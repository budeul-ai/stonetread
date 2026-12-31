//! Dispatch conformance over both real Store implementations.
#![allow(clippy::unwrap_used)]
mod support;
use std::{sync::Arc, time::Duration};
use stonetread::{
    ClientToolResult, Compaction, ContextError, ContextPolicy, ErrorCode, Outcome,
    dispatch::{DispatchPlan, DispatchSnapshot, DispatchStatus, StepStatus},
};
use stonetread::{
    Store,
    prelude::*,
    store::RunQuery,
    testing::{Pause, Reply, ScriptedProvider},
};
use stonetread_store::testing::TestDatabase;

fn input(id: &str) -> Message {
    Message::user("회의록").id(id).author(Author::user("sam"))
}
fn plan() -> DispatchPlan {
    DispatchPlan::start("search").then_on_success("summary")
}
async fn host(store: Arc<dyn Store>, model: &ScriptedProvider) -> Runtime {
    Runtime::builder()
        .store(store)
        .model_provider(model.clone())
        .worker(crate::support::test_worker())
        .agent(support::scripted_agent(
            "search",
            vec![support::approval_tool("publish")],
        ))
        .agent(support::scripted_agent("summary", vec![]))
        .build()
        .await
        .unwrap()
}
async fn conformance(store: Arc<dyn Store>, other: Arc<dyn Store>) {
    let thread = ThreadId::generate();
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(Reply::text("A").pause_after(0, pause.clone()))
        .then_text("B");
    let rt = host(store.clone(), &model).await;
    let second = host(other.clone(), &model).await;
    let (a, b) = tokio::join!(
        rt.dispatch(&thread, input("m1"), plan()),
        second.dispatch(&thread, input("m1"), plan())
    );
    let (job, replay) = (a.unwrap(), b.unwrap());
    assert_ne!(job.replayed, replay.replayed);
    pause.entered().await;
    let active = job.snapshot().await.unwrap();
    assert_eq!(active.status, DispatchStatus::Running);
    assert_eq!(active.steps[1].status, StepStatus::Pending);
    assert!(active.steps[1].run_id.is_none());
    for bad in [
        input("m1").author(Author::user("other")),
        Message::user("changed")
            .id("m1")
            .author(Author::user("sam")),
    ] {
        assert_eq!(
            rt.dispatch(&thread, bad, plan()).await.unwrap_err().code(),
            ErrorCode::InvalidArgument
        );
    }
    assert!(
        rt.dispatch(&thread, input("m1"), DispatchPlan::start("search"))
            .await
            .is_err()
    );
    assert_eq!(store.runs(&RunQuery::new(&thread)).await.unwrap().len(), 1);
    pause.release();
    let done = replay.wait().await.unwrap();
    assert_eq!(done.status, DispatchStatus::Succeeded);
    assert_eq!(done.final_message.as_ref().unwrap().content, "B");
    assert_eq!(done.message_seq, 1);
    assert_eq!(rt.stored_messages(&thread).await.unwrap().len(), 3);
    assert_eq!(store.runs(&RunQuery::new(&thread)).await.unwrap().len(), 2);
    assert_eq!(
        rt.dispatch(&thread, input("m1"), plan())
            .await
            .unwrap()
            .wait()
            .await
            .unwrap(),
        done
    );
    model.assert_done();
    rt.shutdown().await;
    second.shutdown().await;
    Box::pin(check_resume(&thread, store.clone(), other, done)).await;
    check_cancel(&thread, store).await;
}

