//! Exercises the real HTTP model adapter on both sides of a server tool call.
mod support;

use std::fmt::Write as _;
use stonetread::agui;

use axum::{Json, Router, extract::State, http::header, routing::post};
use serde_json::{Value, json};
use stonetread::OpenAiCompatible;
use stonetread::prelude::*;
use stonetread::{ErrorCode, Outcome, agui::Subscribe};
use tokio::sync::mpsc;

/// Returns the scheduled day for a synthetic issue.
#[tool]
async fn scheduled_day(issue: String) -> ToolResult<String> {
    Ok(format!("{issue} Friday"))
}

async fn chat(
    State(seen): State<mpsc::UnboundedSender<Value>>,
    Json(body): Json<Value>,
) -> impl axum::response::IntoResponse {
    let has_result = body["messages"]
        .as_array()
        .expect("the adapter sends a messages array")
        .iter()
        .any(|m| m["role"] == "tool");
    seen.send(body).expect("the test is recording requests");
    let chunks = if has_result {
        vec![json!({"choices":[{"delta":{"content":"Friday."},"finish_reason":"stop"}]})]
    } else {
        vec![
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"provider-1","type":"function"}]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"issue\":"}}]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"scheduled_day","arguments":"\"release\"}"}}]},"finish_reason":"tool_calls"}]}),
        ]
    };
    let mut events = String::new();
    for chunk in chunks {
        writeln!(events, "data: {chunk}\n").expect("writing to a string succeeds");
    }
    events.push_str("data: [DONE]\n\n");
    ([(header::CONTENT_TYPE, "text/event-stream")], events)
}

async fn fixture(app: Router) -> anyhow::Result<(Runtime, tokio::task::JoinHandle<()>)> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let provider = OpenAiCompatible::new("fixture", url, "test")?.max_retries(0);
    let agent = Agent::builder("assistant")
        .model("fixture")
        .collaboration(Collaboration::new().max_tasks(1))
        .tool(scheduled_day)
        .build()?;
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(provider)
        .agent(agent)
        .build()
        .await?;
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .await
            .expect("serve the model fixture");
    });
    Ok((runtime, server))
}

#[tokio::test]
async fn truncated_arguments_are_counted_even_when_the_name_never_arrives() {
    let app = Router::new().route("/chat/completions", post(async || {
        let chunk = json!({"choices":[{
            "delta":{"tool_calls":[{"index":0,"id":"partial","function":{"arguments":"abcdef"}}]},
            "finish_reason":"length"
        }]});
        ([(header::CONTENT_TYPE, "text/event-stream")], format!("data: {chunk}\n\ndata: [DONE]\n\n"))
    }));
    let (runtime, server) = fixture(app).await.unwrap();
    let request = RunRequest::new("truncated", "assistant").message(Message::user("When?"));
    let run = runtime.run(request).await.unwrap();
    let result = support::within("truncated call", run.wait()).await.unwrap();
    assert!(matches!(result.outcome, Outcome::Failed(e) if e.code() == ErrorCode::ModelFailed));
    // The default estimator counts the six bytes once, with no tool name or output text.
    assert_eq!(result.usage.output_tokens, 2);
    runtime.shutdown().await;
    server.abort();
}

