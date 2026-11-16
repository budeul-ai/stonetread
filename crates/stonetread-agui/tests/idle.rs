//! Group B, the end (brief 3.3 b23..b29): `until_idle` on logs written by hand. The "has not
//! ended yet" checks run on a manual tailer and assert after a number of ticks, not after a pause
//! (brief section 3, "No timing-dependent asserts"); the others use the background loop.
#![allow(clippy::unwrap_used)]

mod support;

use std::time::Duration;

use stonetread_agui::{EventTailer, Frame, Subscription, Subscriptions};
use stonetread_core::{RunRef, RunStatus, RunsOn, Subscribe};
use support::{
    Backend, Log, approval, call, calling, check, events, fast_subscriptions, text, to_end,
};

/// A subscription read to its end in its own task, so the test can write while it waits.
fn read_to_end(mut subscription: Subscription) -> tokio::task::JoinHandle<Vec<Frame>> {
    tokio::spawn(async move { to_end(&mut subscription).await })
}

/// Ticks the manual tailer a few times, letting the reader's task run between ticks.
async fn settle(tailer: &EventTailer) {
    for _ in 0..4 {
        tailer.tick().await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }
}

/// Ticks until the reader has ended, 200 rounds at most.
async fn ended(tailer: &EventTailer, reader: tokio::task::JoinHandle<Vec<Frame>>) -> Vec<Frame> {
    for _ in 0..200 {
        if reader.is_finished() {
            return reader.await.unwrap();
        }
        settle(tailer).await;
    }
    panic!("the subscription did not end");
}

fn runs_in(frames: &[Frame]) -> Vec<String> {
    frames
        .iter()
        .filter_map(|frame| match &frame.event {
            ag_ui::Event::RunStarted(started) => Some(started.run_id.as_str().to_owned()),
            _ => None,
        })
        .collect()
}

struct Pod {
    tailer: EventTailer,
    subscriptions: Subscriptions,
}

fn pod(log: &Log) -> Pod {
    let (tailer, subscriptions) = fast_subscriptions(&log.store);
    Pod {
        tailer,
        subscriptions,
    }
}

/// A pod whose tailer polls only on `tick`.
fn manual_pod(log: &Log) -> Pod {
    let (tailer, subscriptions) = support::subscriptions(&log.store);
    Pod {
        tailer,
        subscriptions,
    }
}

impl Pod {
    async fn until_idle(&self, log: &Log, at: Subscribe) -> Subscription {
        self.subscriptions
            .subscribe(&log.thread, at.until_idle())
            .await
            .unwrap()
    }
}

async fn b23_until_idle_waits_for_a_queued_run_that_can_start(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "both of you", "user:1").await;
    let mut x = log.start("rx", "x").await;
    log.emit(&mut x, &text("mx", &["x here"])).await;
    log.request("ry", "y", None).await;
    let pod = manual_pod(&log);
    let reader = read_to_end(pod.until_idle(&log, Subscribe::join()).await);
    settle(&pod.tailer).await;
    log.finish(x, RunStatus::Succeeded, vec![]).await;
    pod.tailer.wake(&log.thread);
    settle(&pod.tailer).await;
    assert!(
        !reader.is_finished(),
        "y's queued run could start: not idle"
    );
    let mut y = log.start_queued("ry", "y").await;
    log.emit(&mut y, &text("my", &["y here"])).await;
    log.finish(y, RunStatus::Succeeded, vec![]).await;
    pod.tailer.wake(&log.thread);
    let frames = ended(&pod.tailer, reader).await;
    assert_eq!(runs_in(&frames), ["rx", "ry"]);
    assert_eq!(
        frames.last().unwrap().event.event_type().as_str(),
        "RUN_FINISHED"
    );
    check(&[], &events(&frames), false);
    assert_eq!(pod.tailer.check_failures(), 0);
}

/// Run r1 of `assistant` finished with one observer whose row is held for an hour.
async fn finished_with_an_observer(log: &Log) -> RunRef {
    log.person("u1", "hi", "user:1").await;
    let mut run = log.start("r1", "assistant").await;
    log.emit(&mut run, &text("m1", &["Hello"])).await;
    let reference = run.run.clone();
    log.finish_with(run, RunStatus::Succeeded, vec![], |mut finish| {
        finish.observers = vec!["obs".into()];
        finish.observer_hold = Duration::from_secs(3600);
        finish
    })
    .await;
    reference
}

