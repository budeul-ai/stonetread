//! A1 to A10 (`record_input`) and C1 to C4 (the run that carries on).

use std::time::Duration;

use serde_json::json;
use stonetread_core::{
    Answer, CancelTarget, ClientToolResult, ClosedQuestions, ErrorCode, GrantQuery, NewGrant,
    QuestionMessage, QuestionStatus, Remember, RunStatus, RunsOn, StoredRunRequest, ThreadId,
    ThreadNews, ToolCallId, ToolCallStarted, ToolCallStatus, ToolCallUpdate, ToolSpec,
};
use time::Duration as TimeDelta;

use super::Harness;
use super::build::{
    AGENT, CLIENT_TOOL_TIMEOUT, KIM, LEE, OTHER_AGENT, Recorder, agent, answer_message, answering,
    approval, approval_remembering, ask_user, by_approval, by_gate, call_of, client_tool, ended_on,
    ending_on, events, finish, gate_input, input, messages, new_run, none, picked_up_by_a_reader,
    posted, posted_and_finished, question_of, queued, queued_runs, quiet, result, retry, run,
    run_ref, running, runs, said, start, step_with_calls, thread,
};

use ToolCallStatus::{Approved, AwaitingApproval, Rejected, Running, Succeeded, Unknown};

async fn approve(h: &Harness, question: &str) -> stonetread_core::InputOutcome {
    h.store
        .record_input(
            answering("t-1", KIM, vec![Answer::approve(question)]),
            &quiet,
        )
        .await
        .unwrap()
}

/// A1: all of one call is stored or none of it.
pub async fn a1_a_call_that_fails_stores_nothing(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    let runs_before = runs(h, "t-1").await;
    let mut sent = answering("t-1", KIM, vec![Answer::approve("call-1")]);
    sent.messages.push(said("m-1", "승인합니다"));
    sent.tool_results.push(ClientToolResult::new("nope", "?"));
    let refused = h.store.record_input(sent, &quiet).await.unwrap_err();

    assert_eq!(refused.code(), ErrorCode::ToolCallNotFound);
    assert_eq!(
        question_of(h, "t-1", "call-1").await.status,
        QuestionStatus::Pending
    );
    assert_eq!(call_of(h, "t-1", "call-1").await.status, AwaitingApproval);
    assert!(
        messages(h, "t-1")
            .await
            .iter()
            .all(|message| message.id != "m-1")
    );
    assert_eq!(runs(h, "t-1").await, runs_before);
}

/// A3: an input question (a gate's input, a blocking `ask_user`) takes `Reply` or `Reject`;
/// an `Approve` on it is `INVALID_ARGUMENT`, and nothing of the input is stored.
pub async fn a3_an_input_question_takes_no_approval(h: &Harness) {
    for (thread, asked) in [("t-1", gate_input("call-1")), ("t-2", ask_user("call-1"))] {
        ended_on(h, thread, "r-1", Some(KIM), "call-1", asked).await;
        let before = messages(h, thread).await.len();
        let mut sent = answering(thread, KIM, vec![Answer::approve("call-1")]);
        sent.messages.push(said("m-1", "네"));
        let refused = h.store.record_input(sent, &quiet).await.unwrap_err();

        assert_eq!(refused.code(), ErrorCode::InvalidArgument, "{thread}");
        assert_eq!(
            question_of(h, thread, "call-1").await.status,
            QuestionStatus::Pending
        );
        assert_eq!(messages(h, thread).await.len(), before);
        none(&queued_runs(h, thread).await);
    }
}

