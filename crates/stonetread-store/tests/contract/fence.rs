//! W1 to W7: the write check (storage.md "쓰기 확인").

use std::time::Duration;

use serde_json::json;
use stonetread_core::{
    CancelTarget, ErrorCode, EventBatch, Fence, Fenced, GrantLookup, GrantQuery, Message,
    NewCompaction, NewGrant, RunStatus, StepWrite, ThreadId,
};

use super::Harness;
use super::build::{
    AGENT, CLIENT_TOOL_TIMEOUT, KIM, LEASE, LEE, OTHER_AGENT, POD_2, Recorder, Writer, approval,
    by_gate, draft, events, finish, input, messages, model_call, new_run, none, posted, queued,
    quiet, result, run, run_ref, running, said, start_by, thread,
};

async fn write_seq(h: &Harness) -> u32 {
    run(h, "t-1", "r-1").await.write_seq
}

/// W1: a write with the run's current fence happens and raises `write_seq` by one. Check
/// group 5 (the fence).
pub async fn w1_a_write_with_the_current_fence_is_applied_and_raises_write_seq(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let before = write_seq(h).await;
    let range = writer
        .flush(&*h.store, vec![draft("TEXT_MESSAGE_START")])
        .await;
    assert_eq!(range.first_seq, range.last_seq);
    assert_eq!(write_seq(h).await, before + 1);
    assert_eq!(writer.fence.write_seq, before + 1);
}

/// W1: every method that takes a fence raises `write_seq` by one when it is applied.
pub async fn w1_every_fenced_write_raises_write_seq_by_one(h: &Harness) {
    let store = &*h.store;
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let mut expected = write_seq(h).await;
    let mut check = async |what: &str| {
        expected += 1;
        assert_eq!(write_seq(h).await, expected, "after {what}");
    };
    writer.prepare(store, Vec::new()).await;
    check("prepare_run").await;
    writer.begin_step(store, 1, true).await;
    check("begin_step").await;
    writer
        .call(store, "a-1", &["call-1", "call-2", "call-3"])
        .await;
    check("write_step").await;
    writer.start_calls(store, vec![by_gate("call-1")]).await;
    check("start_tool_calls").await;
    writer
        .update_calls(
            store,
            vec![result(
                "call-1",
                &[stonetread_core::ToolCallStatus::Running],
                stonetread_core::ToolCallStatus::Succeeded,
            )],
        )
        .await;
    check("update_tool_calls").await;
    writer.post(store, posted("call-2", 1)).await;
    check("post_question").await;
    writer
        .park(store, vec![super::build::subagent("call-3")])
        .await;
    check("park_subagents").await;
    writer.flush(store, vec![draft("TEXT_MESSAGE_START")]).await;
    check("flush_events").await;
    let compaction = NewCompaction {
        agent: AGENT.into(),
        through_seq: 1,
        summary: "요약".into(),
        detail: json!({}),
        model_call: None,
    };
    let saved = store
        .save_compaction(&writer.run, writer.fence, compaction)
        .await
        .unwrap();
    assert_eq!(saved, Fenced::Applied(()));
    writer.fence = writer.fence.next();
    check("save_compaction").await;
    writer.finish(store, finish(RunStatus::Succeeded)).await;
    check("finish_run").await;
}

/// W2: the same write made again with the same fence writes nothing and is
/// `AlreadyApplied`. Check group 5 (the fence).
pub async fn w2_the_same_write_again_is_already_applied_and_writes_nothing(h: &Harness) {
    let writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let batch = || EventBatch {
        run: writer.run.clone(),
        fence: writer.fence,
        events: vec![draft("TEXT_MESSAGE_START")],
    };
    let first = h.store.flush_events(vec![batch()]).await.unwrap();
    assert!(first[0].is_applied());
    let count = events(h, "t-1").await.len();
    let again = h.store.flush_events(vec![batch()]).await.unwrap();
    assert_eq!(again, vec![Fenced::AlreadyApplied]);
    assert_eq!(events(h, "t-1").await.len(), count);
    assert_eq!(write_seq(h).await, writer.fence.write_seq + 1);
}

/// W2: a step written again with the same fence stores its messages and calls once.
pub async fn w2_a_repeated_step_stores_its_messages_once(h: &Harness) {
    let writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let step =
        || super::build::step_with_calls("a-1", &["call-1"], stonetread_core::RunsOn::Server);
    let first = h
        .store
        .write_step(&writer.run, writer.fence, step())
        .await
        .unwrap();
    assert!(first.is_applied());
    let again = h
        .store
        .write_step(&writer.run, writer.fence, step())
        .await
        .unwrap();
    assert_eq!(again, Fenced::AlreadyApplied);
    assert_eq!(messages(h, "t-1").await.len(), 1);
    let calls = h
        .store
        .tool_calls(&stonetread_core::ToolCallQuery::new("t-1"))
        .await
        .unwrap();
    assert_eq!(calls.len(), 1);
}