async fn b24_until_idle_waits_until_observers_were_tried(backend: Backend) {
    let log = backend.log().await;
    let run = finished_with_an_observer(&log).await;
    let pod = manual_pod(&log);
    let reader = read_to_end(pod.until_idle(&log, Subscribe::join()).await);
    settle(&pod.tailer).await;
    assert!(!reader.is_finished(), "an observer was not tried yet");
    log.store.observer_delivered(&run, "obs").await.unwrap();
    let frames = ended(&pod.tailer, reader).await;
    assert_eq!(frames.len(), 4, "the catch-up, then the end");
}

async fn b25_until_idle_does_not_wait_for_a_failing_observer(backend: Backend) {
    let log = backend.log().await;
    let run = finished_with_an_observer(&log).await;
    let pod = manual_pod(&log);
    let reader = read_to_end(pod.until_idle(&log, Subscribe::join()).await);
    settle(&pod.tailer).await;
    assert!(!reader.is_finished());
    log.store
        .observer_failed(&run, "obs", "it failed", Some(Duration::from_secs(60)))
        .await
        .unwrap();
    ended(&pod.tailer, reader).await;
}

async fn b26_until_idle_does_not_wait_for_a_run_held_by_an_answer(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "delete /tmp/x", "user:1").await;
    let mut x = log.start("r1", "x").await;
    let (message, new) = calling("m1", "", "c1", "delete_file", "{}", RunsOn::Server);
    log.step(
        &mut x,
        vec![message],
        vec![new],
        &call("c1", "delete_file", "m1", &["{}"]),
    )
    .await;
    log.finish(
        x,
        RunStatus::Interrupted,
        vec![approval("c1", "delete_file")],
    )
    .await;
    // x's next run waits in the queue for the answer (O3).
    log.request("r2", "x", Some(("u2", "and then?"))).await;
    let pod = pod(&log);
    let frames = to_end(&mut pod.until_idle(&log, Subscribe::join()).await).await;
    assert_eq!(runs_in(&frames).len(), 1, "the catch-up only");
}

async fn b27_until_idle_does_not_wait_for_an_open_question_that_does_not_wait(backend: Backend) {
    let log = backend.log().await;
    log.person("u1", "plan my week", "user:1").await;
    let mut run = log.start("r1", "planner").await;
    log.post_card(&mut run, "q2", "Which day?", &["Mon", "Tue"])
        .await;
    log.finish(run, RunStatus::Succeeded, vec![]).await;
    let pod = pod(&log);
    to_end(&mut pod.until_idle(&log, Subscribe::join()).await).await;
}

async fn b28_until_idle_includes_the_run_an_observer_started(backend: Backend) {
    let log = backend.log().await;
    let run = finished_with_an_observer(&log).await;
    let pod = manual_pod(&log);
    let reader = read_to_end(pod.until_idle(&log, Subscribe::join()).await);
    settle(&pod.tailer).await;
    // The observer asks for y's run, then returns.
    log.request("ry", "y", None).await;
    log.store.observer_delivered(&run, "obs").await.unwrap();
    settle(&pod.tailer).await;
    assert!(!reader.is_finished(), "y's run can start");
    let mut y = log.start_queued("ry", "y").await;
    log.emit(&mut y, &text("my", &["y here"])).await;
    log.finish(y, RunStatus::Succeeded, vec![]).await;
    pod.tailer.wake(&log.thread);
    let frames = ended(&pod.tailer, reader).await;
    assert_eq!(runs_in(&frames)[1..], ["ry"]);
}

async fn b29_until_idle_is_judged_when_first_polled(backend: Backend) {
    let log = backend.log().await;
    let pod = pod(&log);
    // examples/quickstart.md subscribes, then runs, then reads.
    let mut subscription = pod.until_idle(&log, Subscribe::beginning()).await;
    log.request("r1", "assistant", Some(("u1", "hello"))).await;
    let mut run = log.start_queued("r1", "assistant").await;
    log.emit(&mut run, &text("m1", &["Hi!"])).await;
    log.finish(run, RunStatus::Succeeded, vec![]).await;
    let frames = to_end(&mut subscription).await;
    assert!(runs_in(&frames).contains(&"r1".to_owned()));
    assert_eq!(frames.last().unwrap().seq, Some(log.head().await));
    check(&[], &events(&frames), false);
}

on_both_stores!(
    b23_until_idle_waits_for_a_queued_run_that_can_start,
    b24_until_idle_waits_until_observers_were_tried,
    b25_until_idle_does_not_wait_for_a_failing_observer,
    b26_until_idle_does_not_wait_for_a_run_held_by_an_answer,
    b27_until_idle_does_not_wait_for_an_open_question_that_does_not_wait,
    b28_until_idle_includes_the_run_an_observer_started,
    b29_until_idle_is_judged_when_first_polled,
);
