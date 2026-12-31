//! The Runtime's own rules: the builder's checks, and each method
//! handing its work to the part that does it.
//!
//! Lint allowances for the tests: `clippy::unwrap_used`, `clippy::assert_is_empty` (the pages
//! write `assert!(x.is_empty())`, and so do these tests).

#![allow(clippy::unwrap_used, clippy::assert_is_empty)]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use stonetread::agui;

use futures::future::BoxFuture;
use serde_json::json;
use stonetread::limits::MAX_DURATION;
use stonetread::model::{ModelError, ModelRequest, ModelStream};
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use stonetread::{
    AllowedBy, ClockOffset, ModelProvider, Role, RunRef, RunSummaryQuery, RuntimeBuilder, Store,
    agui::ThreadUpdated,
};
use stonetread::{
    ContextPolicy, ErrorCode, ExecutionScope, FinishedRun, GrantQuery, ModelSpec, NewGrant,
    ObserverError, Outcome, RunObserver, RunStatus, agui::Subscribe,
};
use support::{approval_tool, builder, client_tool, request, scripted_agent, wait_until, within};

fn code_of<T: std::fmt::Debug>(result: stonetread::Result<T>) -> (ErrorCode, String) {
    let error = result.unwrap_err();
    (error.code(), error.message().to_owned())
}

/// A scripted model under another name.
#[derive(Clone)]
struct Named(String, ScriptedProvider);

impl ModelProvider for Named {
    fn name(&self) -> &str {
        &self.0
    }

    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        self.1.stream(request)
    }

    fn model_spec(&self, model: &str) -> Option<ModelSpec> {
        self.1.model_spec(model)
    }
}

/// An observer that does nothing.
struct Quiet;

impl RunObserver for Quiet {
    fn run_finished<'a>(
        &'a self,
        _runtime: &'a Runtime,
        _run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn a_runtime_without_a_store_is_invalid_argument() {
    let (code, message) = code_of(
        Runtime::builder()
            .model_provider(ScriptedProvider::new())
            .agent(scripted_agent("assistant", vec![]))
            .build()
            .await,
    );
    assert_eq!(code, ErrorCode::InvalidArgument);
    assert!(message.contains("a store is required"), "{message}");
}

#[tokio::test]
async fn an_observer_name_used_twice_is_invalid_argument() {
    let (code, message) = code_of(
        builder(&MemoryStore::new(), &ScriptedProvider::new())
            .agent(scripted_agent("assistant", vec![]))
            .observer("feed", Quiet)
            .observer("feed", Quiet)
            .build()
            .await,
    );
    assert_eq!(code, ErrorCode::InvalidArgument);
    assert!(
        message.contains("two observers are named `feed`"),
        "{message}"
    );
}

#[tokio::test]
async fn the_builder_refuses_what_the_store_could_not_hold() {
    let base = || {
        Runtime::builder()
            .store(MemoryStore::new())
            .agent(scripted_agent("assistant", vec![]))
    };
    let provider = ScriptedProvider::new();
    let named = |length: usize| Named("p".repeat(length), provider.clone());
    let year = Duration::from_hours(365 * 24);
    let over = MAX_DURATION + Duration::from_secs(1);

    let cases: Vec<(&str, RuntimeBuilder)> = vec![
        ("model_provider", base().model_provider(named(65))),
        (
            "worker.name",
            base()
                .model_provider(provider.clone())
                .worker(stonetread::WorkerSettings {
                    name: "w".repeat(129),
                    ..stonetread::WorkerSettings::default()
                }),
        ),
        (
            "observer",
            base()
                .model_provider(provider.clone())
                .observer("o".repeat(65), Quiet),
        ),
        (
            "observer",
            base()
                .model_provider(provider.clone())
                .observer("my feed", Quiet),
        ),
        (
            "worker.lease_duration",
            base()
                .model_provider(provider.clone())
                .worker(stonetread::WorkerSettings {
                    lease_duration: over,
                    ..stonetread::WorkerSettings::default()
                }),
        ),
        (
            "limits.client_tool_timeout",
            base()
                .model_provider(provider.clone())
                .limits(stonetread::ExecutionLimits {
                    client_tool_timeout: over,
                    ..stonetread::ExecutionLimits::default()
                }),
        ),
        (
            "limits.question_timeout",
            base()
                .model_provider(provider.clone())
                .limits(stonetread::ExecutionLimits {
                    question_timeout: Some(over),
                    ..stonetread::ExecutionLimits::default()
                }),
        ),
    ];
    for (setting, builder) in cases {
        let (code, message) = code_of(builder.build().await);
        assert_eq!(code, ErrorCode::InvalidArgument, "{setting}: {message}");
        assert!(message.starts_with(setting), "{setting}: {message}");
    }

    // At the limit, each builds.
    let runtime = base()
        .model_provider(named(64))
        .worker(stonetread::WorkerSettings {
            name: "w".repeat(128),
            ..stonetread::WorkerSettings::default()
        })
        .observer("o".repeat(64), Quiet)
        .limits(stonetread::ExecutionLimits {
            client_tool_timeout: year,
            question_timeout: Some(year),
            ..stonetread::ExecutionLimits::default()
        })
        .build()
        .await
        .unwrap();
    runtime.shutdown().await;
}

#[tokio::test]
async fn the_default_worker_name_is_worker_and_twelve_hex_digits() -> stonetread::Result<()> {
    let store = MemoryStore::new();
    let pause = Pause::new();
    let provider = ScriptedProvider::new().then(Reply::text("held").pause_after(0, pause.clone()));
    let runtime = builder(&store, &provider)
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let thread = ThreadId::generate();
    let run = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("안녕").author("user:1")))
        .await?;
    within("the model to be asked", pause.entered()).await;

    let record = store.run(&run.run_ref()).await?.expect("the run exists");
    let owner = record.lease_owner.expect("a running run has an owner");
    let digits = owner
        .strip_prefix("worker-")
        .expect("the owner starts with worker-");
    assert_eq!(digits.len(), 12, "{owner}");
    assert!(
        digits.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "{owner}"
    );

    pause.release();
    run.wait().await?;
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn receive_reads_the_request_and_hands_it_to_the_engine() -> stonetread::Result<()> {
    let store = MemoryStore::new();
    let provider = ScriptedProvider::new()
        .then(Reply::call("send", json!({})).and_call("pick_date", json!({})))
        .then_text("보냈고 화요일로 했습니다");
    let runtime = builder(&store, &provider)
        .agent(scripted_agent("assistant", vec![approval_tool("send")]))
        .build()
        .await?;
    let thread = ThreadId::generate();
    let me = Author::user("1");

    let first = runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("보내고 날짜도 골라 줘").author(&me))
                .client_tools([client_tool("pick_date")]),
        )
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(asks) = &first.outcome else {
        panic!("the approval interrupts the run: {:?}", first.outcome);
    };
    let call = first.client_tool_calls[0].id.clone();

    // One request: the approval in `resume`, the client tool's result, a new message, and the
    // screen's tools.
    let body = request(
        &thread,
        json!([
            { "id": "res-1", "role": "tool", "toolCallId": call.as_str(), "content": "화요일" },
            { "id": "u-new", "role": "user", "content": "고마워" },
        ]),
        json!([{ "interruptId": asks[0].id.as_str(), "status": "resolved", "payload": { "approved": true } }]),
        json!([{ "name": "pick_date", "description": "Picks a date.", "parameters": { "type": "object" } }]),
    );
    let received = agui::receive(&runtime, &thread, &body, &me).await?;

    assert_eq!(received.messages.len(), 1);
    assert_eq!(received.messages[0].id, "u-new");
    assert_eq!(received.messages[0].author.as_ref(), Some(&me));
    assert_eq!(received.client_tools.len(), 1);
    assert_eq!(received.client_tools[0].name, "pick_date");
    assert!(received.skipped_answers.is_empty());
    assert_eq!(received.continued.len(), 1, "{:?}", received.continued);

    let result = received.continued[0].wait().await?;
    assert!(
        matches!(result.outcome, Outcome::Succeeded),
        "{:?}",
        result.outcome
    );
    let calls = store
        .tool_calls(&stonetread::store::ToolCallQuery::new(&thread))
        .await?;
    assert!(
        calls
            .iter()
            .all(|call| call.status == stonetread::ToolCallStatus::Succeeded),
        "{calls:?}"
    );
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn cancel_takes_the_run_ref_of_a_handle() -> stonetread::Result<()> {
    let pause = Pause::new();
    let provider = ScriptedProvider::new().then(Reply::text("held").pause_after(0, pause.clone()));
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let thread = ThreadId::generate();
    let run = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("안녕").author("user:1")))
        .await?;
    within("the model to be asked", pause.entered()).await;

    run.cancel().await?;
    pause.release();
    let result = within("the run to end", run.wait()).await?;
    assert!(
        matches!(result.outcome, Outcome::Cancelled),
        "{:?}",
        result.outcome
    );

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_second_shutdown_waits_for_the_first() -> stonetread::Result<()> {
    let pause = Pause::new();
    let provider = ScriptedProvider::new().then(Reply::text("held").pause_after(0, pause.clone()));
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![]))
        .worker(stonetread::WorkerSettings {
            shutdown_timeout: Duration::from_secs(30),
            ..crate::support::test_worker()
        })
        .build()
        .await?;
    let thread = ThreadId::generate();
    runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("안녕").author("user:1")))
        .await?;
    within("the model to be asked", pause.entered()).await;

    // The first shutdown waits for the held run's step.
    let first = tokio::spawn({
        let runtime = runtime.clone();
        async move { runtime.shutdown().await }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let second = tokio::spawn({
        let runtime = runtime.clone();
        async move { runtime.shutdown().await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!first.is_finished(), "the first shutdown waits for the run");
    assert!(
        !second.is_finished(),
        "the second shutdown waits for the first"
    );

    pause.release();
    within("the first shutdown", first).await.unwrap();
    within("the second shutdown", second).await.unwrap();

    // A third, after both, returns at once.
    within("a third shutdown", runtime.shutdown()).await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn last_event_seq_of_an_unknown_thread_is_zero() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new().then_text("안녕하세요");
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let thread = ThreadId::generate();
    assert_eq!(runtime.last_event_seq(&thread).await?, 0);

    runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("안녕").author("user:1")))
        .await?
        .wait()
        .await?;
    assert!(runtime.last_event_seq(&thread).await? > 0);

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn stored_messages_include_hidden_ones() -> stonetread::Result<()> {
    let runtime = builder(&MemoryStore::new(), &ScriptedProvider::new())
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let thread = ThreadId::generate();
    let mut hidden = Message::user("숨은 맥락");
    hidden.visible = false;
    hidden.for_agent = Some("assistant".into());
    runtime
        .append(
            &thread,
            [Message::user("보이는 글").author("user:1"), hidden],
        )
        .await?;

    let stored = runtime.stored_messages(&thread).await?;
    assert_eq!(stored.len(), 2);
    assert!(stored.iter().any(|m| {
        !m.visible
            && m.text() == "숨은 맥락"
            && m.for_agent
                .as_ref()
                .is_some_and(|agent| agent == "assistant")
    }));
    let snapshot = agui::snapshot(&runtime, &thread).await?;
    assert_eq!(snapshot.messages.len(), 1);
    assert_eq!(snapshot.messages[0].text(), "보이는 글");

    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn watch_yields_each_thread_that_moved() -> stonetread::Result<()> {
    let runtime = builder(&MemoryStore::new(), &ScriptedProvider::new())
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let (a, b) = (ThreadId::generate(), ThreadId::generate());
    let mut watch = agui::watch(&runtime, [a.clone(), b.clone(), a.clone()]).await?;

    runtime
        .append(&a, [Message::user("가").author("user:1")])
        .await?;
    let update: ThreadUpdated = within("a's update", watch.next()).await.unwrap()?;
    assert_eq!(update.thread_id, a);
    assert_eq!(update.last_event_seq, runtime.last_event_seq(&a).await?);

    runtime
        .append(&b, [Message::user("나").author("user:1")])
        .await?;
    let update = within("b's update", watch.next()).await.unwrap()?;
    assert_eq!(update.thread_id, b);
    assert_eq!(update.last_event_seq, runtime.last_event_seq(&b).await?);
    assert!(!update.deleted);

    runtime.shutdown().await;
    Ok(())
}

/// A watched thread that is deleted gives one update with `deleted: true`; the watch then
/// drops it and goes on with the others.
#[tokio::test]
async fn a_deleted_thread_is_told_once_and_dropped_from_the_watch() -> stonetread::Result<()> {
    let runtime = builder(&MemoryStore::new(), &ScriptedProvider::new())
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let (gone, kept) = (ThreadId::generate(), ThreadId::generate());
    for thread in [&gone, &kept] {
        runtime
            .append(thread, [Message::user("가").author("user:1")])
            .await?;
    }
    let mut watch = agui::watch(&runtime, [gone.clone(), kept.clone()]).await?;

    runtime.delete_thread(&gone).await?;
    let update = within("the deleted thread's update", watch.next())
        .await
        .unwrap()?;
    assert_eq!(update.thread_id, gone);
    assert!(update.deleted, "{update:?}");

    // Dropped: the next update is the other thread's.
    runtime
        .append(&kept, [Message::user("나").author("user:1")])
        .await?;
    let update = within("the kept thread's update", watch.next())
        .await
        .unwrap()?;
    assert_eq!(update.thread_id, kept);
    assert!(!update.deleted);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), watch.next())
            .await
            .is_err(),
        "nothing more about the deleted thread"
    );
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn an_empty_watch_stays_open_until_shutdown() -> stonetread::Result<()> {
    let runtime = builder(&MemoryStore::new(), &ScriptedProvider::new())
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let mut watch = agui::watch(&runtime, Vec::<ThreadId>::new()).await?;
    assert!(
        tokio::time::timeout(Duration::from_millis(50), watch.next())
            .await
            .is_err(),
        "an empty watch stays open"
    );
    runtime.shutdown().await;
    // Closed by the shutdown: `SHUT_DOWN` once, then the end.
    let closed = within("the watch to close", watch.next()).await;
    assert!(
        matches!(&closed, Some(Err(error)) if error.code() == ErrorCode::ShutDown),
        "{closed:?}"
    );
    assert!(within("the watch to end", watch.next()).await.is_none());
    Ok(())
}

/// A run that left a client tool call open, on a Runtime whose `may_answer` refuses `user:2`
/// (or everyone, with `refuse_all`).
async fn client_call_open(
    store: &MemoryStore,
    provider: &ScriptedProvider,
    refuse_all: bool,
) -> stonetread::Result<(Runtime, ThreadId, stonetread::ToolCallId)> {
    let runtime = builder(store, provider)
        .agent(scripted_agent("assistant", vec![]))
        .may_answer(move |_question, _answer, by| {
            let allowed = !refuse_all && by.id() != "user:2";
            async move { allowed }
        })
        .build()
        .await?;
    let thread = ThreadId::generate();
    let result = runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("날짜를 골라 줘").author("user:1"))
                .client_tools([client_tool("pick_date")]),
        )
        .await?
        .wait()
        .await?;
    assert!(
        matches!(result.outcome, Outcome::Succeeded),
        "{:?}",
        result.outcome
    );
    let call = result.client_tool_calls[0].id.clone();
    Ok((runtime, thread, call))
}

