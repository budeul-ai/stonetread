//! V1 to V3 (the observer outbox), E1 and E2 (pruning events), D1 (deleting a thread).

use std::time::Duration;

use serde_json::json;
use stonetread_core::{
    Answer, ErrorCode, GrantQuery, NewCompaction, NewGrant, RunFinish, RunStatus, StartOutcome,
    ThreadId,
};

use super::Harness;
use super::build::{
    AGENT, KIM, OBSERVER_HOLD, OTHER_AGENT, POD_1, Recorder, Writer, all_messages, answering,
    approval, draft, ended_on, events, finish, input, messages, new_run, none, questions, queued,
    quiet, run, run_ref, running, runs, said, start_by, thread,
};

const DAY: Duration = Duration::from_hours(24);

/// A run in t-1 that finished with observer rows for `feed` and `memory`.
async fn finished_with_observers(h: &Harness) -> Writer {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let done = RunFinish {
        observers: vec!["feed".into(), "memory".into()],
        ..finish(RunStatus::Succeeded)
    };
    writer.finish(&*h.store, done).await;
    writer
}

/// V1: the rows whose `next_attempt_at` has come are due. Check group 11 (due observer rows).
pub async fn v1_due_observers_lists_rows_whose_time_has_come(h: &Harness) {
    let writer = finished_with_observers(h).await;
    none(&h.store.due_observers(10).await.unwrap());
    h.advance(OBSERVER_HOLD + Duration::from_secs(1));
    let due = h.store.due_observers(10).await.unwrap();

    let mut names: Vec<&str> = due.iter().map(|row| row.observer.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, vec!["feed", "memory"]);
    assert!(
        due.iter()
            .all(|row| row.run == writer.run && row.attempt == 0)
    );
    // The eligible row comes after "feed". A filter applied to the first page of
    // all due rows would miss it.
    h.store
        .observer_failed(
            &writer.run,
            "memory",
            "try later",
            Some(Duration::from_secs(1)),
        )
        .await
        .unwrap();
    h.advance(Duration::from_secs(2));
    let rows = h
        .store
        .due_observers_for(&["memory".into(), "other".into()], 1)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].observer, "memory");
    none(&h.store.due_observers_for(&[], 1).await.unwrap());
}

/// V1, V3: an abandoned row is never due again, and is not counted as undelivered.
pub async fn v1_an_abandoned_row_is_never_due(h: &Harness) {
    let writer = finished_with_observers(h).await;
    h.store
        .observer_failed(&writer.run, "feed", "the feed is down", None)
        .await
        .unwrap();
    h.advance(OBSERVER_HOLD + Duration::from_secs(1));

    let due = h.store.due_observers(10).await.unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].observer, "memory");
    assert_eq!(h.store.undelivered_observers().await.unwrap(), 1);
}

/// V2: `observers_untried` is true while a finished run of the thread has a row never tried
/// and not abandoned.
pub async fn v2_observers_untried_while_a_row_was_never_tried(h: &Harness) {
    let writer = finished_with_observers(h).await;
    let untried = async || {
        h.store
            .thread_activity(&thread("t-1"))
            .await
            .unwrap()
            .observers_untried
    };
    assert!(untried().await);
    h.store
        .observer_delivered(&writer.run, "feed")
        .await
        .unwrap();
    assert!(untried().await);
    h.store
        .observer_failed(
            &writer.run,
            "memory",
            "timeout",
            Some(Duration::from_secs(60)),
        )
        .await
        .unwrap();
    assert!(!untried().await);
}

