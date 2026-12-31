//! Regression tests for lifecycle, scheduling, writes, and recovery.

#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::time::{Duration, Instant};

use stonetread_core::{
    AllowedBy, ErrorCode, ExecutionScope, MessageId, ModelCallFinish, ModelCallPurpose,
    ModelCallStart, NewCompaction, OutputSpeed, RunEvent, RunStatus, ToolCallId, ToolCallStart,
    ToolCallStatus, Usage,
};
use stonetread_engine::{EngineSettings, RunHandle};
use support::*;

const PAST_THE_LEASE: Duration = Duration::from_secs(17);

fn slow(chars_per_sec: u32) -> Act {
    Act::Speed(OutputSpeed::chars_per_sec(chars_per_sec))
}

fn deltas(events: &[stonetread_core::StoredEvent]) -> Vec<String> {
    payloads(events, "TEXT_DELTA")
        .iter()
        .map(|payload| payload["delta"].as_str().unwrap().to_owned())
        .collect()
}

/// A run of `a` on engine `i` that waits at `hold`.
async fn held_on(
    h: &Harness,
    i: usize,
    t: &ExecutionScope,
    script: Vec<Act>,
    hold: &Hold,
) -> RunHandle {
    h.body.script("a", script);
    let r = h.pods[i].engine.run(ask(t, "a")).await.unwrap();
    hold.entered().await;
    r
}

/// A's writer loses the run (a store blip of four failed tries), while the body works on.
async fn lost_by_the_writer(h: &Harness) {
    h.a().store.fault_always("flush_events", Fault::Before);
    h.a().tick_flush().await;
    wait_until("the run to be let go", || async {
        h.a().control.held().is_empty()
    })
    .await;
    h.a().store.heal();
    // A call that answers starts the healthy span again (E6).
    h.a().tick_sweep().await;
}

// ---- E1 ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_attempts_body_writes_nothing_after_a_retake_here() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    let work = Hold::new();
    let r = held_on(
        &h,
        0,
        &t,
        vec![
            Act::Emit(vec![RunEvent::TextStarted {
                message: MessageId::generate(),
            }]),
            Act::Work(work.clone()),
            text("written by attempt 1 after it was lost"),
        ],
        &work,
    )
    .await;
    lost_by_the_writer(&h).await;
    let new_body = Hold::new();
    h.body.on_takeover("a", vec![Act::Hold(new_body.clone())]);
    h.advance(PAST_THE_LEASE);
    h.a().tick_sweep().await;
    assert_eq!(
        h.run(&r.run_ref()).await.attempt,
        1,
        "not retaken here while its body works"
    );
    h.b().tick_sweep().await;
    new_body.entered().await;
    assert_eq!(h.run(&r.run_ref()).await.attempt, 2);
    work.release();
    wait_until("the attempt-1 body to end", || async {
        h.body
            .log
            .ends()
            .iter()
            .any(|(run, attempt, _)| run == &r.run_id && *attempt == 1)
    })
    .await;
    assert_eq!(
        h.a().store.count("write_step"),
        0,
        "attempt 1 wrote nothing"
    );
    assert!(
        h.messages(&t)
            .await
            .iter()
            .all(|m| !m.message.content.contains("after it was lost"))
    );
    assert_eq!(h.run(&r.run_ref()).await.status, RunStatus::Running);
    new_body.release();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_attempts_end_leaves_the_next_attempt_alone() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let work = Hold::new();
    let r = held_on(
        &h,
        0,
        &t,
        vec![
            Act::Emit(vec![RunEvent::TextStarted {
                message: MessageId::generate(),
            }]),
            Act::Work(work.clone()),
            Act::CheckLease,
        ],
        &work,
    )
    .await;
    lost_by_the_writer(&h).await;
    work.release();
    h.wait_ended(&r.run_ref(), 1).await;
    let new_body = Hold::new();
    h.body
        .on_takeover("a", vec![Act::Work(new_body.clone()), text("by attempt 2")]);
    h.advance(PAST_THE_LEASE);
    // The body's end is logged before the engine lets it go: sweep until the takeover.
    h.a()
        .sweep_until("the second attempt", || async { new_body.was_entered() })
        .await;
    assert_eq!(h.a().control.held(), [r.run_ref()]);
    new_body.release();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    assert!(
        h.messages(&t)
            .await
            .iter()
            .any(|m| m.message.content == "by attempt 2")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_takeover_while_a_body_of_the_run_still_runs_here() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let work = Hold::new();
    let r = held_on(
        &h,
        0,
        &t,
        vec![
            Act::Emit(vec![RunEvent::TextStarted {
                message: MessageId::generate(),
            }]),
            Act::Work(work.clone()),
        ],
        &work,
    )
    .await;
    lost_by_the_writer(&h).await;
    h.advance(PAST_THE_LEASE * 2);
    h.a().tick_sweep().await;
    assert_eq!(h.a().store.count("take_over"), 0);
    assert_eq!(h.run(&r.run_ref()).await.attempt, 1);
    work.release();
}

// ---- E2, G7 ----

