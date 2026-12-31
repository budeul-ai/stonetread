//! Group 4.9: the sweep (storage.md "주기적으로 찾는 것").

// In the scenarios, `h` is the harness, `t` a thread, and `a`, `b`, and `r` runs.
#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::time::Duration;

use stonetread_core::{
    ExecutionScope, QuestionId, QuestionStatus, RunStatus, ToolCallId, ToolCallStatus,
};
use stonetread_engine::RunHandle;
use support::*;

async fn held(h: &Harness, pod: usize, t: &ExecutionScope, agent: &str) -> (RunHandle, Hold) {
    let hold = Hold::new();
    h.body.script(agent, vec![Act::Hold(hold.clone())]);
    let handle = h.pods[pod].engine.run(ask(t, agent)).await.unwrap();
    if handle.status == Some(RunStatus::Queued) {
        // The place of a run that just ended there is freed after its finish is in the store.
        h.pods[pod]
            .sweep_until("the held run to start", || async { hold.was_entered() })
            .await;
    }
    hold.entered().await;
    (handle, hold)
}

/// `agent` for person 1 ends interrupted on `question` of its call `id`.
async fn ends_on_question(
    h: &Harness,
    t: &ExecutionScope,
    agent: &str,
    id: &str,
    question: stonetread_core::NewQuestion,
    status: RunStatus,
) -> RunHandle {
    h.body.script(
        agent,
        vec![call(id, "send", false), ends_on(status, vec![question])],
    );
    let handle = h
        .a()
        .engine
        .run(ask(t, agent).requested_by(person("1")))
        .await
        .unwrap();
    h.wait_status(&handle.run_ref(), status).await;
    h.wait_ended(&handle.run_ref(), 1).await;
    handle
}

fn expiring(
    mut question: stonetread_core::NewQuestion,
    after: Duration,
) -> stonetread_core::NewQuestion {
    question.expires_in = Some(after);
    question
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sweep_starts_a_run_that_could_not_start_when_it_was_asked_for() {
    let h = Setup::new(2)
        .engine_settings(0, |settings| settings.worker.max_concurrent_runs = 1)
        .memory()
        .await;
    let (_busy, hold) = held(&h, 0, &thread("t0"), "y").await;
    let t = thread("t");
    let queued = h.a().engine.run(ask(&t, "a")).await.unwrap();
    assert_eq!(queued.status, Some(RunStatus::Queued));
    h.b().tick_sweep().await;
    h.wait_status(&queued.run_ref(), RunStatus::Succeeded).await;
    assert!(h.b().store.calls_of("start_run").iter().any(|call| call.ok));
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn startable_runs_put_a_carrying_run_first() {
    let h = Setup::new(2)
        .engine_settings(0, |settings| settings.worker.max_concurrent_runs = 1)
        .memory()
        .await;
    let t = thread("t");
    let c1 = ToolCallId::from("c1");
    ends_on_question(
        &h,
        &t,
        "a",
        "c1",
        approval(&c1, Some(&person("1"))),
        RunStatus::Interrupted,
    )
    .await;
    // A is full with a run in another thread; t is idle with two queued runs.
    let (_busy, busy_hold) = held(&h, 0, &thread("t0"), "y").await;
    let plain = h.a().engine.run(ask(&t, "b")).await.unwrap();
    let carry_hold = Hold::new();
    h.body.script("a", vec![Act::Hold(carry_hold.clone())]);
    let carrying = h
        .a()
        .engine
        .answer(&t, vec![approve(&c1)], &person("1"))
        .await
        .unwrap();
    assert_eq!(
        (plain.status, carrying.status),
        (Some(RunStatus::Queued), Some(RunStatus::Queued))
    );
    h.b().tick_sweep().await;
    carry_hold.entered().await;
    let record = h.run(&carrying.run_ref()).await;
    assert_eq!(
        (record.status, record.lease_owner.as_deref()),
        (RunStatus::Running, Some("pod-b"))
    );
    assert_eq!(h.run(&plain.run_ref()).await.status, RunStatus::Queued);
    carry_hold.release();
    busy_hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_carrier_is_not_replaced() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let c1 = ToolCallId::from("c1");
    ends_on_question(
        &h,
        &t,
        "a",
        "c1",
        approval(&c1, Some(&person("1"))),
        RunStatus::Interrupted,
    )
    .await;
    let (x, x_hold) = held(&h, 0, &t, "x").await;
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![approve(&c1)], &person("1"))
        .await
        .unwrap();
    h.a().engine.cancel(&carrier.run_ref()).await.unwrap();
    assert_eq!(h.call(&t, &c1).await.status, ToolCallStatus::Cancelled);
    x_hold.release();
    h.wait_status(&x.run_ref(), RunStatus::Succeeded).await;
    let runs = h.runs(&t).await.len();
    h.a().tick_sweep().await;
    assert_eq!(h.runs(&t).await.len(), runs, "nothing queued");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_carrier_is_not_replaced() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let c1 = ToolCallId::from("c1");
    ends_on_question(
        &h,
        &t,
        "a",
        "c1",
        approval(&c1, Some(&person("1"))),
        RunStatus::Interrupted,
    )
    .await;
    let mut failed = stonetread_core::RunFinish::new(RunStatus::Failed);
    failed.error = Some(stonetread_core::Error::new(
        stonetread_core::ErrorCode::ModelFailed,
        "the model failed",
    ));
    h.body.script("a", vec![Act::End(failed)]);
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![approve(&c1)], &person("1"))
        .await
        .unwrap();
    h.wait_status(&carrier.run_ref(), RunStatus::Failed).await;
    // The carrier was the last: the call it did not reach is closed as not run (D10).
    let call = h.call(&t, &c1).await;
    assert_eq!(
        (call.status, call.error.as_deref()),
        (ToolCallStatus::Failed, Some("MODEL_FAILED"))
    );
    assert!(call.result_seq.is_some());
    let runs = h.runs(&t).await.len();
    h.a().tick_sweep().await;
    assert_eq!(h.runs(&t).await.len(), runs, "nothing queued");
    let next = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    assert_eq!(h.run(&next.run_ref()).await.continues, None);
}

