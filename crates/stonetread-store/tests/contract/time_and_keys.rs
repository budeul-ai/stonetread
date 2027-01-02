//! T1, T2 (the store's clock) and K1 to K5 (threads, keys, sequence numbers).

use std::time::Duration;

use stonetread_core::{
    CancelTarget, ErrorCode, Message, NotStartable, RequestOutcome, RunStatus, StartOutcome,
};
use time::{Duration as TimeDelta, UtcDateTime};

use super::Harness;
use super::build::{
    AGENT, CLIENT_TOOL_TIMEOUT, KIM, OTHER_AGENT, POD_1, Recorder, approval, draft, ended_on,
    events, input, messages, new_run, none, queued, quiet, run, run_ref, running, said, start_by,
    thread,
};

/// T1: the store's clock is UTC: `now()` is the system's UTC time when no offset is set.
/// Check group 1 (UTC).
pub async fn t1_now_is_utc(h: &Harness) {
    let now = h.store.now().await.unwrap();
    // Any zone error is at least 15 minutes; a database's clock may drift from this host's by
    // a few, so 10 minutes tells the two apart.
    let off = (now - UtcDateTime::now()).abs();
    assert!(off < TimeDelta::minutes(10), "now() is {off} away from UTC");
}

/// T1: every time a store writes, `created_at` included, is its own clock. Check group 1
/// (UTC).
pub async fn t1_every_time_written_is_the_stores_clock(h: &Harness) {
    let unmoved = h.store.now().await.unwrap();
    h.advance(Duration::from_secs(3600));
    let before = h.store.now().await.unwrap();
    let mut request = new_run("t-1", "r-1", AGENT, Some(KIM));
    request.messages.push(said("m-1", "안녕"));
    h.store.request_run(request, &quiet).await.unwrap();
    let mut writer = super::build::start(h, "t-1", "r-1").await;
    writer
        .flush(&*h.store, vec![draft("TEXT_MESSAGE_START")])
        .await;
    let after = h.store.now().await.unwrap();

    assert!(
        before >= unmoved + TimeDelta::hours(1),
        "the offset moved the clock"
    );
    let within = |at: UtcDateTime| {
        assert!(
            before <= at && at <= after,
            "{at} is not between {before} and {after}"
        );
    };
    within(
        h.store
            .thread(&thread("t-1"))
            .await
            .unwrap()
            .unwrap()
            .created_at,
    );
    let record = run(h, "t-1", "r-1").await;
    within(record.created_at);
    within(record.started_at.unwrap());
    within(messages(h, "t-1").await[0].created_at);
    for event in events(h, "t-1").await {
        within(event.created_at);
    }
}

/// T2: moving the offset moves the clock of every handle that shares it.
pub async fn t2_advancing_the_offset_moves_the_clock_of_every_handle(h: &Harness) {
    let second = h.second.clone();
    let before = second.now().await.unwrap();
    h.advance(Duration::from_secs(3600));
    let after = second.now().await.unwrap();
    let moved = after - before;
    assert!(moved >= TimeDelta::hours(1) && moved < TimeDelta::hours(1) + TimeDelta::seconds(5));
}

/// T2: durations are the caller's; the store computes the absolute times from its clock.
pub async fn t2_absolute_times_are_computed_from_the_durations_given(h: &Harness) {
    h.advance(Duration::from_secs(7200));
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let before = h.store.now().await.unwrap();
    let StartOutcome::Started(record) = h
        .store
        .start_run(&run_ref("t-1", "r-1"), start_by(POD_1))
        .await
        .unwrap()
    else {
        panic!("r-1 did not start");
    };
    let after = h.store.now().await.unwrap();
    let lease_until = record.lease_until.unwrap();
    let lease = TimeDelta::seconds(15);
    assert!(before + lease <= lease_until && lease_until <= after + lease);
}