async fn call_status(
    store: &MemoryStore,
    thread: &ThreadId,
    call: &stonetread::ToolCallId,
) -> stonetread::ToolCallStatus {
    store
        .tool_calls(&stonetread::store::ToolCallQuery::new(thread).ids([call.clone()]))
        .await
        .unwrap()[0]
        .status
}

#[tokio::test]
async fn receive_refuses_a_client_tool_result_the_app_does_not_allow() -> stonetread::Result<()> {
    let store = MemoryStore::new();
    let provider = ScriptedProvider::new().then_call("pick_date", json!({}));
    let (runtime, thread, call) = client_call_open(&store, &provider, false).await?;
    let before = runtime.stored_messages(&thread).await?.len();

    let body = request(
        &thread,
        json!([
            { "id": "res-1", "role": "tool", "toolCallId": call.as_str(), "content": "화요일" },
            { "id": "u-2", "role": "user", "content": "내가 골랐어" },
        ]),
        json!([]),
        json!([]),
    );
    let (code, _) = code_of(agui::receive(&runtime, &thread, &body, &Author::user("2")).await);
    assert_eq!(code, ErrorCode::AnswerNotAllowed);
    assert_eq!(runtime.stored_messages(&thread).await?.len(), before);
    assert_eq!(
        call_status(&store, &thread, &call).await,
        stonetread::ToolCallStatus::AwaitingClient
    );

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn submit_tool_results_is_not_checked_by_may_answer() -> stonetread::Result<()> {
    let store = MemoryStore::new();
    let provider = ScriptedProvider::new()
        .then_call("pick_date", json!({}))
        .then_text("화요일로 했습니다");
    let (runtime, thread, call) = client_call_open(&store, &provider, true).await?;

    let handles = runtime
        .submit_tool_results(
            &thread,
            [stonetread::ClientToolResult::new(call.clone(), "화요일")],
        )
        .await?;
    assert_eq!(handles.len(), 1);
    let result = handles[0].wait().await?;
    assert_eq!(result.text(), "화요일로 했습니다");
    assert_eq!(
        call_status(&store, &thread, &call).await,
        stonetread::ToolCallStatus::Succeeded
    );

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn run_summaries_finds_by_agent_and_threads() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new()
        .then_text("하나")
        .then_text("둘")
        .then_text("셋");
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("writer", vec![]))
        .agent(scripted_agent("reader", vec![]))
        .build()
        .await?;
    let (t1, t2) = (ThreadId::generate(), ThreadId::generate());
    for (thread, agent) in [(&t1, "writer"), (&t2, "writer"), (&t2, "reader")] {
        runtime
            .run(RunRequest::new(thread, agent).message(Message::user("해 줘").author("user:1")))
            .await?
            .wait()
            .await?;
    }

    let writer = runtime
        .run_summaries(RunSummaryQuery::new().agent("writer"))
        .await?;
    assert_eq!(writer.len(), 2);
    assert!(writer.iter().all(|summary| summary.agent == "writer"));
    let in_t2 = runtime
        .run_summaries(RunSummaryQuery::new().threads([t2.clone()]))
        .await?;
    assert_eq!(in_t2.len(), 2);
    assert!(
        in_t2
            .iter()
            .all(|summary| summary.scope.conversation_id() == Some(&t2))
    );
    let both = runtime
        .run_summaries(RunSummaryQuery::new().agent("reader").threads([t2.clone()]))
        .await?;
    assert_eq!(both.len(), 1);
    assert_eq!(both[0].response, "셋");

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn grant_and_revoke_grant_round_trip() -> stonetread::Result<()> {
    let clock = ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    let runtime = builder(&store, &ScriptedProvider::new())
        .agent(scripted_agent("assistant", vec![]))
        .clock(clock.clone())
        .build()
        .await?;
    let thread = ThreadId::generate();
    let me = Author::user("1");
    runtime
        .append(&thread, [Message::user("안녕").author(&me)])
        .await?;
    // The store's clock, a day ahead of the system's: `expires_at` is read from it.
    clock.advance(Duration::from_hours(24));

    let grant = runtime
        .grant(
            NewGrant::new("assistant", "github.push:acme/site")
                .requested_by(&me)
                .thread(&thread)
                .granted_by(&me)
                .expires_in(Duration::from_hours(1)),
        )
        .await?;
    let now = store.now().await?;
    let left = grant.expires_at.expect("an expiry") - now;
    assert!((3590..=3600).contains(&left.whole_seconds()), "{left}");

    let listed = runtime.grants(GrantQuery::new().granted_by(&me)).await?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, grant.id);
    assert_eq!(listed[0].expires_at, grant.expires_at);

    runtime.revoke_grant(grant.id, &me).await?;
    assert!(
        runtime
            .grants(GrantQuery::new().granted_by(&me))
            .await?
            .is_empty()
    );
    let revoked = runtime
        .grants(GrantQuery::new().granted_by(&me).include_revoked())
        .await?;
    assert_eq!(revoked[0].revoked_by.as_ref(), Some(&me));
    // Revoking again is fine.
    runtime.revoke_grant(grant.id, &me).await?;

    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_grant_for_an_unknown_thread_is_thread_not_found_and_for_a_deleted_one_thread_deleted()
-> stonetread::Result<()> {
    let runtime = builder(&MemoryStore::new(), &ScriptedProvider::new())
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let grant = |thread: &ThreadId| {
        NewGrant::new("assistant", "github.push:acme/site")
            .requested_by("user:1")
            .thread(thread)
            .granted_by("user:1")
    };

    let unknown = ThreadId::generate();
    let (code, _) = code_of(runtime.grant(grant(&unknown)).await);
    assert_eq!(code, ErrorCode::ThreadNotFound);

    let archived = ThreadId::generate();
    runtime
        .append(&archived, [Message::user("가").author("user:1")])
        .await?;
    runtime.archive_thread(&archived).await?;
    runtime.grant(grant(&archived)).await?;

    let deleted = ThreadId::generate();
    runtime
        .append(&deleted, [Message::user("나").author("user:1")])
        .await?;
    runtime.delete_thread(&deleted).await?;
    let (code, _) = code_of(runtime.grant(grant(&deleted)).await);
    assert_eq!(code, ErrorCode::ThreadDeleted);

    runtime.shutdown().await;
    Ok(())
}

/// A tool that returns at once.
fn noop() -> Tool {
    Tool::builder("noop")
        .description("Does nothing.")
        .input_schema(json!({ "type": "object" }))
        .function(|_cx, _| async move { Ok::<_, ToolError>("ok") })
}

#[tokio::test]
async fn cancel_of_a_merged_runs_handle_stops_the_run_it_merged_into() -> stonetread::Result<()> {
    let store = MemoryStore::new();
    let (step_1, step_2) = (Pause::new(), Pause::new());
    let provider = ScriptedProvider::new()
        .then(Reply::call("noop", json!({})).pause_after(0, step_1.clone()))
        .then(Reply::text("둘째").pause_after(0, step_2.clone()));
    let runtime = builder(&store, &provider)
        .agent(scripted_agent("assistant", vec![noop()]))
        .build()
        .await?;
    let thread = ThreadId::generate();
    let me = Author::user("1");

    let running = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("하나").author(&me)))
        .await?;
    within("step 1", step_1.entered()).await;
    let more = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("더").author(&me)))
        .await?;
    step_1.release();
    within("step 2", step_2.entered()).await;
    wait_until("the second request to be merged", || async {
        store.run(&more.run_ref()).await.unwrap().unwrap().status == RunStatus::Merged
    })
    .await;

    more.cancel().await?;
    step_2.release();
    let result = within("the running run to end", running.wait()).await?;
    assert!(
        matches!(result.outcome, Outcome::Cancelled),
        "{:?}",
        result.outcome
    );

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn cancelling_the_carrier_stops_the_step() -> stonetread::Result<()> {
    let store = MemoryStore::new();
    let held = Pause::new();
    let sends = Arc::new(AtomicUsize::new(0));
    let send = {
        let sends = sends.clone();
        Tool::builder("send")
            .description("보낸다.")
            .input_schema(json!({ "type": "object" }))
            .function(move |_cx, _| {
                let sends = sends.clone();
                async move {
                    sends.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, ToolError>("sent")
                }
            })
            .approval()
    };
    let provider = ScriptedProvider::new()
        .script(
            "a",
            [
                Reply::call("ask_user", json!({ "question": "제목은?", "wait": false }))
                    .and_call("send", json!({})),
            ],
        )
        .script("o", [Reply::text("다른 일").pause_after(0, held.clone())]);
    let asking = Agent::builder("assistant")
        .model("scripted:a")
        .tool(send)
        .tool(stonetread::tools::ask_user())
        .build()?;
    let other = Agent::builder("other").model("scripted:o").build()?;
    let runtime = builder(&store, &provider)
        .agent(asking)
        .agent(other)
        .build()
        .await?;
    let thread = ThreadId::generate();
    let me = Author::user("1");

    // The asking run posts a card and asks for approval of `send`.
    let first = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("보내 줘").author(&me)))
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(asks) = &first.outcome else {
        panic!("the approval interrupts the run: {:?}", first.outcome);
    };
    // Another agent's run holds the thread, so the carrier waits in the queue.
    let busy = runtime
        .run(RunRequest::new(&thread, "other").message(Message::user("다른 일").author(&me)))
        .await?;
    within("the other run's model", held.entered()).await;
    let carrier = runtime
        .answer(&thread, [Answer::approve(&asks[0].id)], &me)
        .await?;

    carrier.cancel().await?;
    held.release();
    busy.wait().await?;
    let carrier_result = within("the carrier to end", carrier.wait()).await?;
    assert!(
        matches!(carrier_result.outcome, Outcome::Cancelled),
        "{:?}",
        carrier_result.outcome
    );

    assert_eq!(
        sends.load(Ordering::SeqCst),
        0,
        "the approved call never ran"
    );
    let calls = store
        .tool_calls(&stonetread::store::ToolCallQuery::new(&thread))
        .await?;
    let send_call = calls.iter().find(|call| call.name == "send").unwrap();
    assert_eq!(send_call.status, stonetread::ToolCallStatus::Cancelled);
    let questions = store
        .questions(&stonetread::store::QuestionQuery::new(&thread))
        .await?;
    assert!(
        questions
            .iter()
            .all(|question| question.status != stonetread::QuestionStatus::Pending),
        "{questions:?}"
    );
    let card = questions
        .iter()
        .find(|question| !question.blocking)
        .expect("the posted card");
    assert_eq!(card.status, stonetread::QuestionStatus::Cancelled);
    let queued = store
        .runs(&stonetread::store::RunQuery::new(&thread).statuses([RunStatus::Queued]))
        .await?;
    assert!(queued.is_empty(), "{queued:?}");

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

