//! `stonetread::testing`: `ScriptedToolset`, `tool_context`,
//! `run_start`, `observers_delivered`.
//!
//! Lint allowances for the tests: `clippy::unwrap_used`, `clippy::assert_is_empty` (the pages
//! write `assert!(x.is_empty())`, and so do these tests).

#![allow(clippy::unwrap_used, clippy::assert_is_empty)]

mod support;

use std::sync::Arc;
use std::time::Duration;
use stonetread::agui;

use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::{
    Pause, Reply, ScriptedProvider, ScriptedToolset, observers_delivered, run_start, tool_context,
};
use stonetread::{ClockOffset, Store, Toolset, ToolsetTool};
use stonetread::{
    ErrorCode, FinishedRun, ObserverError, Outcome, Question, RunObserver, StoredMessage,
    ToolsetPolicy, agui::Subscribe, callbacks::BoxFuture,
};
use support::{builder, within};
use tokio::sync::Notify;

fn notion() -> ScriptedToolset {
    ScriptedToolset::new("notion")
        .tool("create_page", "Notion에 페이지를 만든다")
        .returns(
            "create_page",
            json!({ "url": "https://notion.example/p/1" }),
        )
}

fn with_toolset(toolset: &ScriptedToolset) -> Agent {
    Agent::builder("assistant")
        .model("scripted")
        .toolset(toolset.clone())
        .build()
        .unwrap()
}