/// K1: the first `request_run` that names a thread makes it.
pub async fn k1_the_first_request_makes_the_thread(h: &Harness) {
    assert_eq!(h.store.thread(&thread("t-1")).await.unwrap(), None);
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let made = h.store.thread(&thread("t-1")).await.unwrap().unwrap();
    assert_eq!(made.scope, thread("t-1"));
    assert_eq!(made.running_run, None);
    assert_eq!(made.deleted_at, None);
}

/// K1: the first `record_input` that names a thread makes it.
pub async fn k1_the_first_input_makes_the_thread(h: &Harness) {
    let mut sent = input("t-1", KIM);
    sent.messages.push(said("m-1", "안녕"));
    h.store.record_input(sent, &quiet).await.unwrap();
    let made = h.store.thread(&thread("t-1")).await.unwrap().unwrap();
    assert_eq!(made.last_message_seq, 1);
}

/// K1: `thread()` of an unknown id is `None`.
pub async fn k1_an_unknown_thread_is_none(h: &Harness) {
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    assert_eq!(h.store.thread(&thread("t-2")).await.unwrap(), None);
    none(&h.store.thread_heads(&[thread("t-2")]).await.unwrap());
}

/// K1: stopping, archiving, deleting or expiring in an unknown thread is `THREAD_NOT_FOUND`.
pub async fn k1_stopping_or_closing_an_unknown_thread_is_thread_not_found(h: &Harness) {
    let unknown = thread("t-404");
    assert_eq!(
        code(
            h.store
                .cancel(
                    CancelTarget::Thread(unknown.clone()),
                    CLIENT_TOOL_TIMEOUT,
                    &quiet
                )
                .await
        ),
        ErrorCode::ThreadNotFound
    );
    assert_eq!(
        code(
            h.store
                .cancel(
                    CancelTarget::Run(run_ref("t-404", "r-1")),
                    CLIENT_TOOL_TIMEOUT,
                    &quiet
                )
                .await
        ),
        ErrorCode::ThreadNotFound
    );
    assert_eq!(
        code(h.store.archive_thread(&unknown, &quiet).await),
        ErrorCode::ThreadNotFound
    );
    assert_eq!(
        code(h.store.delete_thread(&unknown, &quiet).await),
        ErrorCode::ThreadNotFound
    );
    assert_eq!(
        code(
            h.store
                .expire_question(&unknown, &"q-1".into(), CLIENT_TOOL_TIMEOUT, &quiet)
                .await
        ),
        ErrorCode::ThreadNotFound
    );
}

fn code<T>(result: Result<T, stonetread_core::Error>) -> ErrorCode {
    result.map(|_| ()).unwrap_err().code()
}

