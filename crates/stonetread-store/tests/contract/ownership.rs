//! O1 to O9: starting runs, leases and taking over.

use std::time::Duration;

use stonetread_core::{
    Answer, CancelTarget, LeaseState, NotStartable, Release, RunRecord, RunRef, RunStatus,
    StartOutcome,
};
use time::Duration as TimeDelta;

use super::Harness;
use super::build::{
    AGENT, CLIENT_TOOL_TIMEOUT, KIM, LEASE, LEE, OTHER_AGENT, POD_1, POD_2, Writer, answering,
    approval, client_tool, ended_on, events, finish, new_run, posted, queued, quiet, run, run_ref,
    running, start_by, thread,
};

async fn try_start(h: &Harness, thread: &str, run: &str) -> StartOutcome {
    h.store
        .start_run(&run_ref(thread, run), start_by(POD_1))
        .await
        .unwrap()
}

/// A start refused for `why`: nothing of the run, the thread or the log changed.
async fn refused(h: &Harness, run_id: &str, why: NotStartable) {
    let run_before = run(h, "t-1", run_id).await;
    let thread_before = h.store.thread(&thread("t-1")).await.unwrap();
    let events_before = events(h, "t-1").await.len();
    assert_eq!(
        try_start(h, "t-1", run_id).await,
        StartOutcome::NotStartable(why)
    );
    assert_eq!(run(h, "t-1", run_id).await, run_before);
    assert_eq!(h.store.thread(&thread("t-1")).await.unwrap(), thread_before);
    assert_eq!(events(h, "t-1").await.len(), events_before);
}

/// O1: starting moves a queued run to running with its owner, attempt, lease, start time,
/// `RUN_STARTED` and `first_event_seq`, and the thread names it. Check group 9 (starting the
/// next run).
pub async fn o1_start_run_makes_the_run_running_with_its_lease_and_run_started(h: &Harness) {
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let before = h.store.now().await.unwrap();
    let StartOutcome::Started(started) = try_start(h, "t-1", "r-1").await else {
        panic!("r-1 did not start");
    };

    assert_eq!(started.status, RunStatus::Running);
    assert_eq!(started.lease_owner.as_deref(), Some(POD_1));
    assert_eq!(started.attempt, 1);
    assert!(started.lease_until.unwrap() >= before + TimeDelta::seconds(15));
    assert!(started.started_at.unwrap() >= before);
    let log = events(h, "t-1").await;
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].event_type, "RUN_STARTED");
    assert_eq!(log[0].run_id, Some("r-1".into()));
    assert_eq!(started.first_event_seq, Some(log[0].seq));
    let head = h.store.thread(&thread("t-1")).await.unwrap().unwrap();
    assert_eq!(head.running_run, Some("r-1".into()));
    assert_eq!(run(h, "t-1", "r-1").await, started);
}

/// O1: a run that is not queued does not start, and nothing changes.
pub async fn o1_a_run_that_is_not_queued_does_not_start(h: &Harness) {
    running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let before = run(h, "t-1", "r-1").await;
    refused(h, "r-1", NotStartable::NotQueued).await;
    assert_eq!(run(h, "t-1", "r-1").await, before);
    assert_eq!(events(h, "t-1").await.len(), 1);
}

/// O2: a thread has at most one running run. Check group 2 (one running run).
pub async fn o2_a_second_run_does_not_start_in_a_busy_thread(h: &Harness) {
    running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    queued(h, "t-1", "r-2", OTHER_AGENT, Some(KIM)).await;
    refused(h, "r-2", NotStartable::ThreadBusy).await;
    assert_eq!(run(h, "t-1", "r-2").await.status, RunStatus::Queued);
}

/// O2: whichever process asks.
pub async fn o2_a_busy_thread_refuses_a_start_from_another_process(h: &Harness) {
    running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    queued(h, "t-1", "r-2", OTHER_AGENT, Some(KIM)).await;
    let outcome = h
        .second
        .clone()
        .start_run(&run_ref("t-1", "r-2"), start_by(POD_2))
        .await
        .unwrap();
    assert_eq!(
        outcome,
        StartOutcome::NotStartable(NotStartable::ThreadBusy)
    );
}