/// `a` for person 1 posts a question that does not wait, which is answered while `a` runs;
/// then `a` ends with `status`.
async fn answered_while_running(h: &Harness, t: &ExecutionScope, status: RunStatus) -> RunHandle {
    let c1 = ToolCallId::from(format!("{t}-c1"));
    let hold = Hold::new();
    let mut finish = stonetread_core::RunFinish::new(status);
    if status == RunStatus::Failed {
        finish.error = Some(stonetread_core::Error::new(
            stonetread_core::ErrorCode::ModelFailed,
            "the model failed",
        ));
    }
    h.body.script(
        "a",
        vec![
            call(c1.as_str(), "work", true),
            Act::Post(posted(&c1, Some(&person("1")))),
            Act::Hold(hold.clone()),
            Act::End(finish),
        ],
    );
    let a = h
        .a()
        .engine
        .run(ask(t, "a").requested_by(person("1")))
        .await
        .unwrap();
    hold.entered().await;
    let answer = reply(&QuestionId::posted(&c1, 1), serde_json::json!("yes"));
    h.a()
        .engine
        .answer(t, vec![answer], &person("1"))
        .await
        .unwrap();
    hold.release();
    h.wait_status(&a.run_ref(), status).await;
    h.wait_ended(&a.run_ref(), 1).await;
    a
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_reader_is_not_replaced() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let c1 = ToolCallId::from("c1");
    h.body.script(
        "a",
        vec![
            call("c1", "work", true),
            Act::Post(posted(&c1, Some(&person("1")))),
        ],
    );
    let a = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    h.wait_status(&a.run_ref(), RunStatus::Succeeded).await;
    // The thread is busy, so the reader the answer makes stays queued.
    let (z, z_hold) = held(&h, 0, &t, "z").await;
    let reader = h
        .a()
        .engine
        .answer(
            &t,
            vec![reply(&QuestionId::posted(&c1, 1), serde_json::json!("yes"))],
            &person("1"),
        )
        .await
        .unwrap();
    assert_eq!(reader.status, Some(RunStatus::Queued));
    h.a().engine.cancel(&reader.run_ref()).await.unwrap();
    z_hold.release();
    h.wait_status(&z.run_ref(), RunStatus::Succeeded).await;
    let runs = h.runs(&t).await.len();
    h.a().tick_sweep().await;
    assert_eq!(h.runs(&t).await.len(), runs, "no second reader");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_a_succeeded_finish_queues_a_reader() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let failed = answered_while_running(&h, &t, RunStatus::Failed).await;
    let readers: Vec<_> = h
        .runs(&t)
        .await
        .into_iter()
        .filter(|run| run.run_id != failed.run_id)
        .collect();
    assert_empty(&readers);

    let u = thread("u");
    let succeeded = answered_while_running(&h, &u, RunStatus::Succeeded).await;
    let readers: Vec<_> = h
        .runs(&u)
        .await
        .into_iter()
        .filter(|run| run.run_id != succeeded.run_id)
        .collect();
    assert_eq!(readers.len(), 1);
    h.wait_status(&readers[0].run_ref(), RunStatus::Succeeded)
        .await;
}

