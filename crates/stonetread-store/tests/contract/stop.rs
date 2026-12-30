//! X1 to X4: stopping and expiry.

use std::time::Duration;

use stonetread_core::{
    Answer, CancelTarget, NewQuestion, QuestionStatus, RunStatus, ThreadNews, ToolCallStarted,
    ToolCallStatus, ToolCallUpdate,
};
use time::Duration as TimeDelta;

use super::Harness;
use super::build::{
    AGENT, CLIENT_TOOL_TIMEOUT, KIM, LEE, OTHER_AGENT, Recorder, answering, approval, ask_user,
    by_approval, by_gate, call_of, client_tool, ended_on, ending_on, input, new_run, none, posted,
    question_of, queued, quiet, result, retry, run, run_ref, running, said, start, thread,
};

async fn cancel_run(h: &Harness, run: &str) -> stonetread_core::CancelOutcome {
    h.store
        .cancel(
            CancelTarget::Run(run_ref("t-1", run)),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap()
}

/// X1: cancelling a running run asks its owner to stop; the run keeps running.
pub async fn x1_cancelling_a_running_run_asks_its_owner_to_stop(h: &Harness) {
    running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let outcome = cancel_run(h, "r-1").await;

    assert_eq!(outcome.requested, vec![run_ref("t-1", "r-1")]);
    none(&outcome.cancelled);
    let record = run(h, "t-1", "r-1").await;
    assert_eq!(record.status, RunStatus::Running);
    assert!(record.cancel_requested_at.is_some());
}

/// X1: cancelling a queued run cancels it.
pub async fn x1_cancelling_a_queued_run_cancels_it(h: &Harness) {
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let outcome = cancel_run(h, "r-1").await;

    assert_eq!(outcome.cancelled, vec![run_ref("t-1", "r-1")]);
    assert_eq!(run(h, "t-1", "r-1").await.status, RunStatus::Cancelled);
}

/// X1: a run that ended on questions keeps its status; its pending questions, blocking or
/// not, and its calls that wait are cancelled.
pub async fn x1_a_finished_run_keeps_its_status_and_its_questions_are_cancelled(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer
        .call(&*h.store, "a-1", &["call-1", "call-2", "call-3"])
        .await;
    writer.post(&*h.store, posted("call-3", 1)).await;
    writer
        .finish(
            &*h.store,
            ending_on(vec![approval("call-1"), client_tool("call-2")]),
        )
        .await;
    let outcome = cancel_run(h, "r-1").await;

    assert_eq!(run(h, "t-1", "r-1").await.status, RunStatus::Interrupted);
    let mut closed = outcome.closed_questions.clone();
    closed.sort();
    assert_eq!(closed, ["call-1", "call-2", "call-3:q1"]);
    for id in ["call-1", "call-2", "call-3:q1"] {
        assert_eq!(
            question_of(h, "t-1", id).await.status,
            QuestionStatus::Cancelled
        );
    }
    let mut calls = outcome.cancelled_calls.clone();
    calls.sort();
    assert_eq!(calls, ["call-1", "call-2"]);
    assert_eq!(
        call_of(h, "t-1", "call-1").await.status,
        ToolCallStatus::Cancelled
    );
    assert_eq!(
        call_of(h, "t-1", "call-3").await.status,
        ToolCallStatus::Pending
    );
}

/// X1: an approved call never runs after a stop: the start finds it cancelled.
pub async fn x1_an_approved_call_never_runs_after_a_stop(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    let answered = h
        .store
        .record_input(
            answering("t-1", KIM, vec![Answer::approve("call-1")]),
            &quiet,
        )
        .await
        .unwrap();
    let mut carrier = start(h, "t-1", answered.continued[0].run_id.as_str()).await;
    let outcome = h
        .store
        .cancel(
            CancelTarget::Thread(thread("t-1")),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();

    assert_eq!(outcome.cancelled_calls, ["call-1"]);
    let started = carrier
        .start_calls(&*h.store, vec![by_approval("call-1")])
        .await;
    assert_eq!(
        started,
        vec![ToolCallStarted::WrongStatus(ToolCallStatus::Cancelled)]
    );
}

/// X1: cancelling a thread does it for every run of the thread.
pub async fn x1_cancelling_a_thread_stops_every_run(h: &Harness) {
    ended_on(h, "t-1", "r-0", Some(KIM), "call-1", approval("call-1")).await;
    running(h, "t-1", "r-1", OTHER_AGENT, Some(KIM)).await;
    queued(h, "t-1", "r-2", AGENT, Some(KIM)).await;
    queued(h, "t-2", "r-9", AGENT, Some(KIM)).await;
    let outcome = h
        .store
        .cancel(
            CancelTarget::Thread(thread("t-1")),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();

    assert_eq!(outcome.requested, vec![run_ref("t-1", "r-1")]);
    assert_eq!(outcome.cancelled, vec![run_ref("t-1", "r-2")]);
    assert_eq!(outcome.closed_questions, ["call-1"]);
    assert_eq!(run(h, "t-2", "r-9").await.status, RunStatus::Queued);
}

/// X1: cancelling a run that a queued run absorbed (R4) cancels the run that absorbed it.
pub async fn x1_cancelling_an_absorbed_request_cancels_the_run_that_absorbed_it(h: &Harness) {
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    h.store
        .request_run(new_run("t-1", "r-2", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap();
    assert_eq!(run(h, "t-1", "r-2").await.status, RunStatus::Merged);
    let outcome = cancel_run(h, "r-2").await;

    assert_eq!(outcome.cancelled, vec![run_ref("t-1", "r-1")]);
    assert_eq!(run(h, "t-1", "r-1").await.status, RunStatus::Cancelled);
    assert_eq!(run(h, "t-1", "r-2").await.status, RunStatus::Merged);
}

/// X1: cancelling a run merged into the running run (B2) asks the running run to stop,
/// following `merged_into` to its end.
pub async fn x1_cancelling_a_merged_run_stops_the_run_it_was_merged_into(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    queued(h, "t-1", "r-2", AGENT, Some(KIM)).await;
    // r-3 is absorbed by r-2, which the step then merges into r-1.
    h.store
        .request_run(new_run("t-1", "r-3", AGENT, Some(KIM)), &quiet)
        .await
        .unwrap();
    writer.begin_step(&*h.store, 1, true).await;
    assert_eq!(run(h, "t-1", "r-2").await.status, RunStatus::Merged);
    let outcome = cancel_run(h, "r-3").await;

    assert_eq!(outcome.requested, vec![run_ref("t-1", "r-1")]);
    assert!(run(h, "t-1", "r-1").await.cancel_requested_at.is_some());
}

fn expiring(question: NewQuestion, after: Duration) -> NewQuestion {
    NewQuestion {
        expires_in: Some(after),
        ..question
    }
}

fn recorded_approval(id: &str) -> NewQuestion {
    let mut q = approval(id);
    q.body.requested_by = Some(stonetread_core::Author::new(KIM));
    q.body.tool = Some("send_mail".into());
    q.body.arguments = Some(r#"{"to":"team@example.com"}"#.into());
    q
}

pub async fn a_policy_withdrawal_preserves_siblings_and_the_client_clock(h: &Harness) {
    let run = run_ref("t-1", "r-1");
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer
        .call(&*h.store, "m1", &["first", "second", "client"])
        .await;
    writer
        .finish(
            &*h.store,
            ending_on(vec![
                recorded_approval("first"),
                recorded_approval("second"),
                client_tool("client"),
            ]),
        )
        .await;
    let get = async |id: &str| question_of(h, "t-1", id).await;
    let q = get("first").await.to_pending();
    let sibling = get("second").await;
    let client = get("client").await;
    assert_eq!(client.expires_at, None);
    let invalid = h
        .store
        .withdraw_approval(&run, &q, CLIENT_TOOL_TIMEOUT, &|_| {
            vec![super::build::draft(&"Z".repeat(512))]
        })
        .await
        .unwrap_err();
    assert_eq!(invalid.code(), stonetread_core::ErrorCode::InvalidArgument);
    assert_eq!(get("first").await.status, QuestionStatus::Pending);
    assert_eq!(
        call_of(h, "t-1", "first").await.status,
        ToolCallStatus::AwaitingApproval
    );
    assert!(
        h.second
            .first_continuation(&run.scope, &q.agent, &q.run_id)
            .await
            .unwrap()
            .is_none()
    );
    let news = Recorder::default();
    let plan = news.news();
    let (won, next) = h
        .store
        .withdraw_approval(&run, &q, CLIENT_TOOL_TIMEOUT, &plan)
        .await
        .unwrap();
    assert!(won);
    let carrier = next.unwrap();
    assert_eq!(carrier.continues, Some(run.run_id.clone()));
    assert_eq!(carrier.status, RunStatus::Queued);
    let moment = news.moment();
    assert!(
        matches!(moment.news.as_slice(), [ThreadNews::Closed { question, status: QuestionStatus::Cancelled }] if question.id == q.id)
    );
    assert_eq!(moment.open_interrupts, [sibling.to_pending()]);
    assert_eq!(get("second").await, sibling);
    assert_eq!(get("client").await, client);
    let closed = get("first").await;
    let denied = call_of(h, "t-1", "first").await;
    assert!(stonetread_core::store::approval_withdrawn(&closed, &denied));
    assert_eq!(denied.allowed_by, None);
    assert_eq!(denied.grant_id, None);
    assert_eq!(
        h.second
            .withdraw_approval(&run, &q, CLIENT_TOOL_TIMEOUT, &quiet)
            .await
            .unwrap(),
        (true, None)
    );
    let result = h
        .second
        .record_input(
            answering("t-1", KIM, vec![Answer::approve("second")]),
            &quiet,
        )
        .await
        .unwrap();
    assert_eq!(result.continued[0].run_id, carrier.run_id);
    assert!(get("client").await.expires_at.is_some());
    assert_eq!(get("first").await, closed);
    assert_eq!(call_of(h, "t-1", "first").await, denied);
}

pub async fn withdrawal_cannot_replace_a_decision_or_an_overdue_approval(h: &Harness) {
    let run = run_ref("t-1", "r-1");
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer
        .call(&*h.store, "m1", &["answered", "overdue", "input"])
        .await;
    writer
        .finish(
            &*h.store,
            ending_on(vec![
                recorded_approval("answered"),
                expiring(recorded_approval("overdue"), Duration::from_secs(30)),
                ask_user("input"),
            ]),
        )
        .await;
    let take = async |id: &str| question_of(h, "t-1", id).await.to_pending();
    let answered = take("answered").await;
    let overdue = take("overdue").await;
    let input = take("input").await;
    h.store
        .record_input(
            answering("t-1", KIM, vec![Answer::reject("answered")]),
            &quiet,
        )
        .await
        .unwrap();
    h.advance(Duration::from_secs(31));
    for q in [answered, overdue, input] {
        assert_eq!(
            h.second
                .withdraw_approval(&run, &q, CLIENT_TOOL_TIMEOUT, &quiet)
                .await
                .unwrap(),
            (false, None)
        );
    }
    assert_eq!(
        call_of(h, "t-1", "answered").await.status,
        ToolCallStatus::Rejected
    );
    assert_eq!(
        question_of(h, "t-1", "answered").await.status,
        QuestionStatus::Answered
    );
    assert_eq!(
        question_of(h, "t-1", "input").await.status,
        QuestionStatus::Pending
    );
    assert!(expire(h, "overdue").await.is_some());
    assert_eq!(
        call_of(h, "t-1", "overdue").await.status,
        ToolCallStatus::Expired
    );
}

async fn expire(h: &Harness, id: &str) -> Option<stonetread_core::ExpiredQuestion> {
    h.store
        .expire_question(&thread("t-1"), &id.into(), CLIENT_TOOL_TIMEOUT, &quiet)
        .await
        .unwrap()
}

/// X2: only a pending question whose time has passed expires; it becomes `expired`. Check
/// group 26 (unknown result, one retry).
pub async fn x2_only_a_pending_question_past_its_time_expires(h: &Harness) {
    let minute = Duration::from_secs(60);
    ended_on(
        h,
        "t-1",
        "r-1",
        Some(KIM),
        "call-1",
        expiring(approval("call-1"), minute),
    )
    .await;
    none(&h.store.expired_questions(10).await.unwrap());
    assert!(expire(h, "call-1").await.is_none());
    h.advance(minute + Duration::from_secs(1));
    assert_eq!(
        h.store.expired_questions(10).await.unwrap(),
        vec![(thread("t-1"), "call-1".into())]
    );
    let expired = expire(h, "call-1").await.unwrap();

    assert_eq!(expired.question.id, "call-1");
    assert_eq!(
        question_of(h, "t-1", "call-1").await.status,
        QuestionStatus::Expired
    );
    assert!(expire(h, "call-1").await.is_none());
    none(&h.store.expired_questions(10).await.unwrap());
}

/// X2: the expired question's call is `expired`, and when the question gates its call the run
/// that carries on is picked as in C1. Check group 26 (unknown result, one retry).
pub async fn x2_an_expired_question_expires_its_call_and_picks_the_carrying_run(h: &Harness) {
    let minute = Duration::from_secs(60);
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-1", &["call-1"]).await;
    writer.start_calls(&*h.store, vec![by_gate("call-1")]).await;
    let lost = ToolCallUpdate {
        result: None,
        ..result(
            "call-1",
            &[ToolCallStatus::Running],
            ToolCallStatus::Unknown,
        )
    };
    writer.update_calls(&*h.store, vec![lost]).await;
    writer
        .finish(
            &*h.store,
            ending_on(vec![expiring(retry("call-1"), minute)]),
        )
        .await;
    h.advance(minute + Duration::from_secs(1));
    let expired = expire(h, "call-1:retry").await.unwrap();

    assert_eq!(
        call_of(h, "t-1", "call-1").await.status,
        ToolCallStatus::Expired
    );
    let carrier = expired.continued.unwrap();
    assert_eq!(carrier.continues, Some("r-1".into()));
    assert_eq!(carrier.status, RunStatus::Queued);
}

/// X2: a question that does not gate its call (a blocking `ask_user`, a client tool call)
/// expires its call and queues no run.
pub async fn x2_a_question_that_does_not_gate_its_call_queues_no_run(h: &Harness) {
    let minute = Duration::from_secs(60);
    ended_on(
        h,
        "t-1",
        "r-1",
        Some(KIM),
        "call-1",
        expiring(ask_user("call-1"), minute),
    )
    .await;
    h.advance(minute + Duration::from_secs(1));
    let expired = expire(h, "call-1").await.unwrap();

    assert_eq!(expired.continued, None);
    assert_eq!(
        call_of(h, "t-1", "call-1").await.status,
        ToolCallStatus::Expired
    );
    none(&super::build::queued_runs(h, "t-1").await);
}

/// X2: the call of a question that does not wait is left alone when the question expires.
pub async fn x2_the_call_of_a_question_that_does_not_wait_is_left_alone(h: &Harness) {
    let minute = Duration::from_secs(60);
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-1", &["call-1"]).await;
    let mut asked = posted("call-1", 1);
    asked.question.expires_in = Some(minute);
    asked.result = Some(result(
        "call-1",
        &[ToolCallStatus::Pending],
        ToolCallStatus::Succeeded,
    ));
    writer.post(&*h.store, asked).await;
    h.advance(minute + Duration::from_secs(1));
    let expired = expire(h, "call-1:q1").await.unwrap();

    assert_eq!(expired.continued, None);
    assert_eq!(
        question_of(h, "t-1", "call-1:q1").await.status,
        QuestionStatus::Expired
    );
    assert_eq!(
        call_of(h, "t-1", "call-1").await.status,
        ToolCallStatus::Succeeded
    );
}

/// X2: a question that does not wait expires, while its call waits on another question (the
/// retry, after the call's result was lost): the call is left alone, and approving the retry
/// still approves it.
pub async fn x2_a_call_waiting_on_its_retry_is_left_alone_by_a_question_that_does_not_wait(
    h: &Harness,
) {
    let minute = Duration::from_secs(60);
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-1", &["call-1"]).await;
    writer.start_calls(&*h.store, vec![by_gate("call-1")]).await;
    let mut asked = posted("call-1", 1);
    asked.question.expires_in = Some(minute);
    writer.post(&*h.store, asked).await;
    let lost = ToolCallUpdate {
        result: None,
        ..result(
            "call-1",
            &[ToolCallStatus::Running],
            ToolCallStatus::Unknown,
        )
    };
    writer.update_calls(&*h.store, vec![lost]).await;
    writer
        .finish(&*h.store, ending_on(vec![retry("call-1")]))
        .await;
    h.advance(minute + Duration::from_secs(1));
    expire(h, "call-1:q1").await.unwrap();

    assert_eq!(
        call_of(h, "t-1", "call-1").await.status,
        ToolCallStatus::AwaitingApproval
    );
    h.store
        .record_input(
            answering("t-1", KIM, vec![Answer::approve("call-1:retry")]),
            &quiet,
        )
        .await
        .unwrap();
    assert_eq!(
        call_of(h, "t-1", "call-1").await.status,
        ToolCallStatus::Approved
    );
}

/// A10, X3, D1: news from outside a run while a run is in progress goes inside that run: the
/// events of `record_input`, `expire_question`, `cancel` and `delete_thread` carry its id.
pub async fn x3_news_while_a_run_is_in_progress_carries_its_id(h: &Harness) {
    let recorder = Recorder::default();
    let plan = recorder.news();
    let minute = Duration::from_secs(60);
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-1", &["call-1"]).await;
    let mut expiring = posted("call-1", 1);
    expiring.question.expires_in = Some(minute);
    writer.post(&*h.store, expiring).await;
    writer.post(&*h.store, posted("call-1", 2)).await;
    let mut sent = input("t-1", LEE);
    sent.messages.push(said("m-1", "끼어든 말"));
    h.store.record_input(sent, &plan).await.unwrap();
    h.advance(minute + Duration::from_secs(1));
    h.store
        .expire_question(
            &thread("t-1"),
            &"call-1:q1".into(),
            CLIENT_TOOL_TIMEOUT,
            &plan,
        )
        .await
        .unwrap()
        .unwrap();
    h.store
        .cancel(
            CancelTarget::Run(run_ref("t-1", "r-1")),
            CLIENT_TOOL_TIMEOUT,
            &plan,
        )
        .await
        .unwrap();
    // The run still runs (its owner ends it); a question it posts now is closed by the delete.
    writer.post(&*h.store, posted("call-1", 3)).await;
    h.store.delete_thread(&thread("t-1"), &plan).await.unwrap();

    let moments = recorder.moments();
    assert_eq!(moments.len(), 4);
    assert!(
        moments
            .iter()
            .all(|moment| moment.running_run == Some("r-1".into()))
    );
    let news: Vec<_> = super::build::events(h, "t-1")
        .await
        .into_iter()
        .filter(|event| event.event_type == "CUSTOM")
        .map(|event| event.run_id)
        .collect();
    assert_eq!(news, vec![Some("r-1".into()); 4]);
}

/// X3: questions closed by a stop or an expiry are told through the plan.
pub async fn x3_closed_questions_are_told_through_the_plan(h: &Harness) {
    let minute = Duration::from_secs(60);
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-1", &["call-1", "call-2"]).await;
    writer
        .finish(
            &*h.store,
            ending_on(vec![
                approval("call-1"),
                expiring(approval("call-2"), minute),
            ]),
        )
        .await;
    h.advance(minute + Duration::from_secs(1));
    let expiry = Recorder::default();
    let plan = expiry.news();
    h.store
        .expire_question(&thread("t-1"), &"call-2".into(), CLIENT_TOOL_TIMEOUT, &plan)
        .await
        .unwrap();
    let stop = Recorder::default();
    let plan = stop.news();
    h.store
        .cancel(
            CancelTarget::Run(run_ref("t-1", "r-1")),
            CLIENT_TOOL_TIMEOUT,
            &plan,
        )
        .await
        .unwrap();

    let moment = expiry.moment();
    assert!(matches!(
        moment.news.as_slice(),
        [ThreadNews::Closed { question, status: QuestionStatus::Expired }] if question.id == "call-2"
    ));
    let open: Vec<&str> = moment
        .open_interrupts
        .iter()
        .map(|q| q.id.as_str())
        .collect();
    assert_eq!(open, vec!["call-1"]);
    let moment = stop.moment();
    assert!(matches!(
        moment.news.as_slice(),
        [ThreadNews::Closed { question, status: QuestionStatus::Cancelled }] if question.id == "call-1"
    ));
    none(&moment.open_interrupts);
}

/// X3, F5: the expiry that closes the thread's last pending interrupt starts the clock of the
/// pending client tool questions again.
pub async fn x3_expiring_the_last_interrupt_starts_the_client_tool_clock(h: &Harness) {
    let minute = Duration::from_secs(60);
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", client_tool("call-1")).await;
    let mut other = running(h, "t-1", "r-2", OTHER_AGENT, Some(KIM)).await;
    other.call(&*h.store, "a-2", &["call-2"]).await;
    other
        .finish(
            &*h.store,
            ending_on(vec![expiring(approval("call-2"), minute)]),
        )
        .await;
    assert_eq!(question_of(h, "t-1", "call-1").await.expires_at, None);
    h.advance(minute + Duration::from_secs(1));
    let before = h.store.now().await.unwrap();
    expire(h, "call-2").await.unwrap();
    let after = h.store.now().await.unwrap();

    let expires_at = question_of(h, "t-1", "call-1").await.expires_at.unwrap();
    let timeout = TimeDelta::try_from(CLIENT_TOOL_TIMEOUT).unwrap();
    assert!(before + timeout <= expires_at && expires_at <= after + timeout);
}

/// X3, F5: the stop that closes the thread's last pending interrupt starts the clock of the
/// pending client tool questions again.
pub async fn x3_a_stop_that_closes_the_last_interrupt_starts_the_client_tool_clock(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", client_tool("call-1")).await;
    let mut other = running(h, "t-1", "r-2", OTHER_AGENT, Some(KIM)).await;
    other.call(&*h.store, "a-2", &["call-2"]).await;
    other
        .finish(&*h.store, ending_on(vec![approval("call-2")]))
        .await;
    assert_eq!(question_of(h, "t-1", "call-1").await.expires_at, None);
    let before = h.store.now().await.unwrap();
    cancel_run(h, "r-2").await;
    let after = h.store.now().await.unwrap();

    let expires_at = question_of(h, "t-1", "call-1").await.expires_at.unwrap();
    let timeout = TimeDelta::try_from(CLIENT_TOOL_TIMEOUT).unwrap();
    assert!(before + timeout <= expires_at && expires_at <= after + timeout);
}

/// X4: `cancel_requests` lists, of the runs given, the running ones whose stop was asked for.
pub async fn x4_cancel_requests_lists_running_runs_asked_to_stop(h: &Harness) {
    running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    running(h, "t-2", "r-1", AGENT, Some(KIM)).await;
    queued(h, "t-3", "r-1", AGENT, Some(KIM)).await;
    cancel_run(h, "r-1").await;
    h.store
        .cancel(
            CancelTarget::Run(run_ref("t-3", "r-1")),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();
    let asked = h
        .store
        .cancel_requests(&[
            run_ref("t-1", "r-1"),
            run_ref("t-2", "r-1"),
            run_ref("t-3", "r-1"),
            run_ref("t-9", "r-9"),
        ])
        .await
        .unwrap();

    assert_eq!(asked, vec![run_ref("t-1", "r-1")]);
    assert_eq!(run(h, "t-1", "r-1").await.status, RunStatus::Running);
}

/// X4, with nothing given: an empty list of runs lists none, though a running run's stop was
/// asked for; an empty list of threads gives no thread head (a list never widens when empty).
pub async fn x4_an_empty_list_of_runs_or_threads_reads_nothing(h: &Harness) {
    running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    cancel_run(h, "r-1").await;
    assert_eq!(
        h.store
            .cancel_requests(&[run_ref("t-1", "r-1")])
            .await
            .unwrap(),
        vec![run_ref("t-1", "r-1")]
    );
    none(&h.store.cancel_requests(&[]).await.unwrap());
    assert_eq!(
        h.store.thread_heads(&["t-1".into()]).await.unwrap().len(),
        1
    );
    none(&h.store.thread_heads(&[]).await.unwrap());
}

/// X1: a cancel also cancels the call of every blocking question it closes, whichever run made
/// the call: here the run that carries an earlier run's step on asks "run it again?" about the
/// earlier run's call.
pub async fn x1_a_cancel_cancels_the_call_of_each_question_it_closes(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    let answered = h
        .store
        .record_input(
            answering("t-1", KIM, vec![Answer::approve("call-1")]),
            &quiet,
        )
        .await
        .unwrap();
    let carrier = answered.continued[0].run_id.clone();
    let mut writer = start(h, "t-1", carrier.as_str()).await;
    writer
        .start_calls(&*h.store, vec![by_approval("call-1")])
        .await;
    let lost = ToolCallUpdate {
        result: None,
        ..result(
            "call-1",
            &[ToolCallStatus::Running],
            ToolCallStatus::Unknown,
        )
    };
    writer.update_calls(&*h.store, vec![lost]).await;
    writer
        .finish(&*h.store, ending_on(vec![retry("call-1")]))
        .await;
    assert_eq!(call_of(h, "t-1", "call-1").await.run_id, "r-1");
    assert_eq!(
        call_of(h, "t-1", "call-1").await.status,
        ToolCallStatus::AwaitingApproval
    );
    let outcome = cancel_run(h, carrier.as_str()).await;

    assert_eq!(outcome.closed_questions, ["call-1:retry"]);
    assert_eq!(outcome.cancelled_calls, ["call-1"]);
    assert_eq!(
        call_of(h, "t-1", "call-1").await.status,
        ToolCallStatus::Cancelled
    );
}

pub async fn observed_stop_survives_an_earlier_ack(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-1", &["call-1", "call-2"]).await;
    let mut finish = ending_on(vec![approval("call-1"), client_tool("call-2")]);
    finish.observers = vec!["feed".to_owned()];
    writer.finish(&*h.store, finish).await;
    let original = run_ref("t-1", "r-1");
    let stops = vec!["stonetread.stop.feed".to_owned()];
    for invalid in [
        vec!["feed".to_owned()],
        vec![stops[0].clone(), stops[0].clone()],
    ] {
        assert!(
            h.store
                .cancel_observed(
                    CancelTarget::Run(original.clone()),
                    CLIENT_TOOL_TIMEOUT,
                    &quiet,
                    &invalid
                )
                .await
                .is_err()
        );
    }
    for _ in 0..2 {
        h.store
            .cancel_observed(
                CancelTarget::Run(original.clone()),
                CLIENT_TOOL_TIMEOUT,
                &quiet,
                &stops,
            )
            .await
            .unwrap();
    }
    h.store.observer_delivered(&original, "feed").await.unwrap();
    assert_eq!(run(h, "t-1", "r-1").await.status, RunStatus::Interrupted);
    let rows = h.store.due_observers(5).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].run, original);
    assert_eq!(rows[0].observer, stops[0]);
    h.store
        .observer_delivered(&original, &stops[0])
        .await
        .unwrap();
    h.store
        .cancel_observed(
            CancelTarget::Run(original),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
            &stops,
        )
        .await
        .unwrap();
    assert_eq!(h.store.undelivered_observers().await.unwrap(), 0);
}
