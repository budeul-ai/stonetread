//! Group 4.2: queueing, merging, a queued run taking a request.

// In the scenarios, `h` is the harness, `t` a thread, and `a`, `b`, and `r` runs.
#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use stonetread_core::{ErrorCode, RunId, RunStatus, ToolCallId};
use support::*;

/// `agent` held in `t` by a fresh hold, started on `pod`.
async fn held(
    h: &Harness,
    pod: usize,
    t: &stonetread_core::ExecutionScope,
    agent: &str,
) -> (stonetread_engine::RunHandle, Hold) {
    let hold = Hold::new();
    h.body.script(
        agent,
        vec![Act::Hold(hold.clone()), end(RunStatus::Succeeded)],
    );
    let handle = h.pods[pod].engine.run(ask(t, agent)).await.unwrap();
    // Started at once, by this call or by the finish of a run that ended just before (whose
    // start of the thread's next run can win the race; the handle then says `Queued`).
    hold.entered().await;
    assert_eq!(h.run(&handle.run_ref()).await.status, RunStatus::Running);
    (handle, hold)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_stores_its_messages_and_starts_at_once_in_an_idle_thread() {
    let h = Harness::memory(1).await;
    let hold = Hold::new();
    h.body.script("a", vec![Act::Hold(hold.clone())]);
    let t = thread("t");
    let handle = h
        .a()
        .engine
        .run(ask(&t, "a").message(said("1", "hi")))
        .await
        .unwrap();
    assert_eq!(handle.status, Some(RunStatus::Running));
    let record = h.run(&handle.run_ref()).await;
    assert_eq!(record.status, RunStatus::Running);
    assert_eq!(record.lease_owner.as_deref(), Some("pod-a"));
    assert_eq!(record.attempt, 1);
    assert_eq!(h.messages(&t).await.len(), 1);
    // The message goes out in its own wrapping run, then the run starts.
    let events = h.events(&t).await;
    let types: Vec<_> = events
        .iter()
        .map(|event| event.event_type.as_str())
        .collect();
    assert_eq!(types, ["RUN_STARTED", "RUN_FINISHED", "RUN_STARTED"]);
    assert_eq!(events[0].payload["wrap"], true);
    assert_eq!(events[2].run_id.as_ref(), Some(&handle.run_id));
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_agents_run_queues_behind_the_running_run() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (_a, hold) = held(&h, 0, &t, "a").await;
    let b = h.a().engine.run(ask(&t, "b")).await.unwrap();
    assert_eq!(b.status, Some(RunStatus::Queued));
    assert_eq!(h.run(&b.run_ref()).await.status, RunStatus::Queued);
    hold.release();
}

#[tokio::test]
async fn dropping_a_start_in_flight_leaves_room_for_the_stored_request() {
    let h = Setup::new(1)
        .settings(|settings| settings.worker.max_concurrent_runs = 1)
        .memory()
        .await;
    let store_call = h.a().store.hold_next("start_run");
    let engine = h.a().engine.clone();
    let request = tokio::spawn(async move { engine.run(ask(&thread("t"), "a")).await });
    store_call.entered().await;
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());

    h.a().tick_sweep().await;
    let runs = h.runs(&thread("t")).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].attempt, 1, "the sweep could start the saved run");
}