// ---- [Y] ----

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn a_runtime_builds_on_a_pool_made_from_pool_options() -> stonetread::Result<()> {
    let Some(database) = stonetread_store::testing::TestDatabase::create("st_facade").await else {
        return Ok(());
    };
    // A pool of the application's own size, with the store's session setup.
    let pool = stonetread::store::MysqlStore::pool_options()
        .max_connections(24)
        .connect(&database.url())
        .await
        .unwrap();
    let store = stonetread::store::MysqlStore::from_pool(pool).await?;
    let provider = ScriptedProvider::new().then_text("MySQL에서 답한다");
    let runtime = Runtime::builder()
        .store(store)
        .model_provider(provider.clone())
        .agent(scripted_agent("assistant", vec![]))
        .worker(crate::support::test_worker())
        .build()
        .await?;
    let result = runtime
        .run(
            RunRequest::new(ThreadId::generate(), "assistant")
                .message(Message::user("안녕").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    assert_eq!(result.text(), "MySQL에서 답한다");
    runtime.shutdown().await;
    provider.assert_done();

    // A pool whose sessions are not strict is refused.
    let loose = sqlx::mysql::MySqlPoolOptions::new()
        .max_connections(2)
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                sqlx::Executor::execute(conn, "SET SESSION sql_mode = ''").await?;
                Ok(())
            })
        })
        .connect(&database.url())
        .await
        .unwrap();
    let error = stonetread::store::MysqlStore::from_pool(loose)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
    assert!(
        error.message().contains("not strict"),
        "{}",
        error.message()
    );
    Ok(())
}