async fn check_resume(
    thread: &ThreadId,
    store: Arc<dyn Store>,
    other: Arc<dyn Store>,
    done: DispatchSnapshot,
) {
    let thread = thread.clone();

    let model = ScriptedProvider::new()
        .then_call("publish", serde_json::json!({}))
        .then_text("result")
        .then_text("summary");
    let rt = host(store.clone(), &model).await;
    assert_eq!(
        rt.dispatch_handle(&thread, "m1")
            .await
            .unwrap()
            .snapshot()
            .await
            .unwrap(),
        done
    );
    let job = rt.dispatch(&thread, input("m2"), plan()).await.unwrap();
    let waiting = job.wait().await.unwrap();
    assert_eq!(waiting.status, DispatchStatus::WaitingInput);
    let first = waiting.steps[0].run_id.clone().unwrap();
    let handle = rt
        .run_handle(&RunRef::new(&thread, first.clone()))
        .await
        .unwrap();
    let Outcome::Interrupted(asks) = handle.wait().await.unwrap().outcome else {
        panic!("question expected")
    };
    assert_eq!(model.requests().len(), 1);
    rt.shutdown().await;
    let rt = host(other.clone(), &model).await;
    let job = rt.dispatch_handle(&thread, "m2").await.unwrap();
    let continued = rt
        .answer(
            &thread,
            [Answer::approve(&asks[0].id)],
            &Author::user("sam"),
        )
        .await
        .unwrap();
    let result = job.wait().await.unwrap();
    assert_eq!(result.status, DispatchStatus::Succeeded);
    // The second step is in the same dispatch. Only the first step's
    // approval continuation belongs to the reconnected request.
    let progress = rt
        .run_handle(&RunRef::new(&thread, &first))
        .await
        .unwrap()
        .progress(&Author::user("sam"))
        .await
        .unwrap();
    assert_eq!(progress.current.run_id, continued.run_id);
    assert_eq!(result.steps[0].first_run_id, Some(first));
    assert_eq!(result.steps[0].run_id, Some(continued.run_id));
    assert_eq!(result.final_message.unwrap().content, "summary");
    model.assert_done();
    let failed = rt
        .dispatch(
            &thread,
            input("m3"),
            DispatchPlan::start("absent").then_on_success("summary"),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(failed.status, DispatchStatus::Failed);
    assert_eq!(failed.steps[1].status, StepStatus::Skipped);
    assert!(failed.final_message.is_none());
    assert!(
        rt.dispatch(&thread, Message::user("author missing"), plan())
            .await
            .is_err()
    );
    rt.append(&thread, [input("m4")]).await.unwrap();
    assert!(rt.dispatch(&thread, input("m4"), plan()).await.is_err());
    rt.shutdown().await;
}

async fn check_cancel(thread: &ThreadId, store: Arc<dyn Store>) {
    let thread = thread.clone();
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(Reply::text("hold").pause_after(0, pause.clone()))
        .then_text("only ordinary");
    let rt = host(store.clone(), &model).await;
    let job = rt.dispatch(&thread, input("m5"), plan()).await.unwrap();
    pause.entered().await;
    let queued = rt.dispatch(&thread, input("m6"), plan()).await.unwrap();
    let ordinary = rt
        .run(RunRequest::new(&thread, "search").message(input("m7")))
        .await
        .unwrap();
    assert_ne!(
        queued.snapshot().await.unwrap().steps[0].run_id,
        Some(ordinary.run_id.clone())
    );
    queued.cancel().await.unwrap();
    queued.cancel().await.unwrap();
    assert_eq!(
        queued.wait().await.unwrap().status,
        DispatchStatus::Cancelled
    );
    job.cancel().await.unwrap();
    pause.release();
    assert_eq!(job.wait().await.unwrap().status, DispatchStatus::Cancelled);
    assert_eq!(ordinary.wait().await.unwrap().text(), "only ordinary");
    model.assert_done();
    rt.shutdown().await;
}

#[tokio::test]
async fn memory() {
    let store = Arc::new(MemoryStore::new());
    tokio::time::timeout(
        Duration::from_secs(30),
        Box::pin(conformance(store.clone(), store)),
    )
    .await
    .unwrap();
}
#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
#[tokio::test]
async fn mysql() {
    let db = TestDatabase::create("st_dispatch_sdk").await.unwrap();
    let other = db.second_store().await;
    tokio::time::timeout(
        Duration::from_secs(60),
        Box::pin(conformance(Arc::new(db.store()), Arc::new(other))),
    )
    .await
    .unwrap();
}

async fn batch(store: Arc<dyn Store>) {
    use serde_json::json;
    let thread = ThreadId::generate();
    let me = Author::user("sam");
    let model = ScriptedProvider::new()
        .then_text("a")
        .then_text("b")
        .then_text("c");
    let rt = host(store.clone(), &model).await;
    let one = json!({"id":"m1","role":"user","content":"one"});
    let two = json!({"id":"m2","role":"user","content":"two"});
    let req = support::request(&thread, json!([one, two]), json!([]), json!([]));
    let failed = rt
        .dispatch_agui(&thread, &req, &me, |msg, _| (msg.id == "m1").then(plan))
        .await;
    assert_eq!(failed.unwrap_err().code(), ErrorCode::InvalidArgument);
    assert_eq!(store.runs(&RunQuery::new(&thread)).await.unwrap().len(), 0);
    let req = support::request(&thread, json!([one]), json!([]), json!([]));
    let jobs = rt
        .dispatch_agui(&thread, &req, &me, |_, _| plan())
        .await
        .unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(
        jobs[0].wait().await.unwrap().final_message.unwrap().content,
        "b"
    );
    let req = support::request(&thread, json!([one, two]), json!([]), json!([]));
    let jobs = rt
        .dispatch_agui(&thread, &req, &me, |msg, _| {
            (msg.id == "m2").then(|| DispatchPlan::start("summary"))
        })
        .await
        .unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].message_id().as_str(), "m2");
    assert_eq!(
        jobs[0].wait().await.unwrap().final_message.unwrap().content,
        "c"
    );
    assert!(
        rt.dispatch_agui(&thread, &req, &me, |_, _| None)
            .await
            .unwrap()
            .is_empty()
    );
    rt.shutdown().await;
    model.assert_done();
}