/// O3: a run does not start while its agent has a pending blocking question in the thread.
/// Check groups 7 (pending for an agent) and 9 (starting the next run).
pub async fn o3_a_run_does_not_start_while_its_agent_waits_for_an_answer(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    queued(h, "t-1", "r-2", AGENT, Some(LEE)).await;
    refused(h, "r-2", NotStartable::AgentWaitsForAnswer).await;
}

/// O3: a pending client tool call holds its agent back as an approval does.
pub async fn o3_a_pending_client_tool_call_holds_the_agent_back(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", client_tool("call-1")).await;
    queued(h, "t-1", "r-2", AGENT, Some(LEE)).await;
    refused(h, "r-2", NotStartable::AgentWaitsForAnswer).await;
}

/// O3: another agent's run starts meanwhile.
pub async fn o3_another_agents_run_starts_meanwhile(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    queued(h, "t-1", "r-2", OTHER_AGENT, Some(KIM)).await;
    assert!(matches!(
        try_start(h, "t-1", "r-2").await,
        StartOutcome::Started(_)
    ));
}

/// O3: a question that does not wait holds the agent's runs back from nothing. Check group 12
/// (a question that does not wait).
pub async fn o3_a_question_that_does_not_wait_holds_nothing_back(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-1", &["call-1"]).await;
    writer.post(&*h.store, posted("call-1", 1)).await;
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    queued(h, "t-1", "r-2", AGENT, Some(KIM)).await;
    assert!(matches!(
        try_start(h, "t-1", "r-2").await,
        StartOutcome::Started(_)
    ));
}

async fn queue_after(h: &Harness, run_id: &str, after: &str) {
    let mut request = new_run("t-1", run_id, OTHER_AGENT, Some(KIM));
    request.starts_after = Some(after.into());
    h.store.request_run(request, &quiet).await.unwrap();
}

/// O4: a run that starts after another waits while that run is queued. Check group 14 (a run
/// that starts after another).
pub async fn o4_a_run_waits_while_the_run_it_follows_is_queued(h: &Harness) {
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    queue_after(h, "w-1", "r-1").await;
    refused(h, "w-1", NotStartable::WaitsForRun).await;
}

/// O4: .. while that run is running. The run it follows is in the same thread (R5), so the
/// thread is busy, and O2 comes before O4 in `start_run`'s order. Check group 14 (a run that
/// starts after another).
pub async fn o4_a_run_waits_while_the_run_it_follows_is_running(h: &Harness) {
    running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    queue_after(h, "w-1", "r-1").await;
    refused(h, "w-1", NotStartable::ThreadBusy).await;
    assert!(
        !h.store
            .startable_runs(10)
            .await
            .unwrap()
            .contains(&run_ref("t-1", "w-1"))
    );
}

/// O4: .. while that run ended on a blocking question that is still pending. Check group 14
/// (a run that starts after another).
pub async fn o4_a_run_waits_while_the_run_it_follows_ended_on_a_pending_question(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    queue_after(h, "w-1", "r-1").await;
    refused(h, "w-1", NotStartable::WaitsForRun).await;
}

/// O4: .. while that run ended succeeded with a client tool call open. Check group 14 (a run
/// that starts after another).
pub async fn o4_a_run_waits_while_the_run_it_follows_has_a_client_tool_call_open(h: &Harness) {
    let ended = ended_on(h, "t-1", "r-1", Some(KIM), "call-1", client_tool("call-1")).await;
    assert_eq!(ended.status, RunStatus::Succeeded);
    queue_after(h, "w-1", "r-1").await;
    refused(h, "w-1", NotStartable::WaitsForRun).await;
}

/// O4: it may start once the run it follows has ended. Check group 14 (a run that starts
/// after another).
pub async fn o4_a_run_starts_once_the_run_it_follows_has_ended(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    queue_after(h, "w-1", "r-1").await;
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    assert!(matches!(
        try_start(h, "t-1", "w-1").await,
        StartOutcome::Started(_)
    ));
}