// ---- Request, response, and recovery paths ----

#[test]
#[allow(clippy::too_many_lines)] // one line per name of the table
fn every_name_of_the_api_is_at_its_path() {
    use stonetread::agui::{self, Event, Input, InputLimit, RunAgentInput, Sse, StreamCheck};
    use stonetread::limits::{
        MAX_TOOL_RESULT_BYTES, MIN_TOOL_RESULT_BYTES, check_tool_name, is_model_tool_name,
    };
    use stonetread::mcp::{CredentialPurpose, CredentialRequest, McpToolset, McpToolsetBuilder};
    use stonetread::prelude::RunRef as RunRefInThePrelude;
    use stonetread::testing::{
        Pause, Reply, ScriptedProvider, ScriptedRequest, ScriptedToolset, TestControl,
        TestToolContext, observers_delivered, run_start, tool_context,
    };
    use stonetread::tools::{AskUser, ask_user};
    use stonetread::{
        Agent, AgentBuilder, AgentKey, AgentResolver, Answer, Author, ClientToolResult,
        ClockOffset, Compaction, ContextAddition, ContextError, ContextPolicy, ContextSource,
        CustomCompaction, CustomSummary, Error, ErrorCode, FinishedRun, GateError, GateOutput,
        Grant, GrantId, GrantQuery, Instruction, Interrupt, IntoTool, MayAnswerOutput, MemoryStore,
        Message, MessageId, ModelParams, ModelProvider, ModelSpec, NewGrant, ObserverError,
        OpenAiCompatible, Outcome, OutputSpeed, PendingQuestion, PermissionDecision,
        PostedQuestion, Question, QuestionId, QuestionKind, QuestionStatus, RecentRuns, Remember,
        RememberOffer, ResolveError, Role, RunHandle, RunId, RunObserver, RunRef, RunRequest,
        RunResult, RunStart, RunStatus, RunSummary, RunSummaryQuery, Runtime, RuntimeBuilder,
        Skill, Store, StoredMessage, SummaryPolicy, ThreadId, Tool, ToolCall, ToolCallId,
        ToolContext, ToolContextParts, ToolError, ToolEvent, ToolResult, Toolset, ToolsetTool,
        Usage,
        agui::Received,
        agui::Subscribe,
        agui::SubscribeStart,
        agui::Subscription,
        agui::{Frame, ThreadSnapshot, ThreadUpdated, ThreadWatch},
        qwen_cloud,
        store::MysqlStore,
        tool,
    };

    fn named<T: ?Sized>() -> &'static str {
        std::any::type_name::<T>()
    }
    let types = [
        named::<Agent>(),
        named::<AgentBuilder>(),
        named::<AgentKey>(),
        named::<dyn AgentResolver>(),
        named::<Answer>(),
        named::<Author>(),
        named::<ClientToolResult>(),
        named::<ClockOffset>(),
        named::<Compaction>(),
        named::<ContextAddition>(),
        named::<ContextError>(),
        named::<ContextPolicy>(),
        named::<dyn ContextSource>(),
        named::<dyn CustomCompaction>(),
        named::<dyn CustomSummary>(),
        named::<Error>(),
        named::<ErrorCode>(),
        named::<FinishedRun>(),
        named::<Frame>(),
        named::<PermissionDecision>(),
        named::<GateError>(),
        named::<Grant>(),
        named::<GrantId>(),
        named::<GrantQuery>(),
        named::<Instruction>(),
        named::<Interrupt>(),
        named::<dyn IntoTool>(),
        named::<MemoryStore>(),
        named::<Message>(),
        named::<MessageId>(),
        named::<ModelParams>(),
        named::<dyn ModelProvider>(),
        named::<ModelSpec>(),
        named::<MysqlStore>(),
        named::<NewGrant>(),
        named::<ObserverError>(),
        named::<OpenAiCompatible>(),
        named::<Outcome>(),
        named::<OutputSpeed>(),
        named::<PendingQuestion>(),
        named::<PostedQuestion>(),
        named::<Question>(),
        named::<QuestionId>(),
        named::<QuestionKind>(),
        named::<QuestionStatus>(),
        named::<Received>(),
        named::<RecentRuns>(),
        named::<Remember>(),
        named::<RememberOffer>(),
        named::<ResolveError>(),
        named::<Role>(),
        named::<RunHandle>(),
        named::<RunId>(),
        named::<dyn RunObserver>(),
        named::<RunRef>(),
        named::<RunRequest>(),
        named::<RunResult>(),
        named::<RunStart>(),
        named::<RunStatus>(),
        named::<RunSummary>(),
        named::<RunSummaryQuery>(),
        named::<Runtime>(),
        named::<RuntimeBuilder>(),
        named::<Skill>(),
        named::<dyn Store>(),
        named::<StoredMessage>(),
        named::<Subscribe>(),
        named::<SubscribeStart>(),
        named::<Subscription>(),
        named::<SummaryPolicy>(),
        named::<ThreadId>(),
        named::<ThreadSnapshot>(),
        named::<agui::ThreadSnapshot>(),
        named::<ThreadUpdated>(),
        named::<ThreadWatch>(),
        named::<Tool>(),
        named::<agui::Tool>(),
        named::<ToolCall>(),
        named::<ToolCallId>(),
        named::<ToolContext>(),
        named::<ToolContextParts>(),
        named::<ToolError>(),
        named::<ToolEvent>(),
        named::<ToolResult<()>>(),
        named::<dyn Toolset>(),
        named::<ToolsetTool>(),
        named::<Usage>(),
        named::<Event>(),
        named::<agui::Message>(),
        named::<Input>(),
        named::<InputLimit>(),
        named::<RunAgentInput>(),
        named::<Sse>(),
        named::<StreamCheck>(),
        named::<CredentialPurpose>(),
        named::<CredentialRequest>(),
        named::<McpToolset>(),
        named::<McpToolsetBuilder>(),
        named::<Pause>(),
        named::<Reply>(),
        named::<ScriptedProvider>(),
        named::<ScriptedRequest>(),
        named::<ScriptedToolset>(),
        named::<TestControl>(),
        named::<TestToolContext>(),
        named::<AskUser>(),
        named::<stonetread::Result<()>>(),
    ];
    assert!(types.iter().all(|name| !name.is_empty()));
    // The functions, and the macro (used throughout tests/tool_macro.rs).
    let _ = (qwen_cloud, ask_user, check_tool_name, is_model_tool_name);
    // What `RuntimeBuilder::store` takes: a store, `Arc<S>` or `Arc<dyn Store>` (review-simplify 2.1).
    let _ = <MemoryStore as stonetread::IntoStore>::into_store;
    // A tool that cannot tell whether its work happened (core's `ToolError::unknown`).
    assert_eq!(ToolError::unknown("cut off").message(), "cut off");
    // The tool result limit: the default at the root, the bounds in `limits`.
    let limits = [
        stonetread::DEFAULT_TOOL_RESULT_LIMIT,
        MIN_TOOL_RESULT_BYTES,
        MAX_TOOL_RESULT_BYTES,
    ];
    assert_eq!(limits, [128 * 1024, 1024, 1024 * 1024]);
    let _ = named::<RunRefInThePrelude>();
    let _ = (
        run_start("assistant", &ThreadId::generate()),
        tool_context("assistant"),
    );
    // The two hook outputs, through what implements them.
    let _ = (
        GateOutput::into_gate(PermissionDecision::Open),
        MayAnswerOutput::into_allowed(true),
    );
    let _ = (agui::decode, agui::frame, agui::sse, agui::last_event_id);
    let _ = observers_delivered;
    let _ = stonetread::sentences::PERMISSION_NOT_CHECKED;
    #[tool]
    /// 경로를 확인한다.
    async fn check(name: String) -> ToolResult<String> {
        Ok(name)
    }
    assert_eq!(check().name(), "check");
}

#[tokio::test]
async fn agui_frame_writes_a_frame_as_the_sse_response_does() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new().then_text("안녕하세요");
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let thread = ThreadId::generate();
    runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("안녕").author("user:1")))
        .await?
        .wait()
        .await?;
    let mut frames =
        agui::subscribe(&runtime, &thread, Subscribe::beginning().until_idle()).await?;
    let first = within("a frame", frames.next()).await.unwrap()?;
    let text = stonetread::agui::frame(&first);
    assert!(
        text.starts_with(&format!("id: {}\ndata: ", first.seq.unwrap())),
        "{text}"
    );
    assert!(text.ends_with("\n\n"), "{text}");
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// A model provider written with `stonetread` alone: it answers every request with the last
/// thing the person said.
struct Echo;

