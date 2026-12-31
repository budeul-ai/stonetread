//! Group 4.10: observers (storage.md "observer"; runtime.md "끝난 run 알리기").

// In the scenarios, `h` is the harness, `t` a thread, and `a`, `b`, and `r` runs.
#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::time::Duration;

use stonetread_core::{ExecutionScope, Outcome, RunFinish, RunStatus, RunTotals, Usage};
use stonetread_engine::RunHandle;
use support::*;

const PAST_THE_HOLD: Duration = Duration::from_secs(31);

async fn finished(h: &Harness, pod: usize, t: &ExecutionScope, agent: &str) -> RunHandle {
    let handle = h.pods[pod].engine.run(ask(t, agent)).await.unwrap();
    h.wait_status(&handle.run_ref(), RunStatus::Succeeded).await;
    handle
}

/// A's sweeps until the observer has been called `calls` times in all. A delivery that has
/// recorded its try may still be leaving the set in flight for a moment, and a round skips a
/// row in delivery here; the next round takes it.
async fn sweeps_until(h: &Harness, what: &str, calls: usize) {
    wait_until(what, || async {
        h.a().tick_sweep().await;
        h.observer.count() >= calls
    })
    .await;
    assert_eq!(h.observer.count(), calls);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_finishing_engine_tells_every_observer_once() {
    let h = Setup::new(1)
        .observer("feed")
        .observer("audit")
        .memory()
        .await;
    let t = thread("t");
    let r = finished(&h, 0, &t, "a").await;
    h.a().engine.observers_delivered().await.unwrap();
    let calls = h.observer.calls();
    assert_eq!(calls.len(), 2, "once for each name");
    assert!(calls.iter().all(|call| call.run_id == r.run_id));
    assert_eq!(h.base.undelivered_observers().await.unwrap(), 0);
    assert_empty(&h.base.due_observers(10).await.unwrap());
    // The row is gone before the delivering task's call is counted.
    wait_until("both removals to be counted", || async {
        h.a().store.count("observer_delivered") == 2
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_merged_run_is_told_only_as_part_of_the_run_that_merged_it() {
    let h = Setup::new(1).observer("feed").memory().await;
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
    let r = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    hold.entered().await;
    let q = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    hold.release();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    h.a().engine.observers_delivered().await.unwrap();
    assert_eq!(h.run(&q.run_ref()).await.status, RunStatus::Merged);
    let calls = h.observer.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].run_id, r.run_id);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failing_observer_is_tried_again_later() {
    let h = Setup::new(1).observer("feed").memory().await;
    let t = thread("t");
    h.observer.fail_next(2);
    finished(&h, 0, &t, "a").await;
    wait_until("the first try", || async {
        h.a().store.count("observer_failed") == 1
    })
    .await;
    h.advance(Duration::from_secs(1));
    let due = h.base.due_observers(10).await.unwrap();
    assert_eq!(due[0].attempt, 1);
    sweeps_until(&h, "the second try", 2).await;
    h.advance(Duration::from_secs(2));
    assert_eq!(h.base.due_observers(10).await.unwrap()[0].attempt, 2);
    h.a().tick_sweep().await;
    assert_eq!(h.observer.count(), 3);
    assert_eq!(h.base.undelivered_observers().await.unwrap(), 0);
}

/// An observer that always fails is tried again after 1, 2, 4,.. s, at
/// most 300 s apart, until its run finished more than `observer_retry_for` ago; then it is given
/// up, with one ERROR line naming the observer, the run, the attempts and the last error.
#[tokio::test]
async fn an_observer_is_given_up_after_its_retry_time() {
    let (log, _guard) = capture();
    let h = Setup::new(1)
        .observer("feed")
        .settings(|settings| settings.worker.observer_retry_for = Duration::from_mins(10))
        .memory()
        .await;
    let t = thread("t");
    h.observer.fail_always();
    let r = finished(&h, 0, &t, "a").await;
    wait_until("the first try", || async {
        h.a().store.count("observer_failed") == 1
    })
    .await;
    // Tried at 0 s, then 1, 2, 4, .. s later, the waits capped at 300 s: the try at 811 s is
    // past the 10 minutes and gives the observer up.
    let waits = [1, 2, 4, 8, 16, 32, 64, 128, 256, 300];
    for (tries, wait) in waits.into_iter().enumerate() {
        h.advance(Duration::from_secs(wait - 1));
        h.a().tick_sweep().await;
        assert_eq!(h.observer.count(), tries + 1, "not due before its wait");
        h.advance(Duration::from_secs(1));
        sweeps_until(&h, "the next try", tries + 2).await;
    }
    h.advance(Duration::from_secs(1_000));
    h.a().tick_sweep().await;
    assert_eq!(h.observer.count(), 11);
    assert_empty(&h.base.due_observers(10).await.unwrap());
    h.a().engine.observers_delivered().await.unwrap();
    let text = logged(&log);
    let given_up: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("an observer is given up"))
        .collect();
    assert_eq!(given_up.len(), 1, "{text}");
    for part in [
        "ERROR",
        "observer=feed",
        r.run_id.as_str(),
        "attempts=11",
        "last_error",
    ] {
        assert!(given_up[0].contains(part), "{part:?} in {}", given_up[0]);
    }
}

crate::both!(another_engine_tells_what_a_dead_engine_did_not, threads);
async fn another_engine_tells_what_a_dead_engine_did_not(backend: Backend) {
    let Some(h) = Setup::new(2).observer("feed").on(backend).await else {
        return;
    };
    let t = thread("t");
    let held = h.observer.hold_next();
    finished(&h, 0, &t, "a").await;
    held.entered().await;
    h.a().kill();
    h.advance(PAST_THE_HOLD);
    h.b().tick_sweep().await;
    assert_eq!(
        h.observer.count(),
        2,
        "A's call that never returned, and B's"
    );
    assert_eq!(h.b().store.count("observer_delivered"), 1);
    assert_eq!(h.base.undelivered_observers().await.unwrap(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_observer_may_be_told_twice_when_its_holder_is_slow() {
    let h = Setup::new(2).observer("feed").memory().await;
    let t = thread("t");
    let slow = h.observer.hold_next();
    finished(&h, 0, &t, "a").await;
    slow.entered().await;
    h.advance(PAST_THE_HOLD);
    h.b().tick_sweep().await;
    assert_eq!(h.b().store.count("observer_delivered"), 1);
    slow.release();
    wait_until("A's delivery", || async {
        h.a().store.count("observer_delivered") == 1
    })
    .await;
    assert_eq!(h.observer.count(), 2);
    let a_delivered = h.a().store.calls_of("observer_delivered");
    assert!(a_delivered[0].ok, "the second removal does not fail");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_next_run_starts_without_waiting_for_observers() {
    let h = Setup::new(1).observer("feed").memory().await;
    let t = thread("t");
    let observing = h.observer.hold_next();
    let hold = Hold::new();
    h.body.script("a", vec![Act::Hold(hold.clone())]);
    let first = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    let next = h.a().engine.run(ask(&t, "b")).await.unwrap();
    hold.release();
    h.wait_status(&first.run_ref(), RunStatus::Succeeded).await;
    observing.entered().await;
    h.wait_status(&next.run_ref(), RunStatus::Succeeded).await;
    observing.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_returns_before_observers_are_called() {
    let h = Setup::new(1).observer("feed").memory().await;
    let t = thread("t");
    let observing = h.observer.hold_next();
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    let result = tokio::time::timeout(PATIENCE, r.wait())
        .await
        .expect("wait returned")
        .unwrap();
    assert_eq!(result.outcome, Outcome::Succeeded);
    observing.entered().await;
    assert_eq!(h.a().store.count("observer_delivered"), 0);
    observing.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observers_delivered_waits_until_no_row_is_left() {
    let h = Setup::new(1).observer("feed").memory().await;
    let t = thread("t");
    let observing = h.observer.hold_next();
    finished(&h, 0, &t, "a").await;
    observing.entered().await;
    let engine = h.a().engine.clone();
    let delivered = tokio::spawn(async move { engine.observers_delivered().await });
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(!delivered.is_finished());
    observing.release();
    tokio::time::timeout(PATIENCE, delivered)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finished_run_carries_what_an_observer_needs() {
    let h = Setup::new(1).observer("feed").memory().await;
    let t = thread("t");
    let mut finish = RunFinish::new(RunStatus::Succeeded);
    finish.summary = Some(("what was asked".into(), "what was answered".into()));
    finish.totals = RunTotals {
        steps: 2,
        usage: Usage::new(10, 4),
    };
    h.body
        .script("a", vec![text("the answer"), Act::End(finish)]);
    let r = h
        .a()
        .engine
        .run(ask(&t, "a").message(said("1", "a question")))
        .await
        .unwrap();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    h.a().engine.observers_delivered().await.unwrap();
    let told = &h.observer.calls()[0];
    let record = h.run(&r.run_ref()).await;
    assert_eq!((&told.run_id, &told.scope), (&r.run_id, &t));
    assert_eq!(told.agent, "a");
    assert_eq!(told.requested_by, Some(person("1")));
    assert_eq!(told.outcome, Outcome::Succeeded);
    let summary = told.run_summary.as_ref().unwrap();
    assert_eq!(
        (summary.request.as_str(), summary.response.as_str()),
        ("what was asked", "what was answered")
    );
    assert_eq!((told.usage.input_tokens, told.usage.output_tokens), (10, 4));
    assert_eq!(told.started_at, record.started_at.unwrap());
    assert_eq!(told.finished_at, record.finished_at.unwrap());
    assert_eq!(told.text(), "the answer");
    assert_eq!(told.messages().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_engine_without_that_observer_leaves_its_row() {
    let h = Setup::new(2).observer_on("feed", vec![0]).memory().await;
    let t = thread("t");
    let held = h.observer.hold_next();
    finished(&h, 0, &t, "a").await;
    held.entered().await;
    h.a().kill();
    h.advance(PAST_THE_HOLD);
    h.b().tick_sweep().await;
    assert_eq!(h.b().store.count("claim_observer"), 0);
    assert_eq!(h.base.due_observers(10).await.unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn older_unregistered_observers_do_not_starve_a_registered_retry() {
    let h = Setup::new(2)
        .observer_on("retired", vec![0])
        .observer_on("feed", vec![1])
        .memory()
        .await;
    // Fill the oldest page of due rows with an observer B cannot deliver.
    h.observer.fail_next(51);
    for n in 0..50 {
        finished(&h, 0, &thread(&format!("old-{n}")), "a").await;
    }
    wait_until("all old failures", || async {
        h.a().store.count("observer_failed") == 50
    })
    .await;
    h.advance(PAST_THE_HOLD);
    finished(&h, 1, &thread("new"), "a").await;
    wait_until("the registered failure", || async {
        h.b().store.count("observer_failed") == 1
    })
    .await;
    h.advance(PAST_THE_HOLD);
    h.b()
        .sweep_until("the retry of feed", || async {
            h.b().store.count("observer_delivered") == 1
        })
        .await;
    assert_eq!(h.base.undelivered_observers().await.unwrap(), 50);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delivery_that_cannot_read_its_run_is_a_failed_try() {
    let h = Setup::new(1).observer("feed").memory().await;
    let t = thread("t");
    // The finishing engine's first read of the run is its delivery's.
    h.a().store.fault_next("run", Fault::Before);
    finished(&h, 0, &t, "a").await;
    wait_until("the failed try", || async {
        h.a().store.count("observer_failed") == 1
    })
    .await;
    assert_eq!(h.observer.count(), 0);
    h.advance(Duration::from_secs(1));
    assert_eq!(h.base.due_observers(10).await.unwrap()[0].attempt, 1);
    sweeps_until(&h, "the second try", 1).await;
    assert_eq!(h.base.undelivered_observers().await.unwrap(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_observer_that_panics_is_a_failed_try() {
    let h = Setup::new(1).observer("feed").memory().await;
    let t = thread("t");
    h.observer.panic_next();
    finished(&h, 0, &t, "a").await;
    wait_until("the failed try", || async {
        h.a().store.count("observer_failed") == 1
    })
    .await;
    h.advance(Duration::from_secs(1));
    sweeps_until(&h, "the second try", 2).await;
    assert_eq!(h.base.undelivered_observers().await.unwrap(), 0);
}

#[tokio::test]
async fn an_explicitly_retired_observer_no_longer_holds_a_thread_open() {
    let h = Setup::new(2)
        .observer_on("old-feed", vec![0])
        .engine_settings(1, |settings| {
            settings.retired_observers.push("old-feed".into());
        })
        .memory()
        .await;
    let t = thread("t");
    let held = h.observer.hold_next();
    finished(&h, 0, &t, "a").await;
    held.entered().await;
    h.a().kill();
    assert!(h.base.thread_activity(&t).await.unwrap().observers_untried);
    h.advance(PAST_THE_HOLD);
    h.b().tick_sweep().await;
    assert_eq!(h.base.undelivered_observers().await.unwrap(), 0);
    assert!(!h.base.thread_activity(&t).await.unwrap().observers_untried);
}
