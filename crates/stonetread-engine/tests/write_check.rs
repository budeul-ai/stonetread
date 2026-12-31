//! Group 4.5: the write check through `RunWriter`.

// In the scenarios, `h` is the harness, `t` a thread, and `a`, `b`, and `r` runs.
#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::collections::HashSet;
use std::time::Duration;

use stonetread_core::{
    ExecutionScope, Fence, ModelCallPurpose, ModelCallStart, RunFinish, RunStatus, StepStart,
    ThreadMoment, ToolCallId, ToolCallStatus, ToolCallUpdate,
};
use stonetread_engine::RunHandle;
use support::*;

async fn started(
    h: &Harness,
    t: &ExecutionScope,
    agent: &str,
    script: Vec<Act>,
    hold: &Hold,
) -> RunHandle {
    h.body.script(agent, script);
    let handle = h.a().engine.run(ask(t, agent)).await.unwrap();
    hold.entered().await;
    handle
}

fn step(n: u32) -> StepStart {
    StepStart {
        merge_queued: false,
        model_call: ModelCallStart {
            purpose: ModelCallPurpose::Step,
            step: n,
            provider: "rogue".into(),
            model: "rogue".into(),
        },
    }
}

crate::both!(b1_every_write_of_a_run_moves_its_fence_by_one, threads);
async fn b1_every_write_of_a_run_moves_its_fence_by_one(backend: Backend) {
    let Some(h) = Harness::on(backend, 1).await else {
        return;
    };
    let t = thread("t");
    let (first, second) = (Hold::new(), Hold::new());
    let c1 = ToolCallId::from("c1");
    let r = started(
        &h,
        &t,
        "a",
        vec![
            Act::BeginStep { merge: false },
            delta("one"),
            Act::Hold(first.clone()),
            delta("two"),
            Act::Hold(second.clone()),
            text("answer"),
            call("c1", "work", true),
            Act::Result("done".into()),
            Act::Post(posted(&c1, None)),
            end(RunStatus::Succeeded),
        ],
        &first,
    )
    .await;
    h.a().tick_flush().await;
    first.release();
    second.entered().await;
    h.a().tick_flush().await;
    second.release();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    // The status is in the store before the finishing call is counted.
    wait_until("the finish to be counted", || async {
        h.a().store.count("finish_run") == 1
    })
    .await;

    let fences = h.a().store.fences(&r.run_ref());
    let methods: Vec<_> = fences.iter().map(|(method, _)| *method).collect();
    assert_eq!(
        methods,
        [
            "prepare_run",
            "begin_step",
            "flush_events",
            "flush_events",
            "write_step",
            "write_step",
            "start_tool_calls",
            "update_tool_calls",
            "post_question",
            "finish_run",
        ]
    );
    for (index, (_, fence)) in fences.iter().enumerate() {
        assert_eq!(
            *fence,
            Fence {
                attempt: 1,
                write_seq: u32::try_from(index).unwrap()
            }
        );
    }
    let record = h.run(&r.run_ref()).await;
    assert_eq!(record.write_seq as usize, fences.len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b2_never_two_writes_of_one_run_in_flight() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    let both = act(|ctx| async move {
        let update = |call: &str| ToolCallUpdate {
            tool_call_id: call.into(),
            expect: vec![ToolCallStatus::Running],
            status: ToolCallStatus::Succeeded,
            account: None,
            account_owner: None,
            target: None,
            error: None,
            result: Some(stonetread_core::Message::tool(call, "done")),
            allowed_by: None,
        };
        for piece in 0..20 {
            ctx.port.emit(stonetread_core::RunEvent::TextDelta {
                message: "m".into(),
                delta: piece.to_string(),
            });
        }
        let first = ctx.port.clone();
        let second = ctx.port.clone();
        let (one, two) = tokio::join!(
            first.update_tool_calls(vec![update("c1")], Vec::new()),
            second.update_tool_calls(vec![update("c2")], Vec::new()),
        );
        Ok(format!("{:?} {:?}", one?, two?))
    });
    let r = started(
        &h,
        &t,
        "a",
        vec![
            call("c1", "one", true),
            call("c2", "two", true),
            Act::Hold(hold.clone()),
            both,
            end(RunStatus::Succeeded),
        ],
        &hold,
    )
    .await;
    hold.release();
    for _ in 0..20 {
        h.a().tick_flush().await;
    }
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    assert_empty(&h.a().store.overlaps());
    assert_eq!(
        h.call(&t, &"c1".into()).await.status,
        ToolCallStatus::Succeeded
    );
    assert_eq!(
        h.call(&t, &"c2".into()).await.status,
        ToolCallStatus::Succeeded
    );
}

crate::both!(
    b3_a_lost_reply_on_a_structural_write_is_not_written_twice,
    threads
);
async fn b3_a_lost_reply_on_a_structural_write_is_not_written_twice(backend: Backend) {
    let Some(h) = Harness::on(backend, 1).await else {
        return;
    };
    let t = thread("t");
    h.a().store.fault_next("write_step", Fault::AfterCommit);
    h.body.script("a", vec![text("once"), text("next")]);
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    let writes = h.a().store.calls_of("write_step");
    let fences: Vec<_> = writes
        .iter()
        .map(|call| (call.runs[0].1.unwrap().write_seq, call.ok))
        .collect();
    assert_eq!(fences, [(1, false), (1, true), (2, true)]);
    let texts: Vec<_> = h
        .messages(&t)
        .await
        .into_iter()
        .map(|m| m.message.content)
        .collect();
    assert_eq!(texts, ["once", "next"]);
    assert_eq!(h.body.log.ended(&r.run_id), ["finished"]);
}

crate::both!(
    queued_writes_recover_their_own_replies_in_fence_order,
    threads
);
async fn queued_writes_recover_their_own_replies_in_fence_order(backend: Backend) {
    use stonetread_core::{EventDraft, Message, ModelCallFinish, StepWrite, Usage};

    let Some(h) = Harness::on(backend, 1).await else {
        return;
    };
    let t = thread("mixed-writes");
    let hold = Hold::new();
    let (sender, mut ports) = tokio::sync::mpsc::unbounded_channel();
    let expose = act(move |ctx| {
        sender.send(ctx.port).unwrap();
        async { Ok("ready".into()) }
    });
    let r = started(
        &h,
        &t,
        "a",
        vec![
            Act::Prepare(vec![said("minsu", "seed")]),
            expose,
            Act::Hold(hold.clone()),
        ],
        &hold,
    )
    .await;
    let port = ports.try_recv().unwrap();
    let store = &h.a().store;
    store.forget();
    let methods = [
        "begin_step",
        "start_model_call",
        "finish_model_call",
        "write_step",
    ];
    for method in methods {
        store.fault_next(method, Fault::AfterCommit);
    }

    // Both reservations use the same step number. Recovery must distinguish their purpose.
    let compaction = ModelCallStart {
        purpose: ModelCallPurpose::Compaction,
        ..step(1).model_call
    };
    let (input, summary) = tokio::try_join!(biased;
        port.begin_step(step(1)),
        port.start_model_call(compaction)
    )
    .unwrap();
    assert_eq!(input.input_through_seq, 1);
    let finish = |id| ModelCallFinish {
        id,
        usage: Usage::default(),
        usage_estimated: false,
        detail: None,
    };
    let ((), receipt) = tokio::try_join!(biased;
        port.finish_model_call(finish(summary)),
        port.write_step(StepWrite {
            messages: vec![Message::assistant("one"), Message::assistant("two")],
            tool_calls: Vec::new(),
            events: vec![EventDraft::new("CUSTOM", serde_json::json!({"done": true}))],
            model_call: Some(finish(input.model_call_id)),
        })
    )
    .unwrap();
    assert_eq!(receipt.message_seqs, [2, 3]);
    assert_eq!(receipt.events, None, "the event range is not recoverable");
    assert_eq!(payloads(&h.events(&t).await, "CUSTOM").len(), 1);
    let rows = h.base.model_calls(&r.run_ref()).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].id, rows[1].id), (input.model_call_id, summary));
    assert_eq!(rows[0].purpose, ModelCallPurpose::Step);
    assert_eq!(rows[1].purpose, ModelCallPurpose::Compaction);
    assert!(rows.iter().all(|row| row.finished_at.is_some()));

    let expected: Vec<_> = methods
        .into_iter()
        .zip(1..)
        .flat_map(|(method, write_seq)| {
            [(
                method,
                Fence {
                    attempt: 1,
                    write_seq,
                },
            ); 2]
        })
        .collect();
    assert_eq!(store.fences(&r.run_ref()), expected);
    assert_empty(&store.overlaps());
    hold.release();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
}