#[tokio::test]
async fn scripted_toolset_lists_its_tools_and_records_calls() -> stonetread::Result<()> {
    let notion = notion().gate(|_tool, _args, _cx| PermissionDecision::Open);
    let listing = notion
        .list_tools(&run_start("assistant", &ThreadId::generate()))
        .await
        .unwrap();
    assert_eq!(listing.tools.len(), 1);
    assert_eq!(listing.tools[0].name(), "create_page");
    assert_eq!(
        listing.tools[0].input_schema(),
        &json!({ "type": "object" })
    );
    assert!(!listing.stale);

    let provider = ScriptedProvider::new()
        .then_call("notion__create_page", json!({ "title": "회의록" }))
        .then_text("만들었습니다");
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(with_toolset(&notion))
        .build()
        .await?;
    let thread = ThreadId::generate();
    let result = runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("페이지 만들어 줘").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    assert_eq!(result.text(), "만들었습니다");

    let calls = notion.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].tool, "create_page");
    assert_eq!(calls[0].arguments, json!({ "title": "회의록" }));
    // The result as compact JSON reached the model.
    assert!(
        provider.requests()[1]
            .messages()
            .iter()
            .any(|m| m.text().contains(r#"{"url":"https://notion.example/p/1"}"#))
    );

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn scripted_toolset_without_a_gate_asks_every_call() -> stonetread::Result<()> {
    let notion = notion();
    let provider = ScriptedProvider::new().then_call("notion__create_page", json!({}));
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(with_toolset(&notion))
        .build()
        .await?;
    let thread = ThreadId::generate();
    let result = runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("페이지 만들어 줘").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(asks) = &result.outcome else {
        panic!("the toolset call asks: {:?}", result.outcome);
    };
    assert_eq!(asks[0].message, "Run notion__create_page?");
    assert!(notion.calls().is_empty());

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn scripted_toolset_owner_alone_may_approve() -> stonetread::Result<()> {
    let notion = notion()
        .account("jiyoung@example.com")
        .account_owner(Author::user("jiyoung"));
    let provider = ScriptedProvider::new()
        .then_call("notion__create_page", json!({}))
        .then_text("만들었습니다");
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(with_toolset(&notion))
        .build()
        .await?;
    let thread = ThreadId::generate();
    let result = runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("페이지 만들어 줘").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(asks) = &result.outcome else {
        panic!("the toolset call asks: {:?}", result.outcome);
    };

    // The requester is not the account's owner.
    let refused = runtime
        .answer(&thread, [Answer::approve(&asks[0].id)], &Author::user("1"))
        .await;
    assert_eq!(refused.unwrap_err().code(), ErrorCode::AnswerNotAllowed);
    let result = runtime
        .answer(
            &thread,
            [Answer::approve(&asks[0].id)],
            &Author::user("jiyoung"),
        )
        .await?
        .wait()
        .await?;
    assert_eq!(result.text(), "만들었습니다");
    assert_eq!(notion.calls().len(), 1);

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn tool_context_builds_a_context_with_data_and_who_asked() {
    let cx = tool_context("assistant")
        .thread("t-1")
        .run("r-1")
        .tool_call("c-1")
        .requested_by("user:1")
        .approved_by(Author::user("2"))
        .input(json!({ "env": "staging" }))
        .data(7_u32)
        .data(String::from("first"))
        .data(String::from("second"))
        .build();
    assert_eq!(cx.conversation_id().map(ThreadId::as_str), Some("t-1"));
    assert_eq!(cx.run_id(), "r-1");
    assert_eq!(cx.tool_call_id(), "c-1");
    assert_eq!(cx.agent(), "assistant");
    assert_eq!(cx.requested_by().map(Author::id), Some("user:1"));
    assert_eq!(cx.approved_by().map(Author::id), Some("user:2"));
    assert_eq!(cx.input(), Some(&json!({ "env": "staging" })));
    assert_eq!(*cx.data::<u32>(), 7);
    assert_eq!(
        cx.data::<String>(),
        "second",
        "a second value of a type replaces the first"
    );
    assert!(!cx.is_cancelled());
    assert!(
        cx.post_question(Question::new("물어도 될까요?"))
            .await
            .is_err()
    );

    // The defaults: new ids, nobody, nothing.
    let plain = tool_context("assistant").build();
    assert!(plain.requested_by().is_none() && plain.approved_by().is_none());
    assert!(plain.input().is_none() && plain.try_data::<u32>().is_none());
    assert_ne!(plain.scope(), tool_context("assistant").build().scope());
}

#[test]
fn run_start_has_attempt_one_and_nobody_who_asked() {
    let thread = ThreadId::generate();
    let start = run_start("instance:aa", &thread);
    assert_eq!(start.conversation_id(), Some(&thread));
    assert_eq!(start.agent(), "instance:aa");
    assert_eq!(start.attempt(), 1);
    assert!(start.requested_by().is_none());
    assert_ne!(start.run_id(), run_start("instance:aa", &thread).run_id());
}

/// Waits inside its call until the test lets it go.
#[derive(Clone, Default)]
struct Held {
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

impl RunObserver for Held {
    fn run_finished<'a>(
        &'a self,
        _runtime: &'a Runtime,
        _run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            self.entered.notify_one();
            self.release.notified().await;
            Ok(())
        })
    }
}

#[tokio::test]
async fn observers_delivered_waits_for_a_held_observer() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new().then_text("끝");
    let held = Held::default();
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(Agent::builder("assistant").model("scripted").build()?)
        .observer("held", held.clone())
        .build()
        .await?;
    let thread = ThreadId::generate();
    runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("해 줘").author("user:1")))
        .await?
        .wait()
        .await?;
    within("the observer to be called", held.entered.notified()).await;

    assert!(
        tokio::time::timeout(Duration::from_millis(50), observers_delivered(&runtime))
            .await
            .is_err(),
        "the held observer is not delivered yet"
    );
    held.release.notify_one();
    within("the observers", observers_delivered(&runtime)).await?;

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// The toolset's gate reaches a call of a scripted toolset (keeps `ToolsetTool` in use).
#[test]
fn scripted_toolset_gate_reads_the_tool() {
    let notion = notion().gate(|tool: &ToolsetTool, _args, _cx| {
        if tool.name() == "create_page" {
            PermissionDecision::Open
        } else {
            PermissionDecision::deny("no")
        }
    });
    let cx = tool_context("assistant").build();
    let tool = ToolsetTool::builder("create_page")
        .input_schema(json!({}))
        .build();
    // The builder's `gate(f)` shadows the trait's `gate(tool, cx)` (usability note).
    assert_eq!(
        Toolset::gate(&notion, &tool, &serde_json::json!({}), &cx),
        PermissionDecision::Open
    );
}

/// `TestControl::tick_tail` (api.md "테스트용"; `RuntimeBuilder::manual_ticks`): with manual ticks
/// the tailer polls only when told, so a subscription's live frames wait for the tick.
#[tokio::test]
async fn tick_tail_delivers_the_live_frames_under_manual_ticks() -> stonetread::Result<()> {
    let runtime = builder(&MemoryStore::new(), &ScriptedProvider::new())
        .agent(support::scripted_agent("assistant", vec![]))
        .manual_ticks()
        .build()
        .await?;
    let thread = ThreadId::generate();
    runtime
        .append(&thread, [Message::user("가").author("user:1")])
        .await?;
    let mut frames = agui::subscribe(&runtime, &thread, Subscribe::join()).await?;
    // The catch-up reads the store itself; its last frame carries the position (the first frame
    // with an id). Waiting for it, not for a pause in the frames, holds on a slow machine too.
    within("the catch-up", async {
        while frames.next().await.unwrap().unwrap().seq.is_none() {}
    })
    .await;
    let before = runtime.last_event_seq(&thread).await?;

    runtime
        .append(&thread, [Message::user("나").author("user:1")])
        .await?;
    assert!(
        tokio::time::timeout(Duration::from_millis(50), frames.next())
            .await
            .is_err(),
        "a live frame came before the tailer was ticked"
    );
    runtime.test_control().tick_tail().await;
    let frame = within("the live frame", frames.next()).await.unwrap()?;
    assert!(frame.seq.is_some_and(|seq| seq > before), "{frame:?}");
    runtime.shutdown().await;
    Ok(())
}

