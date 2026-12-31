//! Private task events are resumable across workers and independent of public thread traffic.
#![allow(clippy::unwrap_used)]

mod support;

use serde_json::{Value, json};
use std::time::Duration;
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use stonetread::{ClockOffset, agui::Frame};
use stonetread::{ErrorCode, ExecutionScope, Subscribe, Subscription, TaskStatus};
use stonetread_store::testing::TestDatabase;
use tokio::time::timeout;

async fn host(store: impl stonetread::IntoStore, provider: &ScriptedProvider) -> Runtime {
    Runtime::builder()
        .store(store)
        .worker(stonetread::WorkerSettings {
            shutdown_timeout: Duration::from_millis(100),
            flush_interval: Duration::from_millis(3),
            ..stonetread::WorkerSettings::default()
        })
        .model_provider(provider.clone())
        .agent(
            Agent::builder("lead")
                .model("scripted:lead")
                .collaboration(Collaboration::new())
                .subagent(Subagent::new("reader").description("Check reports."))
                .build()
                .unwrap(),
        )
        .agent(
            Agent::builder("reader")
                .model("scripted:reader")
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap()
}

fn event(frame: &Frame) -> Value {
    serde_json::from_str(&frame.text()).unwrap()
}

fn text(frames: &[Frame]) -> String {
    frames
        .iter()
        .map(event)
        .filter(|e| e["type"] == "TEXT_MESSAGE_CONTENT")
        .map(|e| e["delta"].as_str().unwrap().to_owned())
        .collect()
}

async fn collect(mut stream: Subscription) -> Vec<Frame> {
    let mut frames = Vec::new();
    while let Some(frame) = stream.next().await {
        frames.push(frame.unwrap());
    }
    frames
}

async fn assert_private(other: &Runtime, thread: &ThreadId, task: &str, owner: &Author) {
    let at = Subscribe::beginning();
    let unknown = other
        .subscribe_task(thread, "missing", owner, at)
        .await
        .unwrap_err();
    assert_eq!(unknown.code(), ErrorCode::InvalidArgument);
    for wrong in [
        other
            .subscribe_task(thread, task, &Author::user("pat"), at)
            .await,
        other
            .subscribe_task(&ThreadId::generate(), task, owner, at)
            .await,
    ] {
        assert_eq!(wrong.unwrap_err().to_string(), unknown.to_string());
    }
}

async fn resume(writer: impl stonetread::IntoStore, reader: impl stonetread::IntoStore) {
    let hold = Pause::new();
    let model = ScriptedProvider::new().script(
        "lead",
        [
            Reply::text("Draft")
                .in_pieces(2)
                .pause_after(1, hold.clone()),
            Reply::text("Revised"),
        ],
    );
    let rt = host(writer, &model).await;
    let other = host(reader, &model).await;
    let thread = ThreadId::generate();
    let owner = Author::user("sam");
    let task = rt
        .start_task(stonetread::TaskRequest::new(
            &thread, "lead", &owner, "one", "Review.",
        ))
        .await
        .unwrap();
    hold.entered().await;
    let at = Subscribe::beginning();
    assert_private(&other, &thread, task.id(), &owner).await;
    let mut first = other
        .subscribe_task(&thread, task.id(), &owner, at)
        .await
        .unwrap();
    assert_eq!(first.thread_id(), &thread);
    let mut seen = Vec::new();
    while text(&seen).is_empty() {
        seen.push(first.next().await.unwrap().unwrap());
    }
    assert_eq!(text(&seen), "Dr");
    drop(first);
    let last = seen.last().unwrap().seq.unwrap();
    let next = other
        .subscribe_task(
            &thread,
            task.id(),
            &owner,
            Subscribe::after(last).until_idle(),
        )
        .await
        .unwrap();
    let observers = futures::future::try_join_all(
        (0..4).map(|_| other.subscribe_task(&thread, task.id(), &owner, Subscribe::beginning())),
    )
    .await
    .unwrap();
    task.steer(&owner, "request", "Revise.").await.unwrap();
    hold.release();
    let (remaining, copies) = tokio::join!(
        collect(next),
        futures::future::join_all(observers.into_iter().map(collect))
    );
    seen.extend(remaining);
    for copy in copies {
        assert_eq!(copy, seen);
    }
    assert_eq!(text(&seen), "DraftRevised");
    assert_eq!(task.wait().await.unwrap().status, TaskStatus::Completed);
    assert_eq!(task.usage(&owner).await.unwrap().run_ids.len(), 2);
    assert!(
        seen.windows(2)
            .all(|f| f[0].seq.unwrap() + 1 == f[1].seq.unwrap())
    );
    let replay = rt
        .subscribe_task(&thread, task.id(), &owner, Subscribe::join())
        .await
        .unwrap();
    assert_eq!(collect(replay).await, seen);
    let end = Subscribe::after(seen.last().unwrap().seq.unwrap());
    let empty = rt
        .subscribe_task(&thread, task.id(), &owner, end)
        .await
        .unwrap();
    assert_eq!(collect(empty).await, Vec::<Frame>::new());
    let future = rt
        .subscribe_task(&thread, task.id(), &owner, Subscribe::after(u64::MAX))
        .await
        .unwrap_err();
    assert_eq!(future.code(), ErrorCode::InvalidArgument);
    let public = collect(rt.subscribe(&thread, at.until_idle()).await.unwrap()).await;
    assert_eq!(text(&public), "");
    assert!(public.iter().any(|f| event(f)["name"] == "stonetread.task"));
    other.shutdown().await;
    rt.shutdown().await;
    model.assert_done();
}

#[tokio::test]
async fn private_replay_and_steering() {
    let store = MemoryStore::new();
    timeout(
        Duration::from_secs(15),
        Box::pin(resume(store.clone(), store)),
    )
    .await
    .unwrap();
}

#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
#[tokio::test]
async fn private_replay_and_steering_mysql() {
    let Some(db) = TestDatabase::create("st_task_events").await else {
        return;
    };
    timeout(
        Duration::from_secs(60),
        Box::pin(resume(db.store(), db.second_store().await)),
    )
    .await
    .unwrap();
}

fn wait() -> Reply {
    Reply::call(
        "wait_agent",
        json!({"tasks":[],"mode":"all","timeout_ms":30_000}),
    )
}

async fn reused(store: impl stonetread::IntoStore) {
    let paused = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                Reply::call(
                    "spawn_agent",
                    json!({"agent":"reader","task":"Check the first report."}),
                ),
                wait(),
            ],
        )
        .script(
            "reader",
            [
                Reply::text("First").pause_after(0, paused.clone()),
                Reply::text("Second"),
            ],
        );
    let rt = host(store, &model).await;
    let thread = ThreadId::generate();
    let owner = Author::user("sam");
    let task = rt
        .start_task(stonetread::TaskRequest::new(
            &thread, "lead", &owner, "one", "Review.",
        ))
        .await
        .unwrap();
    paused.entered().await;
    support::wait_until("waiting for reader", || async {
        task.snapshot().await.unwrap().status == TaskStatus::Waiting
    })
    .await;
    let child = rt
        .tasks(&thread)
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.parent_id.is_some())
        .unwrap();
    let mut waiting = rt
        .subscribe_task(
            &thread,
            task.id(),
            &owner,
            Subscribe::beginning().until_idle(),
        )
        .await
        .unwrap();
    let mut events = Vec::new();
    while let Ok(frame) = timeout(Duration::from_millis(80), waiting.next()).await {
        events.push(frame.unwrap().unwrap());
    }
    assert!(events.iter().any(|f| event(f)["type"] == "TOOL_CALL_START"));
    model.queue_for(
        "lead",
        Reply::call(
            "followup_task",
            json!({"instance_id":child.instance_id,"task":"Read another report."}),
        ),
    );
    model.queue_for("lead", wait());
    model.queue_for("lead", Reply::text("Done."));
    paused.release();
    events.extend(collect(waiting).await);
    assert_eq!(text(&events), "Done.");
    assert!(
        events
            .iter()
            .any(|f| event(f)["type"] == "TOOL_CALL_RESULT")
    );
    let tasks = rt.tasks(&thread).await.unwrap();
    let again = tasks
        .iter()
        .find(|t| t.id != child.id && t.instance_id == child.instance_id)
        .unwrap();
    for (id, expected) in [(&child.id, "First"), (&again.id, "Second")] {
        let private = rt
            .subscribe_task(&thread, id, &owner, Subscribe::beginning())
            .await
            .unwrap();
        let rows = collect(private).await;
        assert_eq!(text(&rows), expected);
    }
    rt.shutdown().await;
    model.assert_done();
}