/// Two runs in two threads, each having emitted and now held.
async fn two_emitting(h: &Harness) -> ([RunHandle; 2], [Hold; 2]) {
    let mut handles = Vec::new();
    let mut holds = Vec::new();
    for name in ["t1", "t2"] {
        let hold = Hold::new();
        let t = thread(name);
        let handle = started(
            h,
            &t,
            "a",
            vec![
                delta(name),
                Act::Hold(hold.clone()),
                delta("more"),
                end(RunStatus::Succeeded),
            ],
            &hold,
        )
        .await;
        handles.push(handle);
        holds.push(hold);
    }
    (handles.try_into().unwrap(), holds.try_into().unwrap())
}

crate::both!(
    b4_a_lost_reply_on_a_write_cycle_is_not_written_twice,
    threads
);
async fn b4_a_lost_reply_on_a_write_cycle_is_not_written_twice(backend: Backend) {
    let Some(h) = Harness::on(backend, 1).await else {
        return;
    };
    let ([r1, r2], [h1, h2]) = two_emitting(&h).await;
    h.a().store.fault_next("flush_events", Fault::AfterCommit);
    h.a().tick_flush().await;
    let flushes = h.a().store.calls_of("flush_events");
    let batches: Vec<_> = flushes
        .iter()
        .map(|call| (call.runs.len(), call.ok))
        .collect();
    assert_eq!(batches, [(2, false), (1, true), (1, true)]);
    for r in [&r1, &r2] {
        let events = h.events(&r.scope).await;
        assert_gapless(&events);
        let seqs: HashSet<_> = events.iter().map(|event| event.seq).collect();
        assert_eq!(seqs.len(), events.len());
        assert_eq!(payloads(&events, "TEXT_DELTA").len(), 1, "written once");
    }
    // The next writes use the next fence and are applied.
    h1.release();
    h2.release();
    h.wait_status(&r1.run_ref(), RunStatus::Succeeded).await;
    h.wait_status(&r2.run_ref(), RunStatus::Succeeded).await;
    assert_eq!(h.body.log.ended(&r1.run_id), ["finished"]);
    assert_eq!(h.body.log.ended(&r2.run_id), ["finished"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b5_a_write_that_failed_before_the_store_is_made_again() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    h.a().store.fault_next("write_step", Fault::Before);
    h.body.script("a", vec![text("once")]);
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    let writes: Vec<_> = h
        .a()
        .store
        .calls_of("write_step")
        .iter()
        .map(|call| call.ok)
        .collect();
    assert_eq!(writes, [false, true]);
    assert_eq!(h.messages(&t).await.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b6_a_store_that_keeps_failing_stops_the_run_here() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    h.a().store.fault_always("write_step", Fault::Before);
    h.body.script("a", vec![text("never")]);
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_ended(&r.run_ref(), 1).await;
    assert_eq!(h.body.log.ended(&r.run_id), ["lost"]);
    // The first try and three more.
    assert_eq!(h.a().store.count("write_step"), 4);
    let_go(&h).await;
    h.a().store.heal();
    h.body.on_takeover("a", vec![end(RunStatus::Succeeded)]);
    h.advance(Duration::from_secs(17));
    h.b().tick_sweep().await;
    assert_eq!(h.run(&r.run_ref()).await.attempt, 2);
}

crate::both!(
    a_failed_read_after_commit_leaves_the_run_for_takeover,
    threads
);
async fn a_failed_read_after_commit_leaves_the_run_for_takeover(backend: Backend) {
    let Some(h) = Harness::on(backend, 2).await else {
        return;
    };
    let t = thread("failed-read-back");
    let store = &h.a().store;
    store.fault_next("write_step", Fault::AfterCommit);
    // The retry gets AlreadyApplied. Only the read of the committed message fails.
    store.fault_next(
        "messages",
        Fault::Refuse(stonetread_core::ErrorCode::InvalidArgument),
    );
    h.body.script("a", vec![text("committed"), text("never")]);
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    let run = r.run_ref();
    h.wait_ended(&run, 1).await;
    let_go(&h).await;
    assert_eq!(h.body.log.ended(&r.run_id), ["lost"]);
    let writes = store.calls_of("write_step");
    assert_eq!(writes.len(), 2);
    assert_eq!(writes[0].runs, writes[1].runs);
    assert_eq!(store.count("messages"), 1);
    assert_eq!(
        store.count("finish_run"),
        0,
        "a failed read is not a refused write"
    );
    assert_eq!(h.run(&run).await.status, RunStatus::Running);

    h.body.on_takeover("a", vec![end(RunStatus::Succeeded)]);
    h.advance(Duration::from_secs(17));
    h.b().tick_sweep().await;
    h.wait_status(&run, RunStatus::Succeeded).await;
    assert_eq!(h.run(&run).await.attempt, 2);
    let messages = h.messages(&t).await;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].content, "committed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b8_out_of_step_stops_the_run() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    let r = started(
        &h,
        &t,
        "a",
        vec![Act::Hold(hold.clone()), text("mine")],
        &hold,
    )
    .await;
    // A rogue writer of the same attempt. One write would make the owner's next fence one
    // behind, which core W2 reads as AlreadyApplied; two make it out of step (W4).
    let fence = h.run(&r.run_ref()).await.fence();
    assert!(
        h.base
            .begin_step(&r.run_ref(), fence, step(1))
            .await
            .unwrap()
            .is_applied()
    );
    assert!(
        h.base
            .begin_step(&r.run_ref(), fence.next(), step(2))
            .await
            .unwrap()
            .is_applied()
    );
    hold.release();
    h.wait_ended(&r.run_ref(), 1).await;
    assert_eq!(h.body.log.ended(&r.run_id), ["lost"]);
    assert_empty(&h.messages(&t).await);
    let_go(&h).await;
    assert_eq!(h.a().store.count("write_step"), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b9_a_finished_runs_fence_is_lost() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    let r = started(
        &h,
        &t,
        "a",
        vec![delta("x"), Act::Hold(hold.clone())],
        &hold,
    )
    .await;
    let fence = h.run(&r.run_ref()).await.fence();
    let plan = |_: &ThreadMoment| Vec::new();
    let finished = h
        .base
        .finish_run(
            &r.run_ref(),
            fence,
            RunFinish::new(RunStatus::Succeeded),
            &plan,
        )
        .await
        .unwrap();
    assert!(finished.is_applied());
    h.a().tick_flush().await;
    h.wait_ended(&r.run_ref(), 1).await;
    assert_eq!(h.body.log.ended(&r.run_id), ["lost"]);
    let_go(&h).await;
    assert_empty(&payloads(&h.events(&t).await, "TEXT_DELTA"));
}

crate::both!(
    b10_a_deleted_threads_run_stops_and_the_other_runs_go_on,
    threads
);
async fn b10_a_deleted_threads_run_stops_and_the_other_runs_go_on(backend: Backend) {
    let Some(h) = Harness::on(backend, 1).await else {
        return;
    };
    let (t1, t2) = (thread("t1"), thread("t2"));
    let [w1, w1b, w2, w2b] = [Hold::new(), Hold::new(), Hold::new(), Hold::new()];
    let r1 = started(
        &h,
        &t1,
        "a",
        vec![Act::Work(w1.clone()), delta("x1"), Act::Work(w1b.clone())],
        &w1,
    )
    .await;
    let r2 = started(
        &h,
        &t2,
        "a",
        vec![Act::Work(w2.clone()), delta("x2"), Act::Work(w2b.clone())],
        &w2,
    )
    .await;
    h.a().engine.delete_thread(&t1).await.unwrap();
    w1.release();
    w2.release();
    w1b.entered().await;
    w2b.entered().await;
    h.a().store.forget();
    h.a().tick_flush().await;
    let flushes = h.a().store.calls_of("flush_events");
    assert_eq!(flushes.len(), 1, "one cycle, one call");
    assert_eq!(flushes[0].runs.len(), 2);
    assert!(
        payloads(&h.events(&t2).await, "TEXT_DELTA")
            .iter()
            .any(|p| p["delta"] == "x2")
    );
    assert_eq!(h.a().control.held(), [r2.run_ref()]);
    w1b.release();
    w2b.release();
    h.wait_status(&r2.run_ref(), RunStatus::Succeeded).await;
    h.wait_ended(&r1.run_ref(), 1).await;
    assert!(h.base.run(&r1.run_ref()).await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b11_already_applied_never_stops_a_run() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let hold = Hold::new();
    h.a().store.fault_next("write_step", Fault::AfterCommit);
    h.a().store.fault_next("flush_events", Fault::AfterCommit);
    let r = started(
        &h,
        &t,
        "a",
        vec![
            delta("x"),
            Act::Hold(hold.clone()),
            text("then"),
            end(RunStatus::Succeeded),
        ],
        &hold,
    )
    .await;
    h.a().tick_flush().await;
    hold.release();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    assert_eq!(h.body.log.ended(&r.run_id), ["finished"]);
    assert!(
        h.body
            .log
            .entries()
            .iter()
            .all(|entry| entry.outcome != "lost")
    );
}

crate::both!(b12_a_lost_reply_on_finish_is_already_applied, threads);
async fn b12_a_lost_reply_on_finish_is_already_applied(backend: Backend) {
    let Some(h) = Setup::new(1).observer("feed").on(backend).await else {
        return;
    };
    let t = thread("t");
    let hold = Hold::new();
    let r = started(
        &h,
        &t,
        "a",
        vec![Act::Hold(hold.clone()), end(RunStatus::Succeeded)],
        &hold,
    )
    .await;
    let next_hold = Hold::new();
    h.body.script("b", vec![Act::Hold(next_hold.clone())]);
    let queued = h.a().engine.run(ask(&t, "b")).await.unwrap();
    assert_eq!(queued.status, Some(RunStatus::Queued));
    h.a().store.fault_next("finish_run", Fault::AfterCommit);
    hold.release();
    let result = r.wait().await.unwrap();
    assert_eq!(result.outcome, stonetread_core::Outcome::Succeeded);
    next_hold.entered().await;
    assert_eq!(h.run(&queued.run_ref()).await.status, RunStatus::Running);
    wait_until("the observer", || async { h.observer.count() == 1 }).await;
    let finish_calls: Vec<_> = h
        .a()
        .store
        .calls_of("finish_run")
        .iter()
        .map(|call| (call.runs[0].1.unwrap(), call.ok))
        .collect();
    assert_eq!(finish_calls.len(), 2);
    assert_eq!(finish_calls[0].0, finish_calls[1].0, "the same fence");
    let events = h.events(&t).await;
    let finished: Vec<_> = events
        .iter()
        .filter(|event| {
            event.event_type == "RUN_FINISHED" && event.run_id.as_ref() == Some(&r.run_id)
        })
        .collect();
    assert_eq!(finished.len(), 1);
    next_hold.release();
    h.a().engine.observers_delivered().await.unwrap();
    // Told of `a` once, its finish's lost reply notwithstanding; `b` may have finished and been
    // told of too by now.
    let told_of_a = h
        .observer
        .calls()
        .iter()
        .filter(|call| call.run_id == r.run_id)
        .count();
    assert_eq!(told_of_a, 1);
}

/// The run ended failed with `INTERNAL`, and its `RUN_FAILED` says so; it was never taken over.
/// The writer tells the body the run is lost a moment before the lease forgets it.
async fn let_go(h: &Harness) {
    wait_until("the run to be let go", || async {
        h.a().control.held().is_empty()
    })
    .await;
}

async fn failed_internal(h: &Harness, r: &RunHandle) -> String {
    h.wait_status(&r.run_ref(), RunStatus::Failed).await;
    let record = h.run(&r.run_ref()).await;
    let error = record.error.clone().unwrap();
    assert_eq!(error.code(), stonetread_core::ErrorCode::Internal);
    assert_eq!(record.attempt, 1, "no takeover");
    let failed = payloads(&h.events(&r.scope).await, "RUN_FAILED");
    assert_eq!(failed.last().unwrap()["code"], "INTERNAL");
    error.message().to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b13_a_write_the_store_refuses_fails_the_run_with_internal_at_once() {
    let h = Setup::new(1).observer("feed").memory().await;
    let t = thread("t");
    // Core S1: tool calls without an assistant message are refused.
    let wrong = act(|ctx| async move {
        ctx.port
            .write_step(stonetread_core::StepWrite {
                messages: Vec::new(),
                tool_calls: vec![stonetread_core::NewToolCall {
                    tool_call_id: "c1".into(),
                    name: "send".into(),
                    arguments: "{}".into(),
                    runs_on: stonetread_core::RunsOn::Server,
                }],
                events: Vec::new(),
                model_call: None,
            })
            .await?;
        Ok("written".into())
    });
    h.body
        .script("a", vec![delta("not written"), wrong, text("never")]);
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    // No tick: the run ends at once.
    let message = failed_internal(&h, &r).await;
    assert!(
        message.starts_with("a write was refused: INVALID_ARGUMENT: "),
        "{message}"
    );
    assert_eq!(h.body.log.ended(&r.run_id), ["lost"]);
    let events = h.events(&t).await;
    assert_empty(&payloads(&events, "TEXT_DELTA"));
    assert_eq!(
        h.a().store.count("write_step"),
        1,
        "a refused write is not made again"
    );
    h.a().engine.observers_delivered().await.unwrap();
    assert!(matches!(
        h.observer.calls()[0].outcome,
        stonetread_core::Outcome::Failed(_)
    ));
    assert_empty(&h.a().control.held());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b14_a_refused_batch_fails_only_its_run() {
    let h = Harness::memory(1).await;
    let ([r1, r2], [h1, h2]) = two_emitting(&h).await;
    // The cycle's call, then one run's own batch, are refused; the other run's goes in. The
    // two batches are made again side by side, so which one meets the second fault
    // is not fixed.
    h.a().store.fault_next(
        "flush_events",
        Fault::Refuse(stonetread_core::ErrorCode::InvalidArgument),
    );
    h.a().store.fault_next(
        "flush_events",
        Fault::Refuse(stonetread_core::ErrorCode::InvalidArgument),
    );
    h.a().tick_flush().await;
    wait_until("one run to fail", || async {
        h.run(&r1.run_ref()).await.status == RunStatus::Failed
            || h.run(&r2.run_ref()).await.status == RunStatus::Failed
    })
    .await;
    let (failed, going, going_hold, failed_hold) =
        if h.run(&r1.run_ref()).await.status == RunStatus::Failed {
            (&r1, &r2, &h2, &h1)
        } else {
            (&r2, &r1, &h1, &h2)
        };
    failed_internal(&h, failed).await;
    assert_eq!(h.run(&going.run_ref()).await.status, RunStatus::Running);
    let written = payloads(&h.events(&going.scope).await, "TEXT_DELTA");
    assert_eq!(written.len(), 1);
    going_hold.release();
    h.wait_status(&going.run_ref(), RunStatus::Succeeded).await;
    failed_hold.release();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b15_a_refused_finish_is_finished_again_failed_with_internal() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    h.a().store.fault_next(
        "finish_run",
        Fault::Refuse(stonetread_core::ErrorCode::InvalidArgument),
    );
    h.body.script("a", vec![text("an answer")]);
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    let message = failed_internal(&h, &r).await;
    assert!(message.contains("refused by the test"), "{message}");
    // The failed status is in the store before the second finish is counted.
    wait_until("both finishes to be counted", || async {
        h.a().store.count("finish_run") == 2
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b16_a_refused_internal_finish_leaves_the_run_to_its_lease() {
    let h = Harness::memory(2).await;
    let t = thread("t");
    h.a().store.fault_always(
        "finish_run",
        Fault::Refuse(stonetread_core::ErrorCode::InvalidArgument),
    );
    h.body.script("a", vec![text("an answer")]);
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    wait_until("both finishes", || async {
        h.a().store.count("finish_run") == 2
    })
    .await;
    wait_until("the run to be let go", || async {
        h.a().control.held().is_empty()
    })
    .await;
    assert_eq!(h.run(&r.run_ref()).await.status, RunStatus::Running);
    h.a().store.heal();
    h.advance(Duration::from_secs(17));
    h.b().tick_sweep().await;
    assert_eq!(h.run(&r.run_ref()).await.attempt, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn b17_a_failure_without_an_error_is_internal() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    h.body.script("a", vec![end(RunStatus::Failed)]);
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    let message = failed_internal(&h, &r).await;
    assert_eq!(message, "the run failed without saying why");
}

crate::both!(
    a_timed_out_commit_reply_recovers_without_repeating_its_messages,
    threads
);
async fn a_timed_out_commit_reply_recovers_without_repeating_its_messages(backend: Backend) {
    let Some(h) = Setup::new(1)
        .settings(|settings| settings.worker.store_write_timeout = Duration::from_millis(200))
        .on(backend)
        .await
    else {
        return;
    };
    let t = thread("timed-out-after-commit");
    h.a()
        .store
        .fault_next("write_step", Fault::HoldReply(Hold::new()));
    h.body.script("a", vec![text("once"), text("next")]);
    let r = h.a().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_status(&r.run_ref(), RunStatus::Succeeded).await;
    let messages: Vec<_> = h
        .messages(&t)
        .await
        .into_iter()
        .map(|m| m.message.content)
        .collect();
    assert_eq!(messages, ["once", "next"]);
    let status = h.a().engine.worker_status().await.unwrap();
    assert!(status.ready);
    assert_eq!((status.write_retries, status.write_timeouts), (1, 1));
}

crate::both!(
    a_longer_retry_window_recovers_the_same_write_after_a_store_outage,
    threads
);
async fn a_longer_retry_window_recovers_the_same_write_after_a_store_outage(backend: Backend) {
    let Some(h) = Setup::new(1)
        .settings(|settings| settings.worker.store_retry_for = Some(Duration::from_secs(6)))
        .on(backend)
        .await
    else {
        return;
    };
    let t = thread("store-outage");
    for _ in 0..4 {
        h.a().store.fault_next("write_step", Fault::Before);
    }
    // When the store comes back the first successful commit loses its response as well.
    h.a().store.fault_next("write_step", Fault::AfterCommit);
    h.body.script("a", vec![text("saved once")]);
    let handle = h.a().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_status(&handle.run_ref(), RunStatus::Succeeded).await;
    let attempts = h.a().store.calls_of("write_step");
    assert_eq!(attempts.len(), 6);
    assert!(attempts[4].started.duration_since(attempts[0].started) >= Duration::from_secs(1));
    assert!(attempts.iter().all(|call| call.runs == attempts[0].runs));
    let messages = h.messages(&t).await;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].message.content, "saved once");
    let status = h.a().engine.worker_status().await.unwrap();
    assert!(status.ready);
    assert_eq!(status.write_retries, 5);
}

#[tokio::test]
async fn an_unconfirmed_commit_at_the_retry_deadline_stops_new_claims() {
    let h = Setup::new(1)
        .auto()
        .settings(|settings| {
            settings.worker.store_write_timeout = Duration::from_millis(50);
            settings.worker.store_retry_for = Some(Duration::from_millis(100));
        })
        .memory()
        .await;
    h.a()
        .store
        .fault_always("write_step", Fault::HoldReply(Hold::new()));
    let t = thread("timed-out-commit");
    h.body.script("a", vec![text("one")]);
    let handle = h.a().engine.run(ask(&t, "a")).await.unwrap();
    wait_until(
        "the worker to exit readiness after its bounded retry",
        || async { !h.a().engine.is_ready() },
    )
    .await;
    assert_eq!(
        handle.wait().await.unwrap_err().code(),
        stonetread_core::ErrorCode::ShutDown
    );
    let messages = h.messages(&t).await;
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].message.content, "one");
    let status = h.a().engine.worker_status().await.unwrap();
    assert!(status.write_timeouts >= 1);
    assert!(status.write_retries <= 1);
}