/// A run that writes a call, then lets 40 characters out at 40 a second and ends with `end`.
async fn finishing_behind_text(h: &Harness, t: &ExecutionScope, end: Act) -> RunHandle {
    let speaking = Hold::new();
    h.body.script(
        "a",
        vec![
            call("c1", "send", false),
            slow(40),
            delta(&"x".repeat(40)),
            Act::Work(speaking.clone()),
            end,
        ],
    );
    let r = h
        .a()
        .engine
        .run(ask(t, "a").requested_by(person("1")))
        .await
        .unwrap();
    speaking.entered().await;
    speaking.release();
    h.wait_ended(&r.run_ref(), 1).await;
    h.a().tick_flush().await;
    r
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_during_the_finish_cancels_an_interrupted_finish() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let c1 = ToolCallId::from("c1");
    let r = finishing_behind_text(
        &h,
        &t,
        ends_on(
            RunStatus::Interrupted,
            vec![approval(&c1, Some(&person("1")))],
        ),
    )
    .await;
    h.a().engine.cancel(&r.run_ref()).await.unwrap();
    h.a().tick_flush().await;
    h.wait_status(&r.run_ref(), RunStatus::Cancelled).await;
    assert_empty(&h.questions(&t).await);
    assert_eq!(h.call(&t, &c1).await.status, ToolCallStatus::Cancelled);
    assert!(
        h.messages(&t)
            .await
            .iter()
            .any(|m| m.message.tool_calls.iter().any(|call| call.id == c1)),
        "the step's message is kept"
    );
    h.body.script("a", vec![text("next")]);
    let next = h.a().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_status(&next.run_ref(), RunStatus::Succeeded).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_during_a_succeeded_finish_keeps_it() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let r = finishing_behind_text(&h, &t, end(RunStatus::Succeeded)).await;
    h.a().engine.cancel(&r.run_ref()).await.unwrap();
    h.a().tick_flush().await;
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
}

crate::both!(
    a_stop_from_another_engine_just_before_the_finish_closes_what_it_opened,
    threads
);
async fn a_stop_from_another_engine_just_before_the_finish_closes_what_it_opened(backend: Backend) {
    let Some(h) = Harness::on(backend, 2).await else {
        return;
    };
    let t = thread("t");
    let c1 = ToolCallId::from("c1");
    let finishing = h.a().store.hold_next("finish_run");
    h.body.script(
        "a",
        vec![
            call("c1", "send", false),
            ends_on(
                RunStatus::Interrupted,
                vec![approval(&c1, Some(&person("1")))],
            ),
        ],
    );
    let r = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    finishing.entered().await;
    h.b().engine.cancel(&r.run_ref()).await.unwrap();
    finishing.release();
    // The store sees the stop in the finish's own transaction and writes the run cancelled
    // (core F1, 7B.G10): no question is stored, and no interrupt names one.
    h.wait_status(&r.run_ref(), RunStatus::Cancelled).await;
    assert_empty(&h.questions(&t).await);
    assert_eq!(h.call(&t, &c1).await.status, ToolCallStatus::Cancelled);
    let finished = payloads(&h.events(&t).await, "RUN_FINISHED");
    assert_eq!(
        finished.last().unwrap()["outcome"],
        serde_json::json!({ "type": "cancelled" })
    );
    h.body.script("a", vec![text("next")]);
    let next = h.a().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_status(&next.run_ref(), RunStatus::Succeeded).await;
}

// ---- Client tool result delivery ----

crate::both!(
    a_stop_while_the_last_words_are_paced_ends_the_run_cancelled,
    threads
);
/// A's body ends `Interrupted` on an approval behind 40 characters paced at 20 a second; B
/// stops the run while the text goes out.
async fn a_stop_while_the_last_words_are_paced_ends_the_run_cancelled(backend: Backend) {
    let Some(h) = Harness::on(backend, 2).await else {
        return;
    };
    let t = thread("t");
    let c1 = ToolCallId::from("c1");
    let words = "x".repeat(40);
    h.body.script(
        "a",
        vec![
            call("c1", "send", false),
            slow(20),
            delta(&words),
            ends_on(
                RunStatus::Interrupted,
                vec![approval(&c1, Some(&person("1")))],
            ),
        ],
    );
    let r = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    // The body has handed its finish over; it waits behind the paced text.
    h.wait_ended(&r.run_ref(), 1).await;
    h.a().tick_flush().await;
    let out = deltas(&h.events(&t).await).concat();
    assert!(
        !out.is_empty() && out.len() < words.len(),
        "still paced: {out:?}"
    );
    h.b().engine.cancel(&r.run_ref()).await.unwrap();
    // A's next cycle sees the stop, which hurries the rest out at once: no other cycle is
    // needed for the text and the finish (written with the hurried text, a moment after the
    // cycle returns).
    h.a().tick_flush().await;
    h.wait_status(&r.run_ref(), RunStatus::Cancelled).await;
    assert_eq!(deltas(&h.events(&t).await).concat(), words);
    assert_empty(&h.questions(&t).await);
    assert_eq!(h.call(&t, &c1).await.status, ToolCallStatus::Cancelled);
    let finished = payloads(&h.events(&t).await, "RUN_FINISHED");
    assert_eq!(
        finished.last().unwrap()["outcome"],
        serde_json::json!({ "type": "cancelled" }),
        "no interrupt names a closed question"
    );
}