/// V3: of two processes that claim a due row, one gets it; it is due again once the hold
/// passes.
pub async fn v3_of_two_processes_one_claims_a_due_row(h: &Harness) {
    let writer = finished_with_observers(h).await;
    assert!(
        !h.store
            .claim_observer(&writer.run, "feed", OBSERVER_HOLD)
            .await
            .unwrap()
    );
    h.advance(OBSERVER_HOLD + Duration::from_secs(1));
    let first = h
        .store
        .claim_observer(&writer.run, "feed", OBSERVER_HOLD)
        .await
        .unwrap();
    let second = h
        .second
        .clone()
        .claim_observer(&writer.run, "feed", OBSERVER_HOLD)
        .await
        .unwrap();
    assert!(first);
    assert!(!second);
    h.advance(OBSERVER_HOLD + Duration::from_secs(1));
    assert!(
        h.second
            .clone()
            .claim_observer(&writer.run, "feed", OBSERVER_HOLD)
            .await
            .unwrap()
    );
}

/// V3: a delivered row is removed.
pub async fn v3_a_delivered_row_is_removed(h: &Harness) {
    let writer = finished_with_observers(h).await;
    h.store
        .observer_delivered(&writer.run, "feed")
        .await
        .unwrap();
    h.store
        .observer_delivered(&writer.run, "memory")
        .await
        .unwrap();
    h.advance(OBSERVER_HOLD + Duration::from_secs(1));

    assert_eq!(h.store.undelivered_observers().await.unwrap(), 0);
    none(&h.store.due_observers(10).await.unwrap());
}

/// V3: a failed row keeps its error and is tried again later, with its attempt raised; when
/// the tries are over it is abandoned.
pub async fn v3_a_failed_row_is_tried_again_later_or_abandoned(h: &Harness) {
    let writer = finished_with_observers(h).await;
    h.store
        .observer_delivered(&writer.run, "memory")
        .await
        .unwrap();
    h.advance(OBSERVER_HOLD + Duration::from_secs(1));
    h.store
        .observer_failed(
            &writer.run,
            "feed",
            "timeout",
            Some(Duration::from_secs(60)),
        )
        .await
        .unwrap();
    none(&h.store.due_observers(10).await.unwrap());
    h.advance(Duration::from_secs(61));
    let due = h.store.due_observers(10).await.unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].attempt, 1);
    h.store
        .observer_failed(&writer.run, "feed", "timeout", None)
        .await
        .unwrap();
    h.advance(Duration::from_secs(3600));
    none(&h.store.due_observers(10).await.unwrap());
    assert_eq!(h.store.undelivered_observers().await.unwrap(), 0);
}

/// A finished run's two events, then a wrapping run's two (a person's message after it).
async fn old_events(h: &Harness, scope: &str) {
    let mut writer = running(h, scope, "r-1", AGENT, Some(KIM)).await;
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    let recorder = Recorder::default();
    let plan = recorder.news();
    let mut sent = input(scope, KIM);
    sent.messages.push(said("m-1", "고마워"));
    h.store.record_input(sent, &plan).await.unwrap();
}

async fn more_news(h: &Harness, scope: &str, id: &str) {
    let recorder = Recorder::default();
    let plan = recorder.news();
    let mut sent = input(scope, KIM);
    sent.messages.push(said(id, "또"));
    h.store.record_input(sent, &plan).await.unwrap();
}

/// E1: events older than the cut are removed from the oldest kept upward, a wrapping run's as
/// well, and the thread's marker and oldest time move on. Check group 28 (pruning by the
/// oldest event).
pub async fn e1_old_events_are_pruned_from_the_oldest_up(h: &Harness) {
    old_events(h, "t-1").await;
    h.advance(DAY + Duration::from_secs(3600));
    more_news(h, "t-1", "m-2").await;
    let recent = h.store.now().await.unwrap();
    let pruned = h
        .store
        .prune_events(&thread("t-1"), DAY, 100)
        .await
        .unwrap();

    assert_eq!(
        (pruned.pruned_through, pruned.removed, pruned.more),
        (4, 4, false)
    );
    let left: Vec<u64> = events(h, "t-1")
        .await
        .iter()
        .map(|event| event.seq)
        .collect();
    assert_eq!(left, vec![5, 6]);
    let head = h.store.thread(&thread("t-1")).await.unwrap().unwrap();
    assert_eq!(head.last_pruned_event_seq, 4);
    assert!(head.oldest_event_at.unwrap() <= recent);
    assert!(head.oldest_event_at.unwrap() > recent - time::Duration::hours(1));
}

