//! Group 4.8: shutdown (runtime.md "배포할 때"), and 5a's a18 (a released run is taken over).

// In the scenarios, `h` is the harness, `t` a thread, and `a`, `b`, and `r` runs.
#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::time::Duration;

use stonetread_core::{ExecutionScope, RunStatus};
use stonetread_engine::RunHandle;
use support::*;

/// Lets the clock pass a lease's length while A keeps its leases, so that B has been healthy
/// for a lease before anything is let go.
async fn age(h: &Harness) {
    for _ in 0..3 {
        h.advance(Duration::from_secs(6));
        h.a().tick_lease().await;
    }
}

/// A run that emits, works on a step until `work` is released, writes it, then waits for the
/// shutdown before its next step.
async fn stepping(h: &Harness, t: &ExecutionScope, work: &Hold) -> RunHandle {
    h.body.script(
        "a",
        vec![
            delta("ab"),
            Act::Work(work.clone()),
            text("done"),
            act(|ctx| async move {
                ctx.signals.released().await;
                Ok("told to shut down".into())
            }),
            Act::BeginStep { merge: false },
            text("never"),
        ],
    );
    let handle = h.a().engine.run(ask(t, "a")).await.unwrap();
    work.entered().await;
    handle
}

crate::both!(
    shutdown_waits_for_the_step_in_progress_then_releases_the_run,
    threads
);
async fn shutdown_waits_for_the_step_in_progress_then_releases_the_run(backend: Backend) {
    let Some(h) = Harness::on(backend, 1).await else {
        return;
    };
    let t = thread("t");
    let work = Hold::new();
    let r = stepping(&h, &t, &work).await;
    let engine = h.a().engine.clone();
    let shutdown = tokio::spawn(async move { engine.shutdown().await });
    work.release();
    shutdown.await.unwrap();

    assert_eq!(h.body.log.ended(&r.run_id), ["released"]);
    let texts: Vec<_> = h
        .messages(&t)
        .await
        .into_iter()
        .map(|m| m.message.content)
        .collect();
    assert_eq!(texts, ["done"]);
    let events = h.events(&t).await;
    assert!(
        payloads(&events, "TEXT_DELTA")
            .iter()
            .any(|p| p["delta"] == "ab")
    );
    let record = h.run(&r.run_ref()).await;
    assert_eq!(record.status, RunStatus::Running);
    assert!(record.lease_until.unwrap() <= h.base.now().await.unwrap());
    assert_eq!(h.a().store.count("release_run"), 1);
}