#[tokio::test]
async fn wait_and_reused_instance() {
    timeout(
        Duration::from_secs(15),
        Box::pin(reused(MemoryStore::new())),
    )
    .await
    .unwrap();
}

#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
#[tokio::test]
async fn wait_and_reused_instance_mysql() {
    let Some(db) = TestDatabase::create("st_task_reuse").await else {
        return;
    };
    timeout(Duration::from_secs(60), Box::pin(reused(db.store())))
        .await
        .unwrap();
}

async fn stopped(store: impl stonetread::IntoStore, clock: ClockOffset) {
    let model = ScriptedProvider::new();
    let rt = Runtime::builder()
        .store(store)
        .clock(clock.clone())
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(3),
            ..stonetread::WorkerSettings::default()
        })
        .limits(stonetread::ExecutionLimits {
            subagent_timeout: Duration::from_secs(5),
            ..stonetread::ExecutionLimits::default()
        })
        .model_provider(model.clone())
        .agent(
            Agent::builder("lead")
                .model("scripted")
                .collaboration(Collaboration::new())
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let thread = ThreadId::generate();
    let owner = Author::user("sam");
    for (key, status) in [
        ("fail", TaskStatus::Failed),
        ("stop", TaskStatus::Cancelled),
        ("expire", TaskStatus::Expired),
    ] {
        let hold = Pause::new();
        if status == TaskStatus::Failed {
            model.queue(Reply::fails(stonetread::model::ModelError::Other(
                "Unavailable".into(),
            )));
        } else {
            model.queue(
                Reply::text("Draft")
                    .in_pieces(2)
                    .pause_after(1, hold.clone()),
            );
        }
        let task = rt
            .start_task(stonetread::TaskRequest::new(
                &thread, "lead", &owner, key, "Review",
            ))
            .await
            .unwrap();
        let mut live = rt
            .subscribe_task(&thread, task.id(), &owner, Subscribe::beginning())
            .await
            .unwrap();
        let mut seen = Vec::new();
        if status != TaskStatus::Failed {
            hold.entered().await;
            while text(&seen).is_empty() {
                seen.push(live.next().await.unwrap().unwrap());
            }
            if status == TaskStatus::Cancelled {
                task.cancel().await.unwrap();
            } else {
                clock.advance(Duration::from_secs(6));
                assert!(task.steer(&owner, "late", "Too late.").await.is_err());
            }
            hold.release();
        }
        seen.extend(collect(live).await);
        assert_eq!(task.snapshot().await.unwrap().status, status);
        let replay = rt
            .subscribe_task(&thread, task.id(), &owner, Subscribe::beginning())
            .await
            .unwrap();
        assert_eq!(collect(replay).await, seen);
    }
    rt.shutdown().await;
    model.assert_done();
}