/// E1: the events of the run in progress are never pruned, nor any after its first.
pub async fn e1_the_run_in_progress_keeps_its_events(h: &Harness) {
    let mut first = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    first.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    let mut second = running(h, "t-1", "r-2", OTHER_AGENT, Some(KIM)).await;
    second
        .flush(&*h.store, vec![super::build::draft("TEXT_MESSAGE_START")])
        .await;
    h.advance(DAY + Duration::from_secs(3600));
    let pruned = h
        .store
        .prune_events(&thread("t-1"), DAY, 100)
        .await
        .unwrap();

    assert_eq!(
        (pruned.pruned_through, pruned.removed, pruned.more),
        (2, 2, false)
    );
    let left: Vec<u64> = events(h, "t-1")
        .await
        .iter()
        .map(|event| event.seq)
        .collect();
    assert_eq!(left, vec![3, 4]);
}

/// O1, E1: a run started without events still has `first_event_seq` (where its events
/// begin), so pruning keeps the events it writes later.
pub async fn e1_a_run_started_without_events_keeps_its_events(h: &Harness) {
    let mut before = running(h, "t-1", "r-0", AGENT, Some(KIM)).await;
    before.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let mut quiet_start = start_by(POD_1);
    quiet_start.run_started = Vec::new();
    let StartOutcome::Started(record) = h
        .store
        .start_run(&run_ref("t-1", "r-1"), quiet_start)
        .await
        .unwrap()
    else {
        panic!("r-1 did not start");
    };
    assert_eq!(record.first_event_seq, Some(3));
    let mut writer = Writer::of(&record);
    writer
        .flush(&*h.store, vec![super::build::draft("TEXT_MESSAGE_START")])
        .await;
    h.advance(DAY + Duration::from_secs(3600));
    let pruned = h
        .store
        .prune_events(&thread("t-1"), DAY, 100)
        .await
        .unwrap();

    assert_eq!((pruned.pruned_through, pruned.removed), (2, 2));
    let left: Vec<u64> = events(h, "t-1")
        .await
        .iter()
        .map(|event| event.seq)
        .collect();
    assert_eq!(left, vec![3]);
}

/// E1: at most `max_rows` go at once, and the outcome says when more are left.
pub async fn e1_pruning_stops_at_max_rows_and_says_there_is_more(h: &Harness) {
    old_events(h, "t-1").await;
    h.advance(DAY + Duration::from_secs(3600));
    let first = h.store.prune_events(&thread("t-1"), DAY, 3).await.unwrap();
    let second = h.store.prune_events(&thread("t-1"), DAY, 3).await.unwrap();

    assert_eq!(
        (first.pruned_through, first.removed, first.more),
        (3, 3, true)
    );
    assert_eq!(
        (second.pruned_through, second.removed, second.more),
        (4, 1, false)
    );
}

/// E1: when no event is left the oldest time is none, and the next event written sets it.
pub async fn e1_when_nothing_is_left_the_next_event_sets_the_oldest_time(h: &Harness) {
    old_events(h, "t-1").await;
    h.advance(DAY + Duration::from_secs(3600));
    h.store
        .prune_events(&thread("t-1"), DAY, 100)
        .await
        .unwrap();
    assert_eq!(
        h.store
            .thread(&thread("t-1"))
            .await
            .unwrap()
            .unwrap()
            .oldest_event_at,
        None
    );
    none(&h.store.threads_to_prune(DAY, 10).await.unwrap());
    let before = h.store.now().await.unwrap();
    more_news(h, "t-1", "m-2").await;

    let head = h.store.thread(&thread("t-1")).await.unwrap().unwrap();
    assert!(head.oldest_event_at.unwrap() >= before);
    assert_eq!(head.last_pruned_event_seq, 4);
    let left: Vec<u64> = events(h, "t-1")
        .await
        .iter()
        .map(|event| event.seq)
        .collect();
    assert_eq!(left, vec![5, 6]);
}

