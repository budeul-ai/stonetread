//! Group 4.11: the write cycle and the speed (runtime.md "이벤트 쓰기와 속도").

// The scenarios use the brief's short names (h the harness, t a thread, a, b, r runs), and the
// support code fails by panicking, like the tests it serves.
#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::time::Duration;

use stonetread_core::{OutputSpeed, RunEvent, RunStatus, ThreadId};
use stonetread_engine::RunHandle;
use support::*;

async fn started(h: &Harness, t: &ThreadId, script: Vec<Act>, hold: &Hold) -> RunHandle {
    h.body.script("a", script);
    let handle = h.a().engine.run(ask(t, "a")).await.unwrap();
    hold.entered().await;
    handle
}

fn deltas(events: &[stonetread_core::StoredEvent]) -> Vec<String> {
    payloads(events, "TEXT_DELTA")
        .into_iter()
        .map(|payload| payload["delta"].as_str().unwrap().to_owned())
        .collect()
}

fn slow(chars_per_sec: u32) -> Act {
    Act::Speed(OutputSpeed::chars_per_sec(chars_per_sec))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_write_cycle_writes_every_runs_events_in_one_store_call() {
    let h = Harness::memory(1).await;
    let (h1, h2) = (Hold::new(), Hold::new());
    started(
        &h,
        &thread("t1"),
        vec![delta("one"), Act::Hold(h1.clone())],
        &h1,
    )
    .await;
    started(
        &h,
        &thread("t2"),
        vec![delta("two"), Act::Hold(h2.clone())],
        &h2,
    )
    .await;
    h.a().tick_flush().await;
    let flushes = h.a().store.calls_of("flush_events");
    assert_eq!(flushes.len(), 1);
    assert_eq!(flushes[0].runs.len(), 2);
    h1.release();
    h2.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_structural_write_carries_the_events_emitted_before_it() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    h.body.script("a", vec![delta("a"), delta("b"), text("x")]);
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    assert_eq!(h.a().store.count("flush_events"), 0);
    let writes = h.a().store.calls_of("write_step");
    assert_eq!(writes.len(), 1);
    // The open message's start and its two deltas, then the new message's three events.
    assert_eq!(writes[0].events, 6);
    let events = h.events(&t).await;
    assert_eq!(deltas(&events), ["a", "b", "x"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tool_result_and_its_event_are_one_write() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    h.body.script(
        "a",
        vec![call("c1", "work", true), Act::Result("found".into())],
    );
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    let updates = h.a().store.calls_of("update_tool_calls");
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].events, 1);
    assert_eq!(h.a().store.count("flush_events"), 0);
    assert_eq!(
        payloads(&h.events(&t).await, "TOOL_RESULT")[0]["content"],
        "found"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unlimited_text_is_written_by_the_next_cycle() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    started(&h, &t, vec![delta("hello"), Act::Hold(hold.clone())], &hold).await;
    assert_empty(&deltas(&h.events(&t).await));
    h.a().tick_flush().await;
    assert_eq!(deltas(&h.events(&t).await), ["hello"]);
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn forty_characters_a_second_is_four_a_cycle() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    let text_40 = "0123456789".repeat(4);
    started(
        &h,
        &t,
        vec![slow(40), delta(&text_40), Act::Hold(hold.clone())],
        &hold,
    )
    .await;
    for _ in 0..10 {
        h.a().tick_flush().await;
    }
    let pieces = deltas(&h.events(&t).await);
    assert_eq!(pieces.len(), 10);
    assert!(pieces.iter().all(|piece| piece.len() == 4), "{pieces:?}");
    assert_eq!(pieces.concat(), text_40);
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_burst_is_out_within_max_lag() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    let burst = "가".repeat(1_000);
    let speed = Act::Speed(OutputSpeed::chars_per_sec(10).max_lag(Duration::from_secs(2)));
    started(
        &h,
        &t,
        vec![speed, delta(&burst), Act::Hold(hold.clone())],
        &hold,
    )
    .await;
    for _ in 0..19 {
        h.a().tick_flush().await;
    }
    assert!(deltas(&h.events(&t).await).concat().chars().count() < 1_000);
    h.a().tick_flush().await;
    assert_eq!(deltas(&h.events(&t).await).concat(), burst);
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tool_call_after_text_goes_out_after_the_text() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    let call_started = Act::Emit(vec![RunEvent::ToolCallStarted {
        call: "c1".into(),
        name: "search".into(),
        parent: None,
    }]);
    started(
        &h,
        &t,
        vec![
            slow(40),
            delta("eight ch"),
            call_started,
            Act::Hold(hold.clone()),
        ],
        &hold,
    )
    .await;
    h.a().tick_flush().await;
    assert!(
        payloads(&h.events(&t).await, "TOOL_CALL_STARTED").is_empty(),
        "behind the text"
    );
    h.a().tick_flush().await;
    let events = h.events(&t).await;
    let last_delta = events
        .iter()
        .rposition(|event| event.event_type == "TEXT_DELTA")
        .unwrap();
    let call = events
        .iter()
        .position(|event| event.event_type == "TOOL_CALL_STARTED")
        .unwrap();
    assert!(last_delta < call);
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_step_message_is_written_only_after_its_text_is_out() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    h.body.script(
        "a",
        vec![
            slow(40),
            Act::Hold(hold.clone()),
            text(&"x".repeat(40)),
            end(RunStatus::Succeeded),
        ],
    );
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    hold.release();
    wait_until("the step to wait for its text", || async {
        h.body
            .log
            .entries()
            .iter()
            .any(|entry| entry.act == "hold" && entry.outcome == "released")
    })
    .await;
    // The release is logged before the body emits the text: cycle until its first piece is out
    // (the first of ten cycles), rather than count cycles that may come before it.
    h.a()
        .flush_until("the text's first piece", || async {
            assert_eq!(h.a().store.count("write_step"), 0);
            !deltas(&h.events(&t).await).is_empty()
        })
        .await;
    for _ in 0..8 {
        h.a().tick_flush().await;
        assert_eq!(h.a().store.count("write_step"), 0);
    }
    h.a().tick_flush().await;
    assert_eq!(h.a().store.count("write_step"), 1);
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_finishes_only_after_its_text_is_out() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let text_events = Act::Emit(vec![
        RunEvent::TextStarted {
            message: "m".into(),
        },
        RunEvent::TextDelta {
            message: "m".into(),
            delta: "eight ch".into(),
        },
        RunEvent::TextFinished {
            message: "m".into(),
            incomplete: false,
        },
    ]);
    h.body
        .script("a", vec![slow(40), text_events, end(RunStatus::Succeeded)]);
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    wait_until("the body to end", || async {
        !h.body.log.ended(&r.run_id).is_empty()
    })
    .await;
    h.a().tick_flush().await;
    assert_eq!(h.a().store.count("finish_run"), 0);
    h.a().tick_flush().await;
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    let events = h.events(&t).await;
    let last_delta = events
        .iter()
        .rposition(|event| event.event_type == "TEXT_DELTA")
        .unwrap();
    let finished = events
        .iter()
        .rposition(|event| event.event_type == "RUN_FINISHED")
        .unwrap();
    assert!(last_delta < finished);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_lets_the_rest_out_at_once() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    let r = started(
        &h,
        &t,
        vec![slow(40), delta(&"y".repeat(40)), Act::Hold(hold.clone())],
        &hold,
    )
    .await;
    h.a().tick_flush().await;
    assert_eq!(deltas(&h.events(&t).await), ["yyyy"]);
    h.a().engine.cancel(&r.run_ref()).await.unwrap();
    h.wait_status(&r.run_ref(), RunStatus::Cancelled).await;
    let events = h.events(&t).await;
    assert_eq!(deltas(&events), ["yyyy", &"y".repeat(36)]);
    let rest = events
        .iter()
        .rposition(|event| event.event_type == "TEXT_DELTA")
        .unwrap();
    assert_eq!(events[rest + 1].event_type, "RUN_FINISHED");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_store_makes_the_run_wait_and_loses_nothing() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    // A body awaits room() between pieces, so it never reaches the limit where `emit` drops
    // (the phase 3 brief's 2.5 rule 6).
    let many = act(|ctx| async move {
        for piece in 0..10_010 {
            if piece % 100 == 0 {
                ctx.port.room().await?;
            }
            ctx.port.emit(RunEvent::TextDelta {
                message: "m".into(),
                delta: piece.to_string(),
            });
        }
        ctx.port.room().await?;
        Ok("room".into())
    });
    let r = started(
        &h,
        &t,
        vec![
            delta("first"),
            Act::Hold(hold.clone()),
            many,
            end(RunStatus::Succeeded),
        ],
        &hold,
    )
    .await;
    let store_hold = h.a().store.hold_next("flush_events");
    let control = h.a().control.clone();
    let held_cycle = tokio::spawn(async move { control.tick_flush().await });
    store_hold.entered().await;
    hold.release();
    wait_until("the body to emit and ask for room", || async {
        h.body
            .log
            .entries()
            .iter()
            .any(|entry| entry.act == "hold" && entry.outcome == "released")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        h.body.log.entries().iter().all(|entry| entry.act != "do"),
        "room() waits"
    );
    store_hold.release();
    held_cycle.await.unwrap();
    assert!(
        h.body.log.entries().iter().all(|entry| entry.act != "do"),
        "the backlog is still there"
    );
    h.a().tick_flush().await;
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    let events = h.events(&t).await;
    assert_gapless(&events);
    let pieces = deltas(&events);
    assert_eq!(pieces.len(), 10_011);
    assert_eq!(pieces[0], "first");
    assert!(
        pieces[1..]
            .iter()
            .enumerate()
            .all(|(n, piece)| piece == &n.to_string())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cycle_with_nothing_to_write_makes_no_store_call() {
    let h = Harness::memory(1).await;
    let (first, written, drained, other) = (Hold::new(), Hold::new(), Hold::new(), Hold::new());
    started(
        &h,
        &thread("t1"),
        vec![
            Act::Hold(first.clone()),
            text("its events go with the step"),
            Act::Hold(written.clone()),
            Act::Drained,
            Act::Hold(drained.clone()),
        ],
        &first,
    )
    .await;
    h.body.script("b", vec![Act::Hold(other.clone())]);
    h.a().engine.run(ask(&thread("t2"), "b")).await.unwrap();
    other.entered().await;
    // Two runs, nothing emitted.
    h.a().tick_flush().await;
    assert_eq!(h.a().store.count("flush_events"), 0);
    // Everything emitted went into a structural write before the cycle.
    first.release();
    written.entered().await;
    h.a().tick_flush().await;
    assert_eq!(h.a().store.count("flush_events"), 0);
    assert_eq!(h.a().store.count("write_step"), 1);
    // drained() with nothing pending.
    written.release();
    drained.entered().await;
    assert_eq!(h.a().store.count("flush_events"), 0);
    drained.release();
    other.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cycle_writes_only_the_runs_with_events() {
    let h = Harness::memory(1).await;
    let (x_hold, y_hold) = (Hold::new(), Hold::new());
    let x = started(
        &h,
        &thread("tx"),
        vec![delta("only x"), Act::Hold(x_hold.clone())],
        &x_hold,
    )
    .await;
    h.body.script("y", vec![Act::Hold(y_hold.clone())]);
    h.a().engine.run(ask(&thread("ty"), "y")).await.unwrap();
    y_hold.entered().await;
    h.a().tick_flush().await;
    let flushes = h.a().store.calls_of("flush_events");
    assert_eq!(flushes.len(), 1);
    assert_eq!(flushes[0].runs.len(), 1);
    assert_eq!(flushes[0].runs[0].0, x.run_ref());
    x_hold.release();
    y_hold.release();
}
