//! examples/client-tools.md as tests. The page's handler (C1, lines
//! 56–94) is in `tests/example_server.rs`, served by the test server.
//!
//! | block | lines | placed |
//! | --- | --- | --- |
//! | C2 | 198–221 | `client_tools_block_2(runtime, thread)`, `use serde_json::json; use stonetread::agui;` added |
//!
//! Lint allowances for the tests: `clippy::unwrap_used`, `clippy::assert_is_empty` (the pages
//! write `assert!(x.is_empty())`, and so do these tests).

#![allow(clippy::unwrap_used, clippy::assert_is_empty)]

mod support;

use std::time::Duration;

use serde_json::json;
use stonetread::ToolCallStatus;
use stonetread::prelude::*;
use stonetread::testing::{Reply, ScriptedProvider};
use stonetread::{ClientToolResult, ErrorCode, Outcome, RunStatus, Subscribe};
use stonetread::{ClockOffset, ToolCallId};
use support::{approval_tool, calls, client_tool, request, request_text, runs, wait_idle, within};

// ---- C2, lines 198–221 ----

#[rustfmt::skip]
async fn client_tools_block_2(runtime: &Runtime, thread: ThreadId) -> stonetread::Result<()> {
    use serde_json::json;
    use stonetread::agui;

    let open_page = agui::Tool::builder("open_page")
        .description("앱의 화면을 연다")
        .parameters(json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}))
        .build();

    let run = runtime
        .run(RunRequest::new(&thread, "instance:budeul")
            .message(Message::user("봄 행사 프로젝트 열어 줘").author("user:1"))
            .client_tools(vec![open_page])
            .requested_by(Author::user("1")))
        .await?;

    // run은 성공으로 끝나고, 결과를 기다리는 호출이 남는다.
    let result = run.wait().await?;
    assert!(matches!(result.outcome, Outcome::Succeeded));
    let call = &result.client_tool_calls[0];
    assert_eq!(call.name, "open_page");

    // 브라우저 대신 결과를 넘긴다. budeul의 run이 줄에 서고, 그 handle이 돌아온다.
    let next = runtime
        .submit_tool_results(&thread, vec![ClientToolResult::new(&call.id, "봄 행사 프로젝트 화면을 열었다")])
        .await?;
    let result = next[0].wait().await?;
    println!("{}", result.text());   // "봄 행사 프로젝트를 열었습니다."
    Ok(())
}

// ---- tests ----

struct Setup {
    store: MemoryStore,
    clock: ClockOffset,
    provider: ScriptedProvider,
    runtime: Runtime,
}

impl Setup {
    /// `instance:budeul` with an approval tool `send`; the clock moves and the ticks are the
    /// test's when `manual`.
    async fn new(provider: ScriptedProvider, manual: bool) -> Self {
        let clock = ClockOffset::new();
        let store = MemoryStore::with_clock(clock.clone());
        let mut builder = support::builder(&store, &provider)
            .agent(
                Agent::builder("instance:budeul")
                    .model("scripted")
                    .tool(approval_tool("send"))
                    .build()
                    .unwrap(),
            )
            .clock(clock.clone());
        if manual {
            builder = builder.manual_ticks();
        }
        let runtime = builder.build().await.unwrap();
        Self {
            store,
            clock,
            provider,
            runtime,
        }
    }

    /// A run that calls the screen's `open_page`.
    async fn opened(&self, thread: &ThreadId) -> (RunHandle, ToolCallId) {
        let run = self
            .runtime
            .run(
                RunRequest::new(thread, "instance:budeul")
                    .message(Message::user("봄 행사 열어 줘").author("user:1"))
                    .client_tools([client_tool("open_page")]),
            )
            .await
            .unwrap();
        let result = run.wait().await.unwrap();
        assert!(
            matches!(result.outcome, Outcome::Succeeded),
            "{:?}",
            result.outcome
        );
        let call = result.client_tool_calls[0].id.clone();
        (run, call)
    }

