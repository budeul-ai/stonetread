//! examples/quickstart.md as tests (phase 7 brief 3.4).
//!
//! - Q1 (lines 16–49) sits at the root verbatim; its `main` needs Qwen Cloud and is not run.
//!   `quickstart_runs_with_a_scripted_model` runs lines 26–47 with line 34 (`qwen_cloud()?`)
//!   replaced by a `ScriptedProvider`.
//! - Q2 (lines 102–117) is the body of `quickstart_block_2(runtime, thread)`, its `use` inside.
//!
//! Lint allowances for the page's code: `dead_code` (Q1's `main` is not called by the test
//! harness).
//!
//! Lint allowances for the tests: `clippy::unwrap_used`, `clippy::assert_is_empty` (the pages
//! write `assert!(x.is_empty())`, and so do these tests).

#![allow(dead_code, clippy::unwrap_used, clippy::assert_is_empty)]

mod support;

use serde_json::json;
use support::within;

// ---- Q1, lines 16–49, verbatim ----

use stonetread::prelude::*;

/// 도시의 지금 날씨를 알려 준다.
#[rustfmt::skip] // added: the page's lines stay as written
#[tool]
async fn weather(city: String) -> ToolResult<String> {
    Ok(format!("{city}: 맑음, 12도"))
}

#[rustfmt::skip] // added: the page's lines stay as written
#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let agent = Agent::builder("assistant")
        .model("qwen3.7-plus")
        .instructions("너는 짧고 정확하게 답하는 조수다.")
        .tool(weather)
        .build()?;

    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(qwen_cloud()?)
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
    Ok(())
}

// ---- Q2, lines 102–117 ----

#[rustfmt::skip]
async fn quickstart_block_2(runtime: &Runtime, thread: ThreadId) -> stonetread::Result<()> {
    use stonetread::agui::Event;

    let mut frames = runtime.subscribe(&thread, Subscribe::beginning().until_idle()).await?;
    runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("서울 날씨 어때?")))
        .await?;

    while let Some(frame) = frames.next().await {
        let frame = frame?;
        match &frame.event {
            Event::TextMessageContent(e) => print!("{}", e.delta),
            Event::ToolCallStart(e) => println!("\n[도구: {}]", e.tool_call_name),
            Event::RunFinished(_) => println!(),
            _ => {}
        }
    }
    Ok(())
}

// ---- tests ----

/// The weather tool called once, then the answer.
fn scripted() -> stonetread::testing::ScriptedProvider {
    stonetread::testing::ScriptedProvider::new()
        .then_call("weather", json!({ "city": "서울" }))
        .then_text("서울은 맑고 12도입니다.")
}

/// Q1's agent and Runtime (lines 26–37) with the scripted model in place of Qwen Cloud.
async fn quickstart_runtime(
    provider: &stonetread::testing::ScriptedProvider,
) -> stonetread::Result<Runtime> {
    let agent = Agent::builder("assistant")
        .model("qwen3.7-plus")
        .instructions("너는 짧고 정확하게 답하는 조수다.")
        .tool(weather)
        .build()?;

    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        // Line 34 changed: `qwen_cloud()?` → the scripted model, the only provider, so
        // "qwen3.7-plus" resolves to it (api.md "모델 이름으로 제공자를 찾는 순서").
        .model_provider(provider.clone())
        .agent(agent)
        .build()
        .await?;
    Ok(runtime)
}

#[tokio::test]
async fn quickstart_runs_with_a_scripted_model() -> stonetread::Result<()> {
    let provider = scripted();
    // Lines 26–47, line 34 replaced (in `quickstart_runtime`).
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

    let mut frames = runtime
        .subscribe(&thread, Subscribe::beginning().until_idle())
        .await?;
    let run = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("서울 날씨 어때?")))
        .await?;

    let mut events = Vec::new();
    within("the subscription to end", async {
        while let Some(frame) = frames.next().await {
            events.push(frame.expect("a frame").event);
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
    assert_eq!(tool.description(), "도시의 지금 날씨를 알려 준다.");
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
