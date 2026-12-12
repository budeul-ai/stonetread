//! Group 4.11: the write cycle and the speed (runtime.md "이벤트 쓰기와 속도").

// In the scenarios, `h` is the harness, `t` a thread, and `a`, `b`, and `r` runs.
#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::time::Duration;

use stonetread_core::{ExecutionScope, OutputSpeed, RunEvent, RunStatus};
use stonetread_engine::RunHandle;
use support::*;

async fn started(h: &Harness, t: &ExecutionScope, script: Vec<Act>, hold: &Hold) -> RunHandle {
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
    // The open message's start and its two deltas joined (F6), then the new message's three
    // events.
    assert_eq!(writes[0].events, 5);
    let events = h.events(&t).await;
    assert_eq!(deltas(&events), ["ab", "x"]);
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
    // A body awaits room() between pieces, so it never reaches the limit where `emit` drops.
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
    // Nothing is lost; the pieces that waited together are joined (F6).
    assert_eq!(pieces[0], "first");
    assert_eq!(
        pieces[1..].concat(),
        (0..10_010).map(|n| n.to_string()).collect::<String>()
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

// ---- F6: a model's pieces are joined before they are stored ----

fn text_delta(message: &str, delta: &str) -> RunEvent {
    RunEvent::TextDelta {
        message: message.into(),
        delta: delta.to_owned(),
    }
}

/// The content events of the log, with what each holds: (type, id, text).
fn contents(events: &[stonetread_core::StoredEvent]) -> Vec<(String, String, String)> {
    events
        .iter()
        .filter_map(|event| {
            let payload = &event.payload;
            let (id, text) = match event.event_type.as_str() {
                "TEXT_DELTA" | "REASONING_DELTA" => (&payload["message"], &payload["delta"]),
                "TOOL_CALL_ARGS" => (&payload["call"], &payload["delta"]),
                "CUSTOM" => (&payload["name"], &payload["name"]),
                _ => return None,
            };
            Some((
                event.event_type.clone(),
                id.as_str().unwrap().to_owned(),
                text.as_str().unwrap().to_owned(),
            ))
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_deltas_of_one_cycle_are_one_event_per_message() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (first, second) = (Hold::new(), Hold::new());
    let pieces: Vec<String> = (0..80).map(|n| format!("가{n}")).collect();
    let mut opening = vec![RunEvent::TextStarted {
        message: "m".into(),
    }];
    opening.extend(pieces[..50].iter().map(|piece| text_delta("m", piece)));
    let more = pieces[50..]
        .iter()
        .map(|piece| text_delta("m", piece))
        .collect();
    started(
        &h,
        &t,
        vec![
            Act::Emit(opening),
            Act::Hold(first.clone()),
            Act::Emit(more),
            Act::Hold(second.clone()),
        ],
        &first,
    )
    .await;
    h.a().tick_flush().await;
    let events = h.events(&t).await;
    assert_eq!(deltas(&events), [pieces[..50].concat()]);
    assert_gapless(&events);
    first.release();
    second.entered().await;
    h.a().tick_flush().await;
    let events = h.events(&t).await;
    assert_eq!(
        deltas(&events),
        [pieces[..50].concat(), pieces[50..].concat()]
    );
    assert_gapless(&events);
    second.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_event_between_two_deltas_ends_the_merge() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    let reasoning = |delta: &str| RunEvent::ReasoningDelta {
        message: "r".into(),
        delta: delta.to_owned(),
    };
    let args = |delta: &str| RunEvent::ToolCallArgs {
        call: "c1".into(),
        delta: delta.to_owned(),
    };
    let events = vec![
        text_delta("m", "a"),
        text_delta("m", "b"),
        RunEvent::Custom {
            name: "between".into(),
            value: serde_json::Value::Null,
        },
        text_delta("m", "c"),
        reasoning("x"),
        reasoning("y"),
        args("{"),
        args("}"),
        text_delta("m2", "d"),
    ];
    started(
        &h,
        &t,
        vec![Act::Emit(events), Act::Hold(hold.clone())],
        &hold,
    )
    .await;
    h.a().tick_flush().await;
    let stored: Vec<(String, String, String)> = contents(&h.events(&t).await);
    let expected: Vec<(String, String, String)> = [
        ("TEXT_DELTA", "m", "ab"),
        ("CUSTOM", "between", "between"),
        ("TEXT_DELTA", "m", "c"),
        ("REASONING_DELTA", "r", "xy"),
        ("TOOL_CALL_ARGS", "c1", "{}"),
        ("TEXT_DELTA", "m2", "d"),
    ]
    .iter()
    .map(|(kind, id, text)| ((*kind).to_owned(), (*id).to_owned(), (*text).to_owned()))
    .collect();
    assert_eq!(stored, expected);
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_merged_delta_stops_at_64_kib() {
    let h = Harness::memory(1).await;
    let (t1, t2) = (thread("t1"), thread("t2"));
    let piece = "x".repeat(30 * 1024);
    let (h1, h2) = (Hold::new(), Hold::new());
    started(
        &h,
        &t1,
        vec![
            Act::Emit((0..5).map(|_| text_delta("m", &piece)).collect()),
            Act::Hold(h1.clone()),
        ],
        &h1,
    )
    .await;
    let long = "y".repeat(100 * 1024);
    started(
        &h,
        &t2,
        vec![
            Act::Emit(vec![text_delta("m", &long)]),
            Act::Hold(h2.clone()),
        ],
        &h2,
    )
    .await;
    h.a().tick_flush().await;
    let joined = deltas(&h.events(&t1).await);
    let sizes: Vec<usize> = joined.iter().map(String::len).collect();
    assert_eq!(sizes, [60 * 1024, 60 * 1024, 30 * 1024]);
    assert_eq!(joined.concat(), piece.repeat(5));
    assert_eq!(
        deltas(&h.events(&t2).await),
        [long],
        "one delta is never cut"
    );
    h1.release();
    h2.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deltas_let_out_while_a_write_of_the_run_is_in_flight_join_in_the_next_batch() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let store_hold = h.a().store.hold_next("flush_events");
    let (in_flight, between, after) = (Hold::new(), Hold::new(), Hold::new());
    let draining = act(|ctx| async move {
        let port = ctx.port.clone();
        tokio::spawn(async move { port.drained().await });
        Ok("draining".into())
    });
    started(
        &h,
        &t,
        vec![
            Act::Emit(vec![
                RunEvent::TextStarted {
                    message: "m".into(),
                },
                text_delta("m", "d1"),
            ]),
            draining,
            Act::Hold(in_flight.clone()),
            Act::Emit(vec![text_delta("m", "d2")]),
            Act::Hold(between.clone()),
            Act::Emit(vec![text_delta("m", "d3")]),
            Act::Hold(after.clone()),
        ],
        &in_flight,
    )
    .await;
    // d1 is on its way in drained()'s write, which is held: the run is busy.
    store_hold.entered().await;
    in_flight.release();
    between.entered().await;
    h.a().tick_flush().await;
    between.release();
    after.entered().await;
    h.a().tick_flush().await;
    store_hold.release();
    wait_until("drained()'s write to come back", || async {
        h.a().store.count("flush_events") == 1
    })
    .await;
    h.a()
        .flush_until("the next batch", || async {
            deltas(&h.events(&t).await).len() == 2
        })
        .await;
    assert_eq!(deltas(&h.events(&t).await), ["d1", "d2d3"]);
    after.release();
}

crate::both!(
    dropping_a_queued_reply_preserves_the_write_and_its_event_barrier,
    threads
);
async fn dropping_a_queued_reply_preserves_the_write_and_its_event_barrier(backend: Backend) {
    use stonetread_core::{Message, StepWrite};

    let Some(h) = Harness::on(backend, 1).await else {
        return;
    };
    let t = thread("dropped-reply");
    let (before, queued) = (Hold::new(), Hold::new());
    let abandon = act(|ctx| async move {
        // The preceding flush is held. Submit the step and drop only its receiver.
        let write = ctx.port.write_step(StepWrite {
            messages: vec![Message::assistant("once")],
            tool_calls: Vec::new(),
            events: Vec::new(),
            model_call: None,
        });
        assert!(futures::poll!(std::pin::pin!(write)).is_pending());
        Ok("submitted".into())
    });
    let r = started(
        &h,
        &t,
        vec![
            delta("first"),
            Act::Hold(before.clone()),
            delta("step"),
            abandon,
            delta("finish"),
            // A round trip through the writer proves it has queued the abandoned step.
            Act::Room,
            Act::Hold(queued.clone()),
        ],
        &before,
    )
    .await;
    let store = &h.a().store;
    let flush = store.hold_next("flush_events");
    store.fault_next("write_step", Fault::AfterCommit);
    let control = h.a().control.clone();
    let cycle = tokio::spawn(async move { control.tick_flush().await });
    flush.entered().await;
    before.release();
    queued.entered().await;
    assert_eq!(store.count("write_step"), 0);
    flush.release();
    cycle.await.unwrap();

    // The first two deltas are durable, while the third still waits for the finish.
    assert_eq!(deltas(&h.events(&t).await), ["first", "step"]);
    let messages = h.messages(&t).await;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].content, "once");
    assert_eq!(store.count("write_step"), 2, "the lost reply was retried");
    queued.release();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    let events = h.events(&t).await;
    assert_gapless(&events);
    assert_eq!(deltas(&events), ["first", "step", "finish"]);
    assert_empty(&store.overlaps());
}

// ---- the review of 2026-11-17, item 6: more of the merge ----

/// An author change is a barrier: the piece open before it is written under the author it was
/// emitted under, and the pieces after it are another event, under the new author.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_author_change_ends_the_merge_and_each_part_keeps_its_author() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    started(
        &h,
        &t,
        vec![
            Act::Emit(vec![
                RunEvent::TextStarted {
                    message: "m".into(),
                },
                text_delta("m", "a"),
                text_delta("m", "b"),
            ]),
            Act::Author(stonetread_core::Author::new("a").name("New name")),
            Act::Emit(vec![text_delta("m", "c"), text_delta("m", "d")]),
            Act::Hold(hold.clone()),
        ],
        &hold,
    )
    .await;
    h.a().tick_flush().await;
    let written: Vec<(String, serde_json::Value)> = payloads(&h.events(&t).await, "TEXT_DELTA")
        .into_iter()
        .map(|payload| {
            (
                payload["delta"].as_str().unwrap().to_owned(),
                payload["author"]["name"].clone(),
            )
        })
        .collect();
    assert_eq!(written.len(), 2, "{written:?}");
    assert_eq!(written[0].0, "ab");
    assert_eq!(written[1].0, "cd");
    assert_ne!(written[0].1, written[1].1, "each under its own author");
    assert_eq!(written[1].1, serde_json::json!("New name"));
    hold.release();
}

/// A piece open when the run's batch is refused is dropped with the rest of what was not
/// written; the run ends failed with `INTERNAL`, as for any refused write.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_piece_open_when_the_runs_batch_is_refused_is_dropped_with_it() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let (first, second) = (Hold::new(), Hold::new());
    let r = started(
        &h,
        &t,
        vec![
            Act::Emit(vec![
                RunEvent::TextStarted {
                    message: "m".into(),
                },
                text_delta("m", "d1"),
            ]),
            Act::Hold(first.clone()),
            Act::Emit(vec![text_delta("m", "d2")]),
            Act::Hold(second.clone()),
            end(RunStatus::Succeeded),
        ],
        &first,
    )
    .await;
    // The cycle's call fails; the run's batch is tried again on its own, held, then refused.
    let retried = Hold::new();
    h.a().store.fault_next("flush_events", Fault::Before);
    h.a().store.fault_next(
        "flush_events",
        Fault::HoldThenRefuse(retried.clone(), stonetread_core::ErrorCode::InvalidArgument),
    );
    // The tick waits for the batch it started, the retry included: on its own task.
    let cycle = {
        let control = h.a().control.clone();
        tokio::spawn(async move { control.tick_flush().await })
    };
    retried.entered().await;
    // While the run's batch is in flight, d2 comes out of the throttle and stays open.
    first.release();
    second.entered().await;
    h.a().tick_flush().await;
    retried.release();
    cycle.await.unwrap();
    h.wait_status(&r.run_ref(), RunStatus::Failed).await;
    let record = h.run(&r.run_ref()).await;
    assert_eq!(
        record.error.unwrap().code(),
        stonetread_core::ErrorCode::Internal
    );
    assert_empty(&deltas(&h.events(&t).await));
    second.release();
}

/// With a speed set, the throttle lets out a paced piece per message each tick, and pieces let
/// out at one tick join; a barrier between two pieces splits them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_a_speed_set_a_barrier_still_splits_the_pieces() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    started(
        &h,
        &t,
        vec![
            slow(1_000),
            Act::Emit(vec![
                RunEvent::TextStarted {
                    message: "m".into(),
                },
                text_delta("m", "ab"),
                text_delta("m", "cd"),
            ]),
            Act::Author(stonetread_core::Author::new("a").name("Then")),
            Act::Emit(vec![text_delta("m", "ef"), text_delta("m", "gh")]),
            Act::Hold(hold.clone()),
        ],
        &hold,
    )
    .await;
    // 1,000 characters a second is 100 a cycle: everything comes out at the first tick.
    h.a().tick_flush().await;
    assert_eq!(deltas(&h.events(&t).await), ["abcd", "efgh"]);
    hold.release();
}