/// O4: and once the question it ended on is closed, when nothing carries it on. Check group 14
/// (a run that starts after another).
pub async fn o4_a_run_starts_once_the_question_is_closed_and_nothing_carries_on(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    queue_after(h, "w-1", "r-1").await;
    h.store
        .cancel(
            CancelTarget::Run(run_ref("t-1", "r-1")),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();
    assert!(matches!(
        try_start(h, "t-1", "w-1").await,
        StartOutcome::Started(_)
    ));
}

/// `start_run` answers with the first check that holds: the run does not exist, it is not
/// queued, its thread is closed (K5), the thread is busy (O2), its agent waits (O3), it waits
/// for a run (O4).
pub async fn start_run_answers_with_the_first_check_that_holds(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    let mut follows = new_run("t-1", "r-2", AGENT, Some(LEE));
    follows.starts_after = Some("r-1".into());
    h.store.request_run(follows, &quiet).await.unwrap();
    running(h, "t-1", "r-3", OTHER_AGENT, Some(KIM)).await;
    let not_startable = |why| StartOutcome::NotStartable(why);

    // Busy, waiting for an answer and for a run all hold: O2 answers.
    assert_eq!(
        try_start(h, "t-1", "r-2").await,
        not_startable(NotStartable::ThreadBusy)
    );
    // A running run is not queued, whatever else holds.
    assert_eq!(
        try_start(h, "t-1", "r-3").await,
        not_startable(NotStartable::NotQueued)
    );
    h.store
        .archive_thread(&thread("t-1"), &quiet)
        .await
        .unwrap();
    assert_eq!(
        try_start(h, "t-1", "r-2").await,
        not_startable(NotStartable::ThreadClosed)
    );
    assert_eq!(
        try_start(h, "t-1", "r-3").await,
        not_startable(NotStartable::NotQueued)
    );
    let unknown = h
        .store
        .start_run(&run_ref("t-1", "r-404"), start_by(POD_1))
        .await
        .unwrap_err();
    assert_eq!(unknown.code(), stonetread_core::ErrorCode::RunNotFound);
}

/// O3 before O4: a run whose agent waits and that waits for a run is `AgentWaitsForAnswer`.
pub async fn o3_an_agent_that_waits_answers_before_the_run_it_follows(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    let mut follows = new_run("t-1", "r-2", AGENT, Some(LEE));
    follows.starts_after = Some("r-1".into());
    h.store.request_run(follows, &quiet).await.unwrap();
    refused(h, "r-2", NotStartable::AgentWaitsForAnswer).await;
}

/// O5, C1, C2: the run chosen to carry a stopped step on waits for nothing, and the run that
/// waited for the asking run now waits for it, so two runs never wait for each other. Check
/// group 27 (the carrying run waits for nothing).
pub async fn o5_a_run_that_carries_a_step_on_waits_for_nothing(h: &Harness) {
    ended_on(h, "t-1", "s-1", Some(KIM), "call-1", approval("call-1")).await;
    queue_after(h, "w-1", "s-1").await;
    let mut carrier = new_run("t-1", "s-2", AGENT, Some(KIM));
    carrier.starts_after = Some("w-1".into());
    h.store.request_run(carrier, &quiet).await.unwrap();
    h.store
        .record_input(
            answering("t-1", KIM, vec![Answer::approve("call-1")]),
            &quiet,
        )
        .await
        .unwrap();

    let carrying = run(h, "t-1", "s-2").await;
    assert_eq!(carrying.continues, Some("s-1".into()));
    assert_eq!(carrying.starts_after, None);
    assert_eq!(run(h, "t-1", "w-1").await.starts_after, Some("s-2".into()));
    assert_eq!(
        h.store.startable_runs(10).await.unwrap(),
        vec![run_ref("t-1", "s-2")]
    );
}

async fn running_lease(h: &Harness) -> Writer {
    running(h, "t-1", "r-1", AGENT, Some(KIM)).await
}

/// O6: a run is taken over only after its lease has passed, by the store's clock.
pub async fn o6_take_over_waits_for_the_lease_to_pass(h: &Harness) {
    running_lease(h).await;
    let second = h.second.clone();
    // 10 s of the 15 s lease: real time spent meanwhile cannot reach the lease's end.
    h.advance(Duration::from_secs(10));
    assert_eq!(
        second
            .take_over(&run_ref("t-1", "r-1"), POD_2, LEASE)
            .await
            .unwrap(),
        None
    );
    h.advance(Duration::from_secs(6));
    let taken = second
        .take_over(&run_ref("t-1", "r-1"), POD_2, LEASE)
        .await
        .unwrap();
    assert_eq!(taken.unwrap().lease_owner.as_deref(), Some(POD_2));
}

/// O6: taking over raises `attempt`, sets the owner and the lease, and keeps `write_seq`.
pub async fn o6_take_over_raises_attempt_and_keeps_write_seq(h: &Harness) {
    let mut writer = running_lease(h).await;
    writer
        .flush(&*h.store, vec![super::build::draft("TEXT_MESSAGE_START")])
        .await;
    h.advance(LEASE + Duration::from_secs(1));
    let before = h.store.now().await.unwrap();
    let taken = h
        .second
        .clone()
        .take_over(&run_ref("t-1", "r-1"), POD_2, LEASE)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(taken.attempt, 2);
    assert_eq!(taken.lease_owner.as_deref(), Some(POD_2));
    assert!(taken.lease_until.unwrap() >= before + TimeDelta::seconds(15));
    assert_eq!(taken.write_seq, 1);
    assert_eq!(taken.status, RunStatus::Running);
}

/// O6: of two processes that try, one gets the run and the other `None`.
pub async fn o6_of_two_processes_that_take_over_one_gets_the_run(h: &Harness) {
    running_lease(h).await;
    h.advance(LEASE + Duration::from_secs(1));
    let first = h
        .store
        .take_over(&run_ref("t-1", "r-1"), POD_2, LEASE)
        .await
        .unwrap();
    let second = h
        .second
        .clone()
        .take_over(&run_ref("t-1", "r-1"), "pod-3", LEASE)
        .await
        .unwrap();
    assert!(first.is_some());
    assert_eq!(second, None);
    assert_eq!(
        run(h, "t-1", "r-1").await.lease_owner.as_deref(),
        Some(POD_2)
    );
}

/// O6: only a running run is taken over.
pub async fn o6_only_a_running_run_is_taken_over(h: &Harness) {
    queued(h, "t-1", "r-1", OTHER_AGENT, Some(KIM)).await;
    let mut writer = running(h, "t-2", "r-2", AGENT, Some(KIM)).await;
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    h.advance(LEASE + Duration::from_secs(1));
    assert_eq!(
        h.store
            .take_over(&run_ref("t-1", "r-1"), POD_2, LEASE)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        h.store
            .take_over(&run_ref("t-2", "r-2"), POD_2, LEASE)
            .await
            .unwrap(),
        None
    );
}

/// O7: renewing moves the lease where the owner and the attempt match.
pub async fn o7_renew_moves_the_lease_where_owner_and_attempt_match(h: &Harness) {
    let writer = running_lease(h).await;
    h.advance(Duration::from_secs(10));
    let before = h.store.now().await.unwrap();
    let states = h
        .store
        .renew_leases(POD_1, &[(writer.run.clone(), 1)], LEASE)
        .await
        .unwrap();
    assert_eq!(
        states,
        vec![LeaseState::Renewed {
            cancel_requested: false
        }]
    );
    assert!(run(h, "t-1", "r-1").await.lease_until.unwrap() >= before + TimeDelta::seconds(15));
}

/// O7: a run whose owner or attempt does not match is `Lost`, and its lease does not move.
pub async fn o7_a_run_that_does_not_match_is_lost(h: &Harness) {
    let writer = running_lease(h).await;
    queued(h, "t-2", "r-2", AGENT, Some(KIM)).await;
    let lease_until = run(h, "t-1", "r-1").await.lease_until;
    let states = h
        .store
        .renew_leases(
            POD_1,
            &[
                (writer.run.clone(), 2),
                (run_ref("t-2", "r-2"), 0),
                (run_ref("t-9", "r-9"), 1),
            ],
            LEASE,
        )
        .await
        .unwrap();
    assert_eq!(states, vec![LeaseState::Lost; 3]);
    let other = h
        .store
        .renew_leases(POD_2, &[(writer.run.clone(), 1)], LEASE)
        .await
        .unwrap();
    assert_eq!(other, vec![LeaseState::Lost]);
    assert_eq!(run(h, "t-1", "r-1").await.lease_until, lease_until);
}

/// O7: renewing reports that someone asked the run to stop.
pub async fn o7_renew_reports_a_requested_stop(h: &Harness) {
    let writer = running_lease(h).await;
    h.second
        .clone()
        .cancel(
            CancelTarget::Run(writer.run.clone()),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();
    let states = h
        .store
        .renew_leases(POD_1, &[(writer.run.clone(), 1)], LEASE)
        .await
        .unwrap();
    assert_eq!(
        states,
        vec![LeaseState::Renewed {
            cancel_requested: true
        }]
    );
}

/// O7: renewing does not touch `write_seq`.
pub async fn o7_renew_does_not_touch_write_seq(h: &Harness) {
    let mut writer = running_lease(h).await;
    writer
        .flush(&*h.store, vec![super::build::draft("TEXT_MESSAGE_START")])
        .await;
    h.store
        .renew_leases(POD_1, &[(writer.run.clone(), 1)], LEASE)
        .await
        .unwrap();
    assert_eq!(run(h, "t-1", "r-1").await.write_seq, 1);
    writer
        .flush(&*h.store, vec![super::build::draft("TEXT_MESSAGE_END")])
        .await;
}

/// O8: a released run can be taken over at once.
pub async fn o8_a_released_run_can_be_taken_over_at_once(h: &Harness) {
    let writer = running_lease(h).await;
    h.store
        .release_run(&writer.run, POD_1, 1, Release::HandOver)
        .await
        .unwrap();
    let taken = h
        .second
        .clone()
        .take_over(&writer.run, POD_2, LEASE)
        .await
        .unwrap();
    assert_eq!(taken.unwrap().attempt, 2);
}

/// O8: only the owner, with its attempt, releases.
pub async fn o8_a_release_by_another_owner_changes_nothing(h: &Harness) {
    let writer = running_lease(h).await;
    let before = run(h, "t-1", "r-1").await;
    for how in [Release::HandOver, Release::AfterFailure] {
        h.store
            .release_run(&writer.run, POD_2, 1, how)
            .await
            .unwrap();
        h.store
            .release_run(&writer.run, POD_1, 2, how)
            .await
            .unwrap();
    }
    assert_eq!(run(h, "t-1", "r-1").await, before);
    assert_eq!(
        h.second
            .clone()
            .take_over(&writer.run, POD_2, LEASE)
            .await
            .unwrap(),
        None
    );
}

/// Takes `r-1` over for `owner` from the second handle, and gives back its record.
async fn taken_by(h: &Harness, owner: &str) -> RunRecord {
    h.second
        .take_over(&run_ref("t-1", "r-1"), owner, LEASE)
        .await
        .unwrap()
        .expect("the run could be taken over")
}

/// O1, O6: a takeover after a lease that lapsed raises `attempt` and `failed_attempts`; a
/// fresh start has none.
pub async fn o6_a_takeover_after_a_lapsed_lease_is_a_failed_attempt(h: &Harness) {
    running_lease(h).await;
    assert_eq!(run(h, "t-1", "r-1").await.failed_attempts, 0);
    h.advance(LEASE + Duration::from_secs(1));
    let taken = taken_by(h, POD_2).await;

    assert_eq!((taken.attempt, taken.failed_attempts), (2, 1));
    assert_eq!(run(h, "t-1", "r-1").await.failed_attempts, 1);
}

/// O6, O8: a run handed over is taken over without a failed attempt; one let go after a
/// failure counts as one.
pub async fn o8_a_hand_over_is_no_failed_attempt_and_a_release_after_failure_is(h: &Harness) {
    running_lease(h).await;
    h.store
        .release_run(&run_ref("t-1", "r-1"), POD_1, 1, Release::HandOver)
        .await
        .unwrap();
    let handed = taken_by(h, POD_2).await;
    assert_eq!((handed.attempt, handed.failed_attempts), (2, 0));
    h.store
        .release_run(&run_ref("t-1", "r-1"), POD_2, 2, Release::AfterFailure)
        .await
        .unwrap();
    let failed = taken_by(h, POD_1).await;

    assert_eq!((failed.attempt, failed.failed_attempts), (3, 1));
}

/// O6: the handed-over mark is used up by the takeover that follows: a lease that then lapses
/// is a failed attempt again.
pub async fn o6_a_hand_over_counts_for_one_takeover_only(h: &Harness) {
    running_lease(h).await;
    h.store
        .release_run(&run_ref("t-1", "r-1"), POD_1, 1, Release::HandOver)
        .await
        .unwrap();
    assert_eq!(taken_by(h, POD_2).await.failed_attempts, 0);
    h.advance(LEASE + Duration::from_secs(1));
    let lapsed = taken_by(h, POD_1).await;

    assert_eq!((lapsed.attempt, lapsed.failed_attempts), (3, 1));
}

/// O6, O8 (D23): every record of a run shows the handed-over mark as stored: set by a
/// `HandOver` release; not by a release after failure or by a lease that lapses; cleared by
/// the takeover that follows (whose record shows it cleared).
pub async fn o8_a_runs_record_shows_its_handed_over_mark(h: &Harness) {
    let mark = async || {
        let one = run(h, "t-1", "r-1").await.lease_handed_over;
        let listed = h
            .store
            .runs(&stonetread_core::RunQuery::new("t-1"))
            .await
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].lease_handed_over, one);
        one
    };
    running_lease(h).await;
    assert!(!mark().await);

    h.store
        .release_run(&run_ref("t-1", "r-1"), POD_1, 1, Release::HandOver)
        .await
        .unwrap();
    assert!(mark().await);
    assert!(!taken_by(h, POD_2).await.lease_handed_over);
    assert!(!mark().await);

    h.store
        .release_run(&run_ref("t-1", "r-1"), POD_2, 2, Release::AfterFailure)
        .await
        .unwrap();
    assert!(!mark().await);
    assert!(!taken_by(h, POD_1).await.lease_handed_over);

    h.advance(LEASE + Duration::from_secs(1));
    assert!(!mark().await);
    assert!(!taken_by(h, POD_2).await.lease_handed_over);
    assert!(!mark().await);
}