// ---- E9 ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_reply_on_start_run_adopts_the_run() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    h.body.script("a", vec![Act::Hold(hold.clone())]);
    h.a().store.fault_next("start_run", Fault::AfterCommit);
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    let began = h.body.log.began();
    assert_eq!(began.len(), 1);
    assert_eq!(began[0].attempt, 1, "no attempt burned");
    assert_eq!(h.a().control.held(), [r.run_ref()]);
    hold.release();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_reply_on_start_run_with_a_stale_lease_is_not_adopted() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    let hold = Hold::new();
    h.body.script("a", vec![Act::Hold(hold.clone())]);
    h.a().store.fault_next("start_run", Fault::AfterCommit);
    // The read after the lost reply waits while the lease passes.
    let reading = h.a().store.hold_next("run");
    let request = {
        let engine = h.a().engine.clone();
        let t = t.clone();
        tokio::spawn(async move { engine.run(ask(&t, "a")).await.unwrap() })
    };
    reading.entered().await;
    h.advance(PAST_THE_LEASE);
    reading.release();
    let r = request.await.unwrap();
    assert_empty(&h.body.log.began());
    assert_empty(&h.a().control.held());
    h.body.on_takeover("a", vec![Act::Hold(hold.clone())]);
    h.b().tick_sweep().await;
    hold.entered().await;
    let record = h.run(&r.run_ref()).await;
    assert_eq!(
        (record.attempt, record.lease_owner.as_deref()),
        (2, Some("pod-b"))
    );
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lost_reply_on_take_over_renew_and_release() {
    // take_over: adopted.
    let h = Harness::memory(2).await;
    let t = thread("t");
    let hold = Hold::new();
    let r = held_on(&h, 0, &t, vec![Act::Hold(hold.clone())], &hold).await;
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    let taker = Hold::new();
    h.body.on_takeover("a", vec![Act::Hold(taker.clone())]);
    h.b().store.fault_next("take_over", Fault::AfterCommit);
    h.b().tick_sweep().await;
    taker.entered().await;
    assert_eq!(h.b().control.held(), [r.run_ref()]);
    // renew_leases: the next renewal holds the run.
    h.b().store.fault_next("renew_leases", Fault::AfterCommit);
    h.b().tick_lease().await;
    h.advance(Duration::from_secs(6));
    h.b().tick_lease().await;
    assert_eq!(h.b().control.held(), [r.run_ref()]);
    taker.release();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;

    // release_run: the run is taken over after the grace.
    let h = Harness::memory(2).await;
    let hold = Hold::new();
    let r = held_on(&h, 0, &t, vec![Act::Hold(hold.clone())], &hold).await;
    h.a().store.fault_next("release_run", Fault::AfterCommit);
    let engine = h.a().engine.clone();
    let shutting = tokio::spawn(async move { engine.shutdown().await });
    shutting.await.unwrap();
    let taker = Hold::new();
    h.body.on_takeover("a", vec![Act::Hold(taker.clone())]);
    // B needs a lease's length of answers before it takes anything over (its own health).
    h.advance(Duration::from_secs(16));
    h.b().tick_sweep().await;
    taker.entered().await;
    assert_eq!(h.run(&r.run_ref()).await.attempt, 2);
    taker.release();
}

// ---- E10 ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_hurries_the_text_at_once() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let work = Hold::new();
    let r = held_on(
        &h,
        0,
        &t,
        vec![slow(10), delta(&"y".repeat(100)), Act::Work(work.clone())],
        &work,
    )
    .await;
    h.a().tick_flush().await;
    h.a().engine.cancel(&r.run_ref()).await.unwrap();
    h.a().tick_flush().await;
    assert_eq!(deltas(&h.events(&t).await).concat(), "y".repeat(100));
    work.release();
}