impl ModelProvider for Echo {
    fn name(&self) -> &'static str {
        "echo"
    }

    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        use stonetread::model::{FinishReason, ModelEvent};
        let said = request
            .messages()
            .last()
            .map_or_else(String::new, |message| message.text().to_owned());
        let events: ModelStream = Box::pin(futures::stream::iter([
            Ok(ModelEvent::Text(format!("들은 말: {said}"))),
            Ok(ModelEvent::Finish(FinishReason::Stop)),
        ]));
        Box::pin(async move { Ok(events) })
    }
}

#[tokio::test]
async fn a_model_provider_is_written_with_stonetread_alone() -> stonetread::Result<()> {
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(Echo)
        .agent(Agent::builder("assistant").model("echo").build()?)
        .worker(crate::support::test_worker())
        .build()
        .await?;
    let result = runtime
        .run(
            RunRequest::new(ThreadId::generate(), "assistant")
                .message(Message::user("안녕").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    // The person's message reaches a model with its author (multi-agent.md: "[지영] ..").
    assert_eq!(result.text(), "들은 말: [user:1] 안녕");
    runtime.shutdown().await;
    Ok(())
}

/// Applying the schema is a deploy step (`store.migrate().await?`);
/// a store without it answers its first call with an error that says so.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn a_runtime_on_a_database_without_the_schema_says_to_migrate() -> stonetread::Result<()> {
    let Some(database) = stonetread_store::testing::TestDatabase::create("st_facade").await else {
        return Ok(());
    };
    // `TestDatabase` applies the schema; this test takes it away again (the database itself is
    // still created and dropped by `TestDatabase`).
    let pool = sqlx::mysql::MySqlPoolOptions::new()
        .max_connections(1)
        .connect(&database.url())
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    sqlx::Executor::execute(&mut *conn, "SET FOREIGN_KEY_CHECKS = 0")
        .await
        .unwrap();
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT CAST(table_name AS CHAR) FROM information_schema.tables WHERE table_schema = DATABASE()",
    )
    .fetch_all(&mut *conn)
    .await
    .unwrap();
    for table in tables {
        sqlx::Executor::execute(
            &mut *conn,
            sqlx::AssertSqlSafe(format!("DROP TABLE `{table}`")),
        )
        .await
        .unwrap();
    }
    drop(conn);
    pool.close().await;

    let store = stonetread::store::MysqlStore::connect(&database.url()).await?;
    let runtime = Runtime::builder()
        .store(store)
        .model_provider(ScriptedProvider::new())
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let error = runtime
        .run(
            RunRequest::new(ThreadId::generate(), "assistant")
                .message(Message::user("안녕").author("user:1")),
        )
        .await
        .unwrap_err();
    assert!(error.message().contains("migrate"), "{}", error.message());
    runtime.shutdown().await;
    Ok(())
}

/// A model names its provider as `provider:model`, so two providers of one name are
/// refused.
#[tokio::test]
async fn two_providers_with_one_name_are_invalid_argument() {
    let (code, message) = code_of(
        builder(&MemoryStore::new(), &ScriptedProvider::new())
            .model_provider(ScriptedProvider::new())
            .agent(scripted_agent("assistant", vec![]))
            .build()
            .await,
    );
    assert_eq!(code, ErrorCode::InvalidArgument);
    assert!(
        message.contains("two model providers are named `scripted`"),
        "{message}"
    );
}

// ---- the third pass; the ending is in tests/shutdown.rs ----

/// `status` is the status when the handle was made; `current_status()` reads it now.
#[tokio::test]
async fn current_status_reads_the_store() -> stonetread::Result<()> {
    let held = Pause::new();
    let provider = ScriptedProvider::new()
        .then(Reply::text("첫째").pause_after(0, held.clone()))
        .then_text("둘째");
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![]))
        .agent(scripted_agent("other", vec![]))
        .build()
        .await?;
    let thread = ThreadId::generate();
    let running = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("하나").author("user:1")))
        .await?;
    within("the model", held.entered()).await;
    let queued = runtime
        .run(RunRequest::new(&thread, "other").message(Message::user("둘").author("user:1")))
        .await?;
    assert_eq!(queued.status, Some(RunStatus::Queued));
    assert_eq!(running.current_status().await?, RunStatus::Running);
    assert_eq!(queued.current_status().await?, RunStatus::Queued);

    held.release();
    queued.wait().await?;
    assert_eq!(
        queued.status,
        Some(RunStatus::Queued),
        "the field does not move"
    );
    assert_eq!(queued.current_status().await?, RunStatus::Succeeded);
    assert_eq!(running.current_status().await?, RunStatus::Succeeded);
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// The store is chosen at run time, as an `Arc<dyn Store>`: MySQL when the test
/// database is configured, else memory (the shape operations.md shows).
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn a_runtime_builds_on_an_arc_dyn_store() -> stonetread::Result<()> {
    let database = stonetread_store::testing::TestDatabase::create("st_facade").await;
    let store: Arc<dyn Store> = match &database {
        Some(database) => Arc::new(database.store()),
        None => Arc::new(MemoryStore::new()),
    };
    let provider = ScriptedProvider::new().then_text("골랐다");
    let runtime = Runtime::builder()
        .store(store)
        .model_provider(provider.clone())
        .agent(scripted_agent("assistant", vec![]))
        .worker(crate::support::test_worker())
        .build()
        .await?;
    let result = runtime
        .run(
            RunRequest::new(ThreadId::generate(), "assistant")
                .message(Message::user("골라").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    assert_eq!(result.text(), "골랐다");
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// A second `.store(..)` replaces the first, as builders do.
#[tokio::test]
async fn a_second_store_replaces_the_first() -> stonetread::Result<()> {
    let (first, second) = (MemoryStore::new(), MemoryStore::new());
    let provider = ScriptedProvider::new().then_text("둘째에");
    let runtime = builder(&first, &provider)
        .store(second.clone())
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let thread = ThreadId::generate();
    runtime
        .run(
            RunRequest::new(&thread, "assistant").message(Message::user("어디에").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    assert_eq!(support::runs(&second, &thread).await.len(), 1);
    assert!(support::runs(&first, &thread).await.is_empty());
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// Stopping a thread nobody wrote in yet is fine, as reading it is.
#[tokio::test]
async fn cancel_thread_of_an_unknown_thread_is_ok() -> stonetread::Result<()> {
    let runtime = builder(&MemoryStore::new(), &ScriptedProvider::new())
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    runtime.cancel_thread(&ThreadId::generate()).await?;
    runtime.shutdown().await;
    Ok(())
}

// ---- Reconnect to an existing run ----

/// Runtimes A and B on one store: B makes a handle on A's run and waits to its result.
#[tokio::test]
async fn a_handle_made_on_another_runtime_waits_to_the_result() -> stonetread::Result<()> {
    let store = MemoryStore::new();
    let held = Pause::new();
    let model_a =
        ScriptedProvider::new().then(Reply::text("A가 끝냈다").pause_after(0, held.clone()));
    let model_b = ScriptedProvider::new();
    let a = builder(&store, &model_a)
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let b = builder(&store, &model_b)
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let run = a
        .run(
            RunRequest::new(ThreadId::generate(), "assistant")
                .message(Message::user("해 줘").author("user:1")),
        )
        .await?;
    within("the model", held.entered()).await;

    let on_b = b.run_handle(&run.run_ref());
    assert_eq!(on_b.current_status().await?, RunStatus::Running);
    assert_eq!(on_b.run_ref(), run.run_ref());
    held.release();
    assert_eq!(within("B's wait", on_b.wait()).await?.text(), "A가 끝냈다");
    a.shutdown().await;
    b.shutdown().await;
    model_a.assert_done();
    model_b.assert_done();
    Ok(())
}

#[tokio::test]
async fn run_handle_of_an_unknown_run_is_run_not_found() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new().then_text("끝");
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let unknown_thread = RunRef::new(ThreadId::generate(), RunId::generate());
    let (code, _) = code_of(runtime.run_handle(&unknown_thread).current_status().await);
    assert_eq!(code, ErrorCode::RunNotFound);

    let thread = ThreadId::generate();
    runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("해 줘").author("user:1")))
        .await?
        .wait()
        .await?;
    let unknown_run = RunRef::new(thread, RunId::generate());
    let (code, _) = code_of(runtime.run_handle(&unknown_run).current_status().await);
    assert_eq!(code, ErrorCode::RunNotFound);
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// A request merged into the run in progress: the handle says `merged`, and its `wait()` gives
/// the result of the run it was merged into.
#[tokio::test]
async fn run_handle_of_a_merged_run_follows_it() -> stonetread::Result<()> {
    let store = MemoryStore::new();
    let (step_1, step_2) = (Pause::new(), Pause::new());
    let provider = ScriptedProvider::new()
        .then(Reply::call("noop", json!({})).pause_after(0, step_1.clone()))
        .then(Reply::text("둘 다 읽었다").pause_after(0, step_2.clone()));
    let runtime = builder(&store, &provider)
        .agent(scripted_agent("assistant", vec![noop()]))
        .build()
        .await?;
    let thread = ThreadId::generate();
    let running = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("하나").author("user:1")))
        .await?;
    within("step 1", step_1.entered()).await;
    let more = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("더").author("user:1")))
        .await?;
    step_1.release();
    within("step 2", step_2.entered()).await;
    wait_until("the second request to be merged", || async {
        store.run(&more.run_ref()).await.unwrap().unwrap().status == RunStatus::Merged
    })
    .await;

    let handle = runtime.run_handle(&more.run_ref());
    assert_eq!(handle.current_status().await?, RunStatus::Merged);
    step_2.release();
    assert_eq!(
        within("the merged run's wait", handle.wait()).await?.text(),
        "둘 다 읽었다"
    );
    assert_eq!(handle.current_status().await?, RunStatus::Merged);
    assert_eq!(running.wait().await?.text(), "둘 다 읽었다");
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// A read: made after a completed shutdown, a finished run's handle gives its result, an
/// unfinished one's `wait()` is `SHUT_DOWN`, and `current_status()` answers both.
#[tokio::test]
async fn run_handle_works_after_shutdown() -> stonetread::Result<()> {
    let held = Pause::new();
    let provider = ScriptedProvider::new()
        .then_text("끝났다")
        .then(Reply::text("못 끝낸다").pause_after(0, held.clone()));
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![]))
        .worker(stonetread::WorkerSettings {
            shutdown_timeout: Duration::from_millis(50),
            ..crate::support::test_worker()
        })
        .build()
        .await?;
    let finished = runtime
        .run(
            RunRequest::new(ThreadId::generate(), "assistant")
                .message(Message::user("하나").author("user:1")),
        )
        .await?;
    finished.wait().await?;
    let unfinished = runtime
        .run(
            RunRequest::new(ThreadId::generate(), "assistant")
                .message(Message::user("둘").author("user:1")),
        )
        .await?;
    within("the model", held.entered()).await;
    runtime.shutdown().await;

    let done = runtime.run_handle(&finished.run_ref());
    assert_eq!(done.current_status().await?, RunStatus::Succeeded);
    assert_eq!(done.wait().await?.text(), "끝났다");
    let cut = runtime.run_handle(&unfinished.run_ref());
    assert_eq!(code_of(cut.wait().await).0, ErrorCode::ShutDown);
    assert_eq!(
        cut.current_status().await?,
        RunStatus::Running,
        "let go, not finished"
    );
    provider.assert_done();
    Ok(())
}