#[tokio::test]
async fn mixed_history() {
    batch(Arc::new(MemoryStore::new())).await;
    if let Some(db) = TestDatabase::create("st_dispatch_batch").await {
        batch(Arc::new(db.store())).await;
    }
}

async fn multiple_inputs(store: Arc<dyn Store>) {
    let thread = ThreadId::generate();
    let model = ScriptedProvider::new()
        .then(Reply::call("pick", serde_json::json!({})).and_call("pick", serde_json::json!({})))
        .then_text("complete")
        .then_text("final");
    let rt = host(store.clone(), &model).await;
    let plan = DispatchPlan::start("search")
        .client_tools([support::client_tool("pick")])
        .then_on_success("summary");
    let job = rt
        .dispatch(&thread, input("both"), plan.clone())
        .await
        .unwrap();
    let waiting = job.wait().await.unwrap();
    assert_eq!(waiting.status, DispatchStatus::WaitingInput);
    let run = RunRef::new(&thread, waiting.steps[0].run_id.clone().unwrap());
    assert_eq!(
        rt.run_handle(&run)
            .await
            .unwrap()
            .dispatch()
            .await
            .unwrap()
            .unwrap()
            .message_id(),
        job.message_id()
    );
    let handle = rt.run_handle(&run).await.unwrap();
    let output = handle.wait().await.unwrap();
    assert_eq!(output.client_tool_calls.len(), 2);
    let mut carriers = vec![];
    for (i, call) in output.client_tool_calls.iter().enumerate() {
        let runs = rt
            .submit_tool_results(&thread, [ClientToolResult::new(&call.id, "done")])
            .await
            .unwrap();
        assert_eq!(runs.len(), 1);
        carriers.push(runs[0].run_id.clone());
        if i == 0 {
            let partial = job.wait().await.unwrap();
            assert_eq!(partial.status, DispatchStatus::WaitingInput);
            assert_eq!(partial.steps[0].run_id, Some(run.run_id.clone()));
            assert_eq!(model.requests().len(), 1);
        }
    }
    assert_eq!(carriers[0], carriers[1]);
    let complete = job.wait().await.unwrap();
    assert_eq!(complete.steps[0].run_id, Some(carriers[1].clone()));
    assert_eq!(complete.final_message.unwrap().content, "final");
    assert!(
        rt.dispatch(
            &thread,
            input("both"),
            DispatchPlan::start("search").then_on_success("summary")
        )
        .await
        .is_err()
    );
    assert!(
        rt.dispatch(&thread, input("both"), plan)
            .await
            .unwrap()
            .replayed
    );
    model.assert_done();
    rt.shutdown().await;
}

