//! Group 4.4: ownership and takeover, the old owner's writes, `max_attempts`.

// In the scenarios, `h` is the harness, `t` a thread, and `a`, `b`, and `r` runs.
#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::time::Duration;

use serde_json::json;
use stonetread_core::{
    Author, ErrorCode, ExecutionScope, JsonObject, Message, ModelCallPurpose, ModelCallStart,
    Outcome, Role, RunEvent, RunFinish, RunStatus, RunTotals, ToolCallStatus, Usage,
};
use stonetread_engine::RunHandle;
use support::*;

const PAST_THE_LEASE: Duration = Duration::from_secs(17);

/// Starts a run of `agent` on engine `pod` with `script`, and waits for `hold`.
async fn started(
    h: &Harness,
    pod: usize,
    t: &ExecutionScope,
    agent: &str,
    script: Vec<Act>,
    hold: &Hold,
) -> RunHandle {
    h.body.script(agent, script);
    let handle = h.pods[pod].engine.run(ask(t, agent)).await.unwrap();
    hold.entered().await;
    handle
}

crate::both!(a1_the_owner_renews_its_lease, threads);
async fn a1_the_owner_renews_its_lease(backend: Backend) {
    let Some(h) = Harness::on(backend, 1).await else {
        return;
    };
    let t = thread("t");
    let hold = Hold::new();
    let r = started(&h, 0, &t, "a", vec![Act::Hold(hold.clone())], &hold).await;
    let before = h.run(&r.run_ref()).await;
    h.advance(Duration::from_secs(6));
    // The renewal's lease is a lease from its own moment, which lies between these two reads.
    let earliest = h.base.now().await.unwrap();
    h.a().tick_lease().await;
    let latest = h.base.now().await.unwrap();
    let after = h.run(&r.run_ref()).await;
    let lease_until = after.lease_until.unwrap();
    assert!(lease_until > before.lease_until.unwrap() + Duration::from_secs(5));
    assert!(lease_until >= earliest + Duration::from_secs(15));
    assert!(lease_until <= latest + Duration::from_secs(15));
    assert_eq!(after.attempt, before.attempt);
    assert_eq!(after.write_seq, before.write_seq);
    hold.release();
}

crate::both!(a2_a_dead_owners_run_is_taken_over_after_its_lease, threads);
async fn a2_a_dead_owners_run_is_taken_over_after_its_lease(backend: Backend) {
    let Some(h) = Harness::on(backend, 2).await else {
        return;
    };
    let t = thread("t");
    let flushed = Hold::new();
    let more = Hold::new();
    let r = started(
        &h,
        0,
        &t,
        "a",
        vec![
            delta("hello wor"),
            Act::Hold(flushed.clone()),
            delta("ld"),
            Act::Hold(more.clone()),
        ],
        &flushed,
    )
    .await;
    h.a().tick_flush().await;
    flushed.release();
    more.entered().await;
    // "ld" was emitted after the cycle and never written.
    h.a().kill();
    let b_hold = Hold::new();
    h.body.on_takeover("a", vec![Act::Hold(b_hold.clone())]);
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    b_hold.entered().await;

    let record = h.run(&r.run_ref()).await;
    assert_eq!(
        (record.attempt, record.lease_owner.as_deref()),
        (2, Some("pod-b"))
    );
    assert_eq!(h.b().store.count("write_step"), 1);
    let messages = h.messages(&t).await;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].message.content, "hello wor");
    assert!(messages[0].message.incomplete);
    assert_eq!(messages[0].run_id.as_ref(), Some(&r.run_id));
    let events = h.events(&t).await;
    assert_eq!(
        payloads(&events, "RUN_STARTED").len(),
        1,
        "no second RUN_STARTED"
    );
    let finished = payloads(&events, "TEXT_FINISHED");
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0]["incomplete"], true);
    assert!(events.iter().all(|event| event.payload["delta"] != "ld"));
    let began = h.body.log.began();
    let output = began[1].taken_over.as_ref().expect("taken over");
    assert_eq!(output.open_text.as_ref().unwrap().1, "hello wor");
    assert_eq!(began[1].attempt, 2);
    b_hold.release();
}

crate::both!(a3_a_frozen_owner_cannot_write_after_the_takeover, threads);
async fn a3_a_frozen_owner_cannot_write_after_the_takeover(backend: Backend) {
    let Some(h) = Harness::on(backend, 2).await else {
        return;
    };
    let t = thread("t");
    let hold = Hold::new();
    let r = started(
        &h,
        0,
        &t,
        "a",
        vec![Act::Hold(hold.clone()), text("late")],
        &hold,
    )
    .await;
    h.a().control.suspend();
    let b_hold = Hold::new();
    h.body.on_takeover("a", vec![Act::Hold(b_hold.clone())]);
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    b_hold.entered().await;
    hold.release();
    h.a().control.resume();
    // A's step write goes first (a cycle that ran before it would lose the run and leave the
    // write unmade); then a cycle, which writes nothing either.
    wait_until("A's step write", || async {
        h.a().store.count("write_step") >= 1
    })
    .await;
    h.a().tick_flush().await;
    h.wait_ended(&r.run_ref(), 1).await;

    assert_eq!(h.body.log.ended(&r.run_id)[0], "lost");
    // The writer tells the body a moment before the lease forgets the run.
    wait_until("A to let the run go", || async {
        h.a().control.held().is_empty()
    })
    .await;
    assert!(
        h.messages(&t)
            .await
            .iter()
            .all(|m| m.message.content != "late")
    );
    let events = h.events(&t).await;
    assert!(events.iter().all(|event| event.payload["delta"] != "late"));
    let lost_write = h.a().store.calls_of("write_step");
    assert_eq!(lost_write.len(), 1, "one try: Lost is not retried");
    let record = h.run(&r.run_ref()).await;
    assert_eq!(record.status, RunStatus::Running);
    assert_eq!(record.lease_owner.as_deref(), Some("pod-b"));
    b_hold.release();
}