#[tokio::test]
async fn a_stalled_start_scan_does_not_block_expiry_or_the_observer_round() {
    let h = Setup::new(1)
        .settings(|s| s.worker.store_write_timeout = Duration::from_millis(50))
        .memory()
        .await;
    let t = thread("t");
    let call = ToolCallId::from("call");
    ends_on_question(
        &h,
        &t,
        "a",
        call.as_str(),
        expiring(approval(&call, Some(&person("1"))), Duration::from_secs(5)),
        RunStatus::Interrupted,
    )
    .await;
    h.advance(Duration::from_secs(6));
    let store = &h.a().store;
    let stalled = store.hold_next("startable_runs");
    tokio::time::timeout(Duration::from_secs(3), h.a().tick_sweep())
        .await
        .expect("each scan has its own deadline");
    assert!(stalled.was_entered());
    assert_eq!(store.count("expired_leases"), 1);
    assert_eq!(store.count("due_observers_for"), 1);
    assert_eq!(
        h.question(&t, &call.as_str().into()).await.status,
        QuestionStatus::Expired
    );
}

#[tokio::test]
async fn stalled_scans_leave_the_next_sweep_free_to_retry() {
    let h = Setup::new(1)
        .settings(|s| s.worker.store_write_timeout = Duration::from_millis(30))
        .memory()
        .await;
    let store = &h.a().store;
    let scans = [
        "expired_leases",
        "expired_questions",
        "threads_to_prune",
        "due_observers_for",
    ];
    let stalled = scans.map(|name| store.hold_next(name));
    tokio::time::timeout(Duration::from_secs(3), h.a().tick_sweep())
        .await
        .expect("one blocked scan must not prevent the next one");
    assert!(stalled.iter().all(Hold::was_entered));
    h.a().tick_sweep().await;
    for name in scans {
        assert_eq!(
            store.count(name),
            1,
            "{name} should complete on the second sweep"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sweep_expires_an_approval_and_queues_the_run_that_carries_on() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let c1 = ToolCallId::from("c1");
    let a = ends_on_question(
        &h,
        &t,
        "a",
        "c1",
        expiring(approval(&c1, Some(&person("1"))), Duration::from_mins(1)),
        RunStatus::Interrupted,
    )
    .await;
    h.advance(Duration::from_secs(61));
    h.a().tick_sweep().await;
    assert_eq!(
        h.question(&t, &c1.as_str().into()).await.status,
        QuestionStatus::Expired
    );
    assert_eq!(h.call(&t, &c1).await.status, ToolCallStatus::Expired);
    assert!(
        h.events(&t)
            .await
            .iter()
            .any(|event| event.payload["news"][0]["kind"] == "closed")
    );
    let carrying = h
        .runs(&t)
        .await
        .into_iter()
        .find(|run| run.continues.as_ref() == Some(&a.run_id))
        .expect("a carrying run");
    h.wait_status(&carrying.run_ref(), RunStatus::Succeeded)
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sweep_expires_a_gates_input_like_an_approval() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let c1 = ToolCallId::from("c1");
    let a = ends_on_question(
        &h,
        &t,
        "a",
        "c1",
        expiring(input(&c1, true, Some(&person("1"))), Duration::from_mins(1)),
        RunStatus::Interrupted,
    )
    .await;
    h.advance(Duration::from_secs(61));
    h.a().tick_sweep().await;
    assert_eq!(
        h.question(&t, &c1.as_str().into()).await.status,
        QuestionStatus::Expired
    );
    assert_eq!(h.call(&t, &c1).await.status, ToolCallStatus::Expired);
    let carrying = h
        .runs(&t)
        .await
        .into_iter()
        .find(|run| run.continues.as_ref() == Some(&a.run_id))
        .expect("a carrying run");
    h.wait_status(&carrying.run_ref(), RunStatus::Succeeded)
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sweep_expires_a_client_tool_call_after_its_timeout() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let c1 = ToolCallId::from("c1");
    ends_on_question(&h, &t, "a", "c1", client_tool(&c1), RunStatus::Succeeded).await;
    h.advance(Duration::from_secs(61));
    h.a().tick_sweep().await;
    h.a().tick_sweep().await;
    assert_eq!(
        h.question(&t, &c1.as_str().into()).await.status,
        QuestionStatus::Expired
    );
    assert_eq!(h.call(&t, &c1).await.status, ToolCallStatus::Expired);
    assert_eq!(h.runs(&t).await.len(), 1, "no run queued");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_expired_blocking_question_that_does_not_gate_a_call_queues_no_run() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let c1 = ToolCallId::from("c1");
    ends_on_question(
        &h,
        &t,
        "a",
        "c1",
        expiring(
            input(&c1, false, Some(&person("1"))),
            Duration::from_secs(1),
        ),
        RunStatus::Interrupted,
    )
    .await;
    h.advance(Duration::from_secs(2));
    h.a().tick_sweep().await;
    h.a().tick_sweep().await;
    assert_eq!(
        h.question(&t, &c1.as_str().into()).await.status,
        QuestionStatus::Expired
    );
    assert_eq!(h.call(&t, &c1).await.status, ToolCallStatus::Expired);
    assert_eq!(h.runs(&t).await.len(), 1, "no run queued");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_expired_question_that_does_not_wait_leaves_its_call_alone() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let c1 = ToolCallId::from("c1");
    h.body.script(
        "a",
        vec![
            call("c1", "work", true),
            Act::Result("done".into()),
            Act::Post(expiring(posted(&c1, None), Duration::from_secs(1))),
        ],
    );
    let a = h.a().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_status(&a.run_ref(), RunStatus::Succeeded).await;
    h.advance(Duration::from_secs(2));
    h.a().tick_sweep().await;
    let question = h.question(&t, &QuestionId::posted(&c1, 1)).await;
    assert_eq!(question.status, QuestionStatus::Expired);
    assert!(
        h.events(&t)
            .await
            .iter()
            .any(|event| event.payload["news"][0]["kind"] == "closed")
    );
    assert_eq!(h.call(&t, &c1).await.status, ToolCallStatus::Succeeded);
    assert_eq!(h.runs(&t).await.len(), 1, "no run queued");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sweep_prunes_events_older_than_a_day() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let first = h
        .a()
        .engine
        .run(ask(&t, "e").message(said("1", "old")))
        .await
        .unwrap();
    h.wait_status(&first.run_ref(), RunStatus::Succeeded).await;
    let (running, hold) = held(&h, 0, &t, "a").await;
    let from = h.run(&running.run_ref()).await.first_event_seq.unwrap();
    h.advance(Duration::from_hours(25));
    h.a().tick_sweep().await;
    let thread_row = h.base.thread(&t).await.unwrap().unwrap();
    assert_eq!(thread_row.last_pruned_event_seq, from - 1);
    let left = h.events(&t).await;
    assert_ne!(left.len(), 0);
    assert!(left.iter().all(|event| event.seq >= from));
    assert!(
        left.iter()
            .all(|event| event.run_id.as_ref() == Some(&running.run_id))
    );
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sweep_on_two_engines_starts_takes_over_and_expires_once_each() {
    let Some(h) = Setup::new(3)
        .engine_settings(0, |settings| settings.worker.max_concurrent_runs = 1)
        .on(Backend::Mysql)
        .await
    else {
        return;
    };
    // Every engine has worked for a lease's length before it takes anything over.
    h.advance(Duration::from_secs(16));
    // An expired question: a blocking input that gates no call, so no run is queued for it.
    let q = thread("q");
    let c1 = ToolCallId::from("c1");
    ends_on_question(
        &h,
        &q,
        "x",
        "c1",
        expiring(
            input(&c1, false, Some(&person("1"))),
            Duration::from_secs(1),
        ),
        RunStatus::Interrupted,
    )
    .await;
    // An expired lease: the run A holds when it dies.
    let (lapsed, _hold) = held(&h, 0, &thread("t0"), "y").await;
    h.body.on_takeover("y", vec![end(RunStatus::Succeeded)]);
    // A startable run: A could not start it (its one slot is taken).
    let t = thread("t");
    h.body.script("a", vec![end(RunStatus::Succeeded)]);
    let queued = h.a().engine.run(ask(&t, "a")).await.unwrap();
    assert_eq!(queued.status, Some(RunStatus::Queued));
    h.a().kill();
    h.advance(Duration::from_secs(17));
    tokio::join!(h.pods[1].tick_sweep(), h.pods[2].tick_sweep());
    h.wait_status(&queued.run_ref(), RunStatus::Succeeded).await;
    h.wait_status(&lapsed.run_ref(), RunStatus::Succeeded).await;
    let bodies = |run: &RunHandle| {
        h.body
            .log
            .began()
            .iter()
            .filter(|began| began.run == run.run_ref().run_id)
            .count()
    };
    assert_eq!(h.run(&queued.run_ref()).await.attempt, 1);
    assert_eq!(bodies(&queued), 1, "started once");
    assert_eq!(h.run(&lapsed.run_ref()).await.attempt, 2);
    assert_eq!(bodies(&lapsed), 2, "taken over once");
    assert_eq!(
        h.question(&q, &c1.as_str().into()).await.status,
        QuestionStatus::Expired
    );
    let closed = h
        .events(&q)
        .await
        .into_iter()
        .filter(|event| event.payload["news"][0]["kind"] == "closed")
        .count();
    assert_eq!(closed, 1, "the expiry's news once");
}