#[tokio::test]
async fn partial_client_results_keep_the_original_waiter() {
    tokio::time::timeout(Duration::from_secs(30), async {
        Box::pin(multiple_inputs(Arc::new(MemoryStore::new()))).await;
        if let Some(db) = TestDatabase::create("st_dispatch_input").await {
            Box::pin(multiple_inputs(Arc::new(db.store()))).await;
        }
    })
    .await
    .unwrap();
}

async fn archived(store: Arc<dyn Store>) {
    let thread = ThreadId::generate();
    let pause = Pause::new();
    let model = ScriptedProvider::new().then(Reply::text("first").pause_after(0, pause.clone()));
    let rt = host(store, &model).await;
    let job = rt
        .dispatch(&thread, input("archived"), plan())
        .await
        .unwrap();
    pause.entered().await;
    rt.archive_thread(&thread).await.unwrap();
    pause.release();
    let err = job.wait().await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::ThreadArchived);
    job.cancel().await.unwrap();
    assert_eq!(
        job.snapshot().await.unwrap().status,
        DispatchStatus::Cancelled
    );
    model.assert_done();
    rt.shutdown().await;
}

#[tokio::test]
async fn archived_plan_stops_waiting() {
    tokio::time::timeout(Duration::from_secs(30), async {
        archived(Arc::new(MemoryStore::new())).await;
        if let Some(db) = TestDatabase::create("st_dispatch_archive").await {
            archived(Arc::new(db.store())).await;
        }
    })
    .await
    .unwrap();
}

async fn turn_host(store: Arc<dyn Store>, model: &ScriptedProvider, compact: bool) -> Runtime {
    let mut builder = Runtime::builder()
        .store(store)
        .model_provider(model.clone())
        .agent(support::scripted_agent(
            "bot",
            vec![support::approval_tool("publish")],
        ))
        .agent(support::scripted_agent("summary", vec![]));
    if compact {
        builder = builder.context_policy(
            ContextPolicy::new().compaction(Compaction::custom("through-b", ThroughB)),
        );
    }
    builder.build().await.unwrap()
}

/// A, B and C are all admitted before A can answer. The transcript stays in admission
/// order; each model must see the input for its own plan next to its own actions.
async fn queued_turns(store: Arc<dyn Store>, compact: bool) {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(Reply::text("answer-a").pause_after(0, pause.clone()))
        .then_call("publish", serde_json::json!({}))
        .then_text("answer-b")
        .then_text("answer-c")
        .then_text("summary-c");
    let rt = turn_host(store.clone(), &model, compact).await;
    let thread = ThreadId::generate();
    let author = Author::user("sam");
    let send = |id: &str| {
        Message::user(format!("question-{id}"))
            .id(id)
            .author(&author)
    };
    let job = DispatchPlan::start("bot");
    let a = rt.dispatch(&thread, send("a"), job.clone()).await.unwrap();
    pause.entered().await;
    let b = rt.dispatch(&thread, send("b"), job.clone()).await.unwrap();
    rt.dispatch(&thread, send("c"), job.then_on_success("summary"))
        .await
        .unwrap();
    pause.release();
    assert_eq!(a.wait().await.unwrap().status, DispatchStatus::Succeeded);
    assert_eq!(b.wait().await.unwrap().status, DispatchStatus::WaitingInput);
    rt.shutdown().await;
    // Reconstruct the projection on another worker, including the interrupted step.
    let rt = turn_host(store, &model, compact).await;
    let pending = rt.snapshot(&thread).await.unwrap().pending_questions;
    rt.answer(&thread, [Answer::approve(&pending[0].id)], &author)
        .await
        .unwrap();
    for id in ["b", "c"] {
        let job = rt.dispatch_handle(&thread, id).await.unwrap();
        assert_eq!(job.wait().await.unwrap().status, DispatchStatus::Succeeded);
    }
    let requests = model.requests();
    let texts = |index: usize| support::request_text(&model, index);
    let before = texts(1);
    assert!(before.ends_with("question-b"), "{before}");
    assert!(!before.contains("question-c"), "{before}");
    if compact {
        assert!(before.contains("old turns"), "{before}");
    } else {
        assert!(
            before.find("question-a").unwrap() < before.find("answer-a").unwrap(),
            "{before}"
        );
    }
    let resumed = texts(2);
    assert!(!resumed.contains("question-c"), "{resumed}");
    assert!(
        resumed.find("question-b").unwrap() < resumed.find("done").unwrap(),
        "{resumed}"
    );
    assert!(
        requests[2]
            .messages()
            .last()
            .unwrap()
            .text()
            .contains("done")
    );
    let next = texts(3);
    assert!(next.ends_with("question-c"), "{next}");
    if !compact {
        let positions = [
            "question-a",
            "answer-a",
            "question-b",
            "done",
            "answer-b",
            "question-c",
        ]
        .map(|s| next.find(s).unwrap());
        assert!(positions.is_sorted(), "{next}");
    }
    let summary = texts(4);
    assert!(
        summary.find("question-c").unwrap() < summary.find("answer-c").unwrap(),
        "{summary}"
    );
    let stored = rt.stored_messages(&thread).await.unwrap();
    assert_eq!(
        stored
            .iter()
            .take(3)
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>(),
        ["question-a", "question-b", "question-c"]
    );
    rt.shutdown().await;
    model.assert_done();
}