    async fn end(self) {
        self.runtime.shutdown().await;
        self.provider.assert_done();
    }
}

fn opens() -> Reply {
    Reply::call("open_page", json!({ "path": "/projects/spring" }))
}

#[tokio::test]
async fn the_browserless_flow_of_the_page() -> stonetread::Result<()> {
    let s = Setup::new(
        ScriptedProvider::new()
            .then(opens())
            .then_text("봄 행사 프로젝트를 열었습니다."),
        false,
    )
    .await;
    let thread = ThreadId::generate();
    client_tools_block_2(&s.runtime, thread.clone()).await?;
    let told = request_text(&s.provider, 1);
    assert!(told.contains("봄 행사 프로젝트 화면을 열었다"), "{told}");
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn the_run_request_stream_ends_when_the_thread_waits_for_the_client() -> stonetread::Result<()>
{
    let s = Setup::new(ScriptedProvider::new().then(opens()), false).await;
    let thread = ThreadId::generate();
    let mut frames = s
        .runtime
        .subscribe(&thread, Subscribe::join().until_idle())
        .await?;
    s.opened(&thread).await;
    let mut ended_with = None;
    within("the stream to end", async {
        while let Some(frame) = frames.next().await {
            ended_with = Some(frame.unwrap().known_event());
        }
    })
    .await;
    assert!(
        matches!(ended_with, Some(stonetread::agui::Event::RunFinished(_))),
        "{ended_with:?}"
    );
    assert_eq!(
        calls(&s.store, &thread).await[0].status,
        ToolCallStatus::AwaitingClient
    );
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn a_tool_message_in_the_next_request_carries_the_run_on() -> stonetread::Result<()> {
    let s = Setup::new(
        ScriptedProvider::new()
            .then(opens())
            .then_text("열었습니다"),
        false,
    )
    .await;
    let thread = ThreadId::generate();
    let (_, call) = s.opened(&thread).await;
    let body = request(
        &thread,
        json!([{ "id": "res-1", "role": "tool", "toolCallId": call.as_str(), "content": "열었다" }]),
        json!([]),
        json!([]),
    );
    let received = s
        .runtime
        .receive(&thread, &body, &Author::user("1"))
        .await?;
    assert!(received.messages.is_empty());
    assert_eq!(received.continued.len(), 1);
    assert_eq!(received.continued[0].wait().await?.text(), "열었습니다");
    // The result is stored under the screen's id for its tool message.
    let stored = s.runtime.stored_messages(&thread).await?;
    assert!(stored.iter().any(|m| m.id == "res-1"));
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn a_second_result_for_one_call_is_ignored() -> stonetread::Result<()> {
    let s = Setup::new(
        ScriptedProvider::new()
            .then(opens())
            .then_text("열었습니다"),
        false,
    )
    .await;
    let thread = ThreadId::generate();
    let (_, call) = s.opened(&thread).await;
    let first = s
        .runtime
        .submit_tool_results(&thread, [ClientToolResult::new(&call, "처음")])
        .await?;
    first[0].wait().await?;
    let again = s
        .runtime
        .submit_tool_results(&thread, [ClientToolResult::new(&call, "다시")])
        .await?;
    assert!(again.is_empty(), "nothing carries on");
    let told = request_text(&s.provider, 1);
    assert!(told.contains("처음") && !told.contains("다시"), "{told}");
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn a_result_for_an_unknown_call_is_tool_call_not_found() -> stonetread::Result<()> {
    let s = Setup::new(ScriptedProvider::new().then(opens()), false).await;
    let thread = ThreadId::generate();
    s.opened(&thread).await;
    let error = s
        .runtime
        .submit_tool_results(&thread, [ClientToolResult::new("no-such-call", "열었다")])
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ToolCallNotFound);
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn an_approval_and_a_client_tool_in_one_step_carry_on_in_one_run() -> stonetread::Result<()> {
    let s = Setup::new(
        ScriptedProvider::new()
            .then(Reply::call("send", json!({})).and_call("open_page", json!({ "path": "/" })))
            .then_text("보내고 열었습니다"),
        false,
    )
    .await;
    let thread = ThreadId::generate();
    let result = s
        .runtime
        .run(
            RunRequest::new(&thread, "instance:budeul")
                .message(Message::user("보내고 열어 줘").author("user:1"))
                .client_tools([client_tool("open_page")]),
        )
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(asks) = &result.outcome else {
        panic!("{:?}", result.outcome)
    };
    let call = result.client_tool_calls[0].id.clone();
    // CopilotKit sends both in one request.
    let body = request(
        &thread,
        json!([{ "id": "res-1", "role": "tool", "toolCallId": call.as_str(), "content": "열었다" }]),
        json!([{ "interruptId": asks[0].id.as_str(), "status": "resolved", "payload": { "approved": true } }]),
        json!([]),
    );
    let received = s
        .runtime
        .receive(&thread, &body, &Author::user("1"))
        .await?;
    assert_eq!(received.continued.len(), 1, "one run carries both on");
    assert_eq!(
        received.continued[0].wait().await?.text(),
        "보내고 열었습니다"
    );
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn the_client_tool_clock_does_not_run_while_an_interrupt_is_open() -> stonetread::Result<()> {
    let s = Setup::new(
        ScriptedProvider::new()
            .then(Reply::call("send", json!({})).and_call("open_page", json!({}))),
        true,
    )
    .await;
    let control = s.runtime.test_control();
    let thread = ThreadId::generate();
    s.runtime
        .run(
            RunRequest::new(&thread, "instance:budeul")
                .message(Message::user("보내고 열어 줘").author("user:1"))
                .client_tools([client_tool("open_page")]),
        )
        .await?
        .wait()
        .await?;
    // An approval is open: the client tool's clock is stopped.
    s.clock.advance(Duration::from_secs(120));
    control.tick_sweep().await;
    let open = calls(&s.store, &thread).await;
    let client = open.iter().find(|call| call.name == "open_page").unwrap();
    assert_eq!(client.status, ToolCallStatus::AwaitingClient);
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn a_client_tool_call_expires_after_client_tool_timeout() -> stonetread::Result<()> {
    let s = Setup::new(
        ScriptedProvider::new()
            .then(opens())
            .then_text("화면이 답하지 않았습니다"),
        true,
    )
    .await;
    let control = s.runtime.test_control();
    let thread = ThreadId::generate();
    s.opened(&thread).await;
    s.clock.advance(Duration::from_secs(61));
    control.tick_sweep().await;
    assert_eq!(
        calls(&s.store, &thread).await[0].status,
        ToolCallStatus::Expired
    );
    // No run is queued for it (C4).
    assert!(
        runs(&s.store, &thread)
            .await
            .iter()
            .all(|run| run.status != RunStatus::Queued)
    );

    // The agent's next run reads it.
    s.runtime
        .run(
            RunRequest::new(&thread, "instance:budeul")
                .message(Message::user("열었어?").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    let told = request_text(&s.provider, 1);
    assert!(
        told.to_lowercase().contains("screen") || told.contains("화면"),
        "{told}"
    );
    s.end().await;
    Ok(())
}

#[tokio::test]
async fn cancel_closes_a_waiting_client_tool_call() -> stonetread::Result<()> {
    let s = Setup::new(ScriptedProvider::new().then(opens()), false).await;
    let thread = ThreadId::generate();
    let (run, call) = s.opened(&thread).await;
    run.cancel().await?;
    assert_eq!(
        calls(&s.store, &thread).await[0].status,
        ToolCallStatus::Cancelled
    );
    // A result after the stop queues nothing (review-store A.3).
    let handles = s
        .runtime
        .submit_tool_results(&thread, [ClientToolResult::new(&call, "늦었다")])
        .await?;
    assert!(handles.is_empty());
    wait_idle(&s.store, &thread).await;
    assert!(
        runs(&s.store, &thread)
            .await
            .iter()
            .all(|run| run.status != RunStatus::Queued)
    );
    s.end().await;
    Ok(())
}