/// W2: a finish written again with the same fence is `AlreadyApplied`, though the run is no
/// longer running; an older fence is `Lost`.
pub async fn w2_a_finish_written_again_is_already_applied(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer
        .flush(&*h.store, vec![draft("TEXT_MESSAGE_START")])
        .await;
    let older = Fence {
        attempt: writer.fence.attempt,
        write_seq: writer.fence.write_seq - 1,
    };
    let fence = writer.fence;
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    let count = events(h, "t-1").await.len();
    let again = h
        .store
        .finish_run(
            &writer.run,
            fence,
            finish(RunStatus::Succeeded),
            &super::build::run_finished,
        )
        .await
        .unwrap();
    assert_eq!(again, Fenced::AlreadyApplied);
    let stale = h
        .store
        .finish_run(
            &writer.run,
            older,
            finish(RunStatus::Failed),
            &super::build::run_finished,
        )
        .await
        .unwrap();
    assert_eq!(stale, Fenced::Lost);
    assert_eq!(events(h, "t-1").await.len(), count);
    assert_eq!(run(h, "t-1", "r-1").await.status, RunStatus::Succeeded);
}

/// W3: after a takeover the old owner's fence is `Lost` and changes nothing; the new owner's
/// writes are applied. Check group 5 (the fence).
pub async fn w3_after_a_takeover_the_old_fence_is_lost_and_the_new_one_writes(h: &Harness) {
    let mut old = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    old.flush(&*h.store, vec![draft("TEXT_MESSAGE_START")])
        .await;
    h.advance(LEASE + Duration::from_secs(1));
    let second = h.second.clone();
    let taken = second
        .take_over(&old.run, POD_2, LEASE)
        .await
        .unwrap()
        .unwrap();
    let mut new = Writer::of(&taken);

    let count = events(h, "t-1").await.len();
    let lost = h
        .store
        .flush_events(vec![EventBatch {
            run: old.run.clone(),
            fence: old.fence,
            events: vec![draft("TEXT_MESSAGE_CONTENT")],
        }])
        .await
        .unwrap();
    assert_eq!(lost, vec![Fenced::Lost]);
    let step = StepWrite {
        messages: vec![Message::assistant("늦은 답").id("a-old")],
        tool_calls: Vec::new(),
        events: Vec::new(),
        model_call: None,
    };
    assert_eq!(
        h.store.write_step(&old.run, old.fence, step).await.unwrap(),
        Fenced::Lost
    );
    assert_eq!(events(h, "t-1").await.len(), count);
    none(&messages(h, "t-1").await);
    new.flush(&*second, vec![draft("TEXT_MESSAGE_CONTENT")])
        .await;
    assert_eq!(write_seq(h).await, new.fence.write_seq);
}

/// W3: a finished run gives `Lost`.
pub async fn w3_a_finished_run_gives_lost(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    let late = h
        .store
        .flush_events(vec![EventBatch {
            run: writer.run.clone(),
            fence: writer.fence,
            events: vec![draft("CUSTOM")],
        }])
        .await
        .unwrap();
    assert_eq!(late, vec![Fenced::Lost]);
}

/// W1, K3: what `flush_events` writes comes back unchanged, whatever text it holds: quotes,
/// backslashes, NUL, line breaks, Korean and an emoji, in keys and in values.
pub async fn w1_a_flushed_payload_comes_back_unchanged(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let odd = "it's \"quoted\" \\ back\\slash \u{0} nul\nline 끝 🎉 '; DROP TABLE st_events; --";
    let payload = serde_json::json!({
        "delta": odd,
        odd: [odd, 0, null, true, 1.5],
        "nested": { "x": odd },
    });
    let draft = stonetread_core::EventDraft::new("TEXT_MESSAGE_CONTENT", payload.clone());
    let range = writer.flush(&*h.store, vec![draft]).await;

    let back = h
        .store
        .events(
            &thread("t-1"),
            range.first_seq - 1,
            Some(range.last_seq),
            10,
        )
        .await
        .unwrap();
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].event_type, "TEXT_MESSAGE_CONTENT");
    assert_eq!(back[0].payload, payload);
}