crate::both!(the_engine_that_finishes_a_run_starts_the_next, threads);
async fn the_engine_that_finishes_a_run_starts_the_next(backend: Backend) {
    let Some(h) = Harness::on(backend, 2).await else {
        return;
    };
    let t = thread("t");
    let (a, hold) = held(&h, 0, &t, "a").await;
    let b_hold = Hold::new();
    h.body.script("b", vec![Act::Hold(b_hold.clone())]);
    let b = h.b().engine.run(ask(&t, "b")).await.unwrap();
    assert_eq!(b.status, Some(RunStatus::Queued));
    hold.release();
    h.wait_status(&a.run_ref(), RunStatus::Succeeded).await;
    // No sweep ran on either engine: the finishing engine started it.
    h.wait_status(&b.run_ref(), RunStatus::Running).await;
    assert_eq!(
        h.run(&b.run_ref()).await.lease_owner.as_deref(),
        Some("pod-a")
    );
    assert_eq!(h.a().store.count("startable_runs"), 0);
    assert_eq!(h.b().store.count("startable_runs"), 0);
    b_hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_request_of_the_same_agent_and_person_returns_the_queued_run() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (_a, hold) = held(&h, 0, &t, "a").await;
    let first = h
        .a()
        .engine
        .run(
            ask(&t, "b")
                .requested_by(person("1"))
                .message(said("1", "one")),
        )
        .await
        .unwrap();
    let second = h
        .a()
        .engine
        .run(
            ask(&t, "b")
                .requested_by(person("1"))
                .message(said("1", "two")),
        )
        .await
        .unwrap();
    assert_eq!(first.admitted_input().unwrap().seq, 1);
    assert!(second.admitted_input().is_none());
    assert_eq!(first.run_id, second.run_id);
    assert_eq!(second.status, Some(RunStatus::Queued));
    let queued: Vec<_> = h
        .runs(&t)
        .await
        .into_iter()
        .filter(|run| run.agent == "b" && run.status == RunStatus::Queued)
        .collect();
    assert_eq!(queued.len(), 1);
    let texts: Vec<_> = h
        .messages(&t)
        .await
        .into_iter()
        .map(|m| m.message.content)
        .collect();
    assert_eq!(texts, ["one", "two"]);
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_persons_request_queues_its_own_run() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (_a, hold) = held(&h, 0, &t, "a").await;
    let first = h
        .a()
        .engine
        .run(ask(&t, "b").requested_by(person("1")))
        .await
        .unwrap();
    let second = h
        .a()
        .engine
        .run(ask(&t, "b").requested_by(person("2")))
        .await
        .unwrap();
    assert_ne!(first.run_id, second.run_id);
    assert_eq!(
        (first.status, second.status),
        (Some(RunStatus::Queued), Some(RunStatus::Queued))
    );
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nobody_is_a_requester_like_any_other() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (_a, hold) = held(&h, 0, &t, "a").await;
    let first = h.a().engine.run(ask(&t, "b")).await.unwrap();
    let second = h.a().engine.run(ask(&t, "b")).await.unwrap();
    assert_eq!(first.run_id, second.run_id);
    assert_eq!(h.run(&first.run_ref()).await.requested_by, None);
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queued_run_takes_the_skills_of_a_later_request() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (_a, hold) = held(&h, 0, &t, "a").await;
    let b = h.a().engine.run(ask(&t, "b").skill("x")).await.unwrap();
    h.a().engine.run(ask(&t, "b").skill("y")).await.unwrap();
    h.a().engine.run(ask(&t, "b").skill("x")).await.unwrap();
    assert_eq!(h.run(&b.run_ref()).await.request.skills, ["x", "y"]);
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_later_starts_after_replaces_the_queued_runs() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (a, hold) = held(&h, 0, &t, "a").await;
    let c = h.a().engine.run(ask(&t, "c")).await.unwrap();
    let b = h
        .a()
        .engine
        .run(ask(&t, "b").starts_after(a.run_id.clone()))
        .await
        .unwrap();
    h.a()
        .engine
        .run(ask(&t, "b").starts_after(c.run_id.clone()))
        .await
        .unwrap();
    assert_eq!(
        h.run(&b.run_ref()).await.starts_after,
        Some(c.run_id.clone())
    );
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_later_request_without_starts_after_keeps_the_queued_runs() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (a, hold) = held(&h, 0, &t, "a").await;
    let b = h
        .a()
        .engine
        .run(ask(&t, "b").starts_after(a.run_id.clone()))
        .await
        .unwrap();
    h.a().engine.run(ask(&t, "b")).await.unwrap();
    assert_eq!(
        h.run(&b.run_ref()).await.starts_after,
        Some(a.run_id.clone())
    );
    hold.release();
}