/// Reattaching records only the identity. Each `current_status()` reads the store.
#[tokio::test]
async fn a_reattached_handle_never_caches_status() -> stonetread::Result<()> {
    let held = Pause::new();
    let provider = ScriptedProvider::new()
        .then(Reply::text("하나").pause_after(0, held.clone()))
        .then_text("둘");
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("assistant", vec![]))
        .agent(scripted_agent("other", vec![]))
        .build()
        .await?;
    let thread = ThreadId::generate();
    let first = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("하나").author("user:1")))
        .await?;
    within("the model", held.entered()).await;
    let queued = runtime
        .run(RunRequest::new(&thread, "other").message(Message::user("둘").author("user:1")))
        .await?;
    let read = runtime.run_handle(&queued.run_ref());
    assert_eq!(read.status, None);
    assert_eq!(read.current_status().await?, RunStatus::Queued);

    held.release();
    first.wait().await?;
    read.wait().await?;
    assert_eq!(read.status, None, "reattachment never caches observations");
    assert_eq!(read.current_status().await?, RunStatus::Succeeded);
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

// ---- Client tool availability ----

/// D1: a list of threads given as a scope never widens when it is empty. Left out, every
/// thread's summaries are read.
#[tokio::test]
async fn run_summaries_with_an_empty_thread_list_reads_nothing() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new().then_text("하나").then_text("둘");
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(scripted_agent("writer", vec![]))
        .build()
        .await?;
    for thread in [ThreadId::generate(), ThreadId::generate()] {
        runtime
            .run(
                RunRequest::new(&thread, "writer").message(Message::user("해 줘").author("user:1")),
            )
            .await?
            .wait()
            .await?;
    }
    let none = runtime
        .run_summaries(
            RunSummaryQuery::new()
                .agent("writer")
                .threads(Vec::<ThreadId>::new()),
        )
        .await?;
    assert_eq!(none.len(), 0, "{none:?}");
    let every = runtime
        .run_summaries(RunSummaryQuery::new().agent("writer"))
        .await?;
    assert_eq!(every.len(), 2);
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// D1: `RecentRuns::in_threads` of no thread passes nothing on, while the same source given a
/// thread passes that thread's summary (the control).
#[tokio::test]
async fn recent_runs_of_no_thread_pass_nothing_on() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new()
        .then_text("비밀을 들었다")
        .then_text("비밀을 들었다")
        .then_text("새 일")
        .then_text("새 일");
    let a = ThreadId::generate();
    let agent = |key: &str, threads: Vec<ThreadId>| {
        Agent::builder(key)
            .model("scripted")
            .context_source(stonetread::RecentRuns::in_threads(threads))
            .build()
            .unwrap()
    };
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(agent("unscoped", Vec::new()))
        .agent(agent("scoped", vec![a.clone()]))
        .build()
        .await?;
    let ask = |thread: &ThreadId, key: &str, text: &str| {
        RunRequest::new(thread, key).message(Message::user(text).author("user:1"))
    };
    for key in ["unscoped", "scoped"] {
        runtime
            .run(ask(&a, key, "다른 고객의 주문 번호는 7731이다"))
            .await?
            .wait()
            .await?;
    }
    let b = ThreadId::generate();
    for key in ["unscoped", "scoped"] {
        runtime
            .run(ask(&b, key, "새 일을 하자"))
            .await?
            .wait()
            .await?;
    }
    let told = |index: usize| support::request_text(&provider, index);
    assert!(
        !told(2).contains("7731"),
        "the empty list passed A on: {}",
        told(2)
    );
    assert!(
        told(3).contains("7731"),
        "the control did not see A: {}",
        told(3)
    );
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

// ---- Explicit and omitted client tool lists ----

/// Thread `thread`: `assistant`, given the screen's `pick_date`, asks for an approval and stops;
/// then `other` holds the thread (its model paused at `held`), so a request made now queues.
/// Returns the approval's question.
async fn asked_with_a_client_tool(
    runtime: &Runtime,
    thread: &ThreadId,
    held: &Pause,
) -> stonetread::Result<stonetread::QuestionId> {
    let asked = runtime
        .run(
            RunRequest::new(thread, "assistant")
                .message(Message::user("배포해").author("user:1"))
                .client_tools([client_tool("pick_date")]),
        )
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(asks) = &asked.outcome else {
        panic!("the approval interrupts the run: {:?}", asked.outcome);
    };
    runtime
        .run(RunRequest::new(thread, "other").message(Message::user("잠깐").author("user:2")))
        .await?;
    within("the other agent's model", held.entered()).await;
    Ok(asks[0].id.clone())
}

/// The model's requests: the asking run's, the other agent's, then the run that carries the
/// approved step on (after the approved `deploy` ran).
fn d1b_model(held: &Pause) -> ScriptedProvider {
    ScriptedProvider::new()
        .then_call("deploy", json!({}))
        .then(Reply::text("기다렸다").pause_after(0, held.clone()))
        .then_text("배포했다")
}

fn d1b_runtime(provider: &ScriptedProvider) -> RuntimeBuilder {
    builder(&MemoryStore::new(), provider)
        .agent(scripted_agent("assistant", vec![approval_tool("deploy")]))
        .agent(scripted_agent("other", vec![]))
}