/// W4: any other mismatch is `OutOfStep` and changes nothing, a fence at `u32::MAX` included
/// (one ahead of it is no number).
pub async fn w4_any_other_mismatch_is_out_of_step(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer
        .flush(&*h.store, vec![draft("TEXT_MESSAGE_START")])
        .await;
    writer
        .flush(&*h.store, vec![draft("TEXT_MESSAGE_CONTENT")])
        .await;
    let count = events(h, "t-1").await.len();
    for write_seq in [0, writer.fence.write_seq + 1, u32::MAX] {
        let fence = Fence {
            attempt: writer.fence.attempt,
            write_seq,
        };
        let out = h
            .store
            .flush_events(vec![EventBatch {
                run: writer.run.clone(),
                fence,
                events: vec![draft("CUSTOM")],
            }])
            .await
            .unwrap();
        assert_eq!(out, vec![Fenced::OutOfStep], "write_seq {write_seq}");
    }
    assert_eq!(events(h, "t-1").await.len(), count);
    assert_eq!(write_seq(h).await, writer.fence.write_seq);
}

/// W5: methods without a fence never change a run's `write_seq`. Check group 24 (the thread
/// row says which run runs).
pub async fn w5_methods_without_a_fence_never_change_write_seq(h: &Harness) {
    let recorder = Recorder::default();
    let plan = recorder.news();
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-1", &["call-1"]).await;
    let mut asked = posted("call-1", 1);
    asked.question.expires_in = Some(Duration::from_secs(1));
    writer.post(&*h.store, asked).await;
    let before = write_seq(h).await;

    let mut request = new_run("t-1", "r-2", OTHER_AGENT, Some(LEE));
    request.messages.push(said("m-1", "안녕"));
    h.store.request_run(request, &plan).await.unwrap();
    let mut sent = input("t-1", LEE);
    sent.messages.push(said("m-2", "또"));
    h.store.record_input(sent, &plan).await.unwrap();
    h.store
        .cancel(
            CancelTarget::Run(run_ref("t-1", "r-2")),
            CLIENT_TOOL_TIMEOUT,
            &plan,
        )
        .await
        .unwrap();
    h.advance(Duration::from_secs(2));
    let expired = h
        .store
        .expire_question(
            &thread("t-1"),
            &"call-1:q1".into(),
            super::build::CLIENT_TOOL_TIMEOUT,
            &plan,
        )
        .await
        .unwrap();
    assert!(expired.is_some());
    h.store
        .prune_events(&thread("t-1"), Duration::from_secs(0), 100)
        .await
        .unwrap();
    let grant = h
        .store
        .put_grant(
            NewGrant::new(AGENT, "mail.send")
                .requested_by(KIM)
                .thread(&ThreadId::from("t-1"))
                .granted_by(KIM),
        )
        .await
        .unwrap();
    h.store
        .find_grant(&GrantLookup {
            agent_instance: None,
            agent: AGENT.into(),
            key: "mail.send".into(),
            account: None,
            account_owner: None,
            target: None,
            requested_by: Some(KIM.into()),
            scope: thread("t-1"),
        })
        .await
        .unwrap();
    h.store.grants(&GrantQuery::new()).await.unwrap();
    h.store.revoke_grant(grant.id, &KIM.into()).await.unwrap();
    h.store.due_observers(10).await.unwrap();
    h.store.undelivered_observers().await.unwrap();

    assert_eq!(write_seq(h).await, before);
    assert!(
        recorder
            .moments()
            .iter()
            .all(|moment| moment.running_run == Some("r-1".into()))
    );
    writer
        .flush(&*h.store, vec![draft("TEXT_MESSAGE_START")])
        .await;
}