/// `b` for person 1 ends interrupted on an approval of call `c1`.
async fn interrupted(
    h: &Harness,
    t: &stonetread_core::ExecutionScope,
    agent: &str,
) -> stonetread_engine::RunHandle {
    let c1 = ToolCallId::from(format!("{agent}-c1"));
    h.body.script(
        agent,
        vec![
            call(c1.as_str(), "send", false),
            ends_on(
                RunStatus::Interrupted,
                vec![approval(&c1, Some(&person("1")))],
            ),
        ],
    );
    let handle = h
        .a()
        .engine
        .run(ask(t, agent).requested_by(person("1")))
        .await
        .unwrap();
    h.wait_status(&handle.run_ref(), RunStatus::Interrupted)
        .await;
    handle
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_carrying_run_drops_the_starts_after_of_a_later_request() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let b = interrupted(&h, &t, "b").await;
    let (x, hold) = held(&h, 0, &t, "x").await;
    let carrying = h
        .a()
        .engine
        .answer(&t, vec![approve(&ToolCallId::from("b-c1"))], &person("1"))
        .await
        .unwrap();
    assert_eq!(carrying.status, Some(RunStatus::Queued));
    let again = h
        .a()
        .engine
        .run(
            ask(&t, "b")
                .requested_by(person("1"))
                .starts_after(x.run_id.clone()),
        )
        .await
        .unwrap();
    assert_eq!(again.run_id, carrying.run_id);
    let record = h.run(&carrying.run_ref()).await;
    assert_eq!(record.continues, Some(b.run_id.clone()));
    assert_eq!(record.starts_after, None);
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_absorbed_application_run_id_points_at_the_queued_run() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (_a, hold) = held(&h, 0, &t, "a").await;
    let queued = h.a().engine.run(ask(&t, "b")).await.unwrap();
    let absorbed = h.a().engine.run(ask(&t, "b").run_id("x")).await.unwrap();
    assert_eq!(absorbed.run_id, queued.run_id);
    let row = h.run(&run_ref(&t, &RunId::from("x"))).await;
    assert_eq!(row.status, RunStatus::Merged);
    assert_eq!(row.merged_into, Some(queued.run_id.clone()));
    let messages_before = h.messages(&t).await.len();
    let again = h
        .a()
        .engine
        .run(ask(&t, "b").run_id("x").message(said("1", "more")))
        .await
        .unwrap();
    assert_eq!(again.run_id, queued.run_id);
    assert_eq!(h.messages(&t).await.len(), messages_before);
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn asking_again_with_an_existing_run_id_returns_that_run_and_stores_nothing() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    h.body.script("a", vec![Act::Hold(hold.clone())]);
    let first = h
        .a()
        .engine
        .run(ask(&t, "a").run_id("r").message(said("1", "m1")))
        .await
        .unwrap();
    let second = h
        .a()
        .engine
        .run(ask(&t, "a").run_id("r").message(said("1", "m2")))
        .await
        .unwrap();
    assert_eq!(first.run_id, second.run_id);
    let texts: Vec<_> = h
        .messages(&t)
        .await
        .into_iter()
        .map(|m| m.message.content)
        .collect();
    assert_eq!(texts, ["m1"]);
    hold.release();
}