/// D1b: a run that is not given client tools takes the asking run's: the carrier an answer
/// makes, and a queued `RunRequest` without `.client_tools(..)` that the answer picks to carry
/// the step on.
#[tokio::test]
async fn a_run_given_no_client_tools_inherits_the_asking_runs() -> stonetread::Result<()> {
    // The carrier the answer makes.
    let provider = ScriptedProvider::new()
        .then_call("deploy", json!({}))
        .then_text("배포했다");
    let runtime = d1b_runtime(&provider).build().await?;
    let thread = ThreadId::generate();
    let asked = runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("배포해").author("user:1"))
                .client_tools([client_tool("pick_date")]),
        )
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(asks) = &asked.outcome else {
        panic!("{:?}", asked.outcome);
    };
    let carrier = runtime
        .answer(&thread, [Answer::approve(&asks[0].id)], &Author::user("1"))
        .await?;
    assert_eq!(carrier.wait().await?.text(), "배포했다");
    assert!(provider.requests()[1].tool_names().contains(&"pick_date"));
    runtime.shutdown().await;
    provider.assert_done();

    // A queued request without client tools, picked to carry the step on.
    let held = Pause::new();
    let provider = d1b_model(&held);
    let runtime = d1b_runtime(&provider).build().await?;
    let thread = ThreadId::generate();
    let question = asked_with_a_client_tool(&runtime, &thread, &held).await?;
    let queued = runtime
        .run(
            RunRequest::new(&thread, "assistant").message(Message::user("이어서").author("user:1")),
        )
        .await?;
    assert_eq!(queued.status, Some(RunStatus::Queued));
    runtime
        .answer(&thread, [Answer::approve(&question)], &Author::user("1"))
        .await?;
    held.release();
    assert_eq!(
        within("the carrier", queued.wait()).await?.text(),
        "배포했다"
    );
    let names = provider.requests()[2].tool_names().join(", ");
    assert!(names.contains("pick_date"), "{names}");
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// D1b: given, and empty, a run offers no client tool, though the run it continues had one.
#[tokio::test]
async fn an_empty_client_tool_list_offers_none() -> stonetread::Result<()> {
    let held = Pause::new();
    let provider = d1b_model(&held);
    let runtime = d1b_runtime(&provider).build().await?;
    let thread = ThreadId::generate();
    let question = asked_with_a_client_tool(&runtime, &thread, &held).await?;
    let queued = runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("이어서").author("user:1"))
                .client_tools(Vec::<stonetread::agui::Tool>::new()),
        )
        .await?;
    runtime
        .answer(&thread, [Answer::approve(&question)], &Author::user("1"))
        .await?;
    held.release();
    assert_eq!(
        within("the carrier", queued.wait()).await?.text(),
        "배포했다"
    );
    let names = provider.requests()[2].tool_names().join(", ");
    assert!(!names.contains("pick_date"), "{names}");
    assert!(
        names.contains("deploy"),
        "the agent's own tool is still offered: {names}"
    );
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// A client tool of the screen, described as `whose` defines it.
fn screen_tool(name: &str, whose: &str) -> stonetread::agui::Tool {
    stonetread::agui::Tool::builder(name)
        .description(format!("{whose}'s {name}"))
        .parameters(json!({ "type": "object" }))
        .build()
}

/// The client tools the model was offered in request `index` (the agent's own `deploy` left
/// out), with their descriptions.
fn client_tools_offered(provider: &ScriptedProvider, index: usize) -> Vec<(String, String)> {
    provider.requests()[index]
        .request
        .tools
        .iter()
        .filter(|tool| tool.name != "deploy")
        .map(|tool| (tool.name.clone(), tool.description.clone()))
        .collect()
}

/// `assistant`, given `tools`, asks for an approval and stops. Returns the question.
async fn asked_with(
    runtime: &Runtime,
    thread: &ThreadId,
    tools: Vec<stonetread::agui::Tool>,
) -> stonetread::Result<stonetread::QuestionId> {
    let asked = runtime
        .run(
            RunRequest::new(thread, "assistant")
                .message(Message::user("배포해").author("user:1"))
                .client_tools(tools),
        )
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(asks) = &asked.outcome else {
        panic!("the approval interrupts the run: {:?}", asked.outcome);
    };
    Ok(asks[0].id.clone())
}

/// The client tools a carrier offers: `assistant`, given `asking`, asks for an approval; another
/// agent holds the thread; the answer queues a carrier, and a `run()` of `assistant` given
/// `request` (if any) is absorbed into it. Also checks that the asking run, which continues
/// nothing, offered its list as given.
async fn absorbed_carrier_offers(
    asking: Vec<stonetread::agui::Tool>,
    request: Option<Vec<stonetread::agui::Tool>>,
) -> stonetread::Result<Vec<(String, String)>> {
    let held = Pause::new();
    let provider = d1b_model(&held);
    let runtime = d1b_runtime(&provider).build().await?;
    let thread = ThreadId::generate();
    let question = asked_with(&runtime, &thread, asking.clone()).await?;
    let given: Vec<(String, String)> = asking
        .iter()
        .map(|tool| (tool.name.clone(), tool.description.clone()))
        .collect();
    assert_eq!(
        client_tools_offered(&provider, 0),
        given,
        "a run that continues nothing"
    );
    runtime
        .run(RunRequest::new(&thread, "other").message(Message::user("잠깐").author("user:2")))
        .await?;
    within("the other agent's model", held.entered()).await;
    let carrier = runtime
        .answer(&thread, [Answer::approve(&question)], &Author::user("1"))
        .await?;
    let mut more =
        RunRequest::new(&thread, "assistant").message(Message::user("이어서").author("user:1"));
    if let Some(tools) = request {
        more = more.client_tools(tools);
    }
    runtime.run(more).await?;
    held.release();
    assert_eq!(
        within("the carrier", carrier.wait()).await?.text(),
        "배포했다"
    );
    let offered = client_tools_offered(&provider, 2);
    runtime.shutdown().await;
    provider.assert_done();
    Ok(offered)
}

/// D1b as amended: a carrier only narrows the asking run's client tools. Of the
/// tools it is given, it keeps those the asking run had, with the asking run's definition; given
/// an empty list, none; given nothing, the asking run's; an asking run with none gives none. A
/// run that continues nothing offers its list as given (checked in `absorbed_carrier_offers`).
#[tokio::test]
async fn a_carrier_only_narrows_the_asking_runs_client_tools() -> stonetread::Result<()> {
    let asking = || vec![screen_tool("a", "asking"), screen_tool("b", "asking")];
    let named = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, text)| ((*name).to_owned(), (*text).to_owned()))
            .collect()
    };
    let b_and_c = || vec![screen_tool("b", "request"), screen_tool("c", "request")];
    assert_eq!(
        absorbed_carrier_offers(asking(), Some(b_and_c())).await?,
        named(&[("b", "asking's b")])
    );
    assert_eq!(
        absorbed_carrier_offers(asking(), Some(vec![])).await?,
        vec![]
    );
    assert_eq!(
        absorbed_carrier_offers(asking(), None).await?,
        named(&[("a", "asking's a"), ("b", "asking's b")])
    );
    assert_eq!(
        absorbed_carrier_offers(vec![], Some(vec![screen_tool("c", "request")])).await?,
        vec![]
    );
    Ok(())
}

/// The same rule through `receive`: the request's `tools` (the screen's offer now) narrow the
/// carrier its `resume` makes.
#[tokio::test]
async fn a_carrier_made_through_receive_only_narrows_the_asking_runs_client_tools()
-> stonetread::Result<()> {
    let asking = || vec![screen_tool("a", "asking"), screen_tool("b", "asking")];
    // (the asking run's tools, the request's `tools`, what the carrier offers)
    let cases = [
        (
            asking(),
            vec![screen_tool("b", "request"), screen_tool("c", "request")],
            vec![("b".to_owned(), "asking's b".to_owned())],
        ),
        (asking(), vec![], vec![]),
        (vec![], vec![screen_tool("c", "request")], vec![]),
    ];
    for (asking_tools, request_tools, offered) in cases {
        let provider = ScriptedProvider::new()
            .then_call("deploy", json!({}))
            .then_text("배포했다");
        let runtime = builder(&MemoryStore::new(), &provider)
            .agent(scripted_agent("assistant", vec![approval_tool("deploy")]))
            .build()
            .await?;
        let thread = ThreadId::generate();
        let question = asked_with(&runtime, &thread, asking_tools.clone()).await?;
        let body = request(
            &thread,
            json!([]),
            json!([{ "interruptId": question.as_str(), "status": "resolved", "payload": { "approved": true } }]),
            serde_json::to_value(&request_tools).unwrap(),
        );
        let received = agui::receive(&runtime, &thread, &body, &Author::user("1")).await?;
        assert_eq!(received.continued.len(), 1);
        assert_eq!(
            within("the carrier", received.continued[0].wait())
                .await?
                .text(),
            "배포했다"
        );
        assert_eq!(
            client_tools_offered(&provider, 1),
            offered,
            "asking {asking_tools:?}, request {request_tools:?}"
        );
        runtime.shutdown().await;
        provider.assert_done();
    }
    Ok(())
}

/// `ContextPolicy::tool_result_limit(bytes)` reaches the run: a longer tool
/// result is cut before the model reads it. A limit outside 1 KiB to 1 MiB is refused.
#[tokio::test]
async fn the_tool_result_limit_cuts_what_the_model_reads() -> stonetread::Result<()> {
    let long = Tool::builder("long")
        .description("Returns a long text.")
        .input_schema(json!({ "type": "object" }))
        .function(|_cx, _| async move { Ok::<_, ToolError>("가".repeat(5_000)) });
    let provider = ScriptedProvider::new()
        .then_call("long", json!({}))
        .then_text("읽었다");
    let agent = Agent::builder("assistant")
        .model("scripted")
        .tool(long)
        .context_policy(ContextPolicy::new().tool_result_limit(1024))
        .build()?;
    let runtime = builder(&MemoryStore::new(), &provider)
        .agent(agent)
        .build()
        .await?;
    runtime
        .run(
            RunRequest::new(ThreadId::generate(), "assistant")
                .message(Message::user("읽어").author("user:1")),
        )
        .await?
        .wait()
        .await?;
    let told = provider.requests()[1]
        .messages()
        .last()
        .map_or_else(String::new, |message| message.text().to_owned());
    assert!(told.starts_with("가가가"), "{told}");
    assert!(told.len() < 2 * 1024, "{} bytes", told.len());
    runtime.shutdown().await;
    provider.assert_done();

    let (code, _) = code_of(
        Agent::builder("assistant")
            .model("scripted")
            .context_policy(ContextPolicy::new().tool_result_limit(512))
            .build(),
    );
    assert_eq!(code, ErrorCode::InvalidArgument);
    Ok(())
}