/// E2: `threads_to_prune` finds threads by their oldest event. Check group 28 (pruning by the
/// oldest event).
pub async fn e2_threads_to_prune_finds_threads_by_their_oldest_event(h: &Harness) {
    old_events(h, "t-1").await;
    h.advance(DAY + Duration::from_secs(3600));
    old_events(h, "t-2").await;
    queued(h, "t-3", "r-1", AGENT, Some(KIM)).await;

    assert_eq!(
        h.store.threads_to_prune(DAY, 10).await.unwrap(),
        vec![thread("t-1")]
    );
}

/// E2: a thread whose old events all belong to the run in progress is no candidate, since
/// `prune_events` would remove none of them; nor is a thread whose events were all pruned.
pub async fn e2_a_thread_with_nothing_to_prune_is_no_candidate(h: &Harness) {
    let mut long = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    long.flush(&*h.store, vec![super::build::draft("TEXT_MESSAGE_START")])
        .await;
    old_events(h, "t-2").await;
    h.advance(DAY + Duration::from_secs(3600));
    assert_eq!(
        h.store.threads_to_prune(DAY, 10).await.unwrap(),
        vec![thread("t-2")]
    );
    h.store
        .prune_events(&thread("t-2"), DAY, 100)
        .await
        .unwrap();

    none(&h.store.threads_to_prune(DAY, 10).await.unwrap());
}

/// D1, X1: deleting marks the thread, stops it like `cancel(Thread)` and keeps its row. Check
/// group 16 (deleted thread).
pub async fn d1_delete_marks_and_stops_the_thread_and_keeps_its_row(h: &Harness) {
    ended_on(h, "t-1", "r-0", Some(KIM), "call-1", approval("call-1")).await;
    running(h, "t-1", "r-1", OTHER_AGENT, Some(KIM)).await;
    queued(h, "t-1", "r-2", AGENT, Some(KIM)).await;
    let recorder = Recorder::default();
    let plan = recorder.news();
    let outcome = h.store.delete_thread(&thread("t-1"), &plan).await.unwrap();

    assert_eq!(outcome.requested, vec![run_ref("t-1", "r-1")]);
    assert_eq!(outcome.cancelled, vec![run_ref("t-1", "r-2")]);
    assert_eq!(outcome.closed_questions, ["call-1"]);
    let head = h.store.thread(&thread("t-1")).await.unwrap().unwrap();
    assert!(head.deleted_at.is_some());
    assert!(run(h, "t-1", "r-1").await.cancel_requested_at.is_some());
    assert_eq!(recorder.moments().len(), 1);
}

/// D1: deleting a thread that is already deleted succeeds and changes nothing.
pub async fn d1_deleting_a_deleted_thread_changes_nothing(h: &Harness) {
    running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    h.store.delete_thread(&thread("t-1"), &quiet).await.unwrap();
    let head = h.store.thread(&thread("t-1")).await.unwrap().unwrap();
    let before = run(h, "t-1", "r-1").await;
    h.advance(Duration::from_secs(60));
    let recorder = Recorder::default();
    let plan = recorder.news();
    let again = h.store.delete_thread(&thread("t-1"), &plan).await.unwrap();

    assert!(again.requested.is_empty() && again.cancelled.is_empty());
    assert!(again.closed_questions.is_empty() && again.cancelled_calls.is_empty());
    none(&recorder.moments());
    assert_eq!(h.store.thread(&thread("t-1")).await.unwrap().unwrap(), head);
    assert_eq!(run(h, "t-1", "r-1").await, before);
}

