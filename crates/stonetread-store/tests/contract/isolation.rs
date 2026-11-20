//! Identity is `(ExecutionScope, X)`: the same run, call and question ids in two threads, and every
//! keyed method used on one of them leaves the other alone.

use std::time::Duration;

use stonetread_core::{
    Answer, ClientToolResult, NewQuestion, QuestionStatus, Release, RunFinish, RunStatus,
    ToolCallStatus,
};

use super::Harness;
use super::build::{
    AGENT, CLIENT_TOOL_TIMEOUT, KIM, LEASE, OBSERVER_HOLD, POD_2, answering, approval, by_gate,
    call_of, client_tool, ending_on, events, finish, messages, none, purge_all, question_of,
    questions, queued, queued_runs, quiet, result, run, run_ref, running, runs, start, thread,
};

const BOTH: [&str; 2] = ["t-1", "t-2"];

/// The same run in each thread: `r-1` made calls 1 to 3 and ended on an approval for call-1,
/// a client tool call-2, and an approval for call-3 that expires in a minute.
async fn ended_on_three(h: &Harness) {
    for id in BOTH {
        let mut writer = running(h, id, "r-1", AGENT, Some(KIM)).await;
        writer
            .call(&*h.store, "a-1", &["call-1", "call-2", "call-3"])
            .await;
        let expiring = NewQuestion {
            expires_in: Some(Duration::from_secs(60)),
            ..approval("call-3")
        };
        writer
            .finish(
                &*h.store,
                ending_on(vec![approval("call-1"), client_tool("call-2"), expiring]),
            )
            .await;
    }
}