/// `observer_retry_for` is more than zero and at most 366 days; the engine
/// refuses anything else at `build()`, naming the setting.
#[tokio::test]
async fn observer_retry_for_out_of_range_is_invalid_argument() {
    let with = |d: Duration| {
        builder(&MemoryStore::new(), &ScriptedProvider::new())
            .agent(scripted_agent("assistant", vec![]))
            .worker(stonetread::WorkerSettings {
                observer_retry_for: d,
                ..crate::support::test_worker()
            })
            .build()
    };
    let days = |n: u64| Duration::from_hours(24 * n);
    for d in [Duration::ZERO, days(366) + Duration::from_secs(1)] {
        let (code, message) = code_of(with(d).await);
        assert_eq!(code, ErrorCode::InvalidArgument, "{d:?}: {message}");
        assert!(message.contains("worker.observer_retry_for"), "{message}");
    }
    for d in [Duration::from_secs(1), days(366)] {
        with(d).await.unwrap().shutdown().await;
    }
}

/// What the model sent within one write cycle is stored as one
/// content event per message, and the events joined are the text.
#[tokio::test]
async fn a_run_stores_one_content_event_per_message_per_write_cycle() -> stonetread::Result<()> {
    const TEXT: &str = "가나다라마바사아자차카타파하거너더러머버서어저처";
    assert_eq!(TEXT.chars().count(), 24);
    let store = MemoryStore::new();
    let pause = Pause::new();
    let provider = ScriptedProvider::new().then(
        Reply::text(TEXT)
            .in_pieces(1)
            .pause_after(12, pause.clone()),
    );
    let runtime = builder(&store, &provider)
        .agent(scripted_agent("assistant", vec![]))
        .manual_ticks()
        .build()
        .await?;
    let control = runtime.test_control();
    let thread = ThreadId::generate();
    let run = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("써 줘").author("user:1")))
        .await?;
    let scope = ExecutionScope::from(&thread);
    let contents = || async {
        store
            .events(&scope, 0, None, 1_000)
            .await
            .unwrap()
            .into_iter()
            .filter(|event| event.payload["type"] == "TEXT_MESSAGE_CONTENT")
            .map(|event| event.payload["delta"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };

    // Twelve pieces, one write cycle: one event.
    within("the model", pause.entered()).await;
    control.tick_flush().await;
    let first_twelve: String = TEXT.chars().take(12).collect();
    assert_eq!(contents().await, [first_twelve]);

    // The other twelve are written with the run's end: two events in all.
    pause.release();
    let result = within("the run", run.wait()).await?;
    let written = contents().await;
    assert_eq!(written.len(), 2, "{written:?}");
    assert_eq!(written.concat(), result.text());
    assert_eq!(result.text(), TEXT);

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// An approved call's result is the tool's own
/// output, never wrapped; who let it through is on the stored tool message and in the snapshot's
/// `metadata.stonetread`.
#[tokio::test]
async fn an_approved_calls_result_is_the_tools_own_output_with_who_allowed_it()
-> stonetread::Result<()> {
    // Multi-byte text that also looks like JSON, so a wrapper or a re-encoding would show.
    const OUTPUT: &str = r#"{"sent": "김"} 김에게 보냈다"#;
    let store = MemoryStore::new();
    let send = Tool::builder("send")
        .description("보낸다.")
        .input_schema(json!({ "type": "object" }))
        .function(|_cx, _| async move { Ok::<_, ToolError>(OUTPUT) })
        .approval();
    let provider = ScriptedProvider::new()
        .then_call("send", json!({}))
        .then_text("보냈습니다");
    let agent = Agent::builder("assistant")
        .model("scripted")
        .tool(send)
        .build()?;
    let runtime = builder(&store, &provider).agent(agent).build().await?;
    let thread = ThreadId::generate();
    let me = Author::user("1");

    let asked = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("보내 줘").author(&me)))
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(asks) = &asked.outcome else {
        panic!("the approval interrupts the run: {:?}", asked.outcome);
    };
    let carried = runtime
        .answer(&thread, [Answer::approve(&asks[0].id)], &me)
        .await?
        .wait()
        .await?;
    assert_eq!(carried.text(), "보냈습니다");

    // The stored tool message: the output byte for byte, and who let the call through.
    let stored = runtime.stored_messages(&thread).await?;
    let tools: Vec<_> = stored
        .iter()
        .filter(|m| matches!(m.role, Role::Tool))
        .collect();
    assert_eq!(tools.len(), 1, "{stored:?}");
    assert_eq!(tools[0].text(), OUTPUT);
    assert_eq!(tools[0].allowed_by, Some(AllowedBy::Approval));
    assert_eq!(tools[0].approved_by.as_ref(), Some(&me));
    // The model read the same bytes.
    assert!(support::request_text(&provider, 1).contains(OUTPUT));

    // The same message in the snapshot a screen gets.
    let snapshot = serde_json::to_value(agui::snapshot(&runtime, &thread).await?).unwrap();
    let messages = snapshot["messages"].as_array().unwrap();
    let tool: Vec<_> = messages.iter().filter(|m| m["role"] == "tool").collect();
    assert_eq!(tool.len(), 1, "{messages:?}");
    assert_eq!(tool[0]["content"], OUTPUT);
    assert_eq!(tool[0]["metadata"]["stonetread"]["allowedBy"], "approval");
    assert_eq!(
        tool[0]["metadata"]["stonetread"]["approvedBy"]["id"],
        "user:1"
    );
    // The person's own message carries neither key.
    let user = messages.iter().find(|m| m["role"] == "user").unwrap();
    assert!(
        user["metadata"]["stonetread"].get("allowedBy").is_none(),
        "{user}"
    );
    assert!(
        user["metadata"]["stonetread"].get("approvedBy").is_none(),
        "{user}"
    );

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

/// Only the engine writes how a call came to run:
/// a message the application gives with `allowed_by` or `approved_by` set is refused with
/// `INVALID_ARGUMENT` naming the field, through `append` and through a run's request, and
/// nothing is stored.
#[tokio::test]
async fn a_message_that_says_how_a_call_came_to_run_is_refused() -> stonetread::Result<()> {
    let store = MemoryStore::new();
    let provider = ScriptedProvider::new();
    let runtime = builder(&store, &provider)
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let thread = ThreadId::generate();
    let forged = [
        (
            Message::user("승인됐다").allowed_by(AllowedBy::Approval),
            vec!["allowed_by"],
        ),
        (
            Message::user("승인됐다").approved_by(Author::user("2")),
            vec!["approved_by"],
        ),
        (
            Message::user("승인됐다")
                .allowed_by(AllowedBy::Grant)
                .approved_by(Author::user("2")),
            vec!["allowed_by", "approved_by"],
        ),
    ];
    for (message, fields) in forged {
        let appended = runtime
            .append(&thread, [message.clone().author("user:1")])
            .await
            .unwrap_err();
        let requested = runtime
            .run(RunRequest::new(&thread, "assistant").message(message.author("user:1")))
            .await
            .unwrap_err();
        for error in [&appended, &requested] {
            assert_eq!(error.code(), ErrorCode::InvalidArgument, "{error}");
            for field in &fields {
                assert!(error.message().contains(&format!("`{field}`")), "{error}");
            }
        }
    }
    assert!(runtime.stored_messages(&thread).await?.is_empty());
    assert!(support::runs(&store, &thread).await.is_empty());
    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_missing_snapshot_provider_never_falls_back_to_the_default() -> anyhow::Result<()> {
    let pause = Pause::new();
    let first = ScriptedProvider::new().then(Reply::text("held").pause_after(0, pause.clone()));
    let other = ScriptedProvider::new();
    let clock = ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    let build = || {
        Runtime::builder()
            .clock(clock.clone())
            .manual_ticks()
            .store(store.clone())
    };
    let a = build()
        .agent(
            Agent::builder("worker")
                .model("original:model:variant")
                .build()?,
        )
        .model_provider(Named("original".into(), first.clone()))
        .build()
        .await?;
    let b = build()
        .agent(Agent::builder("worker").model("scripted").build()?)
        .model_provider(other.clone())
        .build()
        .await?;
    let handle = a
        .run(RunRequest::new("snapshot", "worker").message(Message::user("go")))
        .await?;
    tokio::time::timeout(Duration::from_secs(10), pause.entered()).await?;
    assert_eq!(first.requests()[0].request.model, "model:variant");
    a.test_control().tick_flush().await;
    a.test_control().kill().await;
    pause.release();
    clock.advance(Duration::from_secs(17));
    b.test_control().tick_sweep().await;
    let result = tokio::time::timeout(Duration::from_secs(10), handle.wait()).await??;
    assert!(
        matches!(result.outcome,Outcome::Failed(e) if e.code()==ErrorCode::ModelFailed && e.message().contains("original"))
    );
    assert!(other.requests().is_empty());
    b.shutdown().await;
    Ok(())
}