/// A3: an approval or a retry question takes `Approve` or `Reject`; a `Reply` on it is
/// `INVALID_ARGUMENT`, and nothing of the input is stored.
pub async fn a3_an_approval_or_a_retry_takes_no_reply(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    let refused = h
        .store
        .record_input(
            answering("t-1", KIM, vec![Answer::reply("call-1", json!("네"))]),
            &quiet,
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert_eq!(call_of(h, "t-1", "call-1").await.status, AwaitingApproval);

    let mut writer = running(h, "t-2", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-1", &["call-1"]).await;
    writer.start_calls(&*h.store, vec![by_gate("call-1")]).await;
    let lost = ToolCallUpdate {
        result: None,
        ..result("call-1", &[Running], Unknown)
    };
    writer.update_calls(&*h.store, vec![lost]).await;
    writer
        .finish(&*h.store, ending_on(vec![retry("call-1")]))
        .await;
    let refused = h
        .store
        .record_input(
            answering("t-2", KIM, vec![Answer::reply("call-1:retry", json!(true))]),
            &quiet,
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert_eq!(
        question_of(h, "t-2", "call-1:retry").await.status,
        QuestionStatus::Pending
    );
}

/// The display name of the person a run was requested for.
const NAME: &str = "김지영";

/// In `thread`, r-1 requested for KIM with the display name, started, with call-1 made in a
/// step: its writer.
async fn named_run(h: &Harness, thread: &str) -> super::build::Writer {
    let mut request = new_run(thread, "r-1", AGENT, Some(KIM));
    request.request.requested_by_name = Some(NAME.into());
    h.store.request_run(request, &quiet).await.unwrap();
    let mut writer = start(h, thread, "r-1").await;
    writer.call(&*h.store, "a-1", &["call-1"]).await;
    writer
}

/// The stored request keeps the requester's display name: the run reads back with it, and the
/// runs the store makes from the asking run's request carry it on, the carrier of an answer
/// (C1), the reader of an answered question that does not wait (C3) and the carrier of an
/// expiry (X2). A request without it reads back without it.
pub async fn c1_c3_x2_the_requesters_name_is_carried_on(h: &Harness) {
    let name = Some(NAME.to_owned());
    // C1: an answered approval's carrier.
    let mut writer = named_run(h, "t-1").await;
    assert_eq!(run(h, "t-1", "r-1").await.request.requested_by_name, name);
    writer
        .finish(&*h.store, ending_on(vec![approval("call-1")]))
        .await;
    let carrier = approve(h, "call-1").await.continued[0].clone();
    assert_eq!(carrier.request.requested_by_name, name);

    // C3: the reader of an answer to a question that did not wait.
    let mut writer = named_run(h, "t-2").await;
    writer.post(&*h.store, posted("call-1", 1)).await;
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    let mut sent = input("t-2", KIM);
    sent.messages.push(answer_message("m-a", "call-1:q1", "네"));
    let reader = h.store.record_input(sent, &quiet).await.unwrap().continued[0].clone();
    assert_eq!(reader.request.requested_by_name, name);

    // X2: the carrier of an expired approval.
    let mut writer = named_run(h, "t-3").await;
    let minute = Duration::from_secs(60);
    let expiring = stonetread_core::NewQuestion {
        expires_in: Some(minute),
        ..approval("call-1")
    };
    writer.finish(&*h.store, ending_on(vec![expiring])).await;
    h.advance(minute + Duration::from_secs(1));
    let expired = h
        .store
        .expire_question(
            &thread("t-3"),
            &"call-1".into(),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(expired.continued.unwrap().request.requested_by_name, name);

    // Without a name: none.
    queued(h, "t-4", "r-1", AGENT, Some(KIM)).await;
    assert_eq!(run(h, "t-4", "r-1").await.request.requested_by_name, None);
}

/// A1, A5: a remembering answer in a call that then fails leaves no grant and no event.
pub async fn a1_a_failed_call_leaves_no_grant_and_no_event(h: &Harness) {
    ended_on_remembering(h, false).await;
    let events_before = events(h, "t-1").await.len();
    let recorder = Recorder::default();
    let mut sent = answering(
        "t-1",
        KIM,
        vec![Answer::approve("call-1").remember(Remember::Thread)],
    );
    sent.tool_results.push(ClientToolResult::new("nope", "?"));
    let refused = h
        .store
        .record_input(sent, &recorder.news())
        .await
        .unwrap_err();

    assert_eq!(refused.code(), ErrorCode::ToolCallNotFound);
    none(
        &h.store
            .grants(&GrantQuery::new().include_revoked())
            .await
            .unwrap(),
    );
    assert_eq!(events(h, "t-1").await.len(), events_before);
    assert_eq!(call_of(h, "t-1", "call-1").await.status, AwaitingApproval);
}

/// A2: an answer is taken only while its question is pending; the first one wins. Check
/// group 7 (answered once).
pub async fn a2_an_answer_is_taken_only_while_its_question_is_pending(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    approve(h, "call-1").await;
    let late = h
        .store
        .record_input(
            answering("t-1", LEE, vec![Answer::reject("call-1")]),
            &quiet,
        )
        .await
        .unwrap();

    assert_eq!(late.skipped, ["call-1"]);
    none(&late.answered);
    let question = question_of(h, "t-1", "call-1").await;
    assert_eq!(
        question
            .answered_by
            .as_ref()
            .map(stonetread_core::Author::id),
        Some(KIM)
    );
    assert_eq!(call_of(h, "t-1", "call-1").await.status, Approved);
}

/// A2, A5: the deadline applies while the question is still pending, before X2 runs.
pub async fn a2_late_answers_cannot_authorize_calls_before_the_expiry_sweep(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let calls = ["send", "input", "ask", "retry"];
    writer.call(&*h.store, "a-1", &calls).await;
    writer.start_calls(&*h.store, vec![by_gate("retry")]).await;
    let lost = ToolCallUpdate {
        result: None,
        ..result("retry", &[Running], Unknown)
    };
    writer.update_calls(&*h.store, vec![lost]).await;
    let mut questions = vec![
        approval_remembering("send", "mail.send", false),
        gate_input("input"),
        ask_user("ask"),
        retry("retry"),
    ];
    for question in &mut questions {
        question.expires_in = Some(Duration::from_secs(60));
    }
    writer.finish(&*h.store, ending_on(questions)).await;
    h.advance(Duration::from_secs(61));

    let late = answering(
        "t-1",
        KIM,
        vec![
            Answer::approve("send").remember(Remember::Always),
            Answer::reply("input", json!("yes")),
            Answer::reply("ask", json!("yes")),
            Answer::approve("retry:retry"),
        ],
    )
    .messages([said("m-1", "follow-up")]);
    let refused = h
        .store
        .record_input(late.clone().closed(ClosedQuestions::Fail), &quiet)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::QuestionNotPending);

    let outcome = h.store.record_input(late, &quiet).await.unwrap();
    assert_eq!(outcome.skipped, ["send", "input", "ask", "retry:retry"]);
    assert_eq!(outcome.messages.len(), 1);
    none(&outcome.answered);
    none(&queued_runs(h, "t-1").await);
    none(&h.store.grants(&GrantQuery::new()).await.unwrap());
    for call in calls {
        assert_eq!(call_of(h, "t-1", call).await.status, AwaitingApproval);
    }
    assert_eq!(h.store.expired_questions(10).await.unwrap().len(), 4);
}

/// A2: with `Skip`, an answer to a closed or unknown question is listed and the rest goes on.
pub async fn a2_with_skip_a_closed_question_is_listed_and_the_rest_goes_on(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    let mut sent = answering(
        "t-1",
        KIM,
        vec![Answer::approve("unknown-q"), Answer::approve("call-1")],
    );
    sent.messages.push(said("m-1", "승인합니다"));
    let outcome = h.store.record_input(sent, &quiet).await.unwrap();

    assert_eq!(outcome.skipped, ["unknown-q"]);
    assert_eq!(outcome.answered, ["call-1"]);
    assert_eq!(outcome.messages.len(), 1);
}

/// A2: with `Fail`, an answer to a closed question fails the call with `QUESTION_NOT_PENDING`
/// and nothing is stored.
pub async fn a2_with_fail_a_closed_question_fails_the_call(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    approve(h, "call-1").await;
    let mut sent = answering("t-1", KIM, vec![Answer::approve("call-1")]);
    sent.closed = ClosedQuestions::Fail;
    sent.messages.push(said("m-1", "다시 승인"));
    let refused = h.store.record_input(sent, &quiet).await.unwrap_err();

    assert_eq!(refused.code(), ErrorCode::QuestionNotPending);
    assert!(
        messages(h, "t-1")
            .await
            .iter()
            .all(|message| message.id != "m-1")
    );
}

async fn ended_on_two(
    h: &Harness,
    first: stonetread_core::NewQuestion,
    second: stonetread_core::NewQuestion,
) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-1", &["call-1", "call-2"]).await;
    writer
        .finish(&*h.store, ending_on(vec![first, second]))
        .await;
}

/// A3: an approval's `Approve` approves its call; `Reject` rejects it with the reason.
pub async fn a3_an_approval_approves_or_rejects_its_call(h: &Harness) {
    ended_on_two(h, approval("call-1"), approval("call-2")).await;
    h.store
        .record_input(
            answering(
                "t-1",
                KIM,
                vec![
                    Answer::approve("call-1"),
                    Answer::reject("call-2").reason("보내지 마"),
                ],
            ),
            &quiet,
        )
        .await
        .unwrap();

    assert_eq!(call_of(h, "t-1", "call-1").await.status, Approved);
    let rejected = call_of(h, "t-1", "call-2").await;
    assert_eq!(rejected.status, Rejected);
    assert_eq!(rejected.error.as_deref(), Some("보내지 마"));
}

/// A3: a retry question's `Approve` approves the call; `Reject` puts it back to `unknown`.
/// Check group 26 (unknown result, one retry).
pub async fn a3_a_retry_approves_or_goes_back_to_unknown(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-1", &["call-1", "call-2"]).await;
    writer
        .start_calls(&*h.store, vec![by_gate("call-1"), by_gate("call-2")])
        .await;
    let lost = |call| ToolCallUpdate {
        result: None,
        ..result(call, &[Running], Unknown)
    };
    writer
        .update_calls(&*h.store, vec![lost("call-1"), lost("call-2")])
        .await;
    writer
        .finish(&*h.store, ending_on(vec![retry("call-1"), retry("call-2")]))
        .await;
    h.store
        .record_input(
            answering(
                "t-1",
                KIM,
                vec![
                    Answer::approve("call-1:retry"),
                    Answer::reject("call-2:retry"),
                ],
            ),
            &quiet,
        )
        .await
        .unwrap();

    assert_eq!(call_of(h, "t-1", "call-1").await.status, Approved);
    assert_eq!(call_of(h, "t-1", "call-2").await.status, Unknown);
}

/// A3: a gate's input or a blocking `ask_user`: a reply approves the call, `Reject` rejects
/// it.
pub async fn a3_an_input_reply_approves_and_a_reject_rejects(h: &Harness) {
    ended_on_two(h, gate_input("call-1"), ask_user("call-2")).await;
    h.store
        .record_input(
            answering(
                "t-1",
                KIM,
                vec![
                    Answer::reply("call-1", json!({ "to": "kim@example.com" })),
                    Answer::reject("call-2"),
                ],
            ),
            &quiet,
        )
        .await
        .unwrap();

    assert_eq!(call_of(h, "t-1", "call-1").await.status, Approved);
    assert_eq!(call_of(h, "t-1", "call-2").await.status, Rejected);
}

/// A3: the question keeps the answer, who gave it and when. Check group 18 (answer, grant and
/// call status together).
pub async fn a3_the_question_keeps_the_answer_who_gave_it_and_when(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    let before = h.store.now().await.unwrap();
    let answer = Answer::reject("call-1").reason("아직");
    h.store
        .record_input(answering("t-1", KIM, vec![answer.clone()]), &quiet)
        .await
        .unwrap();
    let after = h.store.now().await.unwrap();

    let question = question_of(h, "t-1", "call-1").await;
    assert_eq!(question.status, QuestionStatus::Answered);
    assert_eq!(question.answer, Some(answer.to_stored()));
    assert_eq!(
        question
            .answered_by
            .as_ref()
            .map(stonetread_core::Author::id),
        Some(KIM)
    );
    let at = question.answered_at.unwrap();
    assert!(before <= at && at <= after);
}

/// A4: remembering on an answer whose question offered nothing is `REMEMBER_NOT_OFFERED`,
/// and nothing is stored.
pub async fn a4_remembering_what_was_not_offered_is_refused(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    let answer = Answer::approve("call-1").remember(Remember::Thread);
    let refused = h
        .store
        .record_input(answering("t-1", KIM, vec![answer]), &quiet)
        .await
        .unwrap_err();

    assert_eq!(refused.code(), ErrorCode::RememberNotOffered);
    assert_eq!(
        question_of(h, "t-1", "call-1").await.status,
        QuestionStatus::Pending
    );
    none(&h.store.grants(&GrantQuery::new()).await.unwrap());
}

/// A4: an answer other than an `Approve` to an approval that offers a key cannot remember: a
/// rejection of an approval that offers one, and an approval of a retry question, are
/// `REMEMBER_NOT_OFFERED`, and nothing is stored.
pub async fn a4_remembering_on_anything_but_an_approving_answer_is_refused(h: &Harness) {
    ended_on_remembering(h, false).await;
    let rejecting = Answer::reject("call-1").remember(Remember::Thread);
    let refused = h
        .store
        .record_input(answering("t-1", KIM, vec![rejecting]), &quiet)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::RememberNotOffered);
    assert_eq!(
        question_of(h, "t-1", "call-1").await.status,
        QuestionStatus::Pending
    );
    assert_eq!(
        call_of(h, "t-1", "call-1").await.status,
        ToolCallStatus::AwaitingApproval
    );

    let mut writer = running(h, "t-2", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-1", &["call-1"]).await;
    let mut asked = retry("call-1");
    asked.body.remember = approval_remembering("call-1", "mail.send", false)
        .body
        .remember;
    writer.finish(&*h.store, ending_on(vec![asked])).await;
    let approving_a_retry = Answer::approve("call-1:retry").remember(Remember::Thread);
    let refused = h
        .store
        .record_input(answering("t-2", KIM, vec![approving_a_retry]), &quiet)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::RememberNotOffered);
    assert_eq!(
        question_of(h, "t-2", "call-1:retry").await.status,
        QuestionStatus::Pending
    );
    none(&h.store.grants(&GrantQuery::new()).await.unwrap());
}

/// A run that made call-1 on the account team@example.com and ended on its approval, which
/// offers to remember `mail.send`.
async fn ended_on_remembering(h: &Harness, any_requester: bool) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-1", &["call-1"]).await;
    let gated = ToolCallUpdate {
        account: Some("team@example.com".into()),
        result: None,
        ..result(
            "call-1",
            &[ToolCallStatus::Pending],
            ToolCallStatus::Pending,
        )
    };
    writer.update_calls(&*h.store, vec![gated]).await;
    let mut question = approval_remembering("call-1", "mail.send", any_requester);
    question.body.account = Some("team@example.com".into());
    writer.finish(&*h.store, ending_on(vec![question])).await;
}