// ---- E3, E4 ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_in_flight_at_shutdown_is_released_not_run() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let starting = h.a().store.hold_next("start_run");
    let body_hold = Hold::new();
    h.body.script("a", vec![Act::Hold(body_hold.clone())]);
    let request = {
        let engine = h.a().engine.clone();
        let t = t.clone();
        tokio::spawn(async move { engine.run(ask(&t, "a")).await.unwrap() })
    };
    starting.entered().await;
    tokio::time::timeout(Duration::from_secs(5), h.a().engine.shutdown())
        .await
        .expect("shutdown returns");
    starting.release();
    let r = request.await.unwrap();
    assert_empty(&h.body.log.began());
    let record = h.run(&r.run_ref()).await;
    let now = h.base.now().await.unwrap();
    assert!(record.lease_until.unwrap() <= now, "released");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_does_not_cut_a_takeover_in_half() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    let hold = Hold::new();
    let r = held_on(&h, 1, &t, vec![Act::Hold(hold.clone())], &hold).await;
    h.b().kill();
    h.advance(PAST_THE_LEASE);
    let taking = h.a().store.hold_next("take_over");
    h.body.on_takeover("a", vec![Act::Hold(Hold::new())]);
    let sweep = {
        let control = h.a().control.clone();
        tokio::spawn(async move { control.tick_sweep().await })
    };
    taking.entered().await;
    let shutting = {
        let engine = h.a().engine.clone();
        tokio::spawn(async move { engine.shutdown().await })
    };
    taking.release();
    sweep.await.unwrap();
    shutting.await.unwrap();
    let record = h.run(&r.run_ref()).await;
    let now = h.base.now().await.unwrap();
    assert_eq!(record.status, RunStatus::Running);
    assert!(
        record.lease_until.unwrap() <= now,
        "never leased here with no body"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_returns_by_its_deadline_when_the_store_hangs() {
    let h = Setup::new(1)
        .settings(|settings| settings.worker.shutdown_timeout = Duration::from_millis(200))
        .memory()
        .await;
    let t = thread("t");
    let hold = Hold::new();
    held_on(
        &h,
        0,
        &t,
        vec![delta("unwritten"), Act::Hold(hold.clone())],
        &hold,
    )
    .await;
    let hung = h.a().store.hold_next("flush_events");
    let started = Instant::now();
    tokio::time::timeout(Duration::from_secs(4), h.a().engine.shutdown())
        .await
        .expect("shutdown returns");
    assert!(
        started.elapsed() < Duration::from_millis(3_500),
        "{:?}",
        started.elapsed()
    );
    hung.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_hurries_a_finish_waiting_behind_paced_text() {
    let h = Setup::new(1)
        .settings(|settings| settings.worker.shutdown_timeout = Duration::from_millis(200))
        .memory()
        .await;
    let t = thread("t");
    h.body.script(
        "a",
        vec![slow(1), delta(&"z".repeat(100)), end(RunStatus::Succeeded)],
    );
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_ended(&r.run_ref(), 1).await;
    let started = Instant::now();
    h.a().engine.shutdown().await;
    assert!(started.elapsed() < Duration::from_millis(2_600));
    assert_eq!(h.run(&r.run_ref()).await.status, RunStatus::Succeeded);
}

// ---- E5 ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_threads_text_is_not_held_by_a_failing_write() {
    let h = Harness::memory(1).await;
    let (t1, t2) = (thread("t1"), thread("t2"));
    let go = Hold::new();
    h.body.script("a", vec![Act::Hold(go.clone()), text("one")]);
    let streaming = Hold::new();
    h.body
        .script("b", vec![delta("t2's text"), Act::Hold(streaming.clone())]);
    h.a().engine.run(ask(&t1, "a")).await.unwrap();
    go.entered().await;
    h.a().engine.run(ask(&t2, "b")).await.unwrap();
    streaming.entered().await;
    h.a().store.fault_always("write_step", Fault::Before);
    go.release();
    wait_until("t1's first write_step", || async {
        !h.a().store.calls_of("write_step").is_empty()
    })
    .await;
    let started = Instant::now();
    h.a().tick_flush().await;
    assert!(
        started.elapsed() < Duration::from_millis(300),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(deltas(&h.events(&t2).await), ["t2's text"]);
    h.a().store.heal();
    streaming.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_cycle_retries_each_run_on_its_own() {
    let h = Harness::memory(1).await;
    let mut holds = Vec::new();
    let mut runs = Vec::new();
    for n in 0..3 {
        let hold = Hold::new();
        let agent = format!("x{n}");
        h.body
            .script(&agent, vec![delta("text"), Act::Hold(hold.clone())]);
        runs.push(
            h.a()
                .engine
                .run(ask(&thread(&format!("t{n}")), &agent))
                .await
                .unwrap(),
        );
        hold.entered().await;
        holds.push(hold);
    }
    h.a().store.fault_next("flush_events", Fault::Before);
    let started = Instant::now();
    h.a().tick_flush().await;
    assert!(
        started.elapsed() < Duration::from_millis(600),
        "side by side: {:?}",
        started.elapsed()
    );
    assert_eq!(h.a().control.held().len(), 3, "each run survives");
    assert_eq!(h.a().store.count("flush_events"), 4);
    for hold in &holds {
        hold.release();
    }
    for r in &runs {
        h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_structural_write_holds_back_only_its_run() {
    let h = Harness::memory(1).await;
    let (t1, t2) = (thread("t1"), thread("t2"));
    let finishing = h.a().store.hold_next("finish_run");
    h.body.script("a", vec![text("one")]);
    let r1 = h.a().engine.run(ask(&t1, "a")).await.unwrap();
    finishing.entered().await;
    let streaming = Hold::new();
    h.body.script(
        "b",
        vec![delta("still going"), Act::Hold(streaming.clone())],
    );
    h.a().engine.run(ask(&t2, "b")).await.unwrap();
    streaming.entered().await;
    h.a().tick_flush().await;
    assert_eq!(deltas(&h.events(&t2).await), ["still going"]);
    assert_eq!(h.run(&r1.run_ref()).await.status, RunStatus::Running);
    finishing.release();
    h.wait_status(&r1.run_ref(), RunStatus::Succeeded).await;
    streaming.release();
}

// ---- E6, E12 ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failing_writer_counts_against_health() {
    let h = Harness::memory(2).await;
    let (ta, tb) = (thread("ta"), thread("tb"));
    let b_hold = Hold::new();
    h.body.script("b", vec![Act::Hold(b_hold.clone())]);
    let rb = h.b().engine.run(ask(&tb, "b")).await.unwrap();
    b_hold.entered().await;
    h.b().kill();
    h.a().store.fault_always("write_step", Fault::Before);
    h.body.script("a", vec![text("never")]);
    let ra = h.a().engine.run(ask(&ta, "a")).await.unwrap();
    h.wait_ended(&ra.run_ref(), 1).await;
    h.a().store.heal();
    h.advance(PAST_THE_LEASE);
    h.body.on_takeover("b", vec![Act::Hold(Hold::new())]);
    h.a().tick_sweep().await;
    assert_eq!(
        h.run(&rb.run_ref()).await.attempt,
        1,
        "not right after its writes failed"
    );
    h.advance(Duration::from_secs(16));
    h.a().tick_sweep().await;
    assert_eq!(
        h.run(&rb.run_ref()).await.attempt,
        2,
        "after a lease of answers"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refusal_is_not_a_failed_database_call() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    let hold = Hold::new();
    let r = held_on(&h, 1, &t, vec![Act::Hold(hold.clone())], &hold).await;
    h.b().kill();
    h.advance(PAST_THE_LEASE);
    h.a()
        .store
        .fault_next("startable_runs", Fault::Refuse(ErrorCode::ThreadNotFound));
    h.body.on_takeover("a", vec![Act::Hold(hold.clone())]);
    h.a().tick_sweep().await;
    assert_eq!(
        h.run(&r.run_ref()).await.attempt,
        2,
        "the takeover was not paused"
    );
    hold.release();
}

// ---- E7, D ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn too_many_attempts_marks_every_running_call_of_the_thread_unknown() {
    let h = Setup::new(2)
        .settings(|settings| settings.worker.max_attempts = 1)
        .memory()
        .await;
    let t = thread("t");
    let c1 = ToolCallId::from("c1");
    h.body.script(
        "a",
        vec![
            call("c1", "send", false),
            ends_on(
                RunStatus::Interrupted,
                vec![approval(&c1, Some(&person("1")))],
            ),
        ],
    );
    let asking = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(person("1")))
        .await
        .unwrap();
    h.wait_status(&asking.run_ref(), RunStatus::Interrupted)
        .await;
    h.wait_ended(&asking.run_ref(), 1).await;
    let running = Hold::new();
    let c1_start = c1.clone();
    h.body.script(
        "a",
        vec![
            act(move |ctx| {
                let c1 = c1_start.clone();
                async move {
                    let started = ctx
                        .port
                        .start_tool_calls(vec![ToolCallStart {
                            tool_call_id: c1,
                            allowed_by: AllowedBy::Approval,
                            grant_id: None,
                            account: None,
                            account_owner: None,
                            target: None,
                            retry: false,
                        }])
                        .await?;
                    Ok(format!("{started:?}"))
                }
            }),
            Act::Work(running.clone()),
        ],
    );
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![approve(&c1)], &person("1"))
        .await
        .unwrap();
    running.entered().await;
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    h.wait_status(&carrier.run_ref(), RunStatus::Failed).await;
    running.release();
    assert_eq!(h.call(&t, &c1).await.status, ToolCallStatus::Unknown);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn too_many_attempts_with_its_finish_lost_or_refused() {
    for refused in [false, true] {
        let h = Setup::new(2)
            .settings(|settings| settings.worker.max_attempts = 1)
            .memory()
            .await;
        let t = thread("t");
        let hold = Hold::new();
        let r = held_on(&h, 0, &t, vec![Act::Hold(hold.clone())], &hold).await;
        h.a().kill();
        h.advance(PAST_THE_LEASE);
        if refused {
            h.b()
                .store
                .fault_always("finish_run", Fault::Refuse(ErrorCode::InvalidArgument));
        } else {
            h.b().store.fault_next("finish_run", Fault::AfterCommit);
        }
        h.b().tick_sweep().await;
        if refused {
            wait_until("the refused finishes", || async {
                h.b().store.count("finish_run") >= 2
            })
            .await;
            assert_eq!(
                h.run(&r.run_ref()).await.status,
                RunStatus::Running,
                "the lease lapses"
            );
        } else {
            h.wait_status(&r.run_ref(), RunStatus::Failed).await;
            let record = h.run(&r.run_ref()).await;
            assert_eq!(record.error.unwrap().code(), ErrorCode::TooManyAttempts);
        }
        hold.release();
    }
}

// ---- E8 ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hung_observer_is_a_failed_attempt_and_is_given_up_in_time() {
    let h = Setup::new(1)
        .observer("feed")
        .settings(|settings| {
            settings.worker.shutdown_timeout = Duration::from_millis(100);
            settings.worker.observer_retry_for = Duration::from_mins(2);
        })
        .memory()
        .await;
    let t = thread("t");
    let holds: Vec<Hold> = (0..4).map(|_| h.observer.hold_next()).collect();
    h.body.script("a", vec![text("done")]);
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    holds[0].entered().await;
    for (n, hold) in holds.iter().enumerate().skip(1) {
        // The delivery in flight is past its hold: it fails, with the backoff. Nothing is due
        // yet, so this round starts no delivery and the tick returns.
        h.advance(Duration::from_secs(31));
        h.a().tick_sweep().await;
        assert_eq!(h.observer.count(), n, "one delivery at a time");
        let wait = 1u64 << (n - 1);
        h.advance(Duration::from_secs(wait + 1));
        // This round starts the next delivery, which hangs: the tick would wait for it, so it
        // is dropped once the observer is called (the delivery goes on without it).
        tokio::select! {
            () = h.a().tick_sweep() => {}
            () = hold.entered() => {}
        }
        hold.entered().await;
    }
    // The fourth hangs past the 2 minutes since the run finished: given up (D8).
    h.advance(Duration::from_secs(31));
    h.a().tick_sweep().await;
    h.advance(Duration::from_secs(400));
    h.a().tick_sweep().await;
    assert_eq!(h.observer.count(), 4);
    assert_empty(&h.base.due_observers(10).await.unwrap());
    h.a().engine.shutdown().await;
    for hold in &holds {
        hold.release();
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        h.a().store.count("observer_delivered"),
        0,
        "no delivery after shutdown"
    );
}

// ---- E11 ----

#[tokio::test]
async fn settings_refuse_durations_above_their_caps() {
    let refused = |change: fn(&mut EngineSettings)| {
        let mut settings = EngineSettings::default();
        change(&mut settings);
        settings.validate().unwrap_err().code()
    };
    assert_eq!(
        refused(|s| s.worker.shutdown_timeout = Duration::from_hours(25)),
        ErrorCode::InvalidArgument
    );
    assert_eq!(
        refused(|s| s.limits.question_timeout = Some(Duration::from_hours(367 * 24))),
        ErrorCode::InvalidArgument
    );
    assert_eq!(
        refused(|s| s.worker.shutdown_timeout = Duration::MAX),
        ErrorCode::InvalidArgument
    );
    assert_eq!(
        refused(|s| s.worker.flush_interval = Duration::MAX),
        ErrorCode::InvalidArgument
    );
}

// ---- E14 ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_whose_caller_is_gone_is_still_made() {
    let h = Setup::new(1)
        .settings(|settings| settings.worker.shutdown_timeout = Duration::from_millis(100))
        .memory()
        .await;
    let t = thread("t");
    let c1 = ToolCallId::from("c1");
    let c1_start = c1.clone();
    h.body.script(
        "a",
        vec![
            call("c1", "send", false),
            slow(1),
            delta(&"w".repeat(100)),
            act(move |ctx| {
                let c1 = c1_start.clone();
                async move {
                    ctx.port
                        .start_tool_calls(vec![ToolCallStart {
                            tool_call_id: c1,
                            allowed_by: AllowedBy::Gate,
                            grant_id: None,
                            account: None,
                            account_owner: None,
                            target: None,
                            retry: false,
                        }])
                        .await?;
                    Ok("started".into())
                }
            }),
        ],
    );
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    wait_until("the body to wait behind the text", || async {
        h.body
            .log
            .entries()
            .iter()
            .any(|entry| entry.act == "delta")
    })
    .await;
    h.a().engine.shutdown().await;
    assert_eq!(h.call(&t, &c1).await.status, ToolCallStatus::Running);
    let _ = r;
}

// ---- D ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kill_between_the_repairs_two_writes_and_a_second_takeover() {
    let h = Harness::memory(3).await;
    let t = thread("t");
    let hold = Hold::new();
    let r = held_on(
        &h,
        0,
        &t,
        vec![
            Act::BeginStep { merge: false },
            delta("half"),
            Act::Hold(hold.clone()),
        ],
        &hold,
    )
    .await;
    h.a().tick_flush().await;
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    let repairing = h.b().store.hold_next("write_step");
    h.body.on_takeover("a", vec![Act::Hold(hold.clone())]);
    let sweep = {
        let control = h.b().control.clone();
        tokio::spawn(async move { control.tick_sweep().await })
    };
    repairing.entered().await;
    assert_eq!(h.b().store.count("finish_model_call"), 1);
    h.b().kill();
    sweep.abort();
    h.advance(PAST_THE_LEASE);
    h.pods[2].tick_sweep().await;
    hold.entered().await;
    let calls = h.base.model_calls(&r.run_ref()).await.unwrap();
    assert!(calls.iter().all(|call| call.finished_at.is_some()));
    assert_eq!(
        h.pods[2].store.count("finish_model_call"),
        0,
        "already finished"
    );
    let closings = payloads(&h.events(&t).await, "TEXT_FINISHED");
    assert_eq!(closings.len(), 1, "the closing events once");
    repairing.release();
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_requested_elsewhere_is_seen_by_the_write_cycle() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    let hold = Hold::new();
    let r = held_on(&h, 0, &t, vec![Act::Hold(hold.clone())], &hold).await;
    h.b().engine.cancel(&r.run_ref()).await.unwrap();
    h.a().tick_flush().await;
    h.wait_status(&r.run_ref(), RunStatus::Cancelled).await;
    assert_eq!(h.a().store.count("renew_leases"), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_while_the_run_is_being_started_or_taken_over() {
    // Started: the start's reply is lost; the stop lands before the row is read back.
    let h = Harness::memory(2).await;
    let t = thread("t");
    let hold = Hold::new();
    h.body.script("a", vec![Act::Hold(hold.clone())]);
    h.a().store.fault_next("start_run", Fault::AfterCommit);
    let reading = h.a().store.hold_next("run");
    let request = {
        let engine = h.a().engine.clone();
        let t = t.clone();
        tokio::spawn(async move { engine.run(ask(&t, "a")).await.unwrap() })
    };
    reading.entered().await;
    let r = h.runs(&t).await.remove(0);
    h.b().engine.cancel(&r.run_ref()).await.unwrap();
    reading.release();
    request.await.unwrap();
    h.wait_status(&r.run_ref(), RunStatus::Cancelled).await;

    // Taken over: the stop lands while the takeover is in flight.
    let h = Harness::memory(3).await;
    let owned = Hold::new();
    let r = held_on(&h, 0, &t, vec![Act::Hold(owned.clone())], &owned).await;
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    let taking = h.b().store.hold_next("take_over");
    h.body.on_takeover("a", vec![Act::Hold(Hold::new())]);
    let sweep = {
        let control = h.b().control.clone();
        tokio::spawn(async move { control.tick_sweep().await })
    };
    taking.entered().await;
    h.pods[2].engine.cancel(&r.run_ref()).await.unwrap();
    taking.release();
    sweep.await.unwrap();
    h.wait_status(&r.run_ref(), RunStatus::Cancelled).await;
}

#[tokio::test]
async fn emit_on_a_full_backlog_drops_counts_and_logs_once() {
    let (log, _capture) = capture();
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    let flooding = act(|ctx| async move {
        for piece in 0..10_050 {
            ctx.port.emit(RunEvent::TextDelta {
                message: "m".into(),
                delta: piece.to_string(),
            });
        }
        ctx.port.room().await?;
        Ok("room".into())
    });
    let r = held_on(
        &h,
        0,
        &t,
        vec![
            delta("first"),
            Act::Hold(hold.clone()),
            flooding,
            end(RunStatus::Succeeded),
        ],
        &hold,
    )
    .await;
    let store_hold = h.a().store.hold_next("flush_events");
    let cycle = {
        let control = h.a().control.clone();
        tokio::spawn(async move { control.tick_flush().await })
    };
    store_hold.entered().await;
    hold.release();
    let limit_warning = "the run's unwritten events are at their limit";
    wait_until("the writer to reach its backlog limit", || async {
        logged(&log).contains(limit_warning)
    })
    .await;
    assert_eq!(logged(&log).matches(limit_warning).count(), 1);
    assert!(
        h.body.log.entries().iter().all(|entry| entry.act != "do"),
        "room() waits"
    );
    store_hold.release();
    cycle.await.unwrap();
    for _ in 0..3 {
        h.a().tick_flush().await;
    }
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    let pieces = deltas(&h.events(&t).await);
    // The backlog counts as before: the 50 extra pieces were dropped, the rest are joined (F6).
    assert_eq!(
        pieces.concat(),
        format!(
            "first{}",
            (0..10_000).map(|n| n.to_string()).collect::<String>()
        ),
        "the extra events were dropped"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn max_concurrent_runs_holds_across_takeovers() {
    let h = Setup::new(2)
        .engine_settings(1, |settings| settings.worker.max_concurrent_runs = 1)
        .memory()
        .await;
    let (t1, t2) = (thread("t1"), thread("t2"));
    let hold = Hold::new();
    let r1 = held_on(&h, 0, &t1, vec![Act::Hold(hold.clone())], &hold).await;
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    let taker = Hold::new();
    h.body.on_takeover("a", vec![Act::Hold(taker.clone())]);
    h.b().tick_sweep().await;
    taker.entered().await;
    h.body.script("b", vec![text("second")]);
    let r2 = h.b().engine.run(ask(&t2, "b")).await.unwrap();
    assert_eq!(
        h.run(&r2.run_ref()).await.status,
        RunStatus::Queued,
        "the takeover's place counts"
    );
    taker.release();
    h.wait_status(&r1.run_ref(), RunStatus::Succeeded).await;
    // r1's place is freed after its finish is in the store: sweep until r2 starts.
    h.b()
        .sweep_until("r2 to start", || async {
            h.run(&r2.run_ref()).await.status != RunStatus::Queued
        })
        .await;
    h.wait_status(&r2.run_ref(), RunStatus::Succeeded).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_backs_after_a_lost_reply_for_every_fenced_method() {
    let methods = [
        "prepare_run",
        "begin_step",
        "write_step",
        "start_tool_calls",
        "update_tool_calls",
        "post_question",
        "start_model_call",
        "finish_model_call",
        "save_compaction",
        "flush_events",
        "finish_run",
    ];
    for method in methods {
        let h = Harness::memory(1).await;
        let t = thread(&format!("t-{}", method.replace('_', "-")));
        let script = vec![
            Act::BeginStep { merge: false },
            delta("hello"),
            Act::Drained,
            call("c1", "send", true),
            Act::Result("sent".into()),
            Act::Post(posted(&ToolCallId::from("c1"), None)),
            act(|ctx| async move {
                let id = ctx
                    .port
                    .start_model_call(ModelCallStart {
                        purpose: ModelCallPurpose::Compaction,
                        step: 1,
                        provider: "p".into(),
                        model: "m".into(),
                    })
                    .await?;
                ctx.port
                    .finish_model_call(ModelCallFinish {
                        id,
                        usage: Usage::default(),
                        usage_estimated: true,
                        detail: None,
                    })
                    .await?;
                let again = ctx
                    .port
                    .start_model_call(ModelCallStart {
                        purpose: ModelCallPurpose::Compaction,
                        step: 2,
                        provider: "p".into(),
                        model: "m".into(),
                    })
                    .await?;
                ctx.port
                    .save_compaction(NewCompaction {
                        agent: ctx.record.agent.clone(),
                        through_seq: 1,
                        summary: "s".into(),
                        detail: serde_json::json!({}),
                        model_call: Some(ModelCallFinish {
                            id: again,
                            usage: Usage::default(),
                            usage_estimated: false,
                            detail: None,
                        }),
                    })
                    .await?;
                Ok("compacted".into())
            }),
            end(RunStatus::Succeeded),
        ];
        h.body.script("a", script);
        h.a().store.fault_next(method, Fault::AfterCommit);
        let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
        for _ in 0..3 {
            h.a().tick_flush().await;
        }
        h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
        assert_eq!(h.run(&r.run_ref()).await.attempt, 1, "{method}");
        let calls = h.base.model_calls(&r.run_ref()).await.unwrap();
        let compactions: Vec<_> = calls
            .iter()
            .filter(|call| call.purpose == ModelCallPurpose::Compaction)
            .collect();
        assert_eq!(compactions.len(), 2, "{method}");
        assert!(
            compactions.iter().all(|call| call.finished_at.is_some()),
            "{method}"
        );
        assert_eq!(h.questions(&t).await.len(), 1, "{method}");
        assert_eq!(
            h.call(&t, &ToolCallId::from("c1")).await.status,
            ToolCallStatus::Succeeded,
            "{method}"
        );
    }
}

// ---- Tool cancellation during shutdown ----

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tool_that_stops_within_the_shutdown_wait_is_recorded_cancelled() {
    use serde_json::json;
    use stonetread_model_provider::scripted::ScriptedProvider;

    // `late`: the tool says it stopped this long after its cancel; `None`: it never does.
    let tool = |late: Option<Duration>, release: &Hold| {
        let release = release.clone();
        stonetread_core::Tool::builder("work")
            .description("Works.")
            .input_schema(json!({"type": "object"}))
            .function(move |cx, _| {
                let release = release.clone();
                async move {
                    if let Some(late) = late {
                        cx.cancelled().await;
                        tokio::time::sleep(late).await;
                        return Err(stonetread_core::ToolError::stopped("stopped"));
                    }
                    release.wait().await;
                    Ok("done".to_owned())
                }
            })
    };
    for late in [Some(Duration::from_millis(100)), None] {
        let release = Hold::new();
        let model = ScriptedProvider::new()
            .then_call("work", json!({}))
            .then_text("끝");
        let h = Setup::new(2)
            .settings(|settings| settings.worker.shutdown_timeout = Duration::from_millis(100))
            .agents(
                Parts::new(&model).agent(agent("a").tool(tool(late, &release)).build().unwrap()),
            )
            .memory()
            .await;
        let t = thread("t");
        let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
        wait_until("the tool to run", || async {
            h.calls(&t)
                .await
                .iter()
                .any(|call| call.status == ToolCallStatus::Running)
        })
        .await;
        let started = Instant::now();
        h.a().engine.shutdown().await;
        let call = h.calls(&t).await.remove(0);
        h.advance(PAST_THE_LEASE);
        h.b().tick_sweep().await;
        h.wait_status(&run.run_ref(), RunStatus::Succeeded).await;
        let after = h.calls(&t).await.remove(0);
        if late.is_some() {
            assert_eq!(
                call.status,
                ToolCallStatus::Cancelled,
                "written before shutdown returned"
            );
            assert_eq!(
                after.status,
                ToolCallStatus::Cancelled,
                "nothing to ask about"
            );
            assert_empty(&h.questions(&t).await);
        } else {
            assert!(
                started.elapsed() >= Duration::from_millis(100 + 500),
                "aborted after the wait"
            );
            assert_eq!(call.status, ToolCallStatus::Running);
            assert_eq!(after.status, ToolCallStatus::Unknown, "the taker's");
        }
        release.release();
        assert_eq!(model.remaining(), 0);
    }
}

// ---- Requester display names ----

crate::both!(a_runs_requester_keeps_its_name, threads);
async fn a_runs_requester_keeps_its_name(backend: Backend) {
    use serde_json::json;
    use stonetread_core::{Answer, Author, Message};
    use stonetread_model_provider::scripted::ScriptedProvider;

    let (mail, _) = support::tools::send_mail();
    let model = ScriptedProvider::new()
        .then_call("send_mail", json!({"to": "t", "subject": "s", "body": "b"}))
        .then_text("보냈습니다")
        .then_text("안녕하세요");
    let Some(h) = Setup::new(1)
        .agents(Parts::new(&model).agent(agent("a").tool(mail).build().unwrap()))
        .on(backend)
        .await
    else {
        return;
    };
    let name = |record: &stonetread_core::RunRecord| record.request.requested_by_name.clone();
    // Named in the request.
    let t = thread("t");
    let minsu = Author::user("1").name("Minsu");
    let first = h
        .a()
        .engine
        .run(ask(&t, "a").requested_by(minsu.clone()))
        .await
        .unwrap();
    let result = first.wait().await.unwrap();
    assert_eq!(
        name(&h.run(&first.run_ref()).await).as_deref(),
        Some("Minsu")
    );
    let asks = interrupts(&result);
    assert_eq!(
        asks[0].requested_by.as_ref().and_then(Author::display_name),
        Some("Minsu")
    );
    // The carrier an answer makes inherits it.
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu)
        .await
        .unwrap();
    carrier.wait().await.unwrap();
    assert_eq!(
        name(&h.run(&carrier.run_ref()).await).as_deref(),
        Some("Minsu")
    );
    // No `requested_by`: the first person message's author.
    let u = thread("u");
    let second = h
        .a()
        .engine
        .run(ask(&u, "a").message(Message::user("안녕").author(Author::user("2").name("Jiyoung"))))
        .await
        .unwrap();
    second.wait().await.unwrap();
    assert_eq!(
        name(&h.run(&second.run_ref()).await).as_deref(),
        Some("Jiyoung")
    );
    assert_eq!(model.remaining(), 0);
}