crate::both!(
    a4_a_frozen_owners_renewal_after_the_takeover_is_lost,
    threads
);
async fn a4_a_frozen_owners_renewal_after_the_takeover_is_lost(backend: Backend) {
    let Some(h) = Harness::on(backend, 2).await else {
        return;
    };
    let t = thread("t");
    let hold = Hold::new();
    let r = started(&h, 0, &t, "a", vec![Act::Hold(hold.clone())], &hold).await;
    h.a().control.suspend();
    let b_hold = Hold::new();
    h.body.on_takeover("a", vec![Act::Hold(b_hold.clone())]);
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    b_hold.entered().await;
    h.a().control.resume();
    h.a().tick_lease().await;
    h.wait_ended(&r.run_ref(), 1).await;
    assert_eq!(h.body.log.ended(&r.run_id)[0], "lost");
    assert_empty(&h.a().control.held());
    assert_eq!(h.a().store.count("renew_leases"), 1);
    b_hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a6_an_engine_takes_nothing_over_until_it_has_been_healthy_for_a_lease() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    let hold = Hold::new();
    let r = started(&h, 0, &t, "a", vec![Act::Hold(hold.clone())], &hold).await;
    h.b().store.fault_next(ANY, Fault::Before);
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    assert_eq!(h.b().store.count("take_over"), 0);
    assert_eq!(h.run(&r.run_ref()).await.attempt, 1);
    // A sweep whose calls answer starts the healthy span again; it is not a lease long yet.
    h.b().tick_sweep().await;
    assert_eq!(h.b().store.count("take_over"), 0);
    // The taker's body is held, so the run is still B's when it is read.
    let b_hold = Hold::new();
    h.body.on_takeover("a", vec![Act::Hold(b_hold.clone())]);
    h.advance(Duration::from_secs(15));
    h.b().tick_sweep().await;
    b_hold.entered().await;
    let record = h.run(&r.run_ref()).await;
    assert_eq!(
        (record.attempt, record.lease_owner.as_deref()),
        (2, Some("pod-b"))
    );
    b_hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a7_a_lease_passed_by_less_than_the_grace_is_not_taken() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    let hold = Hold::new();
    let r = started(&h, 0, &t, "a", vec![Act::Hold(hold.clone())], &hold).await;
    h.a().kill();
    // Half a second past the lease's end, counted from a read just before the sweep rather than
    // from the start (the takeover probe's finding 5).
    let lease_until = h.run(&r.run_ref()).await.lease_until.unwrap();
    let now = h.base.now().await.unwrap();
    h.advance(Duration::try_from(lease_until - now).unwrap() + Duration::from_millis(500));
    h.b().tick_sweep().await;
    assert_eq!(h.run(&r.run_ref()).await.attempt, 1);
    h.advance(Duration::from_secs(1));
    h.b().tick_sweep().await;
    assert_eq!(h.run(&r.run_ref()).await.attempt, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a8_too_many_attempts_fails_the_run_with_run_error() {
    let h = Setup::new(6).observer("feed").memory().await;
    let t = thread("t");
    let hold = Hold::new();
    let r = started(
        &h,
        0,
        &t,
        "a",
        vec![
            call("c1", "work", true),
            delta("half"),
            Act::Hold(hold.clone()),
        ],
        &hold,
    )
    .await;
    h.a().tick_flush().await;
    for taker in 1..=4 {
        let next = Hold::new();
        h.body
            .on_takeover("a", vec![delta("again"), Act::Hold(next.clone())]);
        h.pods[taker - 1].kill();
        h.advance(PAST_THE_LEASE);
        h.pods[taker].tick_sweep().await;
        next.entered().await;
        h.pods[taker].tick_flush().await;
        assert_eq!(
            h.run(&r.run_ref()).await.attempt,
            u32::try_from(taker).unwrap() + 1
        );
    }
    h.pods[4].kill();
    h.advance(PAST_THE_LEASE);
    h.pods[5].tick_sweep().await;

    let record = h.run(&r.run_ref()).await;
    assert_eq!(record.status, RunStatus::Failed);
    assert_eq!(record.attempt, 6);
    assert_eq!(record.failed_attempts, 5);
    assert_eq!(
        record.error.as_ref().unwrap().code(),
        ErrorCode::TooManyAttempts
    );
    assert_eq!(
        record.error.as_ref().unwrap().message(),
        "the run's owner failed 5 times (its lease lapsed, or its body panicked), which reaches the limit of 5"
    );
    let finishes = h.pods[5].store.calls_of("finish_run");
    assert_eq!(finishes.len(), 1);
    let events = h.events(&t).await;
    let last = events.last().unwrap();
    assert_eq!(last.event_type, "RUN_FAILED");
    assert_eq!(last.payload["code"], "TOO_MANY_ATTEMPTS");
    let before_last = &events[events.len() - 2];
    assert_eq!(before_last.event_type, "TEXT_FINISHED");
    assert_eq!(before_last.payload["incomplete"], true);
    let cut: Vec<_> = h
        .messages(&t)
        .await
        .into_iter()
        .filter(|m| m.message.role == Role::Assistant && m.message.incomplete)
        .collect();
    assert_eq!(cut.len(), 5, "the first owner's text and the four takers'");
    assert_eq!(
        h.call(&t, &"c1".into()).await.status,
        ToolCallStatus::Unknown
    );
    let handle_result = r.wait().await.unwrap();
    assert!(matches!(
        handle_result.outcome,
        Outcome::Failed(ref error) if error.code() == ErrorCode::TooManyAttempts
    ));
    wait_until("the observer to be told", || async {
        h.observer.count() == 1
    })
    .await;
    assert!(matches!(h.observer.calls()[0].outcome, Outcome::Failed(_)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a9_a_run_whose_renewals_fail_stops_before_its_lease_is_gone() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    let hold = Hold::new();
    let r = started(
        &h,
        0,
        &t,
        "a",
        vec![Act::Hold(hold.clone()), Act::CheckLease, text("never")],
        &hold,
    )
    .await;
    let write_seq = h.run(&r.run_ref()).await.write_seq;
    h.a().store.fault_always("renew_leases", Fault::Before);
    h.advance(Duration::from_secs(6));
    h.a().tick_lease().await;
    h.advance(Duration::from_secs(5));
    h.a().tick_lease().await;
    hold.release();
    h.wait_ended(&r.run_ref(), 1).await;
    assert_eq!(h.body.log.ended(&r.run_id)[0], "lost");
    let record = h.run(&r.run_ref()).await;
    assert_eq!(record.write_seq, write_seq, "nothing more was written");
    assert_empty(&h.messages(&t).await);
    h.advance(Duration::from_secs(6));
    h.b().tick_sweep().await;
    assert_eq!(h.run(&r.run_ref()).await.attempt, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a10_a_run_taken_over_before_its_preparation_is_prepared_by_the_taker() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    let hold = Hold::new();
    h.body
        .script("a", vec![Act::HoldBeforePrepare(hold.clone())]);
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    let began = h.body.log.began();
    assert!(began[1].taken_over.is_some());
    assert!(!began[1].had_snapshot);
    let prepared: Vec<_> = h
        .body
        .log
        .entries()
        .into_iter()
        .filter(|entry| entry.act == "prepare")
        .collect();
    assert_eq!(prepared.len(), 1);
    assert_eq!(prepared[0].attempt, 2);
    assert!(h.run(&r.run_ref()).await.agent_snapshot.is_some());
    assert_eq!(h.b().store.count("prepare_run"), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a11_a_taker_sees_a_stop_requested_before_it_took_over() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    let hold = Hold::new();
    let r = started(&h, 0, &t, "a", vec![Act::Hold(hold.clone())], &hold).await;
    h.a().kill();
    h.b().engine.cancel(&r.run_ref()).await.unwrap();
    h.body.on_takeover("a", vec![Act::Hold(Hold::new())]);
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    h.b().tick_lease().await;
    h.wait_status(&r.run_ref(), RunStatus::Cancelled).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a12_an_engine_does_not_take_over_a_run_it_holds() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    let r = started(&h, 0, &t, "a", vec![Act::Hold(hold.clone())], &hold).await;
    // Nothing renews the lease (manual ticks): it passes while A holds the run.
    h.advance(PAST_THE_LEASE);
    h.a().tick_sweep().await;
    assert_eq!(h.a().store.count("take_over"), 0);
    assert_eq!(h.a().store.count("expired_leases"), 1);
    assert_eq!(h.run(&r.run_ref()).await.attempt, 1);
    hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a13_the_repair_closes_open_tool_calls_and_reasoning() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    let hold = Hold::new();
    let open = vec![
        RunEvent::StepStarted {
            name: "think".into(),
        },
        RunEvent::ReasoningStarted {
            message: "m-r".into(),
        },
        RunEvent::ReasoningDelta {
            message: "m-r".into(),
            delta: "hmm".into(),
        },
        RunEvent::ToolCallStarted {
            call: "c-open".into(),
            name: "search".into(),
            parent: Some("m-t".into()),
        },
        RunEvent::ToolCallArgs {
            call: "c-open".into(),
            delta: "{\"q\":".into(),
        },
        RunEvent::TextStarted {
            message: "m-t".into(),
        },
        RunEvent::TextDelta {
            message: "m-t".into(),
            delta: "so far".into(),
        },
    ];
    let r = started(
        &h,
        0,
        &t,
        "a",
        vec![Act::Emit(open), Act::Hold(hold.clone())],
        &hold,
    )
    .await;
    h.a().tick_flush().await;
    h.a().kill();
    let b_hold = Hold::new();
    h.body.on_takeover("a", vec![Act::Hold(b_hold.clone())]);
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    b_hold.entered().await;

    let messages = h.messages(&t).await;
    let roles: Vec<_> = messages
        .iter()
        .map(|m| {
            (
                m.message.role,
                m.message.content.as_str(),
                m.message.incomplete,
            )
        })
        .collect();
    assert_eq!(
        roles,
        [
            (Role::Reasoning, "hmm", true),
            (Role::Assistant, "so far", true)
        ]
    );
    let events = h.events(&t).await;
    let closing: Vec<_> = events[events.len() - 4..]
        .iter()
        .map(|e| e.event_type.as_str())
        .collect();
    assert_eq!(
        closing,
        [
            "TEXT_FINISHED",
            "TOOL_CALL_FINISHED",
            "REASONING_FINISHED",
            "STEP_FINISHED"
        ]
    );
    assert_eq!(events[events.len() - 4].payload["incomplete"], true);
    assert_eq!(events[events.len() - 2].payload["incomplete"], true);
    // no tool call row.
    assert_empty(&h.calls(&t).await);
    let output = h.body.log.began()[1].taken_over.clone().unwrap();
    assert_eq!(
        output.open_tool_calls,
        [stonetread_core::ToolCallId::from("c-open")]
    );
    assert_eq!(output.open_steps, ["think"]);
    let _ = r;
    b_hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a14_a_finished_message_without_its_step_is_stored_incomplete() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    let hold = Hold::new();
    let whole = vec![
        RunEvent::TextStarted {
            message: "m-1".into(),
        },
        RunEvent::TextDelta {
            message: "m-1".into(),
            delta: "all of it".into(),
        },
        RunEvent::TextFinished {
            message: "m-1".into(),
            incomplete: false,
        },
    ];
    started(
        &h,
        0,
        &t,
        "a",
        vec![Act::Emit(whole), Act::Hold(hold.clone())],
        &hold,
    )
    .await;
    h.a().tick_flush().await;
    h.a().kill();
    let b_hold = Hold::new();
    h.body.on_takeover("a", vec![Act::Hold(b_hold.clone())]);
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    b_hold.entered().await;

    let messages = h.messages(&t).await;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].message.content, "all of it");
    assert!(messages[0].message.incomplete);
    let finished = payloads(&h.events(&t).await, "TEXT_FINISHED");
    assert_eq!(finished.len(), 1, "no second closing event");
    assert_eq!(finished[0]["incomplete"], false);
    let output = h.body.log.began()[1].taken_over.clone().unwrap();
    assert_eq!(
        output.unstored_text,
        [("m-1".into(), "all of it".to_owned())]
    );
    assert_eq!(output.open_text, None);
    b_hold.release();
}

/// An earlier run of agent `e` that ends with this finish.
async fn earlier(h: &Harness, t: &ExecutionScope, finish: RunFinish) {
    h.body.script("e", vec![Act::End(finish)]);
    let run = h.a().engine.run(ask(t, "e")).await.unwrap();
    h.wait_status(&run.run_ref(), RunStatus::Succeeded).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a15_the_shared_state_is_rebuilt_from_the_events_on_the_threads_state() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    let mut finish = RunFinish::new(RunStatus::Succeeded);
    finish.state = Some(json!({ "a": 1, "b": 1 }));
    earlier(&h, &t, finish).await;
    let hold = Hold::new();
    let changes = vec![
        RunEvent::State {
            state: json!({ "a": 2, "b": 1 }),
            previous: Some(json!({ "a": 1, "b": 1 })),
        },
        RunEvent::State {
            state: json!({ "a": 2, "b": 3 }),
            previous: Some(json!({ "a": 2, "b": 1 })),
        },
    ];
    let r = started(
        &h,
        0,
        &t,
        "a",
        vec![Act::Emit(changes), Act::Hold(hold.clone())],
        &hold,
    )
    .await;
    h.a().tick_flush().await;
    let patches = payloads(&h.events(&t).await, "STATE_PATCH");
    assert_eq!(
        patches[0]["patch"],
        json!({ "a": 2 }),
        "stored as a patch of one key"
    );
    h.a().kill();
    h.body
        .on_takeover("a", vec![Act::EndPassingState(RunStatus::Succeeded)]);
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;

    let bases = h.translator.bases();
    assert_eq!(bases.last().unwrap().state, Some(json!({ "a": 1, "b": 1 })));
    let output = h
        .body
        .log
        .began()
        .last()
        .unwrap()
        .taken_over
        .clone()
        .unwrap();
    assert_eq!(output.state, Some(json!({ "a": 2, "b": 3 })));
    let thread_row = h.base.thread(&t).await.unwrap().unwrap();
    assert_eq!(thread_row.state, Some(json!({ "a": 2, "b": 3 })));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a15b_an_activity_an_earlier_run_made_is_rebuilt_on_its_stored_content() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    let mut content = JsonObject::new();
    content.insert("done".into(), json!(1));
    content.insert("total".into(), json!(5));
    let mut finish = RunFinish::new(RunStatus::Succeeded);
    finish.messages = vec![Message::activity("progress", content.clone()).id("m-act")];
    earlier(&h, &t, finish).await;
    let hold = Hold::new();
    let patch = vec![RunEvent::ActivityPatch {
        message: "m-act".into(),
        kind: "progress".into(),
        patch: vec![json!({ "op": "replace", "path": "/done", "value": 3 })],
    }];
    started(
        &h,
        0,
        &t,
        "a",
        vec![Act::Emit(patch), Act::Hold(hold.clone())],
        &hold,
    )
    .await;
    h.a().tick_flush().await;
    h.a().kill();
    let b_hold = Hold::new();
    h.body.on_takeover("a", vec![Act::Hold(b_hold.clone())]);
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    b_hold.entered().await;

    let base = h.translator.bases().last().cloned().unwrap();
    assert_eq!(base.activities, [("m-act".into(), content)]);
    let output = h
        .body
        .log
        .began()
        .last()
        .unwrap()
        .taken_over
        .clone()
        .unwrap();
    assert_eq!(output.activities.len(), 1);
    assert_eq!(output.activities[0].0, "m-act");
    assert_eq!(output.activities[0].2["done"], 3);
    assert_eq!(output.activities[0].2["total"], 5);
    let reads: Vec<_> = h
        .b()
        .store
        .calls_of("messages")
        .into_iter()
        .filter(|call| call.roles == [Role::Activity])
        .collect();
    assert_eq!(reads.len(), 1);
    b_hold.release();
}

crate::both!(a15c_a_runs_events_carry_its_author, threads);
async fn a15c_a_runs_events_carry_its_author(backend: Backend) {
    let Some(h) = Harness::on(backend, 2).await else {
        return;
    };
    // A start: RUN_STARTED is named with the key; after set_author, the display name.
    let t1 = thread("t1");
    h.body.script(
        "a",
        vec![Act::Author(Author::new("a").name("Agent A")), text("hi")],
    );
    let first = h.a().engine.run(ask(&t1, "a")).await.unwrap();
    h.wait_status(&first.run_ref(), RunStatus::Succeeded).await;
    let events = h.events(&t1).await;
    assert_eq!(
        events[0].payload["author"],
        json!({ "id": "a", "name": "a" })
    );
    let started = payloads(&events, "TEXT_STARTED");
    assert_eq!(started[0]["author"]["name"], "Agent A");

    // A takeover after the preparation: the snapshot's name from the first event.
    let t2 = thread("t2");
    let hold = Hold::new();
    let second = {
        h.body
            .script("a", vec![delta("cut"), Act::Hold(hold.clone())]);
        let run = h.a().engine.run(ask(&t2, "a")).await.unwrap();
        hold.entered().await;
        run
    };
    h.a().tick_flush().await;
    h.a().kill();
    let b_hold = Hold::new();
    h.body.on_takeover("a", vec![Act::Hold(b_hold.clone())]);
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    b_hold.entered().await;
    let closing = payloads(&h.events(&t2).await, "TEXT_FINISHED");
    assert_eq!(closing[0]["author"]["name"], "Agent A");
    let cut = &h.messages(&t2).await[0].message;
    assert_eq!(cut.author.as_ref().unwrap().display_name(), Some("Agent A"));
    b_hold.release();
    h.wait_status(&second.run_ref(), RunStatus::Succeeded).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a15c_a_takeover_before_the_preparation_names_the_run_with_its_key() {
    let mut h = Harness::memory(1).await;
    h.add_engine().await;
    let t = thread("t3");
    let hold = Hold::new();
    h.body
        .script("a", vec![Act::HoldBeforePrepare(hold.clone())]);
    h.a().engine.run(ask(&t, "a")).await.unwrap();
    hold.entered().await;
    h.a().kill();
    let b_hold = Hold::new();
    h.body.on_takeover(
        "a",
        vec![
            delta("x"),
            Act::Author(Author::new("a").name("Agent A")),
            delta("y"),
            Act::Hold(b_hold.clone()),
        ],
    );
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    b_hold.entered().await;
    h.b().tick_flush().await;
    let events = h.events(&t).await;
    let names: Vec<_> = events
        .iter()
        .filter(|event| event.event_type.starts_with("TEXT"))
        .map(|event| event.payload["author"]["name"].clone())
        .collect();
    assert_eq!(names, [json!("a"), json!("a"), json!("Agent A")]);
    b_hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a16_an_unfinished_model_call_is_finished_with_an_estimate() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    let hold = Hold::new();
    let r = started(
        &h,
        0,
        &t,
        "a",
        vec![
            Act::BeginStep { merge: false },
            delta("twelve bytes"),
            Act::Hold(hold.clone()),
        ],
        &hold,
    )
    .await;
    h.a().tick_flush().await;
    h.a().kill();
    let b_hold = Hold::new();
    h.body.on_takeover("a", vec![Act::Hold(b_hold.clone())]);
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    b_hold.entered().await;

    let rows = h.base.model_calls(&r.run_ref()).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].finished_at.is_some());
    assert!(rows[0].usage_estimated);
    assert_eq!(rows[0].usage.output_tokens, 4, "a third of 12 bytes");
    let order: Vec<_> = h
        .b()
        .store
        .calls()
        .into_iter()
        .filter(|call| matches!(call.method, "finish_model_call" | "write_step"))
        .map(|call| call.method)
        .collect();
    assert_eq!(order, ["finish_model_call", "write_step"]);
    b_hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a16b_a_step_row_and_a_compaction_row_both_left_open_are_both_finished() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    let hold = Hold::new();
    let compaction = ModelCallStart {
        purpose: ModelCallPurpose::Compaction,
        step: 1,
        provider: "test".into(),
        model: "test-model".into(),
    };
    let r = started(
        &h,
        0,
        &t,
        "a",
        vec![
            Act::BeginStep { merge: false },
            Act::StartModelCall(compaction),
            Act::Hold(hold.clone()),
        ],
        &hold,
    )
    .await;
    h.a().kill();
    let b_hold = Hold::new();
    h.body.on_takeover("a", vec![Act::Hold(b_hold.clone())]);
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    b_hold.entered().await;
    let rows = h.base.model_calls(&r.run_ref()).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|row| row.finished_at.is_some() && row.usage_estimated)
    );
    assert_eq!(h.b().store.count("finish_model_call"), 2);
    b_hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a17_a_panicking_body_releases_its_run() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    // B has worked for a lease's length before the first takeover.
    h.advance(Duration::from_secs(16));
    h.body.script("a", vec![Act::Panic]);
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    // The call counter advances on entry. Advance the clock only after release commits.
    wait_until("the release", || async {
        h.a().store.releases().len() == 1
    })
    .await;
    let released = h.run(&r.run_ref()).await;
    assert!(released.lease_until.unwrap() <= h.base.now().await.unwrap());
    assert_eq!(
        h.a().store.releases(),
        [stonetread_core::Release::AfterFailure]
    );
    // The store can acknowledge a release before the supervisor has removed
    // the previous body. The same worker skips takeover until that cleanup.
    let run = r.run_ref();
    for attempt in 2..=6 {
        if attempt < 6 {
            h.body.on_takeover("a", vec![Act::Panic]);
        }
        h.advance(Duration::from_millis(1_500));
        h.b()
            .sweep_until("the next attempt after release", || async {
                h.run(&run).await.attempt >= attempt
            })
            .await;
        let record = h.run(&run).await;
        assert_eq!(record.attempt, attempt);
        assert_eq!(record.failed_attempts, attempt - 1);
        if attempt < 6 {
            wait_until("the release", || async {
                h.b().store.releases().len() == usize::try_from(attempt).unwrap() - 1
            })
            .await;
            assert!(h.run(&run).await.lease_until.unwrap() <= h.base.now().await.unwrap());
        }
    }
    let record = h.run(&run).await;
    assert_eq!(record.status, RunStatus::Failed);
    assert_eq!(record.error.unwrap().code(), ErrorCode::TooManyAttempts);
}

crate::both!(
    a19_a_handle_on_the_old_owner_still_sees_the_run_finish,
    threads
);
async fn a19_a_handle_on_the_old_owner_still_sees_the_run_finish(backend: Backend) {
    let Some(h) = Harness::on(backend, 2).await else {
        return;
    };
    let t = thread("t");
    let hold = Hold::new();
    let r = started(&h, 0, &t, "a", vec![Act::Hold(hold.clone())], &hold).await;
    let mut finish = RunFinish::new(RunStatus::Succeeded);
    finish.totals = RunTotals {
        steps: 1,
        usage: Usage::new(0, 7),
    };
    h.body
        .on_takeover("a", vec![text("done"), Act::End(finish)]);
    h.a().control.suspend();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    let result = r.wait().await.unwrap();
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert_eq!(result.text(), "done");
    assert_eq!(result.usage.output_tokens, 7);
    h.a().control.resume();
    h.a().tick_lease().await;
    h.wait_ended(&r.run_ref(), 2).await;
    let again = r.wait().await.unwrap();
    assert_eq!(again, result);
}

crate::both!(hand_overs_do_not_count_toward_max_attempts, threads);
async fn hand_overs_do_not_count_toward_max_attempts(backend: Backend) {
    let Some(h) = Setup::new(4)
        .settings(|settings| settings.worker.max_attempts = 2)
        .on(backend)
        .await
    else {
        return;
    };
    let t = thread("t");
    // Every engine has worked for a lease's length before it takes anything over.
    h.advance(Duration::from_secs(16));
    let hold = Hold::new();
    let r = started(&h, 0, &t, "a", vec![Act::Hold(hold.clone())], &hold).await;
    for owner in 0..3 {
        let next = Hold::new();
        if owner < 2 {
            h.body.on_takeover("a", vec![Act::Hold(next.clone())]);
        } else {
            h.body.on_takeover("a", vec![end(RunStatus::Succeeded)]);
        }
        h.pods[owner].engine.shutdown().await;
        h.advance(Duration::from_secs(2));
        h.pods[owner + 1].tick_sweep().await;
        if owner < 2 {
            next.entered().await;
        }
    }
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    let record = h.run(&r.run_ref()).await;
    assert_eq!((record.attempt, record.failed_attempts), (4, 0));
    for pod in &h.pods[..3] {
        assert_eq!(pod.store.releases(), [stonetread_core::Release::HandOver]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lapses_and_panics_count_toward_max_attempts() {
    let h = Setup::new(4)
        .settings(|settings| settings.worker.max_attempts = 2)
        .memory()
        .await;
    let t = thread("t");
    h.advance(Duration::from_secs(16));
    let hold = Hold::new();
    let r = started(&h, 0, &t, "a", vec![Act::Hold(hold.clone())], &hold).await;
    // A lapse: the owner dies.
    let taken = Hold::new();
    h.body.on_takeover("a", vec![Act::Hold(taken.clone())]);
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    taken.entered().await;
    assert_eq!(h.run(&r.run_ref()).await.failed_attempts, 1);
    // A hand-over: it does not count.
    h.body.on_takeover("a", vec![Act::Panic]);
    h.b().engine.shutdown().await;
    h.advance(Duration::from_secs(2));
    h.pods[2].tick_sweep().await;
    // A panic: it counts, and the next taker fails the run.
    wait_until("the panic's release", || async {
        h.pods[2].store.releases() == [stonetread_core::Release::AfterFailure]
    })
    .await;
    assert_eq!(h.run(&r.run_ref()).await.failed_attempts, 1);
    h.advance(Duration::from_secs(2));
    h.pods[3].tick_sweep().await;
    h.wait_status(&r.run_ref(), RunStatus::Failed).await;
    let record = h.run(&r.run_ref()).await;
    assert_eq!(record.failed_attempts, 2);
    assert_eq!(
        record.error.unwrap().message(),
        "the run's owner failed 2 times (its lease lapsed, or its body panicked), which reaches the limit of 2"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a5_of_two_engines_that_take_over_at_once_one_wins() {
    let Some(h) = Harness::on(Backend::Mysql, 3).await else {
        return;
    };
    h.advance(Duration::from_secs(16));
    let t = thread("t");
    let hold = Hold::new();
    let r = started(&h, 0, &t, "a", vec![Act::Hold(hold.clone())], &hold).await;
    let next = Hold::new();
    h.body.on_takeover("a", vec![Act::Hold(next.clone())]);
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    // Two engines on two pools, at once.
    tokio::join!(h.pods[1].tick_sweep(), h.pods[2].tick_sweep());
    next.entered().await;
    let holding: Vec<usize> = (1..3)
        .filter(|&pod| !h.pods[pod].control.held().is_empty())
        .collect();
    assert_eq!(holding.len(), 1, "one engine holds the run");
    let record = h.run(&r.run_ref()).await;
    assert_eq!(record.attempt, 2);
    assert_eq!(
        record.lease_owner.as_deref(),
        Some(h.pods[holding[0]].name.as_str())
    );
    let won: usize = (1..3)
        .map(|pod| {
            h.pods[pod]
                .store
                .calls_of("take_over")
                .iter()
                .filter(|call| call.ok)
                .count()
        })
        .sum();
    assert!(won >= 1);
    next.release();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
}

// ---- a lost run says so once ----

/// The `run lease lost` lines logged so far about `run`.
fn lost_lines(log: &std::sync::Mutex<Vec<u8>>, run: &RunHandle) -> Vec<String> {
    logged(log)
        .lines()
        .filter(|line| line.contains("run lease lost") && line.contains(run.run_id.as_str()))
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn renewal_during_finish_ignores_our_committed_finish() {
    let (log, _guard) = capture();
    let h = Harness::memory(1).await;
    let reply = Hold::new();
    h.a()
        .store
        .fault_next("finish_run", Fault::HoldReply(reply.clone()));
    let t = thread("t");
    let run = started(&h, 0, &t, "a", vec![end(RunStatus::Succeeded)], &reply).await;
    // The store no longer renews this row, but the writer hasn't seen the reply yet.
    assert_eq!(h.run(&run.run_ref()).await.status, RunStatus::Succeeded);
    h.a().tick_lease().await;
    assert_eq!(h.a().store.count("renew_leases"), 1);
    reply.release();
    wait_until("the finish reply", || async {
        h.a().store.count("finish_run") == 1 && h.a().control.held().is_empty()
    })
    .await;
    assert!(lost_lines(&log, &run).is_empty(), "{}", logged(&log));
}

#[tokio::test]
async fn renewal_during_finish_still_warns_once_when_another_owner_won() {
    let (log, _guard) = capture();
    let h = Harness::memory(2).await;
    // This time the original finish has not reached the store yet.
    let write = h.a().store.hold_next("finish_run");
    let t = thread("t");
    let run = started(&h, 0, &t, "a", vec![end(RunStatus::Succeeded)], &write).await;
    h.body.on_takeover("a", vec![end(RunStatus::Succeeded)]);
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    h.wait_status(&run.run_ref(), RunStatus::Succeeded).await;
    assert_eq!(h.run(&run.run_ref()).await.attempt, 2);
    h.a().tick_lease().await;
    assert_eq!(h.a().store.count("renew_leases"), 1);
    write.release();
    wait_until("the old owner's fenced finish", || async {
        h.a().store.count("finish_run") == 1 && h.a().control.held().is_empty()
    })
    .await;
    let lines = lost_lines(&log, &run);
    assert_eq!(lines.len(), 1, "{lines:#?}");
    for part in ["WARN", "attempt=1", "a write was fenced out"] {
        assert!(lines[0].contains(part), "{part:?} in {}", lines[0]);
    }
}

/// The writer fences out a run; separately, a renewal finds another owner: one WARN line each,
/// with the thread, the run, the attempt and why.
#[tokio::test]
async fn losing_a_run_logs_one_warning() {
    let (log, _guard) = capture();
    let h = Harness::memory(2).await;
    // A write fenced out: another writer finished the run.
    let t = thread("t1");
    let hold = Hold::new();
    let fenced = started(
        &h,
        0,
        &t,
        "a",
        vec![delta("x"), Act::Hold(hold.clone())],
        &hold,
    )
    .await;
    let fence = h.run(&fenced.run_ref()).await.fence();
    let plan = |_: &stonetread_core::ThreadMoment| Vec::new();
    h.base
        .finish_run(
            &fenced.run_ref(),
            fence,
            RunFinish::new(RunStatus::Succeeded),
            &plan,
        )
        .await
        .unwrap();
    h.a().tick_flush().await;
    h.wait_ended(&fenced.run_ref(), 1).await;
    // A renewal that finds another owner.
    let t = thread("t2");
    let hold = Hold::new();
    let renewed = started(&h, 0, &t, "a", vec![Act::Hold(hold.clone())], &hold).await;
    h.advance(PAST_THE_LEASE);
    h.body.on_takeover("a", vec![end(RunStatus::Succeeded)]);
    h.b().tick_sweep().await;
    h.wait_status(&renewed.run_ref(), RunStatus::Succeeded)
        .await;
    h.a().tick_lease().await;
    hold.release();
    h.wait_ended(&renewed.run_ref(), 1).await;

    for (run, thread, why) in [
        (&fenced, "t1", "a write was fenced out"),
        (&renewed, "t2", "the renewal found another owner"),
    ] {
        let lines = lost_lines(&log, run);
        assert_eq!(lines.len(), 1, "{lines:#?}");
        for part in ["WARN", &format!("thread={thread}"), "attempt=1", why] {
            assert!(lines[0].contains(part), "{part:?} in {}", lines[0]);
        }
    }
}

// ---- the health rule is for lapsed leases only ----

/// B is young (its healthy span starts again after a failed call); A shuts down holding `x`'s
/// run, and C dies holding `y`'s. At B's next sweep it takes the handed-over run, and the lapsed
/// one only once it has been healthy for a lease.
#[tokio::test]
async fn a_young_engine_takes_a_handed_over_run_at_its_next_sweep() {
    let (log, _guard) = capture();
    let h = Harness::memory(3).await;
    let waits_for_release = || {
        act(|ctx| async move {
            ctx.signals.released().await;
            Ok("told to shut down".into())
        })
    };
    let (tx, ty) = (thread("tx"), thread("ty"));
    // At the release its next step is not begun: the run is handed over.
    h.body.script(
        "x",
        vec![
            waits_for_release(),
            Act::BeginStep { merge: false },
            text("never"),
        ],
    );
    let handed = h.a().engine.run(ask(&tx, "x")).await.unwrap();
    let hold = Hold::new();
    let lapsed = started(&h, 2, &ty, "y", vec![Act::Hold(hold.clone())], &hold).await;
    h.a().engine.shutdown().await;
    h.pods[2].kill();
    h.advance(PAST_THE_LEASE);
    h.body.on_takeover("x", vec![end(RunStatus::Succeeded)]);
    h.body.on_takeover("y", vec![end(RunStatus::Succeeded)]);
    // This sweep's first call fails, so B's span of working calls starts again with its next
    // one: B is younger than a lease for the takeovers of this sweep.
    h.b().store.fault_next(ANY, Fault::Before);
    h.b().tick_sweep().await;
    let record = h.run(&handed.run_ref()).await;
    assert_eq!(
        (record.attempt, record.lease_owner.as_deref()),
        (2, Some("pod-b")),
        "the handed-over run, at once"
    );
    assert_eq!(
        h.run(&lapsed.run_ref()).await.attempt,
        1,
        "not the lapsed one yet"
    );
    h.advance(Duration::from_secs(15));
    h.b().tick_sweep().await;
    assert_eq!(
        h.run(&lapsed.run_ref()).await.attempt,
        2,
        "once healthy for a lease"
    );
    h.wait_status(&handed.run_ref(), RunStatus::Succeeded).await;
    h.wait_status(&lapsed.run_ref(), RunStatus::Succeeded).await;
    hold.release();
    let text = logged(&log);
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| l.contains("run taken over"))
        .collect();
    assert_eq!(lines.len(), 2, "{text}");
    assert!(lines[0].contains(handed.run_id.as_str()) && lines[0].contains("handed over"));
    assert!(lines[1].contains(lapsed.run_id.as_str()) && lines[1].contains("lease lapsed"));
}

// ---- the takeover probe's finding 1: a renewal in flight and a release ----

/// A's renewal has read the runs it holds and is on its way to the store when A hands its run
/// over. The renewal does not land after the release, so the handed-over lease stays ended and B
/// takes the run at its next sweep.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_renewal_in_flight_does_not_undo_a_hand_over() {
    let h = Harness::memory(2).await;
    h.advance(Duration::from_secs(16));
    let t = thread("t");
    let hold = Hold::new();
    let r = started(&h, 0, &t, "a", vec![Act::Hold(hold.clone())], &hold).await;
    let gate = h.a().store.hold_next("renew_leases");
    let a = h.a().control.clone();
    let renewing = tokio::spawn(async move { a.tick_lease().await });
    gate.entered().await;
    let engine = h.a().engine.clone();
    let shutting = tokio::spawn(async move { engine.shutdown().await });
    // Without a lock the release reaches the store while the renewal waits; with one, the
    // release waits for the renewal and this gives up after a second.
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        while h.a().store.count("release_run") == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    gate.release();
    renewing.await.unwrap();
    shutting.await.unwrap();
    assert_eq!(h.a().store.releases(), [stonetread_core::Release::HandOver]);
    let record = h.run(&r.run_ref()).await;
    assert!(record.lease_handed_over);
    assert!(
        record.lease_until.unwrap() <= h.base.now().await.unwrap(),
        "the released lease was renewed"
    );
    h.body.on_takeover("a", vec![end(RunStatus::Succeeded)]);
    h.advance(Duration::from_secs(2));
    h.b().tick_sweep().await;
    assert_eq!(h.b().store.count("take_over"), 1);
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
}

#[tokio::test]
async fn unreadable_recovery_history_at_the_attempt_limit_terminates_without_running_tools() {
    for fault in [Fault::Before, Fault::Hold(Hold::new())] {
        let h = Setup::new(2)
            .settings(|s| {
                s.worker.max_attempts = 1;
                s.worker.store_write_timeout = Duration::from_millis(200);
            })
            .memory()
            .await;
        let t = thread("unreadable");
        let hold = Hold::new();
        let run = started(
            &h,
            0,
            &t,
            "a",
            vec![call("tool", "work", true), Act::Hold(hold.clone())],
            &hold,
        )
        .await;
        h.a().kill();
        h.advance(PAST_THE_LEASE);
        h.b().store.fault_always("events", fault);
        h.b().tick_sweep().await;
        let r = h.run(&run.run_ref()).await;
        assert_eq!(r.status, RunStatus::Failed);
        assert_eq!(r.error.unwrap().code(), ErrorCode::TooManyAttempts);
        let calls = h.calls(&t).await;
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].status, ToolCallStatus::Unknown);
    }
}