/// A5: an approving answer that remembers writes the grant in the same call: the asking
/// agent, the offered key, the call's account, the asking run's requester, this thread, the
/// answerer and the question. Check group 18 (answer, grant and call status together).
pub async fn a5_an_approval_that_remembers_writes_the_grant_with_it(h: &Harness) {
    ended_on_remembering(h, false).await;
    let answer = Answer::approve("call-1").remember(Remember::Thread);
    h.store
        .record_input(answering("t-1", "user:jiyoung", vec![answer]), &quiet)
        .await
        .unwrap();

    let grants = h.store.grants(&GrantQuery::new()).await.unwrap();
    assert_eq!(grants.len(), 1);
    let grant = &grants[0];
    assert_eq!(grant.agent, agent(AGENT));
    assert_eq!(grant.key, "mail.send");
    assert_eq!(grant.account.as_deref(), Some("team@example.com"));
    assert_eq!(
        grant.requested_by.as_ref().map(stonetread_core::Author::id),
        Some(KIM)
    );
    assert!(!grant.any_requester);
    assert_eq!(grant.thread, Some(thread("t-1")));
    assert_eq!(grant.granted_by.id(), "user:jiyoung");
    assert_eq!(grant.question_id, Some("call-1".into()));
    assert_eq!(grant.expires_at, None);
    assert_eq!(call_of(h, "t-1", "call-1").await.status, Approved);
    assert_eq!(
        question_of(h, "t-1", "call-1").await.status,
        QuestionStatus::Answered
    );
}

/// A5: a question that names another destination cannot create a grant.
pub async fn a5_a_different_connection_cannot_be_remembered(h: &Harness) {
    let mut question = approval_remembering("call-1", "mail.send", false);
    question.body.account = Some("other".into());
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", question).await;
    let answer = Answer::approve("call-1").remember(Remember::Thread);
    let refused = h
        .store
        .record_input(answering("t-1", KIM, vec![answer]), &quiet)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert_eq!(
        question_of(h, "t-1", "call-1").await.status,
        QuestionStatus::Pending
    );
    none(&h.store.grants(&GrantQuery::new()).await.unwrap());
}

/// A5: an offer with `expires_in` gives the grant `expires_at = now + expires_in`.
pub async fn a5_a_remembered_approval_expires_when_the_offer_says(h: &Harness) {
    let hour = Duration::from_secs(3600);
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-1", &["call-1"]).await;
    let mut asked = approval_remembering("call-1", "mail.send", false);
    if let Some(offer) = asked.body.remember.as_mut() {
        offer.expires_in = Some(hour);
    }
    writer.finish(&*h.store, ending_on(vec![asked])).await;
    let before = h.store.now().await.unwrap();
    let answer = Answer::approve("call-1").remember(Remember::Thread);
    h.store
        .record_input(answering("t-1", "user:jiyoung", vec![answer]), &quiet)
        .await
        .unwrap();
    let after = h.store.now().await.unwrap();

    let grants = h.store.grants(&GrantQuery::new()).await.unwrap();
    assert_eq!(grants.len(), 1);
    let expires_at = grants[0].expires_at.unwrap();
    let hour = TimeDelta::hours(1);
    assert!(before + hour <= expires_at && expires_at <= after + hour);
}

/// A5, G3: remembering what a live grant already covers renews that grant.
pub async fn a5_remembering_again_renews_the_live_grant(h: &Harness) {
    ended_on_remembering(h, false).await;
    h.store
        .put_grant(
            NewGrant::new(AGENT, "mail.send")
                .account("team@example.com")
                .requested_by(KIM)
                .thread(&ThreadId::from("t-1"))
                .granted_by(LEE),
        )
        .await
        .unwrap();
    let answer = Answer::approve("call-1").remember(Remember::Thread);
    h.store
        .record_input(answering("t-1", "user:jiyoung", vec![answer]), &quiet)
        .await
        .unwrap();

    let grants = h.store.grants(&GrantQuery::new()).await.unwrap();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].granted_by.id(), "user:jiyoung");
    assert_eq!(grants[0].question_id, Some("call-1".into()));
}

/// A5: an offer for anyone, remembered always, is a grant for anyone in every thread.
pub async fn a5_an_offer_for_anyone_remembered_always_holds_everywhere(h: &Harness) {
    ended_on_remembering(h, true).await;
    let answer = Answer::approve("call-1").remember(Remember::Always);
    h.store
        .record_input(answering("t-1", "user:jiyoung", vec![answer]), &quiet)
        .await
        .unwrap();

    let grants = h.store.grants(&GrantQuery::new()).await.unwrap();
    assert_eq!(grants.len(), 1);
    assert!(grants[0].any_requester);
    assert_eq!(grants[0].requested_by, None);
    assert_eq!(grants[0].thread, None);
}

/// A6: a client tool's result answers its question, moves the call to `succeeded` and is
/// stored as a tool message.
pub async fn a6_a_client_tool_result_answers_the_call_and_is_stored(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", client_tool("call-1")).await;
    let mut sent = input("t-1", KIM);
    sent.by = None;
    sent.tool_results
        .push(ClientToolResult::new("call-1", "맑음"));
    let outcome = h.store.record_input(sent, &quiet).await.unwrap();

    assert!(outcome.answered.contains(&"call-1".into()));
    assert_eq!(
        question_of(h, "t-1", "call-1").await.status,
        QuestionStatus::Answered
    );
    let call = call_of(h, "t-1", "call-1").await;
    assert_eq!(call.status, Succeeded);
    let stored = messages(h, "t-1")
        .await
        .into_iter()
        .find(|message| Some(message.seq) == call.result_seq)
        .unwrap();
    assert_eq!(stored.role, stonetread_core::Role::Tool);
    assert_eq!(stored.tool_call_id, Some("call-1".into()));
    assert_eq!(stored.content, "맑음");
    assert!(call.finished_at.is_some());
    // Nobody named: no answerer, and the tool message has no author and no run.
    let question = question_of(h, "t-1", "call-1").await;
    assert_eq!(question.answered_by, None);
    assert!(question.answered_at.is_some());
    assert_eq!((stored.author.clone(), stored.run_id.clone()), (None, None));
}

