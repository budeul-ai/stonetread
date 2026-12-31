//! Exercises the guide's scripted weather tool, event subscription and HTTP response.

#![allow(dead_code, clippy::unwrap_used, clippy::assert_is_empty)]

mod support;

use serde_json::json;
use support::within;

use stonetread::agui;
use stonetread::agui::Subscribe;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

/// 예제 도시의 날씨를 반환한다.
#[rustfmt::skip]
#[tool]
async fn weather(city: String) -> ToolResult<String> {
    Ok(format!("{city}: 맑음, 12도"))
}

#[rustfmt::skip]
#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new()
        .then_call("weather", json!({ "city": "서울" }))
        .then_text("서울은 맑고 12도입니다.");
    let agent = Agent::builder("assistant")
        .model("scripted")
        .tool(weather)
        .build()?;

    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(provider.clone())
        .agent(agent)
        .build()
        .await?;

    let thread = ThreadId::generate();
    let run = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("서울 날씨 어때?")))
        .await?;

    let result = run.wait().await?;
    println!("{}", result.text());

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[rustfmt::skip]
async fn quickstart_block_2(runtime: &Runtime, thread: ThreadId) -> stonetread::Result<()> {
    use stonetread::agui::Event;

    let mut frames = agui::subscribe(runtime, &thread, Subscribe::beginning().until_idle()).await?;
    runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("서울 날씨 어때?")))
        .await?;

    while let Some(frame) = frames.next().await {
        let frame = frame?;
        match &frame.known_event() {
            Event::TextMessageContent(e) => print!("{}", e.delta),
            Event::ToolCallStart(e) => println!("\n[도구: {}]", e.tool_call_name),
            Event::RunFinished(_) => println!(),
            _ => {}
        }
    }
    Ok(())
}

// ---- Q3, lines 151–175 ----

#[rustfmt::skip]
mod screen {
    use stonetread::prelude::*; // added: the page's first block imports it

    use axum::Router;
    use axum::extract::{Path, State};
    use axum::http::StatusCode;
    use axum::routing::post;
    use stonetread::agui;

    async fn sse_reply(
        runtime: &Runtime, thread: &ThreadId, request: &agui::RunAgentInput, user: &Author,
    ) -> stonetread::Result<agui::Sse> {
        let events = agui::respond(runtime, thread, "assistant", request, user, None).await?;
        Ok(agui::sse(events))
    }

    async fn run(State(runtime): State<Runtime>, Path(thread): Path<ThreadId>, agui::Input(request): agui::Input)
        -> Result<agui::Sse, (StatusCode, String)> {
        sse_reply(&runtime, &thread, &request, &Author::user("1")).await
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
    }

    /// Serve the documented response helper on a test listener.
    pub async fn quickstart_block_3(runtime: Runtime, listener: tokio::net::TcpListener) -> anyhow::Result<()> {
        let router = Router::new()
            .route("/threads/{thread}/runs", post(run))
            .with_state(runtime.clone());
        axum::serve(listener, router).await?;
        Ok(())
    }
}

// ---- tests ----

/// The weather tool called once, then the answer.
fn scripted() -> stonetread::testing::ScriptedProvider {
    stonetread::testing::ScriptedProvider::new()
        .then_call("weather", json!({ "city": "서울" }))
        .then_text("서울은 맑고 12도입니다.")
}

/// The guide's agent and Runtime, with a provider whose calls the tests inspect.
async fn quickstart_runtime(
    provider: &stonetread::testing::ScriptedProvider,
) -> stonetread::Result<Runtime> {
    let agent = Agent::builder("assistant")
        .model("scripted")
        .tool(weather)
        .build()?;

    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(provider.clone())
        .agent(agent)
        .build()
        .await?;
    Ok(runtime)
}

#[tokio::test]
async fn quickstart_runs_with_a_scripted_model() -> stonetread::Result<()> {
    let provider = scripted();
    let runtime = quickstart_runtime(&provider).await?;

    let thread = ThreadId::generate();
    let run = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("서울 날씨 어때?")))
        .await?;

    let result = run.wait().await?;
    println!("{}", result.text());

    runtime.shutdown().await;

    assert_eq!(result.text(), "서울은 맑고 12도입니다.");
    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[1]
            .messages()
            .iter()
            .any(|message| message.text().contains("서울: 맑음, 12도")),
        "the second model request holds the tool's result: {:?}",
        requests[1].messages()
    );
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn the_streamed_frames_of_the_page_print_text_and_the_tool() -> stonetread::Result<()> {
    let provider = scripted();
    let runtime = quickstart_runtime(&provider).await?;
    let thread = ThreadId::generate();

    within(
        "the page's stream to end",
        Box::pin(quickstart_block_2(&runtime, thread.clone())),
    )
    .await?;

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_subscription_from_the_beginning_ends_when_the_thread_is_idle() -> stonetread::Result<()>
{
    use stonetread::agui::Event;

    let provider = scripted();
    let runtime = quickstart_runtime(&provider).await?;
    let thread = ThreadId::generate();

    let mut frames =
        agui::subscribe(&runtime, &thread, Subscribe::beginning().until_idle()).await?;
    let run = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("서울 날씨 어때?")))
        .await?;

    let mut events = Vec::new();
    within("the subscription to end", async {
        while let Some(frame) = frames.next().await {
            events.push(frame.expect("a frame").known_event());
        }
    })
    .await;
    let result = run.wait().await?;

    // A run started by a message of a person is wrapped, so the first frame is its run's start.
    assert!(
        matches!(events.first(), Some(Event::RunStarted(_))),
        "{events:?}"
    );
    assert!(events.iter().any(
        |event| matches!(event, Event::ToolCallStart(start) if start.tool_call_name == "weather")
    ));
    let text: String = events
        .iter()
        .filter_map(|event| match event {
            Event::TextMessageContent(content) => Some(content.delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, result.text());
    assert!(
        matches!(events.last(), Some(Event::RunFinished(_))),
        "{events:?}"
    );

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[test]
fn the_tool_name_description_and_schema_come_from_the_function() {
    let tool = weather();
    assert_eq!(tool.name(), "weather");
    assert_eq!(tool.description(), "예제 도시의 날씨를 반환한다.");
    assert_eq!(
        tool.input_schema(),
        &json!({
            "type": "object",
            "properties": { "city": { "type": "string" } },
            "required": ["city"],
            "additionalProperties": false
        })
    );
}

/// Q3: the page's handler, served on a free port with the scripted model, answers an AG-UI
/// request as the standard client sends it.
#[tokio::test]
async fn the_quickstart_server_answers_an_ag_ui_request() -> stonetread::Result<()> {
    let provider = scripted();
    let runtime = quickstart_runtime(&provider).await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(screen::quickstart_block_3(runtime.clone(), listener));

    let body = json!({
        "threadId": "t-1", "runId": "client-run", "state": {},
        "messages": [{ "id": "u1", "role": "user", "content": "서울 날씨 어때?" }],
        "tools": [], "context": [], "forwardedProps": {},
    });
    let response = reqwest::Client::new()
        .post(format!("{base}/threads/t-1/runs"))
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let frames = within("the response", support::sse::SseReader::new(response).all()).await;
    assert_eq!(
        support::sse::shown_text(frames.iter().map(|(_, event)| event)),
        "서울은 맑고 12도입니다."
    );
    assert!(matches!(
        frames.last().map(|(_, event)| event),
        Some(stonetread::agui::Event::RunFinished(_))
    ));

    server.abort();
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}