/// `b` for person 1, held, then a step that merges, a text and the end.
async fn merging(
    h: &Harness,
    t: &stonetread_core::ExecutionScope,
) -> (stonetread_engine::RunHandle, Hold) {
    let hold = Hold::new();
    h.body.script(
        "b",
        vec![
            Act::Hold(hold.clone()),
            Act::BeginStep { merge: true },
            text("merged answer"),
            end(RunStatus::Succeeded),
        ],
    );
    let b = h
        .a()
        .engine
        .run(ask(t, "b").requested_by(person("1")))
        .await
        .unwrap();
    hold.entered().await;
    (b, hold)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_running_run_merges_the_same_persons_queued_run_at_its_next_step() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (b, hold) = merging(&h, &t).await;
    let queued = h
        .a()
        .engine
        .run(
            ask(&t, "b")
                .requested_by(person("1"))
                .message(said("1", "and this")),
        )
        .await
        .unwrap();
    assert_eq!(queued.status, Some(RunStatus::Queued));
    let seq = h.messages(&t).await.last().unwrap().seq;
    hold.release();
    h.wait_status(&b.run_ref(), RunStatus::Succeeded).await;
    let steps = h.body.log.steps();
    let (run, input) = &steps[0];
    assert_eq!(run, &b.run_id);
    assert_eq!(input.merged, std::slice::from_ref(&queued.run_id));
    assert!(input.input_through_seq >= seq);
    let merged = h.run(&queued.run_ref()).await;
    assert_eq!(merged.status, RunStatus::Merged);
    assert_eq!(merged.merged_into, Some(b.run_id.clone()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_merged_runs_handle_waits_for_the_run_that_merged_it() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (b, hold) = merging(&h, &t).await;
    let queued = h
        .a()
        .engine
        .run(
            ask(&t, "b")
                .requested_by(person("1"))
                .message(said("1", "and this")),
        )
        .await
        .unwrap();
    hold.release();
    let merged_result = queued.wait().await.unwrap();
    let own_result = b.wait().await.unwrap();
    assert_eq!(merged_result, own_result);
    assert_eq!(merged_result.text(), "merged answer");
    assert_eq!(merged_result.outcome, stonetread_core::Outcome::Succeeded);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queued_run_with_starts_after_is_not_merged() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (b, hold) = merging(&h, &t).await;
    let waiting = h
        .a()
        .engine
        .run(
            ask(&t, "b")
                .requested_by(person("1"))
                .starts_after(b.run_id.clone()),
        )
        .await
        .unwrap();
    hold.release();
    h.wait_status(&b.run_ref(), RunStatus::Succeeded).await;
    assert_empty(&h.body.log.steps()[0].1.merged);
    // It runs after `b`, started by the engine that finished `b`.
    h.wait_status(&waiting.run_ref(), RunStatus::Succeeded)
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queued_run_with_a_picked_skill_is_not_merged() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (b, hold) = merging(&h, &t).await;
    let skilled = h
        .a()
        .engine
        .run(ask(&t, "b").requested_by(person("1")).skill("x"))
        .await
        .unwrap();
    hold.release();
    h.wait_status(&b.run_ref(), RunStatus::Succeeded).await;
    assert_empty(&h.body.log.steps()[0].1.merged);
    h.wait_status(&skilled.run_ref(), RunStatus::Succeeded)
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_persons_queued_run_is_never_merged() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (b, hold) = merging(&h, &t).await;
    let other = h
        .a()
        .engine
        .run(ask(&t, "b").requested_by(person("2")))
        .await
        .unwrap();
    hold.release();
    h.wait_status(&b.run_ref(), RunStatus::Succeeded).await;
    assert_empty(&h.body.log.steps()[0].1.merged);
    assert_ne!(h.run(&other.run_ref()).await.status, RunStatus::Merged);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn after_a_merge_the_same_person_can_queue_again() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    let after = Hold::new();
    h.body.script(
        "b",
        vec![
            Act::Hold(hold.clone()),
            Act::BeginStep { merge: true },
            Act::Hold(after.clone()),
            end(RunStatus::Succeeded),
        ],
    );
    let b = h
        .a()
        .engine
        .run(ask(&t, "b").requested_by(person("1")))
        .await
        .unwrap();
    hold.entered().await;
    let merged = h
        .a()
        .engine
        .run(ask(&t, "b").requested_by(person("1")))
        .await
        .unwrap();
    hold.release();
    after.entered().await;
    assert_eq!(h.run(&merged.run_ref()).await.status, RunStatus::Merged);
    let again = h
        .a()
        .engine
        .run(ask(&t, "b").requested_by(person("1")))
        .await
        .unwrap();
    assert_ne!(again.run_id, merged.run_id);
    assert_ne!(again.run_id, b.run_id);
    assert_eq!(again.status, Some(RunStatus::Queued));
    after.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn begin_step_without_merging_leaves_the_boundary_without_input() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    h.body.script(
        "b",
        vec![
            Act::Hold(hold.clone()),
            Act::BeginStep { merge: false },
            end(RunStatus::Succeeded),
        ],
    );
    let b = h
        .a()
        .engine
        .run(ask(&t, "b").requested_by(person("1")))
        .await
        .unwrap();
    hold.entered().await;
    let queued = h
        .a()
        .engine
        .run(
            ask(&t, "b")
                .requested_by(person("1"))
                .message(said("1", "later")),
        )
        .await
        .unwrap();
    let boundary = h.run(&b.run_ref()).await.input_through_seq;
    hold.release();
    h.wait_status(&b.run_ref(), RunStatus::Succeeded).await;
    let input = &h.body.log.steps()[0].1;
    assert_empty(&input.merged);
    assert_eq!(input.input_through_seq, boundary);
    assert_ne!(h.run(&queued.run_ref()).await.status, RunStatus::Merged);
    let rows = h.base.model_calls(&b.run_ref()).await.unwrap();
    assert_eq!(rows.len(), 1, "B1: the step's model call row");
    assert_eq!(rows[0].id, input.model_call_id);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_engine_starts_at_most_max_concurrent_runs() {
    let h = Setup::new(2)
        .engine_settings(0, |settings| settings.worker.max_concurrent_runs = 1)
        .memory()
        .await;
    let (t1, t2) = (thread("t1"), thread("t2"));
    let (_first, hold) = held(&h, 0, &t1, "a").await;
    let b_hold = Hold::new();
    h.body.script("b", vec![Act::Hold(b_hold.clone())]);
    let second = h.a().engine.run(ask(&t2, "b")).await.unwrap();
    assert_eq!(second.status, Some(RunStatus::Queued));
    assert_eq!(h.a().control.held().len(), 1);
    h.b().tick_sweep().await;
    let record = h.run(&second.run_ref()).await;
    assert_eq!(record.status, RunStatus::Running);
    assert_eq!(record.lease_owner.as_deref(), Some("pod-b"));
    hold.release();
    b_hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_archived_thread_refuses_a_run() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    h.a()
        .engine
        .append(&t, vec![said("1", "hello")])
        .await
        .unwrap();
    h.a().engine.archive_thread(&t).await.unwrap();
    let error = h.a().engine.run(ask(&t, "a")).await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::ThreadArchived);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_thread_refuses_a_run() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    h.a()
        .engine
        .append(&t, vec![said("1", "hello")])
        .await
        .unwrap();
    h.a().engine.delete_thread(&t).await.unwrap();
    let error = h.a().engine.run(ask(&t, "a")).await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::ThreadDeleted);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_thread_called_again_finishes_the_purge() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    // More rows than one purge removes (1,000 a call): 1,000 messages and their two events.
    let many: Vec<_> = (0..1_000).map(|n| said("1", &n.to_string())).collect();
    h.a().engine.append(&t, many).await.unwrap();
    h.a().store.fault_later("purge_thread", 1, Fault::Before);
    let error = h.a().engine.delete_thread(&t).await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::StoreFailed);
    assert_ne!(h.messages(&t).await.len(), 0, "the purge stopped half-way");
    h.a().engine.delete_thread(&t).await.unwrap();
    assert_empty(&h.messages(&t).await);
    assert_empty(&h.events(&t).await);
    assert_empty(&h.runs(&t).await);
    h.a().store.forget();
    h.a().engine.delete_thread(&t).await.unwrap();
    let purges: Vec<_> = h.a().store.calls_of("purge_thread");
    assert_eq!(purges.len(), 1, "one purge, answered false");
}

#[tokio::test]
async fn cancelling_a_committed_start_recovers_its_original_attempt() {
    let h = Harness::memory(1).await;
    let hold = Hold::new();
    h.a()
        .store
        .fault_next("start_run", support::store::Fault::HoldReply(hold.clone()));
    let t = thread("disconnected");
    let engine = h.a().engine.clone();
    let input = ask(&t, "a");
    let request = tokio::spawn(async move { engine.run(input).await });
    hold.entered().await;
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    h.a().tick_sweep().await;
    let row = h.runs(&t).await.remove(0);
    h.wait_status(&row.run_ref(), RunStatus::Succeeded).await;
    assert_eq!(h.run(&row.run_ref()).await.attempt, 1);
}