/// A6: a result given by a person records who answered the client tool question.
pub async fn a6_a_result_records_who_gave_it(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", client_tool("call-1")).await;
    let mut sent = input("t-1", KIM);
    sent.tool_results
        .push(ClientToolResult::new("call-1", "맑음"));
    h.store.record_input(sent, &quiet).await.unwrap();

    let question = question_of(h, "t-1", "call-1").await;
    assert_eq!(
        question
            .answered_by
            .as_ref()
            .map(stonetread_core::Author::id),
        Some(KIM)
    );
}

/// A6: a result for a call that already has one is listed in `ignored_tool_results`.
pub async fn a6_a_result_for_a_call_that_has_one_is_ignored(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", client_tool("call-1")).await;
    let send = || {
        let mut sent = input("t-1", KIM);
        sent.tool_results
            .push(ClientToolResult::new("call-1", "맑음"));
        sent
    };
    h.store.record_input(send(), &quiet).await.unwrap();
    let again = h.store.record_input(send(), &quiet).await.unwrap();

    assert_eq!(again.ignored_tool_results, ["call-1"]);
    let tool_messages = messages(h, "t-1")
        .await
        .into_iter()
        .filter(|message| message.role == stonetread_core::Role::Tool)
        .count();
    assert_eq!(tool_messages, 1);
}

/// A6: a result naming a call that is not in the thread is `TOOL_CALL_NOT_FOUND`.
pub async fn a6_a_result_for_an_unknown_call_is_refused(h: &Harness) {
    queued(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    let mut sent = input("t-1", KIM);
    sent.tool_results
        .push(ClientToolResult::new("call-404", "?"));
    let refused = h.store.record_input(sent, &quiet).await.unwrap_err();
    assert_eq!(refused.code(), ErrorCode::ToolCallNotFound);
}

/// A7: a message naming a pending question that did not wait answers it. Check group 12 (a
/// question that does not wait).
pub async fn a7_a_message_naming_a_posted_question_answers_it(h: &Harness) {
    posted_and_finished(h, "t-1", "r-1", Some(KIM), "call-1").await;
    let mut sent = input("t-1", KIM);
    sent.messages
        .push(answer_message("m-a", "call-1:q1", "스테이징부터"));
    let outcome = h.store.record_input(sent, &quiet).await.unwrap();

    none(&outcome.messages);
    assert_eq!(outcome.answer_messages.len(), 1);
    let question = question_of(h, "t-1", "call-1:q1").await;
    assert_eq!(question.status, QuestionStatus::Answered);
    assert_eq!(
        question.answer_message_seq,
        Some(outcome.answer_messages[0].seq)
    );
    assert_eq!(
        question
            .answered_by
            .as_ref()
            .map(stonetread_core::Author::id),
        Some(KIM)
    );
}

/// A7: a message naming a closed, blocking or unknown question is an ordinary message.
pub async fn a7_a_message_naming_another_question_is_ordinary(h: &Harness) {
    posted_and_finished(h, "t-1", "r-1", Some(KIM), "call-1").await;
    let mut first = input("t-1", KIM);
    first
        .messages
        .push(answer_message("m-a", "call-1:q1", "첫 답"));
    let reader = h.store.record_input(first, &quiet).await.unwrap().continued[0]
        .run_id
        .clone();
    let mut writer = start(h, "t-1", reader.as_str()).await;
    writer.call(&*h.store, "a-2", &["call-2"]).await;
    writer
        .finish(&*h.store, ending_on(vec![approval("call-2")]))
        .await;
    let mut sent = input("t-1", KIM);
    sent.messages = vec![
        answer_message("m-b", "call-1:q1", "두 번째 답"),
        answer_message("m-c", "call-2", "승인?"),
        answer_message("m-d", "nope", "?"),
    ];
    let outcome = h.store.record_input(sent, &quiet).await.unwrap();

    assert_eq!(outcome.messages.len(), 3);
    none(&outcome.answer_messages);
    assert_eq!(
        question_of(h, "t-1", "call-2").await.status,
        QuestionStatus::Pending
    );
    let kept = question_of(h, "t-1", "call-1:q1").await.answer.unwrap();
    assert_eq!(
        Answer::from_stored("call-1:q1".into(), kept).unwrap(),
        Answer::reply("call-1:q1", json!("첫 답"))
    );
}

/// A competing explicit reply follows A2 even if its caller saw the card while it was
/// pending. An ordinary message naming the same closed card still follows A7.
pub async fn a2_explicit_card_replies_check_pending_inside_the_write(h: &Harness) {
    let id = "call-1:q1";
    posted_and_finished(h, "t-1", "r-1", Some(KIM), "call-1").await;
    // The caller classified this as chat before the card was posted. Preserve both its
    // question reference and that decision even though the question is pending now.
    let mut chat = input("t-1", KIM).messages([answer_message("m-early", id, "ordinary")]);
    chat.question_messages
        .insert((None, "m-early".into()), QuestionMessage::Ordinary);
    let ordinary = h.store.record_input(chat, &quiet).await.unwrap();
    assert_eq!(ordinary.messages.len(), 1);
    assert_eq!(
        ordinary.messages[0].question_id.as_ref().unwrap().as_str(),
        id
    );
    none(&ordinary.answered);

    let replies = input("t-1", KIM)
        .messages([said("m-before", "before")])
        .reply_messages([
            answer_message("m-first", id, "first"),
            answer_message("m-late", id, "late"),
        ])
        .messages([answer_message("m-chat", id, "ordinary chat")]);
    let before = messages(h, "t-1").await;
    let error = h
        .store
        .record_input(replies.clone().closed(ClosedQuestions::Fail), &quiet)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::QuestionNotPending);
    assert_eq!(messages(h, "t-1").await, before);
    assert_eq!(
        question_of(h, "t-1", id).await.status,
        QuestionStatus::Pending
    );

    let result = h.second.record_input(replies, &quiet).await.unwrap();
    assert_eq!(result.answered, [id]);
    assert_eq!(result.skipped, [id]);
    assert_eq!(result.answer_messages.len(), 1);
    assert_eq!(result.answer_messages[0].id, "m-first");
    assert_eq!(
        result
            .messages
            .iter()
            .map(|m| m.id.as_str())
            .collect::<Vec<_>>(),
        ["m-before", "m-chat"]
    );
    assert_eq!(messages(h, "t-1").await.len(), before.len() + 3);
}