crate::both!(
    a_released_run_is_taken_over_without_waiting_for_its_lease,
    threads
);
async fn a_released_run_is_taken_over_without_waiting_for_its_lease(backend: Backend) {
    let Some(h) = Harness::on(backend, 2).await else {
        return;
    };
    let t = thread("t");
    let work = Hold::new();
    let r = stepping(&h, &t, &work).await;
    age(&h).await;
    let engine = h.a().engine.clone();
    let shutdown = tokio::spawn(async move { engine.shutdown().await });
    work.release();
    shutdown.await.unwrap();
    // Far less than the lease, which was just renewed: only the grace.
    h.advance(Duration::from_secs(2));
    h.body.on_takeover("a", vec![end(RunStatus::Succeeded)]);
    h.b().tick_sweep().await;
    let record = h.run(&r.run_ref()).await;
    assert_eq!(record.attempt, 2);
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_gives_up_on_a_body_after_the_timeout_and_still_releases() {
    let h = Setup::new(2)
        .engine_settings(0, |settings| {
            settings.worker.shutdown_timeout = Duration::from_millis(50);
        })
        .memory()
        .await;
    let t = thread("t");
    let stuck = Hold::new();
    h.body.script("a", vec![Act::Work(stuck.clone())]);
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    stuck.entered().await;
    age(&h).await;
    h.a().engine.shutdown().await;
    assert!(
        h.body.log.ended(&r.run_id).is_empty(),
        "the body was aborted, not ended"
    );
    let record = h.run(&r.run_ref()).await;
    assert_eq!(record.status, RunStatus::Running);
    assert!(record.lease_until.unwrap() <= h.base.now().await.unwrap());
    assert_eq!(h.a().store.count("release_run"), 1);
    h.advance(Duration::from_secs(2));
    h.b().tick_sweep().await;
    assert_eq!(h.run(&r.run_ref()).await.attempt, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_engine_that_shuts_down_starts_no_run() {
    let h = Harness::memory(2).await;
    let (_busy, work, told) = working(&h, &thread("t0")).await;
    let shutting = shutting_down(&h, &told).await;
    // During the shutdown: stored, not started here.
    let t2 = thread("t2");
    let handle = h.a().engine.run(ask(&t2, "a")).await.unwrap();
    assert_eq!(handle.status, Some(RunStatus::Queued));
    assert_eq!(
        h.a().store.count("start_run"),
        1,
        "only the run before the shutdown"
    );
    work.release();
    shutting.await.unwrap();
    h.b().tick_sweep().await;
    h.wait_status(&handle.run_ref(), RunStatus::Succeeded).await;
}

#[tokio::test]
async fn a_stalled_background_sweep_cannot_hold_shutdown_open() {
    let h = Setup::new(1)
        .auto()
        .settings(|settings| settings.worker.shutdown_timeout = Duration::from_millis(50))
        .memory()
        .await;
    let stalled = h.a().store.hold_next("startable_runs");
    stalled.entered().await;
    tokio::time::timeout(Duration::from_secs(3), h.a().engine.shutdown())
        .await
        .expect("the shutdown deadline also bounds an in-flight sweep");
    shut(&h.a().engine.run(ask(&thread("t"), "a")).await.unwrap_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_flushes_what_was_emitted_before_it_releases() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    h.body
        .script("a", vec![delta("unflushed"), Act::Hold(hold.clone())]);
    h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    h.a().engine.shutdown().await;
    assert!(
        payloads(&h.events(&t).await, "TEXT_DELTA")
            .iter()
            .any(|p| p["delta"] == "unflushed")
    );
    let calls = h.a().store.calls();
    let flushed = calls
        .iter()
        .rposition(|call| call.method == "flush_events" && call.ok)
        .unwrap();
    let released = calls
        .iter()
        .position(|call| call.method == "release_run")
        .unwrap();
    assert!(flushed < released);
    assert!(calls[flushed].ended <= calls[released].started);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_waits_for_an_observer_in_flight() {
    let h = Setup::new(1).observer("feed").memory().await;
    let t = thread("t");
    let observing = h.observer.hold_next();
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    observing.entered().await;
    let engine = h.a().engine.clone();
    let shutdown = tokio::spawn(async move { engine.shutdown().await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!shutdown.is_finished(), "shutdown waits for the observer");
    observing.release();
    shutdown.await.unwrap();
    assert_eq!(h.a().store.count("observer_delivered"), 1);
}

/// A run of `w` on A whose body works until `work` is released, whatever else happens: it holds
/// a shutdown up to its timeout.
/// The third hold has something at it once the run is told to release.
async fn working(h: &Harness, t: &ExecutionScope) -> (RunHandle, Hold, Hold) {
    let (work, told) = (Hold::new(), Hold::new());
    h.body
        .script("w", vec![Act::Told(told.clone()), Act::Work(work.clone())]);
    let run = h.a().engine.run(ask(t, "w")).await.unwrap();
    work.entered().await;
    (run, work, told)
}

/// A's shutdown, begun (its queue closed) and not yet returned. `told`: the hold of a run of
/// [`working`], which the shutdown tells to release right after it closes the queue.
async fn shutting_down(h: &Harness, told: &Hold) -> tokio::task::JoinHandle<()> {
    let engine = h.a().engine.clone();
    let shutting = tokio::spawn(async move { engine.shutdown().await });
    told.entered().await;
    shutting
}

fn shut(error: &stonetread_core::Error) {
    assert_eq!(
        error.code(),
        stonetread_core::ErrorCode::ShutDown,
        "{error}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn calls_after_shutdown_are_shut_down() {
    use stonetread_core::{Answer, ClientToolResult, GrantId, GrantQuery, NewGrant, RunRef};
    use stonetread_engine::Incoming;
    let h = Harness::memory(1).await;
    let t = thread("t");
    h.body.script("a", vec![end(RunStatus::Succeeded)]);
    let finished = h.a().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_status(&finished.run_ref(), RunStatus::Succeeded)
        .await;
    let hold = Hold::new();
    h.body.script("a", vec![Act::Hold(hold.clone())]);
    let unfinished = h.a().engine.run(ask(&thread("u"), "a")).await.unwrap();
    hold.entered().await;
    h.a().engine.shutdown().await;
    let messages = h.messages(&t).await.len();
    let engine = &h.a().engine;
    let by = person("1");
    shut(&engine.run(ask(&t, "a")).await.unwrap_err());
    shut(
        &engine
            .receive(&t, Incoming::default(), &by)
            .await
            .unwrap_err(),
    );
    shut(
        &engine
            .append(&t, vec![said("1", "늦은 말")])
            .await
            .unwrap_err(),
    );
    shut(
        &engine
            .answer(&t, vec![Answer::approve("q")], &by)
            .await
            .unwrap_err(),
    );
    shut(
        &engine
            .submit_tool_results(&t, vec![ClientToolResult::new("c1", "x")])
            .await
            .unwrap_err(),
    );
    shut(&engine.cancel(&finished.run_ref()).await.unwrap_err());
    shut(&engine.cancel_thread(&t).await.unwrap_err());
    shut(
        &engine
            .grant(
                NewGrant::new("a", "k")
                    .requested_by(by.clone())
                    .granted_by(by.clone()),
            )
            .await
            .unwrap_err(),
    );
    shut(&engine.revoke_grant(GrantId(1), &by).await.unwrap_err());
    shut(&engine.archive_thread(&t).await.unwrap_err());
    shut(&engine.delete_thread(&t).await.unwrap_err());
    assert_eq!(h.messages(&t).await.len(), messages, "nothing stored");
    // Reads still answer from the store.
    assert_empty(&engine.grants(&GrantQuery::default()).await.unwrap());
    assert_eq!(
        finished.current_status().await.unwrap(),
        RunStatus::Succeeded
    );
    assert_eq!(
        finished.wait().await.unwrap().outcome,
        stonetread_core::Outcome::Succeeded
    );
    shut(&unfinished.wait().await.unwrap_err());
    engine.observers_delivered().await.unwrap();
    engine.shutdown().await;
    engine.shutdown_now();
    assert_eq!(engine.settings().worker.name, "pod-a");
    let _ = RunRef::clone(&finished.run_ref());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn current_status_reads_the_store() {
    let h = Setup::new(1)
        .engine_settings(0, |settings| settings.worker.max_concurrent_runs = 1)
        .memory()
        .await;
    let (busy, work, _) = working(&h, &thread("t0")).await;
    let t = thread("t");
    let hold = Hold::new();
    h.body.script(
        "a",
        vec![
            Act::Hold(hold.clone()),
            Act::BeginStep { merge: true },
            end(RunStatus::Succeeded),
        ],
    );
    let queued = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    assert_eq!(queued.status, Some(RunStatus::Queued));
    work.release();
    h.wait_status(&busy.run_ref(), RunStatus::Succeeded).await;
    // busy's place is freed after its finish is in the store: sweep until the queued run starts.
    h.a()
        .sweep_until("the queued run to start", || async { hold.was_entered() })
        .await;
    assert_eq!(queued.current_status().await.unwrap(), RunStatus::Running);
    let merged = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    hold.release();
    h.wait_status(&queued.run_ref(), RunStatus::Succeeded).await;
    assert_eq!(queued.current_status().await.unwrap(), RunStatus::Succeeded);
    assert_eq!(merged.current_status().await.unwrap(), RunStatus::Merged);
    h.a().engine.delete_thread(&t).await.unwrap();
    assert_eq!(
        queued.current_status().await.unwrap_err().code(),
        stonetread_core::ErrorCode::RunNotFound
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn calls_during_shutdown_still_store() {
    use stonetread_core::{Answer, QuestionStatus, ToolCallId};
    let h = Harness::memory(2).await;
    // A question to answer, from an earlier run.
    let call = ToolCallId::from("c1");
    h.body.script(
        "x",
        vec![
            call_act("c1"),
            ends_on(
                RunStatus::Interrupted,
                vec![approval(&call, Some(&person("1")))],
            ),
        ],
    );
    let asking = h
        .a()
        .engine
        .run(ask(&thread("q"), "x").requested_by(person("1")))
        .await
        .unwrap();
    h.wait_status(&asking.run_ref(), RunStatus::Interrupted)
        .await;
    h.wait_ended(&asking.run_ref(), 1).await;
    let (_busy, work, told) = working(&h, &thread("t0")).await;
    let shutting = shutting_down(&h, &told).await;
    let t = thread("t");
    let starts = h.a().store.count("start_run");
    let requested = h.a().engine.run(ask(&t, "a")).await.unwrap();
    assert_eq!(requested.status, Some(RunStatus::Queued));
    let carrier = h
        .a()
        .engine
        .answer(
            &thread("q"),
            vec![Answer::approve(call.as_str())],
            &person("1"),
        )
        .await
        .unwrap();
    assert_eq!(
        h.question(&thread("q"), &call.as_str().into()).await.status,
        QuestionStatus::Answered
    );
    h.a().engine.cancel(&requested.run_ref()).await.unwrap();
    assert_eq!(
        h.run(&requested.run_ref()).await.status,
        RunStatus::Cancelled
    );
    assert_eq!(
        h.a().store.count("start_run"),
        starts,
        "nothing started here"
    );
    work.release();
    shutting.await.unwrap();
    shut(&h.a().engine.run(ask(&t, "a")).await.unwrap_err());
    shut(
        &h.a()
            .engine
            .answer(
                &thread("q"),
                vec![Answer::approve(call.as_str())],
                &person("1"),
            )
            .await
            .unwrap_err(),
    );
    shut(&h.a().engine.cancel(&carrier.run_ref()).await.unwrap_err());
}

/// A step with one call `id`, not started.
fn call_act(id: &str) -> Act {
    call(id, "send", false)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wait_in_flight_ends_with_shut_down() {
    let h = Setup::new(1)
        .engine_settings(0, |settings| settings.worker.max_concurrent_runs = 1)
        .memory()
        .await;
    h.body.script("a", vec![end(RunStatus::Succeeded)]);
    let done = h.a().engine.run(ask(&thread("d"), "a")).await.unwrap();
    h.wait_status(&done.run_ref(), RunStatus::Succeeded).await;
    let hold = Hold::new();
    h.body.script("h", vec![Act::Hold(hold.clone())]);
    let busy = h.a().engine.run(ask(&thread("t0"), "h")).await.unwrap();
    if busy.status == Some(RunStatus::Queued) {
        // `done`'s place is freed after its finish is in the store.
        h.a()
            .sweep_until("the busy run to start", || async { hold.was_entered() })
            .await;
    }
    hold.entered().await;
    let queued = h.a().engine.run(ask(&thread("t"), "a")).await.unwrap();
    assert_eq!(queued.status, Some(RunStatus::Queued));
    let waiting = tokio::spawn(async move { queued.wait().await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    h.a().engine.shutdown().await;
    let ended = tokio::time::timeout(Duration::from_millis(500), waiting)
        .await
        .expect("the wait ends when shutdown() returns")
        .unwrap();
    shut(&ended.unwrap_err());
    assert_eq!(
        done.wait().await.unwrap().outcome,
        stonetread_core::Outcome::Succeeded,
        "a finished run's result, as before"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_now_starts_nothing_and_hands_over() {
    let h = Setup::new(2)
        .engine_settings(0, |settings| settings.worker.max_concurrent_runs = 1)
        .memory()
        .await;
    let t = thread("t");
    let work = Hold::new();
    h.body.script("a", vec![Act::Work(work.clone())]);
    let held = h.a().engine.run(ask(&t, "a")).await.unwrap();
    work.entered().await;
    let queued = h.a().engine.run(ask(&thread("q"), "b")).await.unwrap();
    assert_eq!(queued.status, Some(RunStatus::Queued));
    let starts = h.a().store.count("start_run");
    h.a().engine.shutdown_now();
    wait_until("the held run to be let go", || async {
        h.a().store.releases() == [stonetread_core::Release::HandOver]
    })
    .await;
    assert_empty(&h.a().control.held());
    assert!(
        h.body.log.ended(&held.run_id).is_empty(),
        "the body was aborted, not ended"
    );
    assert_eq!(
        h.a().store.count("start_run"),
        starts,
        "nothing started here"
    );
    shut(&h.a().engine.run(ask(&t, "a")).await.unwrap_err());
    work.release();
    // A second engine starts the queued run, and takes the released one over.
    h.body.script("b", vec![end(RunStatus::Succeeded)]);
    h.body.on_takeover("a", vec![end(RunStatus::Succeeded)]);
    h.advance(Duration::from_secs(16));
    h.b().tick_sweep().await;
    h.wait_status(&queued.run_ref(), RunStatus::Succeeded).await;
    h.wait_status(&held.run_ref(), RunStatus::Succeeded).await;
    let record = h.run(&held.run_ref()).await;
    assert_eq!(
        (record.attempt, record.failed_attempts),
        (2, 0),
        "handed over"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_thread_of_a_thread_that_does_not_exist_is_ok() {
    let h = Harness::memory(1).await;
    let never = thread("never");
    h.a().engine.cancel_thread(&never).await.unwrap();
    assert!(
        h.base.thread(&never).await.unwrap().is_none(),
        "nothing stored"
    );
    // A run that does not exist, in a thread that does, stays RUN_NOT_FOUND.
    let t = thread("t");
    h.a()
        .engine
        .append(&t, vec![said("1", "hello")])
        .await
        .unwrap();
    let unknown = stonetread_core::RunRef {
        scope: t,
        run_id: "r".into(),
    };
    assert_eq!(
        h.a().engine.cancel(&unknown).await.unwrap_err().code(),
        stonetread_core::ErrorCode::RunNotFound
    );
}

// ---- run_handle ----

crate::both!(reattaching_is_lazy_and_progress_reads_the_run_once, threads);
/// A run B started, waited on from A, which never saw it.
async fn reattaching_is_lazy_and_progress_reads_the_run_once(backend: Backend) {
    let Some(h) = Setup::new(2)
        .engine_settings(0, |settings| {
            settings.worker.flush_interval = Duration::from_mins(1);
            settings.worker.lease_duration = Duration::from_mins(3);
        })
        .on(backend)
        .await
    else {
        return;
    };
    let t = thread("t");
    let hold = Hold::new();
    h.body.script("a", vec![Act::Hold(hold.clone())]);
    let by = person("requester");
    let started = h
        .b()
        .engine
        .run(ask(&t, "a").requested_by(&by))
        .await
        .unwrap();
    hold.entered().await;
    h.a().store.forget();
    let handle = h.a().engine.run_handle(&started.run_ref());
    assert_eq!(handle.run_ref(), started.run_ref());
    assert_eq!(handle.status, None);
    assert_eq!(h.a().store.count("run"), 0);
    let progress = handle.progress(&by).await.unwrap();
    assert_eq!(progress.current.status, Some(RunStatus::Running));
    assert_eq!(h.a().store.count("run"), 1);
    assert_eq!(h.a().store.count("thread_heads"), 1);
    assert_eq!(h.a().store.count("questions"), 0);
    assert_eq!(handle.current_status().await.unwrap(), RunStatus::Running);
    assert_eq!(h.a().store.count("run"), 2);
    assert_eq!(
        handle.progress(&person("other")).await.unwrap_err().code(),
        stonetread_core::ErrorCode::RunNotFound
    );
    h.a().store.forget();
    let waiter = handle.clone();
    let waiting = tokio::spawn(async move { waiter.wait().await });
    wait_until("the waiting engine to read the running row", || async {
        h.a().store.count("run") > 0
    })
    .await;
    hold.release();
    assert_eq!(
        tokio::time::timeout(PATIENCE, waiting)
            .await
            .expect("the first poll is bounded even with a long flush interval")
            .unwrap()
            .unwrap()
            .outcome,
        stonetread_core::Outcome::Succeeded
    );
    assert_eq!(handle.current_status().await.unwrap(), RunStatus::Succeeded);
}

#[tokio::test]
async fn malformed_attachments_fail_before_accessing_storage() {
    let h = Harness::memory(1).await;
    h.a().store.forget();
    for invalid in [
        stonetread_core::RunRef::new(thread("room"), ""),
        stonetread_core::RunRef::standalone_child("", "valid"),
    ] {
        let run = h.a().engine.run_handle(&invalid);
        let by = person("reader");
        for error in [
            run.current_status().await.unwrap_err(),
            run.progress(&by).await.unwrap_err(),
            run.wait().await.unwrap_err(),
            run.cancel().await.unwrap_err(),
        ] {
            assert_eq!(error.code(), stonetread_core::ErrorCode::InvalidId);
        }
    }
    assert_eq!(h.a().store.count("run"), 0);
}

#[tokio::test]
async fn run_handle_of_an_unknown_run_is_run_not_found() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let unknown_thread = stonetread_core::RunRef {
        scope: thread("never"),
        run_id: "r".into(),
    };
    let not_found = |error: stonetread_core::Error| {
        assert_eq!(error.code(), stonetread_core::ErrorCode::RunNotFound);
    };
    not_found(
        h.a()
            .engine
            .run_handle(&unknown_thread)
            .current_status()
            .await
            .unwrap_err(),
    );
    h.body.script("a", vec![end(RunStatus::Succeeded)]);
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    let unknown_run = stonetread_core::RunRef {
        scope: t.clone(),
        run_id: "r".into(),
    };
    not_found(
        h.a()
            .engine
            .run_handle(&unknown_run)
            .current_status()
            .await
            .unwrap_err(),
    );
    // Both an existing handle and a new attachment must respect the tombstone.
    let existing = h.a().engine.run_handle(&r.run_ref());
    h.a().engine.delete_thread(&t).await.unwrap();
    not_found(existing.current_status().await.unwrap_err());
    not_found(existing.cancel().await.unwrap_err());
    not_found(
        h.a()
            .engine
            .run_handle(&r.run_ref())
            .current_status()
            .await
            .unwrap_err(),
    );
}

#[tokio::test]
async fn run_handle_works_after_shutdown() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    h.body.script("a", vec![end(RunStatus::Succeeded)]);
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    h.a().engine.shutdown().await;
    let handle = h.a().engine.run_handle(&r.run_ref());
    assert_eq!(handle.current_status().await.unwrap(), RunStatus::Succeeded);
    assert_eq!(
        handle.wait().await.unwrap().outcome,
        stonetread_core::Outcome::Succeeded,
        "a finished run is read after shutdown too"
    );
}

// ---- a takeover says why, and a hand-over is taken at once ----

/// The `run taken over` lines logged so far.
fn takeover_lines(log: &std::sync::Mutex<Vec<u8>>) -> Vec<String> {
    logged(log)
        .lines()
        .filter(|line| line.contains("run taken over"))
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn a_takeover_is_logged_with_why() {
    let (log, _guard) = capture();
    let t = thread("t");
    // A lapsed lease.
    let h = Harness::memory(2).await;
    let hold = Hold::new();
    h.body.script("a", vec![Act::Hold(hold.clone())]);
    let lapsed = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    h.a().kill();
    h.advance(Duration::from_secs(17));
    h.body.on_takeover("a", vec![end(RunStatus::Succeeded)]);
    h.b().tick_sweep().await;
    h.wait_status(&lapsed.run_ref(), RunStatus::Succeeded).await;
    // A run handed over at a shutdown.
    let h = Harness::memory(2).await;
    let work = Hold::new();
    let handed = stepping(&h, &t, &work).await;
    age(&h).await;
    let engine = h.a().engine.clone();
    let shutdown = tokio::spawn(async move { engine.shutdown().await });
    work.release();
    shutdown.await.unwrap();
    h.advance(Duration::from_secs(2));
    h.body.on_takeover("a", vec![end(RunStatus::Succeeded)]);
    h.b().tick_sweep().await;
    h.wait_status(&handed.run_ref(), RunStatus::Succeeded).await;

    let lines = takeover_lines(&log);
    assert_eq!(lines.len(), 2, "{lines:#?}");
    for (line, run, why) in [
        (&lines[0], &lapsed, "lease lapsed"),
        (&lines[1], &handed, "handed over"),
    ] {
        for part in [
            "INFO",
            "thread=t",
            run.run_id.as_str(),
            "attempt=2",
            "pod-a",
            why,
        ] {
            assert!(line.contains(part), "{part:?} in {line}");
        }
    }
}

/// A run handed over at a shutdown is taken within the takeover grace
/// (1 s) and one sweep (2 s), with a second to spare.
#[tokio::test]
async fn a_handed_over_run_is_taken_within_grace_and_one_sweep() {
    let Some(h) = Setup::new(2)
        .auto()
        .settings(|settings| {
            settings.sweep_interval = Duration::from_secs(2);
            // The taker must have been healthy for a lease's length (here 3 s) first.
            settings.worker.lease_duration = Duration::from_secs(3);
        })
        .on(Backend::Mysql)
        .await
    else {
        return;
    };
    let (log, _guard) = capture();
    let t = thread("t");
    let work = Hold::new();
    let run = stepping(&h, &t, &work).await;
    // The health window passes in real time with the background loops on.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let engine = h.a().engine.clone();
    let shutdown = tokio::spawn(async move { engine.shutdown().await });
    work.release();
    shutdown.await.unwrap();
    let released = std::time::Instant::now();
    h.body.on_takeover("a", vec![end(RunStatus::Succeeded)]);
    wait_until("B's takeover", || async {
        !takeover_lines(&log).is_empty()
    })
    .await;
    let after = released.elapsed();
    assert!(
        after <= Duration::from_secs(4),
        "taken over {after:?} after the release"
    );
    assert!(takeover_lines(&log)[0].contains("handed over"));
    h.wait_status(&run.run_ref(), RunStatus::Succeeded).await;
}