/// `ScriptedToolset::idempotent`: the tools named are listed as idempotent (they may be run again
/// once on their own when their result is unknown); the others are not.
#[tokio::test]
async fn scripted_toolset_marks_the_idempotent_tools() {
    let toolset = ScriptedToolset::new("notion")
        .tool("search", "Searches.")
        .tool("create_page", "Creates a page.")
        .idempotent(["search"]);
    let listing = toolset
        .list_tools(&run_start("assistant", &ThreadId::generate()))
        .await
        .unwrap();
    let marks: Vec<(&str, bool)> = listing
        .tools
        .iter()
        .map(|tool| (tool.name(), tool.is_idempotent()))
        .collect();
    assert_eq!(marks, [("search", true), ("create_page", false)]);
}

/// `TestControl::tick_lease` under manual ticks: a held run's lease is renewed only by the
/// tick, from the clock's now then.
#[tokio::test]
async fn tick_lease_renews_the_lease_of_a_held_run() -> stonetread::Result<()> {
    let clock = ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    let held = Pause::new();
    let provider =
        ScriptedProvider::new().then(Reply::text("오래 걸린다").pause_after(0, held.clone()));
    let runtime = builder(&store, &provider)
        .agent(support::scripted_agent("assistant", vec![]))
        .clock(clock.clone())
        .manual_ticks()
        .build()
        .await?;
    let run = runtime
        .run(
            RunRequest::new(ThreadId::generate(), "assistant")
                .message(Message::user("해 줘").author("user:1")),
        )
        .await?;
    within("the model", held.entered()).await;
    let lease = || async {
        store
            .run(&run.run_ref())
            .await
            .unwrap()
            .unwrap()
            .lease_until
    };
    let before = lease().await.expect("a held run has a lease");

    clock.advance(Duration::from_secs(5));
    assert_eq!(lease().await, Some(before), "no renewal without the tick");
    runtime.test_control().tick_lease().await;
    let after = lease().await.unwrap();
    assert!(
        after >= before + time::Duration::seconds(5),
        "renewed from the later now: {before} -> {after}"
    );

    held.release();
    within("the run", run.wait()).await?;
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// `TestControl::suspend` and `resume`: a frozen process makes no store call, so its run does
/// not finish (the model's answer is not stored); once the process goes on, it does.
#[tokio::test]
async fn a_suspended_runtime_writes_nothing_until_it_is_resumed() -> stonetread::Result<()> {
    let held = Pause::new();
    let provider = ScriptedProvider::new().then(Reply::text("끝났다").pause_after(0, held.clone()));
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(support::scripted_agent("assistant", vec![]))
        .manual_ticks()
        .build()
        .await?;
    let thread = ThreadId::generate();
    let run = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("해 줘").author("user:1")))
        .await?;
    within("the model", held.entered()).await;

    let control = runtime.test_control();
    control.suspend();
    held.release();
    let waiting = tokio::spawn(async move { run.wait().await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !waiting.is_finished(),
        "the run finished while the process was frozen"
    );
    let texts = |messages: Vec<StoredMessage>| -> Vec<String> {
        messages.iter().map(|m| m.text().to_owned()).collect()
    };
    assert_eq!(texts(runtime.stored_messages(&thread).await?), ["해 줘"]);

    control.resume();
    let result = within("the run after resume", waiting).await.unwrap()?;
    assert_eq!(result.text(), "끝났다");
    assert_eq!(
        texts(runtime.stored_messages(&thread).await?),
        ["해 줘", "끝났다"]
    );
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn scripted_policy_uses_the_validated_arguments() {
    let set = notion().policy(
        ToolsetPolicy::closed("no")
            .approval(["create_page"], Approval::new().remember("write:{project}")),
    );
    let model = ScriptedProvider::new().then_call("notion__create_page", json!({"project":"demo"}));
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("assistant")
                .model("scripted")
                .toolset(set.clone())
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let run = runtime
        .run(RunRequest::new("t-1", "assistant").requested_by("user:1"))
        .await
        .unwrap();
    let Outcome::Interrupted(asks) = run.wait().await.unwrap().outcome else {
        panic!("approval")
    };
    assert_eq!(asks[0].remember.as_ref().unwrap().key, "write:demo");
    assert!(set.calls().is_empty());
    runtime.shutdown().await;
    model.assert_done();
}