/// A3, A6, X2: an answer, a client result and an expiry in t-1 change nothing in t-2.
pub async fn isolation_answers_results_and_expiries_stay_in_their_thread(h: &Harness) {
    ended_on_three(h).await;
    let messages_before = messages(h, "t-2").await.len();
    let mut sent = answering("t-1", KIM, vec![Answer::approve("call-1")]);
    sent.tool_results
        .push(ClientToolResult::new("call-2", "맑음"));
    h.store.record_input(sent, &quiet).await.unwrap();
    h.advance(Duration::from_secs(61));
    h.store
        .expire_question(
            &thread("t-1"),
            &"call-3".into(),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap()
        .unwrap();

    assert_eq!(
        call_of(h, "t-1", "call-1").await.status,
        ToolCallStatus::Approved
    );
    for (call, status) in [
        ("call-1", ToolCallStatus::AwaitingApproval),
        ("call-2", ToolCallStatus::AwaitingClient),
        ("call-3", ToolCallStatus::AwaitingApproval),
    ] {
        let kept = call_of(h, "t-2", call).await;
        assert_eq!((kept.status, kept.result_seq), (status, None), "{call}");
        assert_eq!(
            question_of(h, "t-2", call).await.status,
            QuestionStatus::Pending,
            "{call}"
        );
    }
    assert_eq!(messages(h, "t-2").await.len(), messages_before);
    none(&queued_runs(h, "t-2").await);
}

/// S2, S5, V1, V3: call writes and observer rows in t-1 change nothing in t-2, where the same
/// keys are.
pub async fn isolation_call_writes_and_observers_stay_in_their_thread(h: &Harness) {
    let mut writers = Vec::new();
    for id in BOTH {
        let mut writer = running(h, id, "r-1", AGENT, Some(KIM)).await;
        writer.call(&*h.store, "a-1", &["call-1"]).await;
        writers.push(writer);
    }
    writers[0]
        .start_calls(&*h.store, vec![by_gate("call-1")])
        .await;
    writers[0]
        .update_calls(
            &*h.store,
            vec![result(
                "call-1",
                &[ToolCallStatus::Running],
                ToolCallStatus::Succeeded,
            )],
        )
        .await;
    let kept = call_of(h, "t-2", "call-1").await;
    assert_eq!(
        (kept.status, kept.result_seq),
        (ToolCallStatus::Pending, None)
    );
    assert_eq!(kept.started_at, None);

    // Observers: the same run key and observer in both threads.
    for writer in &mut writers {
        let done = RunFinish {
            observers: vec!["feed".into()],
            ..finish(RunStatus::Succeeded)
        };
        writer.finish(&*h.store, done).await;
    }
    h.advance(OBSERVER_HOLD + Duration::from_secs(1));
    let first = run_ref("t-1", "r-1");
    assert!(
        h.store
            .claim_observer(&first, "feed", Duration::from_secs(60))
            .await
            .unwrap()
    );
    h.store
        .observer_failed(&first, "feed", "timeout", None)
        .await
        .unwrap();
    let due = h.store.due_observers(10).await.unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(
        (due[0].run.clone(), due[0].attempt),
        (run_ref("t-2", "r-1"), 0)
    );
    h.store.observer_delivered(&first, "feed").await.unwrap();
    assert_eq!(h.store.undelivered_observers().await.unwrap(), 1);
}

/// O6, O7, O8: takeovers, renewals and releases in t-1 change nothing in t-2, where the same
/// run key has the same owner and attempt; the hand-over mark is t-1's only.
pub async fn isolation_leases_stay_in_their_thread(h: &Harness) {
    for id in BOTH {
        queued(h, id, "r-2", AGENT, Some(KIM)).await;
        start(h, id, "r-2").await;
    }
    h.advance(LEASE + Duration::from_secs(1));
    for id in BOTH {
        let taken = h
            .store
            .take_over(&run_ref(id, "r-2"), POD_2, LEASE)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(taken.attempt, 2);
    }
    let held = run(h, "t-2", "r-2").await.lease_until;
    h.advance(Duration::from_secs(5));
    h.store
        .renew_leases(POD_2, &[(run_ref("t-1", "r-2"), 2)], LEASE)
        .await
        .unwrap();
    h.store
        .release_run(&run_ref("t-1", "r-2"), POD_2, 2, Release::HandOver)
        .await
        .unwrap();
    let other = run(h, "t-2", "r-2").await;
    assert_eq!(
        (
            other.lease_owner.as_deref(),
            other.attempt,
            other.lease_until
        ),
        (Some(POD_2), 2, held)
    );
    assert_ne!(run(h, "t-1", "r-2").await.lease_until, held);
    // The hand-over mark is t-1's only: after both leases lapse, t-2's takeover counts.
    h.advance(LEASE + Duration::from_secs(1));
    let counts: Vec<u32> = {
        let mut counts = Vec::new();
        for id in BOTH {
            let taken = h
                .store
                .take_over(&run_ref(id, "r-2"), POD_2, LEASE)
                .await
                .unwrap()
                .unwrap();
            counts.push(taken.failed_attempts);
        }
        counts
    };
    assert_eq!(counts, [1, 2]);
}

/// B2: a queued run of the same agent and requester in another thread is never merged.
pub async fn isolation_b2_never_merges_a_run_of_another_thread(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    queued(h, "t-2", "r-2", AGENT, Some(KIM)).await;
    let step = writer.begin_step(&*h.store, 1, true).await;

    none(&step.merged);
    assert_eq!(run(h, "t-2", "r-2").await.status, RunStatus::Queued);
}

/// E1 and D1: pruning and purging one thread leave the other's rows alone.
pub async fn isolation_e1_and_d1_touch_one_thread_only(h: &Harness) {
    for id in BOTH {
        let mut writer = running(h, id, "r-1", AGENT, Some(KIM)).await;
        writer.call(&*h.store, "a-1", &["call-1"]).await;
        let done = RunFinish {
            observers: vec!["feed".into()],
            ..ending_on(vec![approval("call-1")])
        };
        writer.finish(&*h.store, done).await;
    }
    let events_before = events(h, "t-2").await.len();
    h.advance(Duration::from_hours(48));
    h.store
        .prune_events(&thread("t-1"), Duration::from_hours(1), 100)
        .await
        .unwrap();
    assert_eq!(events(h, "t-2").await.len(), events_before);
    h.store.delete_thread(&thread("t-1"), &quiet).await.unwrap();
    purge_all(h, "t-1", 3).await;

    assert_eq!(messages(h, "t-2").await.len(), 1);
    assert_eq!(runs(h, "t-2").await.len(), 1);
    assert_eq!(questions(h, "t-2").await.len(), 1);
    assert_eq!(
        call_of(h, "t-2", "call-1").await.status,
        ToolCallStatus::AwaitingApproval
    );
    assert_eq!(h.store.undelivered_observers().await.unwrap(), 1);
}