/// D1, K5, G6: after `purge_thread` returns false the thread has nothing left but its row,
/// and its id still cannot be used. Check group 16 (deleted thread).
pub async fn d1_after_purging_nothing_is_left_but_the_row(h: &Harness) {
    let mut request = new_run("t-1", "r-1", AGENT, Some(KIM));
    request.messages.push(said("m-1", "안녕"));
    h.store.request_run(request, &quiet).await.unwrap();
    let mut writer = super::build::start(h, "t-1", "r-1").await;
    writer.prepare(&*h.store, vec![said("h-1", "맥락")]).await;
    writer.begin_step(&*h.store, 1, false).await;
    writer.call(&*h.store, "a-1", &["call-1"]).await;
    let compaction = NewCompaction {
        agent: AGENT.into(),
        through_seq: 1,
        summary: "요약".into(),
        detail: json!({}),
        model_call: None,
    };
    h.store
        .save_compaction(&writer.run, writer.fence, compaction)
        .await
        .unwrap();
    writer.fence = writer.fence.next();
    let done = RunFinish {
        observers: vec!["feed".into()],
        ..super::build::ending_on(vec![approval("call-1")])
    };
    writer.finish(&*h.store, done).await;
    h.store
        .record_input(
            answering("t-1", KIM, vec![Answer::reject("call-1")]),
            &quiet,
        )
        .await
        .unwrap();
    h.store
        .put_grant(
            NewGrant::new(AGENT, "mail.send")
                .requested_by(KIM)
                .thread(&ThreadId::from("t-1"))
                .granted_by(KIM),
        )
        .await
        .unwrap();
    let last_message_seq = h
        .store
        .thread(&thread("t-1"))
        .await
        .unwrap()
        .unwrap()
        .last_message_seq;
    h.store.delete_thread(&thread("t-1"), &quiet).await.unwrap();
    let rounds = super::build::purge_all(h, "t-1", 2).await;

    assert!(
        rounds > 0,
        "a purge of 2 rows at a time takes more than one call"
    );
    none(&messages(h, "t-1").await);
    none(&h.store.messages(&all_messages("t-1")).await.unwrap());
    none(&runs(h, "t-1").await);
    none(
        &h.store
            .tool_calls(&stonetread_core::ToolCallQuery::new("t-1"))
            .await
            .unwrap(),
    );
    none(&questions(h, "t-1").await);
    none(&events(h, "t-1").await);
    assert_eq!(
        h.store
            .latest_compaction(&thread("t-1"), &AGENT.into())
            .await
            .unwrap(),
        None
    );
    none(&h.store.model_calls(&writer.run).await.unwrap());
    assert_eq!(h.store.undelivered_observers().await.unwrap(), 0);
    let grants = h
        .store
        .grants(
            &GrantQuery::new()
                .thread(&ThreadId::from("t-1"))
                .include_revoked(),
        )
        .await
        .unwrap();
    none(&grants);
    let head = h.store.thread(&thread("t-1")).await.unwrap().unwrap();
    assert!(head.deleted_at.is_some());
    assert_eq!(head.last_message_seq, last_message_seq);
    let refused = h
        .store
        .request_run(new_run("t-1", "r-1", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::ThreadDeleted);
}

/// D1: purging a thread that is not deleted is refused; an unknown thread has nothing left.
pub async fn d1_purging_a_live_thread_is_refused(h: &Harness) {
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let refused = h.store.purge_thread(&thread("t-1"), 100).await.unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert_eq!(runs(h, "t-1").await.len(), 1);
    assert!(!h.store.purge_thread(&thread("t-404"), 100).await.unwrap());
}

/// D1: deleting clears the thread's shared state; purging clears `running_run` with the run.
pub async fn d1_delete_clears_the_state_and_purge_the_running_run(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let done = RunFinish {
        state: Some(json!({ "step": 2 })),
        ..finish(RunStatus::Succeeded)
    };
    writer.finish(&*h.store, done).await;
    let mut last = running(h, "t-1", "r-2", AGENT, Some(KIM)).await;
    h.store.delete_thread(&thread("t-1"), &quiet).await.unwrap();
    let head = h.store.thread(&thread("t-1")).await.unwrap().unwrap();
    assert_eq!(head.state, None);
    assert_eq!(head.running_run, Some("r-2".into()));
    last.finish(
        &*h.store,
        RunFinish {
            state: Some(json!({ "late": true })),
            ..finish(RunStatus::Cancelled)
        },
    )
    .await;
    assert!(h.store.scope_state(&thread("t-1")).await.unwrap().is_none());
    super::build::purge_all(h, "t-1", 100).await;

    let head = h.store.thread(&thread("t-1")).await.unwrap().unwrap();
    assert_eq!(head.running_run, None);
}

/// E1: pruning an unknown thread removes nothing.
pub async fn e1_pruning_an_unknown_thread_removes_nothing(h: &Harness) {
    let pruned = h
        .store
        .prune_events(&thread("t-404"), DAY, 100)
        .await
        .unwrap();
    assert_eq!(
        (pruned.pruned_through, pruned.removed, pruned.more),
        (0, 0, false)
    );
}

async fn finished_call(h: &Harness, scope: &str) -> Writer {
    let mut writer = running(h, scope, "r", AGENT, Some(KIM)).await;
    let input = writer.begin_step(&*h.store, 1, false).await;
    let mut done = finish(RunStatus::Succeeded);
    done.model_call = Some(stonetread_core::ModelCallFinish {
        id: input.model_call_id,
        usage: stonetread_core::Usage::default(),
        usage_estimated: false,
        detail: None,
    });
    writer.finish(&*h.store, done).await;
    writer
}

pub async fn parity_history_retention_is_oldest_first_across_scopes(h: &Harness) {
    let old = finished_call(h, "z-old").await;
    h.advance(Duration::from_secs(2));
    let recent = finished_call(h, "a-new").await;
    let cutoff = h.store.now().await.unwrap() + time::Duration::SECOND;
    assert_eq!(
        h.store.prune_history(None, Some(cutoff), 1).await.unwrap(),
        1
    );
    none(&h.second.model_calls(&old.run).await.unwrap());
    assert_eq!(h.second.model_calls(&recent.run).await.unwrap().len(), 1);
    assert_eq!(
        h.second.prune_history(None, Some(cutoff), 1).await.unwrap(),
        1
    );
    none(&h.store.model_calls(&recent.run).await.unwrap());
    assert_eq!(
        h.store.prune_history(None, Some(cutoff), 1).await.unwrap(),
        0
    );
}

pub async fn parity_model_retention_uses_a_strict_cutoff(h: &Harness) {
    let writer = finished_call(h, "history").await;
    let at = h
        .store
        .run(&writer.run)
        .await
        .unwrap()
        .unwrap()
        .finished_at
        .unwrap();
    assert_eq!(h.store.prune_history(None, Some(at), 1).await.unwrap(), 0);
    assert_eq!(
        h.store
            .prune_history(None, Some(at + time::Duration::NANOSECOND), 1)
            .await
            .unwrap(),
        1
    );
    none(&h.second.model_calls(&writer.run).await.unwrap());
}

/// Removing events in chunks must advance the replay boundary even if
/// cleanup is interrupted before the messages and runs are gone.
pub async fn parity_purge_tracks_the_remaining_event_prefix(h: &Harness) {
    let scope = thread("history");
    let mut writer = running(h, "history", "r", AGENT, Some(KIM)).await;
    h.advance(Duration::from_secs(1));
    writer.flush(&*h.store, vec![draft("A"), draft("B")]).await;
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    h.store.delete_thread(&scope, &quiet).await.unwrap();
    let stored = events(h, "history").await;
    assert!(stored.len() >= 3);
    let last = stored.last().unwrap().seq;
    for (index, removed) in stored.iter().enumerate() {
        assert!(h.store.purge_thread(&scope, 1).await.unwrap());
        let head = h.second.thread(&scope).await.unwrap().unwrap();
        assert_eq!(head.last_event_seq, last);
        assert_eq!(head.last_pruned_event_seq, removed.seq);
        assert_eq!(
            head.oldest_event_at,
            stored.get(index + 1).map(|e| e.created_at)
        );
    }
    super::build::purge_all(h, "history", 1).await;
    h.advance(DAY + Duration::from_secs(1));
    none(&h.store.threads_to_prune(DAY, 1).await.unwrap());
}