/// K2: a run id is unique within its thread only. Check group 4 (run key per thread).
pub async fn k2_a_run_id_may_be_used_again_in_another_thread(h: &Harness) {
    let first = h
        .store
        .request_run(new_run("t-1", "r-1", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap();
    let second = h
        .store
        .request_run(new_run("t-2", "r-1", OTHER_AGENT, Some(KIM)), &quiet)
        .await
        .unwrap();
    assert_eq!(first.how, RequestOutcome::Queued);
    assert_eq!(second.how, RequestOutcome::Queued);
    assert_eq!(run(h, "t-1", "r-1").await.agent, super::build::agent(AGENT));
    assert_eq!(
        run(h, "t-2", "r-1").await.agent,
        super::build::agent(OTHER_AGENT)
    );
}

/// K3: message sequence numbers run 1, 2, 3.. per thread with no gap, whichever write stores
/// them, and a message not stored again takes no number.
pub async fn k3_message_seqs_count_from_one_without_gaps(h: &Harness) {
    let mut request = new_run("t-1", "r-1", AGENT, Some(KIM));
    request.messages = vec![said("m-1", "하나"), said("m-2", "둘")];
    h.store.request_run(request, &quiet).await.unwrap();
    let mut sent = input("t-1", KIM);
    sent.messages = vec![said("m-2", "다시"), said("m-3", "셋")];
    h.store.record_input(sent, &quiet).await.unwrap();
    let mut writer = super::build::start(h, "t-1", "r-1").await;
    writer
        .prepare(&*h.store, vec![said("h-1", "숨은 맥락")])
        .await;
    writer.call(&*h.store, "a-1", &["call-1"]).await;
    let mut other = input("t-2", KIM);
    other.messages = vec![said("m-1", "다른 thread")];
    h.store.record_input(other, &quiet).await.unwrap();

    let seqs: Vec<u64> = messages(h, "t-1").await.iter().map(|m| m.seq).collect();
    assert_eq!(seqs, vec![1, 2, 3, 4, 5]);
    let head = h.store.thread(&thread("t-1")).await.unwrap().unwrap();
    assert_eq!(head.last_message_seq, 5);
    let seqs: Vec<u64> = messages(h, "t-2").await.iter().map(|m| m.seq).collect();
    assert_eq!(seqs, vec![1]);
}

/// K3: event sequence numbers run 1, 2, 3.. per thread with no gap, and after each write every
/// number up to the thread's last is there to read. (Readers racing writers: MySQL only.)
pub async fn k3_event_seqs_count_from_one_without_gaps(h: &Harness) {
    let recorder = Recorder::default();
    let plan = recorder.news();
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    contiguous(h).await;
    writer
        .flush(
            &*h.store,
            vec![draft("TEXT_MESSAGE_START"), draft("TEXT_MESSAGE_CONTENT")],
        )
        .await;
    contiguous(h).await;
    let mut sent = input("t-1", KIM);
    sent.messages.push(said("m-1", "끼어든 말"));
    h.store.record_input(sent, &plan).await.unwrap();
    contiguous(h).await;
    writer
        .finish(&*h.store, super::build::finish(RunStatus::Succeeded))
        .await;
    let seen = contiguous(h).await;
    assert_eq!(seen, vec![1, 2, 3, 4, 5]);
}

/// The event numbers of t-1 that can be read, which must be 1 to the thread's last.
async fn contiguous(h: &Harness) -> Vec<u64> {
    let all: Vec<u64> = events(h, "t-1")
        .await
        .iter()
        .map(|event| event.seq)
        .collect();
    let last = h
        .store
        .thread(&thread("t-1"))
        .await
        .unwrap()
        .unwrap()
        .last_event_seq;
    assert_eq!(all, (1..=last).collect::<Vec<_>>());
    all
}

/// K4: a message whose id is already in the thread is not stored again; the first body stays.
pub async fn k4_a_message_id_already_in_the_thread_is_not_stored_again(h: &Harness) {
    let mut first = new_run("t-1", "r-1", AGENT, Some(KIM));
    first.messages.push(said("m-1", "처음"));
    h.store.request_run(first, &quiet).await.unwrap();
    let mut again = new_run("t-1", "r-2", OTHER_AGENT, Some(KIM));
    again.messages.push(said("m-1", "다시"));
    let accepted = h.store.request_run(again, &quiet).await.unwrap();

    none(&accepted.stored);
    let kept = messages(h, "t-1").await;
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].content, "처음");
}

/// K4: the same id is stored once for each agent it is meant for. Check group 6 (hidden
/// messages per agent).
pub async fn k4_the_same_id_may_be_stored_once_for_each_agent(h: &Harness) {
    let hidden = || said("summary:r-0", "A에서 한 일");
    let mut first = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    assert_eq!(
        first
            .prepare(&*h.store, vec![hidden()])
            .await
            .hidden_stored
            .len(),
        1
    );
    first
        .finish(&*h.store, super::build::finish(RunStatus::Succeeded))
        .await;
    let mut second = running(h, "t-1", "r-2", OTHER_AGENT, Some(KIM)).await;
    assert_eq!(
        second
            .prepare(&*h.store, vec![hidden()])
            .await
            .hidden_stored
            .len(),
        1
    );
    second
        .finish(&*h.store, super::build::finish(RunStatus::Succeeded))
        .await;
    let mut third = running(h, "t-1", "r-3", AGENT, Some(KIM)).await;
    let mut again = hidden();
    again.content = "다시".into();
    none(&third.prepare(&*h.store, vec![again]).await.hidden_stored);

    let kept: Vec<_> = messages(h, "t-1")
        .await
        .into_iter()
        .filter(|message| message.id == "summary:r-0")
        .collect();
    assert_eq!(kept.len(), 2);
    assert!(kept.iter().all(|message| message.content == "A에서 한 일"));
    let agents: Vec<_> = kept
        .iter()
        .map(|message| message.for_agent.clone().unwrap())
        .collect();
    assert_eq!(
        agents,
        vec![super::build::agent(AGENT), super::build::agent(OTHER_AGENT)]
    );
}