/// A8: an `Answer` naming a question that did not wait is `INVALID_ARGUMENT`.
pub async fn a8_an_answer_to_a_question_that_did_not_wait_is_invalid(h: &Harness) {
    posted_and_finished(h, "t-1", "r-1", Some(KIM), "call-1").await;
    let refused = h
        .store
        .record_input(
            answering(
                "t-1",
                KIM,
                vec![Answer::reply("call-1:q1", json!("스테이징부터"))],
            ),
            &quiet,
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert_eq!(
        question_of(h, "t-1", "call-1:q1").await.status,
        QuestionStatus::Pending
    );
}

/// A9, F5: the answer that closes the thread's last pending interrupt starts the clock of its
/// pending client tool questions again.
pub async fn a9_answering_the_last_interrupt_starts_the_client_tool_clock(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", client_tool("call-1")).await;
    let mut other = running(h, "t-1", "r-2", OTHER_AGENT, Some(KIM)).await;
    other.call(&*h.store, "a-2", &["call-2"]).await;
    other
        .finish(&*h.store, ending_on(vec![approval("call-2")]))
        .await;
    assert_eq!(question_of(h, "t-1", "call-1").await.expires_at, None);
    let before = h.store.now().await.unwrap();
    approve(h, "call-2").await;
    let after = h.store.now().await.unwrap();

    let expires_at = question_of(h, "t-1", "call-1").await.expires_at.unwrap();
    let timeout = TimeDelta::try_from(CLIENT_TOOL_TIMEOUT).unwrap();
    assert!(before + timeout <= expires_at && expires_at <= after + timeout);
}

/// A10: the plan is called once, after everything else, with the visible messages, each
/// answered question and each client tool result; with no run in progress its events are a
/// wrapping run with no run id.
pub async fn a10_the_plan_is_called_once_with_everything_the_call_did(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-1", &["call-1", "call-3"]).await;
    writer
        .write_step(
            &*h.store,
            step_with_calls("a-2", &["call-2"], RunsOn::Client),
        )
        .await;
    writer.post(&*h.store, posted("call-3", 1)).await;
    writer
        .finish(
            &*h.store,
            ending_on(vec![approval("call-1"), client_tool("call-2")]),
        )
        .await;
    let events_before = events(h, "t-1").await.len();
    let recorder = Recorder::default();
    let plan = recorder.news();
    let mut sent = answering("t-1", KIM, vec![Answer::approve("call-1")]);
    sent.tool_results
        .push(ClientToolResult::new("call-2", "맑음"));
    sent.messages = vec![
        said("m-1", "고마워"),
        answer_message("m-a", "call-3:q1", "네"),
    ];
    h.store.record_input(sent, &plan).await.unwrap();

    let moment = recorder.moment();
    assert_eq!(moment.running_run, None);
    none(&moment.open_interrupts);
    let answered: Vec<(&str, bool)> = moment
        .news
        .iter()
        .filter_map(|news| match news {
            ThreadNews::Answered {
                question,
                answer_message,
            } => Some((question.id.as_str(), answer_message.is_some())),
            _ => None,
        })
        .collect();
    assert!(answered.contains(&("call-1", false)));
    assert!(answered.contains(&("call-3:q1", true)));
    assert!(moment.news.iter().any(|news| matches!(
        news,
        ThreadNews::ClientToolResult { call, .. } if call == "call-2"
    )));
    let told: Vec<&ThreadNews> = moment
        .news
        .iter()
        .filter(|news| matches!(news, ThreadNews::Messages { .. }))
        .collect();
    let [ThreadNews::Messages { messages: told }] = told.as_slice() else {
        panic!("one Messages entry");
    };
    let ids: Vec<&str> = told.iter().map(|message| message.id.as_str()).collect();
    assert_eq!(ids, vec!["m-1"]);
    let log = events(h, "t-1").await;
    assert_eq!(log.len(), events_before + 2);
    assert!(
        log[events_before..]
            .iter()
            .all(|event| event.run_id.is_none())
    );
}

/// C1: an answer to a blocking question picks the queued run of the asking agent whose
/// requester is the asking run's, which then carries the step on.
pub async fn c1_an_answer_picks_the_queued_run_of_the_agent_and_requester(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    queued(h, "t-1", "r-2", AGENT, Some(LEE)).await;
    queued(h, "t-1", "r-3", AGENT, Some(KIM)).await;
    let outcome = approve(h, "call-1").await;

    assert_eq!(outcome.continued.len(), 1);
    assert_eq!(outcome.continued[0].run_id, "r-3");
    assert_eq!(run(h, "t-1", "r-3").await.continues, Some("r-1".into()));
    assert_eq!(run(h, "t-1", "r-2").await.continues, None);
}

/// C1: with no such queued run, a new queued run carries the step on, with the asking run's
/// requester and request, and client tools not given (`None`: the engine resolves them when
/// the run starts). Check group 27 (the carrying run waits for nothing).
pub async fn c1_without_one_a_new_run_carries_the_step_on(h: &Harness) {
    let mut request = new_run("t-1", "r-1", AGENT, Some(KIM));
    request.request.client_tools = Some(vec![
        ToolSpec::builder("location")
            .description("Where am I?")
            .parameters(json!({}))
            .build(),
    ]);
    request.request.skills = vec!["deploy".into()];
    h.store.request_run(request, &quiet).await.unwrap();
    let mut writer = start(h, "t-1", "r-1").await;
    writer.call(&*h.store, "a-1", &["call-1"]).await;
    writer
        .finish(&*h.store, ending_on(vec![approval("call-1")]))
        .await;
    let outcome = approve(h, "call-1").await;

    let carrier = &outcome.continued[0];
    assert_eq!(carrier.status, RunStatus::Queued);
    assert_eq!(carrier.agent, agent(AGENT));
    assert_eq!(carrier.continues, Some("r-1".into()));
    assert_eq!(carrier.starts_after, None);
    assert_eq!(
        carrier
            .requested_by
            .as_ref()
            .map(stonetread_core::Author::id),
        Some(KIM)
    );
    let asking = run(h, "t-1", "r-1").await.request;
    assert_eq!(asking.client_tools.as_ref().map(Vec::len), Some(1));
    assert_eq!(carrier.request.client_tools, None);
    assert_eq!(
        carrier.request,
        StoredRunRequest {
            client_tools: None,
            ..asking
        }
    );
    assert_eq!(
        run(h, "t-1", carrier.run_id.as_str()).await.request,
        carrier.request
    );
    assert_eq!(queued_runs(h, "t-1").await.len(), 1);
}

/// C1: a run that was already queued keeps its own request as it is: its client tools not
/// given, given and empty, or given, whatever the asking run offered.
pub async fn c1_a_picked_run_keeps_its_request_as_it_is(h: &Harness) {
    let tool = |name: &str| {
        ToolSpec::builder(name)
            .description("a client tool")
            .parameters(json!({}))
            .build()
    };
    let cases = [
        ("t-1", None),
        ("t-2", Some(Vec::new())),
        ("t-3", Some(vec![tool("camera")])),
    ];
    for (scope, own_tools) in &cases {
        let mut asking = new_run(scope, "r-1", AGENT, Some(KIM));
        asking.request.client_tools = Some(vec![tool("location")]);
        h.store.request_run(asking, &quiet).await.unwrap();
        let mut writer = start(h, scope, "r-1").await;
        writer.call(&*h.store, "a-1", &["call-1"]).await;
        writer
            .finish(&*h.store, ending_on(vec![approval("call-1")]))
            .await;
        let mut later = new_run(scope, "r-2", AGENT, Some(KIM));
        later.request.skills = vec!["deploy".into()];
        later.request.client_tools.clone_from(own_tools);
        h.store.request_run(later, &quiet).await.unwrap();
        h.store
            .record_input(
                answering(scope, KIM, vec![Answer::approve("call-1")]),
                &quiet,
            )
            .await
            .unwrap();
    }

    for (scope, own_tools) in cases {
        let picked = run(h, scope, "r-2").await;
        assert_eq!(picked.continues, Some("r-1".into()), "{scope}");
        assert_eq!(picked.request.skills, vec!["deploy".to_owned()]);
        assert_eq!(picked.request.client_tools, own_tools, "{scope}");
    }
}

/// C3, X2: a run the store makes to read an answer or to carry an expired question's step on
/// has the asking run's request with client tools not given (`None`), whatever the asking run
/// offered. (The sweep, C4, makes its runs the same way.)
pub async fn c3_x2_a_run_the_store_makes_is_given_no_client_tools(h: &Harness) {
    let offering = |scope: &str| {
        let mut asking = new_run(scope, "r-1", AGENT, Some(KIM));
        asking.request.client_tools = Some(vec![
            ToolSpec::builder("location")
                .description("Where am I?")
                .parameters(json!({}))
                .build(),
        ]);
        asking.request.skills = vec!["deploy".into()];
        asking
    };
    let not_given = |request: &StoredRunRequest| StoredRunRequest {
        client_tools: None,
        ..request.clone()
    };

    // C3: an answer to a question that did not wait, after the asking run ended.
    h.store.request_run(offering("t-1"), &quiet).await.unwrap();
    let mut writer = start(h, "t-1", "r-1").await;
    writer.call(&*h.store, "m-r-1", &["call-1"]).await;
    writer.post(&*h.store, posted("call-1", 1)).await;
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    let mut sent = input("t-1", KIM);
    sent.messages.push(answer_message("m-a", "call-1:q1", "네"));
    let reader = h.store.record_input(sent, &quiet).await.unwrap().continued;
    let asking = run(h, "t-1", "r-1").await.request;
    assert_eq!(reader.len(), 1);
    assert_ne!(reader[0].run_id, "r-1");
    assert_eq!(reader[0].request, not_given(&asking));

    // X2: an expired question about a call whose result is unknown.
    let minute = Duration::from_secs(60);
    h.store.request_run(offering("t-2"), &quiet).await.unwrap();
    let mut writer = start(h, "t-2", "r-1").await;
    writer.call(&*h.store, "m-r-1", &["call-1"]).await;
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
    let asked = stonetread_core::NewQuestion {
        expires_in: Some(minute),
        ..retry("call-1")
    };
    writer.finish(&*h.store, ending_on(vec![asked])).await;
    h.advance(minute + Duration::from_secs(1));
    let expired = h
        .store
        .expire_question(
            &"t-2".into(),
            &"call-1:retry".into(),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap()
        .unwrap();
    let carrier = expired.continued.unwrap();
    let asking = run(h, "t-2", "r-1").await.request;
    assert_eq!(carrier.request, not_given(&asking));
    assert_eq!(
        run(h, "t-2", carrier.run_id.as_str())
            .await
            .request
            .client_tools,
        None
    );
}

/// C1: when the input gives the client tools the sender's screen offers now, the run that
/// carries the step on stores them, replacing what it had, an empty list included: a new
/// carrier given `Some([])` offers none, a picked queued run that had `[a]` now has `[b]`.
/// Not given (`None`), a new carrier stores `None`, as before.
pub async fn c1_the_screens_client_tools_go_to_the_run_that_carries_on(h: &Harness) {
    let tool = |name: &str| {
        ToolSpec::builder(name)
            .description("a client tool")
            .parameters(json!({}))
            .build()
    };
    let offering = |scope: &str, run_id: &str, tools: Vec<ToolSpec>| {
        let mut request = new_run(scope, run_id, AGENT, Some(KIM));
        request.request.client_tools = Some(tools);
        request
    };
    for scope in ["t-1", "t-2", "t-3"] {
        h.store
            .request_run(offering(scope, "r-1", vec![tool("location")]), &quiet)
            .await
            .unwrap();
        let mut writer = start(h, scope, "r-1").await;
        writer.call(&*h.store, "a-1", &["call-1"]).await;
        writer
            .finish(&*h.store, ending_on(vec![approval("call-1")]))
            .await;
    }
    h.store
        .request_run(offering("t-2", "r-2", vec![tool("a")]), &quiet)
        .await
        .unwrap();
    let answer = async |scope: &str, tools: Option<Vec<ToolSpec>>| {
        let mut sent = answering(scope, KIM, vec![Answer::approve("call-1")]);
        sent.client_tools = tools;
        let continued = h.store.record_input(sent, &quiet).await.unwrap().continued;
        assert_eq!(continued.len(), 1, "{scope}");
        let stored = run(h, scope, continued[0].run_id.as_str()).await;
        assert_eq!(stored.request, continued[0].request, "{scope}");
        stored
    };

    let made = answer("t-1", Some(Vec::new())).await;
    assert_eq!(made.continues, Some("r-1".into()));
    assert_eq!(made.request.client_tools, Some(Vec::new()));
    let picked = answer("t-2", Some(vec![tool("b")])).await;
    assert_eq!(picked.run_id, "r-2");
    assert_eq!(picked.request.client_tools, Some(vec![tool("b")]));
    let not_given = answer("t-3", None).await;
    assert_eq!(not_given.request.client_tools, None);
    assert_eq!(
        run(h, "t-1", "r-1").await.request.client_tools,
        Some(vec![tool("location")])
    );
}

/// C3: the screen's client tools, when given, go to a queued run that reads an answer (a new
/// one here), not to a running run that reads it.
pub async fn c3_the_screens_client_tools_go_to_a_queued_reader_only(h: &Harness) {
    let tool = |name: &str| {
        ToolSpec::builder(name)
            .description("a client tool")
            .parameters(json!({}))
            .build()
    };
    let answer = async |scope: &str| {
        let mut sent = input(scope, KIM);
        sent.messages.push(answer_message("m-a", "call-1:q1", "네"));
        sent.client_tools = Some(vec![tool("b")]);
        h.store.record_input(sent, &quiet).await.unwrap().continued
    };
    posted_and_finished(h, "t-1", "r-1", Some(KIM), "call-1").await;
    let reader = answer("t-1").await;
    assert_eq!(reader.len(), 1);
    assert_eq!(reader[0].status, RunStatus::Queued);
    assert_eq!(
        run(h, "t-1", reader[0].run_id.as_str())
            .await
            .request
            .client_tools,
        Some(vec![tool("b")])
    );

    posted_and_finished(h, "t-2", "r-1", Some(KIM), "call-1").await;
    let mut running_one = new_run("t-2", "r-2", AGENT, Some(KIM));
    running_one.request.client_tools = Some(vec![tool("a")]);
    h.store.request_run(running_one, &quiet).await.unwrap();
    start(h, "t-2", "r-2").await;
    let reader = answer("t-2").await;
    assert_eq!(reader.len(), 1);
    assert_eq!(reader[0].run_id, "r-2");
    assert_eq!(reader[0].request.client_tools, Some(vec![tool("a")]));
    assert_eq!(
        run(h, "t-2", "r-2").await.request.client_tools,
        Some(vec![tool("a")])
    );
}

/// C1: a client tool's result picks the run that carries the step on, like an answer.
pub async fn c1_a_client_tool_result_picks_the_carrying_run(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", client_tool("call-1")).await;
    let mut sent = input("t-1", KIM);
    sent.tool_results
        .push(ClientToolResult::new("call-1", "맑음"));
    let outcome = h.store.record_input(sent, &quiet).await.unwrap();

    assert_eq!(outcome.continued.len(), 1);
    assert_eq!(outcome.continued[0].continues, Some("r-1".into()));
}

/// C2: runs that were to start after the asking run now start after the picked run. Check
/// group 27 (the carrying run waits for nothing).
pub async fn c2_runs_that_waited_for_the_asking_run_wait_for_the_picked_one(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    let mut follows = new_run("t-1", "w-1", OTHER_AGENT, Some(KIM));
    follows.starts_after = Some("r-1".into());
    h.store.request_run(follows, &quiet).await.unwrap();
    let outcome = approve(h, "call-1").await;

    let carrier = outcome.continued[0].run_id.clone();
    assert_eq!(run(h, "t-1", "w-1").await.starts_after, Some(carrier));
}

/// C3: the asking run reads an answer to its question while it still runs.
pub async fn c3_the_asking_run_reads_an_answer_while_it_runs(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-1", &["call-1"]).await;
    writer.post(&*h.store, posted("call-1", 1)).await;
    let mut sent = input("t-1", KIM);
    sent.messages.push(answer_message("m-a", "call-1:q1", "네"));
    let outcome = h.store.record_input(sent, &quiet).await.unwrap();

    assert_eq!(outcome.continued.len(), 1);
    assert_eq!(outcome.continued[0].run_id, "r-1");
    none(&queued_runs(h, "t-1").await);
}

async fn answer_posted(h: &Harness) -> stonetread_core::InputOutcome {
    let mut sent = input("t-1", KIM);
    sent.messages.push(answer_message("m-a", "call-1:q1", "네"));
    h.store.record_input(sent, &quiet).await.unwrap()
}

/// C3: else the agent's running run reads it, if that run has the asking run's requester.
pub async fn c3_else_the_agents_running_run_of_that_requester_reads_it(h: &Harness) {
    posted_and_finished(h, "t-1", "r-1", Some(KIM), "call-1").await;
    running(h, "t-1", "r-2", AGENT, Some(KIM)).await;
    let outcome = answer_posted(h).await;

    assert_eq!(outcome.continued.len(), 1);
    assert_eq!(outcome.continued[0].run_id, "r-2");
    none(&queued_runs(h, "t-1").await);
}

/// C3: else the agent's queued run for that requester reads it.
pub async fn c3_else_its_queued_run_for_that_requester_reads_it(h: &Harness) {
    posted_and_finished(h, "t-1", "r-1", Some(KIM), "call-1").await;
    running(h, "t-1", "r-2", OTHER_AGENT, Some(KIM)).await;
    queued(h, "t-1", "r-3", AGENT, Some(KIM)).await;
    let outcome = answer_posted(h).await;

    assert_eq!(outcome.continued.len(), 1);
    assert_eq!(outcome.continued[0].run_id, "r-3");
}

/// C3: else a new run that carries the asking run on; a run of another requester never reads
/// it.
pub async fn c3_else_a_new_run_and_never_one_of_another_requester(h: &Harness) {
    posted_and_finished(h, "t-1", "r-1", Some(KIM), "call-1").await;
    running(h, "t-1", "r-2", AGENT, Some(LEE)).await;
    let outcome = answer_posted(h).await;

    assert_eq!(outcome.continued.len(), 1);
    let reader = &outcome.continued[0];
    assert_ne!(reader.run_id, "r-2");
    assert_eq!(reader.status, RunStatus::Queued);
    assert_eq!(reader.continues, Some("r-1".into()));
    assert_eq!(
        reader
            .requested_by
            .as_ref()
            .map(stonetread_core::Author::id),
        Some(KIM)
    );
}

/// X1: cancelling the run that carries a stopped step on stops the step: the approved call is
/// cancelled, and it never starts.
pub async fn x1_cancelling_the_carrier_stops_the_step_it_carries_on(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    let outcome = approve(h, "call-1").await;
    let stopped = h
        .store
        .cancel(
            CancelTarget::Run(outcome.continued[0].run_ref()),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();

    assert_eq!(stopped.cancelled, vec![outcome.continued[0].run_ref()]);
    assert_eq!(stopped.cancelled_calls, vec![ToolCallId::from("call-1")]);
    assert_eq!(
        call_of(h, "t-1", "call-1").await.status,
        ToolCallStatus::Cancelled
    );
    let mut next = running(h, "t-1", "r-2", AGENT, Some(KIM)).await;
    assert_eq!(
        next.start_calls(&*h.store, vec![by_approval("call-1")])
            .await,
        vec![ToolCallStarted::WrongStatus(ToolCallStatus::Cancelled)]
    );
}

/// X1: cancelling the asking run stops the run that carries its step on.
pub async fn x1_cancelling_the_asking_run_stops_its_carrier(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    let carrier = approve(h, "call-1").await.continued[0].run_ref();
    let stopped = h
        .store
        .cancel(
            CancelTarget::Run(run_ref("t-1", "r-1")),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();

    assert_eq!(stopped.cancelled, vec![carrier.clone()]);
    assert_eq!(
        run(h, "t-1", carrier.run_id.as_str()).await.status,
        RunStatus::Cancelled
    );
    assert_eq!(
        call_of(h, "t-1", "call-1").await.status,
        ToolCallStatus::Cancelled
    );
}

/// X1: `cancel(Thread)` leaves a rejected call without a result as it is: rejected.
pub async fn x1_a_stopped_thread_leaves_a_rejected_call_rejected(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", approval("call-1")).await;
    h.store
        .record_input(
            answering("t-1", KIM, vec![Answer::reject("call-1")]),
            &quiet,
        )
        .await
        .unwrap();
    h.store
        .cancel(
            CancelTarget::Thread("t-1".into()),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();

    assert_eq!(call_of(h, "t-1", "call-1").await.status, Rejected);
}

/// C1: the agent's queued run that only reads an answer (its `continues` has no owed step) is
/// picked as a carrier and then continues the asking run.
pub async fn c1_a_queued_reader_picked_as_a_carrier_continues_the_step(h: &Harness) {
    let picked = picked_up_by_a_reader(h, Answer::approve("call-2")).await;

    assert_eq!(picked.continues, Some("r-2".into()));
    assert_eq!(
        run(h, "t-1", picked.run_id.as_str()).await.continues,
        Some("r-2".into())
    );
}

/// C1, P1: after its `continues` moved to the step it carries, that run still reads the answer
/// it was made to read.
pub async fn p1_a_reader_picked_as_a_carrier_still_reads_its_answer(h: &Harness) {
    let picked = picked_up_by_a_reader(h, Answer::approve("call-2")).await;
    let mut writer = start(h, "t-1", picked.run_id.as_str()).await;
    let prepared = writer.prepare(&*h.store, Vec::new()).await;

    assert_eq!(prepared.answers_read, ["call-1:q1"]);
    assert_eq!(
        question_of(h, "t-1", "call-1:q1").await.read_by,
        Some(picked.run_id)
    );
}

/// X1: stopping that run stops the step it picked up: an approved call is cancelled.
pub async fn x1_stopping_a_reader_that_carries_a_step_stops_the_step(h: &Harness) {
    let picked = picked_up_by_a_reader(h, Answer::approve("call-2")).await;
    h.store
        .cancel(
            CancelTarget::Run(picked.run_ref()),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();

    assert_eq!(
        call_of(h, "t-1", "call-2").await.status,
        ToolCallStatus::Cancelled
    );
}

/// X1: stopping the carrier of a rejected call (a reader it picked up) leaves the call
/// rejected.
pub async fn x1_stopping_the_carrier_of_a_rejected_call_leaves_it_rejected(h: &Harness) {
    let picked = picked_up_by_a_reader(h, Answer::reject("call-2")).await;
    h.store
        .cancel(
            CancelTarget::Run(picked.run_ref()),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();

    assert_eq!(call_of(h, "t-1", "call-2").await.status, Rejected);
}

/// C1, X2, X1: an expired approval picks the queued reader as its carrier too; stopping that
/// run leaves the call expired.
pub async fn x2_an_expired_approval_is_carried_by_the_queued_reader(h: &Harness) {
    posted_and_finished(h, "t-1", "r-1", Some(KIM), "call-1").await;
    let minute = Duration::from_secs(60);
    let expiring = stonetread_core::NewQuestion {
        expires_in: Some(minute),
        ..approval("call-2")
    };
    ended_on(h, "t-1", "r-2", Some(KIM), "call-2", expiring).await;
    let reader = answer_posted(h).await.continued[0].clone();
    h.advance(minute + Duration::from_secs(1));
    let expired = h
        .store
        .expire_question(
            &thread("t-1"),
            &"call-2".into(),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap()
        .unwrap();
    let carrier = expired.continued.unwrap();
    assert_eq!(carrier.run_id, reader.run_id);
    assert_eq!(carrier.continues, Some("r-2".into()));
    h.store
        .cancel(
            CancelTarget::Run(carrier.run_ref()),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();

    assert_eq!(
        call_of(h, "t-1", "call-2").await.status,
        ToolCallStatus::Expired
    );
}

/// A4: an offer whose key is empty offers nothing.
pub async fn a4_an_offer_without_a_key_offers_nothing(h: &Harness) {
    let mut asked = approval_remembering("call-1", "", false);
    asked.body.remember.as_mut().unwrap().key.clear();
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", asked).await;
    let answer = Answer::approve("call-1").remember(Remember::Thread);
    let refused = h
        .store
        .record_input(answering("t-1", KIM, vec![answer]), &quiet)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::RememberNotOffered);
}

/// A5: a remembering answer must say who gave it: `INVALID_ARGUMENT`, nothing stored.
pub async fn a5_remembering_without_who_answered_is_invalid(h: &Harness) {
    ended_on_remembering(h, false).await;
    let mut sent = answering(
        "t-1",
        KIM,
        vec![Answer::approve("call-1").remember(Remember::Thread)],
    );
    sent.by = None;
    let refused = h.store.record_input(sent, &quiet).await.unwrap_err();

    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert_eq!(
        question_of(h, "t-1", "call-1").await.status,
        QuestionStatus::Pending
    );
    none(&h.store.grants(&GrantQuery::new()).await.unwrap());
}

/// A6: the question of a client tool call keeps no copy of the result; the result's tool
/// message is stored under the screen's id when given.
pub async fn a6_a_result_is_stored_under_the_screens_message_id(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", client_tool("call-1")).await;
    let mut sent = input("t-1", KIM);
    sent.tool_results
        .push(ClientToolResult::new("call-1", "맑음").message_id("tool-msg-1"));
    h.store.record_input(sent, &quiet).await.unwrap();

    let answer = question_of(h, "t-1", "call-1").await.answer.unwrap();
    assert_eq!(
        Answer::from_stored("call-1".into(), answer).unwrap(),
        Answer::reply("call-1", serde_json::Value::Null)
    );
    let stored = messages(h, "t-1")
        .await
        .into_iter()
        .find(|message| message.id == "tool-msg-1")
        .unwrap();
    assert_eq!(
        (stored.author.as_ref(), stored.run_id.as_ref()),
        (None, None)
    );
    assert_eq!(
        call_of(h, "t-1", "call-1").await.result_seq,
        Some(stored.seq)
    );
}

/// A6: a screen's id the thread already has, for a call without a result, is
/// `INVALID_ARGUMENT` (unlike K4), and nothing of the input is stored.
pub async fn a6_a_message_id_already_in_the_thread_is_refused(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", client_tool("call-1")).await;
    let mut first = input("t-1", KIM);
    first.messages.push(said("tool-msg-1", "먼저 온 메시지"));
    h.store.record_input(first, &quiet).await.unwrap();
    let before = messages(h, "t-1").await.len();
    let mut sent = input("t-1", KIM);
    sent.messages.push(said("m-2", "결과 보냅니다"));
    sent.tool_results
        .push(ClientToolResult::new("call-1", "맑음").message_id("tool-msg-1"));
    let refused = h.store.record_input(sent, &quiet).await.unwrap_err();

    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert_eq!(messages(h, "t-1").await.len(), before);
    let call = call_of(h, "t-1", "call-1").await;
    assert_eq!(call.status, ToolCallStatus::AwaitingClient);
    assert_eq!(call.result_seq, None);
    assert_eq!(
        question_of(h, "t-1", "call-1").await.status,
        QuestionStatus::Pending
    );
}

/// A6: a result for a call that no longer waits for the client is ignored, and nothing of it is
/// stored.
pub async fn a6_a_result_for_a_call_that_no_longer_waits_is_ignored(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", client_tool("call-1")).await;
    h.store
        .cancel(
            CancelTarget::Thread(thread("t-1")),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();
    let before = messages(h, "t-1").await.len();
    let mut sent = input("t-1", KIM);
    sent.tool_results
        .push(ClientToolResult::new("call-1", "늦은 결과"));
    let outcome = h.store.record_input(sent, &quiet).await.unwrap();

    assert_eq!(outcome.ignored_tool_results, ["call-1"]);
    assert_eq!(messages(h, "t-1").await.len(), before);
    assert_eq!(
        call_of(h, "t-1", "call-1").await.status,
        ToolCallStatus::Cancelled
    );
}

/// A7: who answered is the message's author, or the sender when the message has none.
pub async fn a7_who_answered_is_the_author_or_the_sender(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "a-1", &["call-1", "call-2"]).await;
    writer.post(&*h.store, posted("call-1", 1)).await;
    writer.post(&*h.store, posted("call-2", 1)).await;
    let mut sent = input("t-1", "user:proxy");
    let mut signed = answer_message("m-a", "call-1:q1", "네");
    signed.author = Some(KIM.into());
    sent.messages = vec![signed, answer_message("m-b", "call-2:q1", "아니요")];
    h.store.record_input(sent, &quiet).await.unwrap();

    let by = |question: stonetread_core::QuestionRecord| {
        question.answered_by.map(|by| by.id().to_owned())
    };
    assert_eq!(
        by(question_of(h, "t-1", "call-1:q1").await).as_deref(),
        Some(KIM)
    );
    assert_eq!(
        by(question_of(h, "t-1", "call-2:q1").await).as_deref(),
        Some("user:proxy")
    );
}

/// A8: an `Answer` naming a client tool question is `INVALID_ARGUMENT`; its result comes as a
/// `ClientToolResult`.
pub async fn a8_an_answer_to_a_client_tool_question_is_invalid(h: &Harness) {
    ended_on(h, "t-1", "r-1", Some(KIM), "call-1", client_tool("call-1")).await;
    let refused = h
        .store
        .record_input(
            answering("t-1", KIM, vec![Answer::reply("call-1", json!("맑음"))]),
            &quiet,
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert_eq!(
        question_of(h, "t-1", "call-1").await.status,
        QuestionStatus::Pending
    );
}

pub async fn a4_thread_offer_rejects_wider_scope_atomically(h: &Harness) {
    ended_on_remembering(h, false).await;
    let before = runs(h, "t-1").await;
    let answer = Answer::approve("call-1").remember(Remember::Always);
    let input = answering("t-1", KIM, vec![answer]).messages([said("m-extra", "extra")]);
    let error = h.store.record_input(input, &quiet).await.unwrap_err();
    assert_eq!(error.code(), ErrorCode::RememberNotOffered);
    assert_eq!(
        question_of(h, "t-1", "call-1").await.status,
        QuestionStatus::Pending
    );
    assert_eq!(call_of(h, "t-1", "call-1").await.status, AwaitingApproval);
    assert!(
        messages(h, "t-1")
            .await
            .iter()
            .all(|message| message.id != "m-extra")
    );
    assert_eq!(runs(h, "t-1").await, before);
    none(&h.store.grants(&GrantQuery::new()).await.unwrap());
}

pub async fn keyed_batch_rollback_and_replay(h: &Harness) {
    use super::build::draft;
    ended_on(h, "t", "r", Some(KIM), "approve", approval("approve")).await;
    let batch = |answer: Answer| answering("t", KIM, vec![answer]).closed(ClosedQuestions::Fail);
    let approve = Answer::approve("approve");
    let refuse = Answer::reject("approve").reason("change of plans");
    let accepted = std::slice::from_ref(&approve);
    let rejected = std::slice::from_ref(&refuse);
    let before = events(h, "t").await;
    // An inconsistent replay proof must not be applied, even via the raw store.
    assert_eq!(
        h.store
            .record_answer_once(batch(approve.clone()), "once", rejected, &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );
    assert_eq!(
        h.store
            .record_answer_once(batch(approve.clone()), "once", accepted, &|_| vec![draft(
                &"x".repeat(512)
            )])
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );
    assert_eq!(
        question_of(h, "t", "approve").await.status,
        QuestionStatus::Pending
    );
    assert_eq!(events(h, "t").await, before);
    none(&queued_runs(h, "t").await);

    let (left, right) = tokio::join!(
        h.store
            .record_answer_once(batch(refuse.clone()), "once", rejected, &quiet),
        h.second
            .record_answer_once(batch(refuse.clone()), "once", rejected, &quiet)
    );
    assert_ne!(left.unwrap().is_some(), right.unwrap().is_some());
    let after = runs(h, "t").await;
    let probe = || input("t", KIM).closed(ClosedQuestions::Fail);
    assert!(
        h.second
            .record_answer_once(probe(), "once", rejected, &quiet)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        h.second
            .record_answer_once(probe(), "once", accepted, &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );
    assert_eq!(call_of(h, "t", "approve").await.status, Rejected);
    assert_eq!(runs(h, "t").await, after);
}

pub async fn keyed_nonblocking_replies_keep_the_submitted_type(h: &Harness) {
    posted_and_finished(h, "t", "r", Some(KIM), "ask").await;
    let answer = Answer::reply("ask:q1", json!(true));
    let reply = |id: &str| {
        input("t", KIM)
            .closed(ClosedQuestions::Fail)
            .reply_messages([answer_message(id, "ask:q1", "true").author(KIM)])
    };
    let submitted = std::slice::from_ref(&answer);
    assert!(
        h.store
            .record_answer_once(reply("m1"), "response", submitted, &quiet)
            .await
            .unwrap()
            .is_some()
    );
    let after = messages(h, "t").await;
    assert!(
        h.second
            .record_answer_once(reply("m2"), "response", submitted, &quiet)
            .await
            .unwrap()
            .is_none()
    );
    let other = [Answer::reply("ask:q1", json!("true"))];
    assert_eq!(
        h.second
            .record_answer_once(reply("m2"), "response", &other, &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );
    assert_eq!(messages(h, "t").await, after);
}