#[tokio::test]
async fn failed_cancelled_and_expired_tasks_drain() {
    let clock = ClockOffset::new();
    timeout(
        Duration::from_secs(20),
        Box::pin(stopped(MemoryStore::with_clock(clock.clone()), clock)),
    )
    .await
    .unwrap();
}

#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
#[tokio::test]
async fn failed_cancelled_and_expired_tasks_drain_mysql() {
    let clock = ClockOffset::new();
    let Some(db) = TestDatabase::create_with_clock("st_task_stop", clock.clone()).await else {
        return;
    };
    timeout(
        Duration::from_secs(60),
        Box::pin(stopped(db.store(), clock)),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn deletion_or_shutdown_closes_a_waiting_reader() {
    for reason in ["thread_deleted", "shutdown"] {
        let hold = Pause::new();
        let model = ScriptedProvider::new()
            .script("lead", [Reply::text("Hidden").pause_after(0, hold.clone())]);
        let rt = host(MemoryStore::new(), &model).await;
        let thread = ThreadId::generate();
        let by = Author::user("sam");
        let task = rt
            .start_task(stonetread::TaskRequest::new(
                &thread, "lead", &by, "request", "Review",
            ))
            .await
            .unwrap();
        hold.entered().await;
        let mut stream = rt
            .subscribe_task(&thread, task.id(), &by, Subscribe::beginning())
            .await
            .unwrap();
        while let Ok(frame) = timeout(Duration::from_millis(60), stream.next()).await {
            let _ = frame.unwrap().unwrap();
        }
        let expected = if reason == "thread_deleted" {
            rt.delete_thread(&thread).await.unwrap();
            ErrorCode::ThreadDeleted
        } else {
            rt.shutdown().await;
            ErrorCode::ShutDown
        };
        hold.release();
        let frames = support::within("closing", collect(stream)).await;
        let closed = event(frames.last().expect("closing event"));
        assert_eq!(closed["name"], "stonetread.closing");
        assert_eq!(closed["value"]["reason"], reason);
        assert_eq!(
            rt.subscribe_task(&thread, task.id(), &by, Subscribe::join())
                .await
                .unwrap_err()
                .code(),
            expected
        );
        rt.shutdown().await;
    }
}

#[tokio::test]
async fn a_pruned_cursor_fails_instead_of_jumping_over_missing_events() {
    use stonetread::Store;

    let clock = ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    let model = ScriptedProvider::new().script("lead", [Reply::text("Finished")]);
    let rt = host(store.clone(), &model).await;
    let thread = ThreadId::generate();
    let by = Author::user("sam");
    let task = rt
        .start_task(stonetread::TaskRequest::new(
            &thread, "lead", &by, "one", "Check",
        ))
        .await
        .unwrap();
    let done = task.wait().await.unwrap();
    let scope = ExecutionScope::standalone(&RunId::from(done.instance_id));
    let mut slow = rt
        .subscribe_task(&thread, task.id(), &by, Subscribe::after(0))
        .await
        .unwrap();
    clock.advance(Duration::from_secs(1));
    let pruned = store.prune_events(&scope, Duration::ZERO, 1).await.unwrap();
    assert_eq!(pruned.removed, 1);
    assert_eq!(
        slow.next().await.unwrap().unwrap_err().code(),
        ErrorCode::StoreFailed
    );
    assert!(slow.next().await.is_none());
    assert_eq!(
        rt.subscribe_task(&thread, task.id(), &by, Subscribe::after(0))
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );
    let replay = rt
        .subscribe_task(&thread, task.id(), &by, Subscribe::beginning())
        .await
        .unwrap();
    let frames = collect(replay).await;
    assert_eq!(frames[0].seq, Some(pruned.pruned_through + 1));
    let resumed = rt
        .subscribe_task(
            &thread,
            task.id(),
            &by,
            Subscribe::after(pruned.pruned_through),
        )
        .await
        .unwrap();
    assert_eq!(collect(resumed).await, frames);
    rt.shutdown().await;
    model.assert_done();
}

/// A new root keeps its own history even when one agent handles both. Replaying
/// the earlier tool call does not execute it again or grant an approval.
#[tokio::test]
async fn observation_does_not_share_context_or_authorize_an_action() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use stonetread::{Store, ToolCallStatus, store::ToolCallQuery};
    let count = Arc::new(AtomicUsize::new(0));
    let target = count.clone();
    let submit = Tool::builder("submit")
        .description("Submit the reviewed draft.")
        .input_schema(json!({"type":"object"}))
        .function(move |_, _| {
            let calls = target.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok::<_, ToolError>("submitted")
            }
        })
        .approval();
    let store = MemoryStore::new();
    let model = ScriptedProvider::new()
        .then_call("submit", json!({}))
        .then_text("First private result.")
        .then_text("Second private result.");
    let rt = Runtime::builder()
        .store(store.clone())
        .worker(crate::support::test_worker())
        .agent(
            Agent::builder("reviewer")
                .model("scripted")
                .collaboration(Collaboration::new())
                .tool(submit)
                .build()
                .unwrap(),
        )
        .model_provider(model.clone())
        .build()
        .await
        .unwrap();
    let thread = ThreadId::generate();
    let by = Author::user("sam");
    let first = rt
        .start_task(stonetread::TaskRequest::new(
            &thread,
            "reviewer",
            &by,
            "a",
            "First private draft.",
        ))
        .await
        .unwrap();
    let old = first.wait().await.unwrap();
    let again = rt
        .start_task(stonetread::TaskRequest::new(
            &thread,
            "reviewer",
            &by,
            "a",
            "First private draft.",
        ))
        .await
        .unwrap();
    assert_eq!(first.id(), again.id());
    let second = rt
        .start_task(stonetread::TaskRequest::new(
            &thread,
            "reviewer",
            &by,
            "b",
            "Second draft.",
        ))
        .await
        .unwrap();
    let current = second.wait().await.unwrap();
    assert_ne!(old.instance_id, current.instance_id);
    assert!(
        model.requests()[2]
            .messages()
            .iter()
            .all(|m| !m.text().contains("First private"))
    );
    for job in [first, again] {
        let stream = rt
            .subscribe_task(&thread, job.id(), &by, Subscribe::beginning())
            .await
            .unwrap();
        let frames = collect(stream).await;
        assert_eq!(text(&frames), "First private result.");
        assert!(frames.iter().any(|f| event(f)["type"] == "TOOL_CALL_START"));
    }
    let scope = ExecutionScope::standalone(&RunId::from(old.instance_id));
    let calls = store.tool_calls(&ToolCallQuery::new(scope)).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].status, ToolCallStatus::Denied);
    assert_eq!(count.load(Ordering::SeqCst), 0);
    rt.shutdown().await;
    model.assert_done();
}