/// K5: an archived thread refuses `request_run` and `record_input` with `THREAD_ARCHIVED`.
pub async fn k5_an_archived_thread_refuses_requests_and_input(h: &Harness) {
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    h.store
        .archive_thread(&thread("t-1"), &quiet)
        .await
        .unwrap();
    let refused = h
        .store
        .request_run(new_run("t-1", "r-2", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::ThreadArchived);
    let preflight = h
        .store
        .run_admission(&run_ref("t-1", "r-2"), &OTHER_AGENT.into())
        .await
        .unwrap_err();
    assert_eq!(preflight.code(), ErrorCode::ThreadArchived);
    let mut sent = input("t-1", KIM);
    sent.messages.push(Message::user("안녕"));
    let refused = h.store.record_input(sent, &quiet).await.unwrap_err();
    assert_eq!(refused.code(), ErrorCode::ThreadArchived);
}

/// K5: an archived thread starts no run, and offers none to start.
pub async fn k5_an_archived_thread_starts_no_run(h: &Harness) {
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    h.store
        .archive_thread(&thread("t-1"), &quiet)
        .await
        .unwrap();
    let before = run(h, "t-1", "r-1").await;
    let thread_before = h.store.thread(&thread("t-1")).await.unwrap();
    let outcome = h
        .store
        .start_run(&run_ref("t-1", "r-1"), start_by(POD_1))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        StartOutcome::NotStartable(NotStartable::ThreadClosed)
    );
    none(&h.store.startable_runs(10).await.unwrap());
    // Nothing of the refused start was written.
    assert_eq!(run(h, "t-1", "r-1").await, before);
    assert_eq!(h.store.thread(&thread("t-1")).await.unwrap(), thread_before);
    none(&super::build::events(h, "t-1").await);
}

/// K5: a deleted thread refuses `request_run` and `record_input` with `THREAD_DELETED`. Check
/// group 16 (deleted thread).
pub async fn k5_a_deleted_thread_refuses_requests_and_input(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    h.store.delete_thread(&thread("t-1"), &quiet).await.unwrap();
    let refused = h
        .store
        .request_run(new_run("t-1", "r-2", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::ThreadDeleted);
    let preflight = h
        .store
        .run_admission(&run_ref("t-1", "r-2"), &OTHER_AGENT.into())
        .await
        .unwrap_err();
    assert_eq!(preflight.code(), ErrorCode::ThreadDeleted);
    let answer =
        super::build::answering("t-1", KIM, vec![stonetread_core::Answer::approve("call-1")]);
    let refused = h.store.record_input(answer, &quiet).await.unwrap_err();
    assert_eq!(refused.code(), ErrorCode::ThreadDeleted);
}

/// Both backends store deadlines at the same precision as their UTC clock.
pub async fn parity_lease_deadlines_use_whole_microseconds(h: &Harness) {
    let row = queued(h, "lease", "one", AGENT, Some(KIM)).await;
    let mut start = start_by(POD_1);
    start.lease_duration = Duration::new(10, 123_456_789);
    let StartOutcome::Started(started) = h.store.start_run(&row.run_ref(), start).await.unwrap()
    else {
        panic!("expected start")
    };
    let expected = started.started_at.unwrap() + TimeDelta::microseconds(10_123_456);
    assert_eq!(started.lease_until, Some(expected));
    assert_eq!(
        h.second
            .run(&row.run_ref())
            .await
            .unwrap()
            .unwrap()
            .lease_until,
        Some(expected)
    );
}