#[tokio::test]
async fn arguments_before_the_name_replay_in_bounded_utf8_deltas() -> anyhow::Result<()> {
    // One multibyte character straddles the 64 KiB split in the accumulated arguments.
    let arguments = json!({"issue": "🌳".repeat(18_000)}).to_string();
    let (a, b) = arguments.split_at(arguments.floor_char_boundary(arguments.len() / 2));
    let mut stream = String::new();
    for part in [a, b] {
        let call = json!({"index": 0, "function": {"arguments": part}});
        let chunk = json!({"choices": [{"delta": {"tool_calls": [call]}}]});
        writeln!(stream, "data: {chunk}\n")?;
    }
    let name = json!({"index": 0, "function": {"name": "scheduled_day"}});
    let last =
        json!({"choices": [{"delta": {"tool_calls": [name]}, "finish_reason": "tool_calls"}]});
    writeln!(stream, "data: {last}\n")?;
    let respond = async |State(stream): State<String>, Json(body): Json<Value>| {
        let data = if body["messages"].as_array().unwrap().last().unwrap()["role"] == "tool" {
            let done = json!({"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]});
            format!("data: {done}\n\n")
        } else {
            stream
        };
        ([(header::CONTENT_TYPE, "text/event-stream")], data)
    };
    let app = Router::new()
        .route("/chat/completions", post(respond))
        .with_state(stream);
    let (runtime, server) = fixture(app).await?;
    let thread = ThreadId::generate();
    let request = RunRequest::new(&thread, "assistant").message(Message::user("When?"));
    let run = runtime.run(request).await?;
    assert_eq!(
        support::within("late name", run.wait()).await?.outcome,
        Outcome::Succeeded
    );
    let mut frames =
        agui::subscribe(&runtime, &thread, Subscribe::beginning().until_idle()).await?;
    let mut replayed = String::new();
    while let Some(frame) = support::within("replay", frames.next()).await {
        if let stonetread::agui::Event::ToolCallArgs(piece) = frame?.known_event() {
            assert!(piece.delta.len() <= 64 * 1024);
            replayed.push_str(&piece.delta);
        }
    }
    assert_eq!(replayed, arguments);
    runtime.shutdown().await;
    server.abort();
    Ok(())
}

#[tokio::test]
async fn model_and_tool_share_the_call_reference_across_http_turns() {
    let (seen, mut requests) = mpsc::unbounded_channel();
    let app = Router::new()
        .route("/chat/completions", post(chat))
        .with_state(seen);
    let (runtime, server) = fixture(app).await.unwrap();

    let request =
        RunRequest::new("calendar", "assistant").message(Message::user("When is the release?"));
    let run = runtime.run(request).await.unwrap();
    let result = support::within("two model turns", run.wait())
        .await
        .unwrap();
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert!(result.text().contains("Friday."));

    let first = requests.try_recv().unwrap();
    let functions = first["tools"].as_array().unwrap();
    let offered = functions
        .iter()
        .find(|tool| tool["function"]["name"] == "scheduled_day")
        .unwrap();
    assert_eq!(
        offered["function"]["parameters"]["properties"]["issue"]["type"],
        "string"
    );

    let second = requests.try_recv().unwrap();
    let messages = second["messages"].as_array().unwrap();
    let assistant = messages
        .iter()
        .find(|msg| msg["tool_calls"].is_array())
        .unwrap();
    let call = &assistant["tool_calls"][0];
    let output = messages.iter().find(|msg| msg["role"] == "tool").unwrap();
    assert!(call["id"].as_str().is_some_and(|key| !key.is_empty()));
    assert_eq!(output["tool_call_id"], call["id"]);
    assert_eq!(call["function"]["name"], "scheduled_day");
    let arguments: Value =
        serde_json::from_str(call["function"]["arguments"].as_str().unwrap()).unwrap();
    assert_eq!(arguments, json!({"issue":"release"}));
    assert!(
        output["content"]
            .as_str()
            .unwrap()
            .contains("release Friday")
    );
    assert!(requests.try_recv().is_err());
    runtime.shutdown().await;
    server.abort();
}

#[tokio::test]
async fn scheduler_addresses_are_absent_from_the_model_wire() -> anyhow::Result<()> {
    let (send, mut calls) = mpsc::unbounded_channel();
    let app = Router::new().route(
        "/chat/completions",
        post(move |Json(body): Json<Value>| {
            send.send(body).unwrap();
            async {
                let event = json!({"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]});
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    format!("data: {event}\n\ndata: [DONE]\n\n"),
                )
            }
        }),
    );
    let (runtime, server) = fixture(app).await?;
    let room = ThreadId::from("host-private-room");
    let task = runtime
        .start_task(TaskRequest::new(
            &room,
            "assistant",
            &Author::user("visitor"),
            "key",
            "Hi",
        ))
        .await?;
    let done = support::within("single model response", task.wait()).await?;
    assert_eq!(done.result.as_deref(), Some("ok"));
    let request = calls.recv().await.unwrap().to_string();
    assert!(!request.contains(room.as_str()));
    assert!(!request.contains(task.id()));
    assert!(!request.contains(&done.instance_id));
    runtime.shutdown().await;
    server.abort();
    Ok(())
}