/// W5: queued rows that R3, C1, C2 and B2 change keep `write_seq` 0, and cancelling the
/// running run leaves its `write_seq` as its writer holds it.
pub async fn w5_queued_rows_and_a_cancelled_run_keep_their_write_seq(h: &Harness) {
    super::build::ended_on(h, "t-1", "r-0", Some(KIM), "call-1", approval("call-1")).await;
    queued(h, "t-1", "r-2", AGENT, Some(KIM)).await;
    // R3: r-3 is absorbed into r-2, which takes its skill.
    let mut absorbed = new_run("t-1", "r-3", AGENT, Some(KIM));
    absorbed.request.skills = vec!["deploy".into()];
    h.store.request_run(absorbed, &quiet).await.unwrap();
    // C2: r-4 waits for the asking run, and moves to wait for its carrier.
    let mut after = new_run("t-1", "r-4", OTHER_AGENT, Some(LEE));
    after.starts_after = Some("r-0".into());
    h.store.request_run(after, &quiet).await.unwrap();
    // C1: the answer picks r-2 to carry r-0's step on.
    h.store
        .record_input(
            super::build::answering("t-1", KIM, vec![stonetread_core::Answer::approve("call-1")]),
            &quiet,
        )
        .await
        .unwrap();
    assert_eq!(run(h, "t-1", "r-2").await.continues, Some("r-0".into()));
    assert_eq!(run(h, "t-1", "r-4").await.starts_after, Some("r-2".into()));
    // B2: r-2 runs and merges r-5.
    let mut writer = super::build::start(h, "t-1", "r-2").await;
    queued(h, "t-1", "r-5", AGENT, Some(KIM)).await;
    writer.begin_step(&*h.store, 1, true).await;
    assert_eq!(run(h, "t-1", "r-5").await.status, RunStatus::Merged);
    h.store
        .cancel(
            CancelTarget::Run(run_ref("t-1", "r-2")),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();

    for untouched in ["r-3", "r-4", "r-5"] {
        assert_eq!(run(h, "t-1", untouched).await.write_seq, 0, "{untouched}");
    }
    let carrier = run(h, "t-1", "r-2").await;
    assert!(carrier.cancel_requested_at.is_some());
    assert_eq!(carrier.write_seq, writer.fence.write_seq);
}

/// W6: `flush_events` judges each batch on its own; one that is not applied writes nothing
/// and does not undo the others. (A call that fails half-way cannot be caused through the
/// trait; MySQL's tests cover the rollback.)
pub async fn w6_each_batch_is_judged_on_its_own(h: &Harness) {
    let first = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let second = running(h, "t-2", "r-1", AGENT, Some(KIM)).await;
    let stale = Fence {
        attempt: second.fence.attempt,
        write_seq: second.fence.write_seq + 3,
    };
    let out = h
        .store
        .flush_events(vec![
            EventBatch {
                run: first.run.clone(),
                fence: first.fence,
                events: vec![draft("TEXT_MESSAGE_START"), draft("TEXT_MESSAGE_CONTENT")],
            },
            EventBatch {
                run: second.run.clone(),
                fence: stale,
                events: vec![draft("TEXT_MESSAGE_START")],
            },
            EventBatch {
                run: run_ref("t-3", "r-1"),
                fence: first.fence,
                events: vec![draft("TEXT_MESSAGE_START")],
            },
        ])
        .await
        .unwrap();

    assert!(
        matches!(out[0], Fenced::Applied(range) if range.first_seq == 2 && range.last_seq == 3)
    );
    assert_eq!(out[1], Fenced::OutOfStep);
    assert_eq!(out[2], Fenced::Lost);
    assert_eq!(events(h, "t-1").await.len(), 3);
    assert_eq!(events(h, "t-2").await.len(), 1);
    assert_eq!(run(h, "t-2", "r-1").await.write_seq, second.fence.write_seq);
}

/// W7: a fenced write for a run whose thread was purged is `Lost`.
pub async fn w7_a_write_for_a_purged_run_is_lost(h: &Harness) {
    let writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    h.store.delete_thread(&thread("t-1"), &quiet).await.unwrap();
    super::build::purge_all(h, "t-1", 2).await;
    let out = h
        .store
        .flush_events(vec![EventBatch {
            run: writer.run.clone(),
            fence: writer.fence,
            events: vec![draft("TEXT_MESSAGE_START")],
        }])
        .await
        .unwrap();
    assert_eq!(out, vec![Fenced::Lost]);
    let step = h
        .store
        .begin_step(
            &writer.run,
            writer.fence,
            stonetread_core::StepStart {
                merge_queued: false,
                model_call: model_call(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(step, Fenced::Lost);
}

/// W7: starting, taking over or stopping an unknown run is `RUN_NOT_FOUND`.
pub async fn w7_starting_taking_over_or_stopping_an_unknown_run_is_run_not_found(h: &Harness) {
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let unknown = run_ref("t-1", "r-404");
    let refused = h
        .store
        .start_run(&unknown, start_by(POD_2))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::RunNotFound);
    let refused = h.store.take_over(&unknown, POD_2, LEASE).await.unwrap_err();
    assert_eq!(refused.code(), ErrorCode::RunNotFound);
    let refused = h
        .store
        .cancel(
            CancelTarget::Run(unknown.clone()),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::RunNotFound);
}

/// W6: a batch without events refuses the whole call, and nothing of any batch is written.
pub async fn w6_a_batch_without_events_refuses_the_whole_call(h: &Harness) {
    let first = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let second = running(h, "t-2", "r-1", AGENT, Some(KIM)).await;
    let refused = h
        .store
        .flush_events(vec![
            EventBatch {
                run: first.run.clone(),
                fence: first.fence,
                events: vec![draft("TEXT_MESSAGE_START")],
            },
            EventBatch {
                run: second.run.clone(),
                fence: second.fence,
                events: Vec::new(),
            },
        ])
        .await
        .unwrap_err();

    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert_eq!(events(h, "t-1").await.len(), 1);
    assert_eq!(run(h, "t-1", "r-1").await.write_seq, first.fence.write_seq);
}