/// O1: a run starts with no failed attempt. (A run that was taken over never becomes queued
/// again, so the reset `start_run` makes is seen only as this.)
pub async fn o1_a_start_counts_no_failed_attempt(h: &Harness) {
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let StartOutcome::Started(started) = try_start(h, "t-1", "r-1").await else {
        panic!("r-1 did not start");
    };

    assert_eq!((started.attempt, started.failed_attempts), (1, 0));
}

/// O9: `startable_runs` lists a run only if O2, O3, O4 and K5 let it start.
pub async fn o9_startable_runs_lists_only_runs_that_could_start(h: &Harness) {
    running(h, "busy", "r-1", AGENT, Some(KIM)).await;
    queued(h, "busy", "r-2", OTHER_AGENT, Some(KIM)).await;
    ended_on(h, "waits", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    queued(h, "waits", "r-2", AGENT, Some(LEE)).await;
    queued(h, "after", "r-1", AGENT, Some(KIM)).await;
    let mut follows = new_run("after", "r-2", OTHER_AGENT, Some(KIM));
    follows.starts_after = Some("r-1".into());
    h.store.request_run(follows, &quiet).await.unwrap();
    queued(h, "closed", "r-1", AGENT, Some(KIM)).await;
    h.store
        .archive_thread(&thread("closed"), &quiet)
        .await
        .unwrap();
    queued(h, "free", "r-1", AGENT, Some(KIM)).await;

    let listed = h.store.startable_runs(10).await.unwrap();
    assert_eq!(
        listed,
        vec![run_ref("after", "r-1"), run_ref("free", "r-1")]
    );
    let activity = h.store.thread_activity(&thread("busy")).await.unwrap();
    assert!(activity.running && !activity.startable);
    let activity = h.store.thread_activity(&thread("free")).await.unwrap();
    assert!(!activity.running && activity.startable);
}

/// O9: runs that carry a stopped step on come first, then the oldest first.
pub async fn o9_carrying_runs_come_first_then_oldest_first(h: &Harness) {
    ended_on(h, "t-3", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    queued(h, "t-2", "r-1", AGENT, Some(KIM)).await;
    let outcome = h
        .store
        .record_input(
            answering("t-3", KIM, vec![Answer::approve("call-1")]),
            &quiet,
        )
        .await
        .unwrap();
    let carrier = RunRef::new(thread("t-3"), outcome.continued[0].run_id.clone());

    let listed = h.store.startable_runs(10).await.unwrap();
    assert_eq!(
        listed,
        vec![carrier, run_ref("t-1", "r-1"), run_ref("t-2", "r-1")]
    );
    assert_eq!(h.store.startable_runs(1).await.unwrap().len(), 1);
}