/// An interrupted step can have a tool result but no final answer.
async fn cancelled_turn(store: Arc<dyn Store>) {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then_call("publish", serde_json::json!({}))
        .then(Reply::text("unpublished").pause_after(0, pause.clone()))
        .then_text("answer-b");
    let rt = turn_host(store, &model, false).await;
    let thread = ThreadId::generate();
    let author = Author::user("sam");
    let job = DispatchPlan::start("bot");
    let a = rt.dispatch(&thread, input("a"), job.clone()).await.unwrap();
    assert_eq!(a.wait().await.unwrap().status, DispatchStatus::WaitingInput);
    let b = rt
        .dispatch(
            &thread,
            Message::user("question-b").id("b").author(&author),
            job,
        )
        .await
        .unwrap();
    let pending = rt.snapshot(&thread).await.unwrap().pending_questions;
    rt.answer(&thread, [Answer::approve(&pending[0].id)], &author)
        .await
        .unwrap();
    pause.entered().await;
    a.cancel().await.unwrap();
    pause.release();
    assert_eq!(a.wait().await.unwrap().status, DispatchStatus::Cancelled);
    assert_eq!(b.wait().await.unwrap().status, DispatchStatus::Succeeded);
    let next = support::request_text(&model, 2);
    assert!(
        next.contains("done") && next.ends_with("question-b"),
        "{next}"
    );
    rt.shutdown().await;
    model.assert_done();
}

struct ThroughB;
impl stonetread::CustomCompaction for ThroughB {
    fn compact<'a>(
        &'a self,
        input: &'a stonetread::CompactionInput,
    ) -> futures::future::BoxFuture<'a, Result<Option<stonetread::CompactionOutput>, ContextError>>
    {
        Box::pin(async move {
            Ok(input
                .messages
                .iter()
                .find(|m| m.content == "question-b")
                .map(|m| stonetread::CompactionOutput::new(m.seq, "old turns")))
        })
    }
}

#[tokio::test]
async fn queued_dispatch_order_in_memory() {
    support::within(
        "cancel after result",
        Box::pin(cancelled_turn(Arc::new(MemoryStore::new()))),
    )
    .await;
    for compact in [false, true] {
        support::within(
            "queued turns",
            Box::pin(queued_turns(Arc::new(MemoryStore::new()), compact)),
        )
        .await;
    }
}
#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
#[tokio::test]
async fn queued_dispatch_order_in_mysql() {
    let db = TestDatabase::create("st_queued_dispatch").await.unwrap();
    tokio::time::timeout(
        Duration::from_secs(30),
        Box::pin(cancelled_turn(Arc::new(db.store()))),
    )
    .await
    .unwrap();
    for compact in [false, true] {
        tokio::time::timeout(
            Duration::from_secs(30),
            Box::pin(queued_turns(Arc::new(db.store()), compact)),
        )
        .await
        .unwrap();
    }
}
