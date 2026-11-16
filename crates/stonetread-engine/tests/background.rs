//! The background loops (brief 4.1 `.auto()`): the timed write cycle, the lease loop and the
//! sweep loop, with a 2 ms write cycle and a 10 ms sweep. No clock is moved here.

// The scenarios use the brief's short names (h the harness, t a thread, a, b, r runs), and the
// support code fails by panicking, like the tests it serves.
#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::time::Duration;

use stonetread_core::RunStatus;
use support::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_write_cycle_runs_by_itself() {
    let h = Setup::new(1).auto().memory().await;
    let t = thread("t");
    let hold = Hold::new();
    h.body
        .script("a", vec![delta("on its own"), Act::Hold(hold.clone())]);
    h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    wait_until("the delta to be written", || async {
        payloads(&h.events(&t).await, "TEXT_DELTA")
            .iter()
            .any(|payload| payload["delta"] == "on its own")
    })
    .await;
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_lease_loop_sees_a_stop_requested_elsewhere() {
    let h = Setup::new(2).auto().memory().await;
    let t = thread("t");
    let hold = Hold::new();
    h.body.script("a", vec![Act::Hold(hold.clone())]);
    // B's sweep could start the run before A does, and then A would hold nothing to look at:
    // B is frozen until A runs it.
    h.b().control.suspend();
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    h.b().control.resume();
    assert_eq!(
        h.run(&r.run_ref()).await.lease_owner.as_deref(),
        Some("pod-a")
    );
    h.b().engine.cancel(&r.run_ref()).await.unwrap();
    h.wait_status(&r.run_ref(), RunStatus::Cancelled).await;
    // The lease loop learns it from its stop check, or from a renewal that came first.
    let seen = h.a().store.count("cancel_requests") + h.a().store.count("renew_leases");
    assert_ne!(seen, 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_lease_loop_keeps_a_held_run_its_own() {
    let h = Setup::new(2)
        .auto()
        .settings(|settings| settings.lease_duration = Duration::from_millis(150))
        .memory()
        .await;
    let t = thread("t");
    let hold = Hold::new();
    h.body.script("a", vec![Act::Hold(hold.clone())]);
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    // Either engine may start it (B's sweep can come first on a busy machine); whichever did
    // keeps it.
    let started = h.run(&r.run_ref()).await;
    let first = started.lease_until.unwrap();
    wait_until("three leases' worth of renewals", || async {
        h.run(&r.run_ref()).await.lease_until.unwrap() > first + Duration::from_millis(450)
    })
    .await;
    let record = h.run(&r.run_ref()).await;
    assert_eq!(
        (record.attempt, record.lease_owner.as_deref()),
        (1, started.lease_owner.as_deref())
    );
    assert_eq!(
        h.a().store.calls_of("take_over").len() + h.b().store.calls_of("take_over").len(),
        0
    );
    hold.release();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_sweep_loop_starts_what_could_not_start() {
    let h = Setup::new(2)
        .auto()
        .engine_settings(0, |settings| settings.max_concurrent_runs = 1)
        .memory()
        .await;
    let hold = Hold::new();
    h.body.script("y", vec![Act::Hold(hold.clone())]);
    // B's sweep could start a run before A does (then A would be free and start the second run
    // itself): B is frozen until A is full and the second run is queued.
    h.b().control.suspend();
    let busy = h.a().engine.run(ask(&thread("t0"), "y")).await.unwrap();
    hold.entered().await;
    assert_eq!(
        h.run(&busy.run_ref()).await.lease_owner.as_deref(),
        Some("pod-a")
    );
    let queued = h.a().engine.run(ask(&thread("t"), "a")).await.unwrap();
    assert_eq!(queued.status, RunStatus::Queued);
    h.b().control.resume();
    h.wait_status(&queued.run_ref(), RunStatus::Succeeded).await;
    hold.release();
}
