//! A private answer and a public POST receipt must survive retries together.
use stonetread_core::{
    Answer, ErrorCode, GrantQuery, QuestionQuery, QuestionStatus, Remember, ResponseEnd,
    ResponseSubmission, RunId, RunQuery, RunRef, RunStatus, StartOutcome, SubagentContext,
    SubagentParent, ThreadInput,
};

use super::Harness;
use super::build::{
    AGENT, KIM, LEE, OTHER_AGENT, POD_1, Writer, approval, approval_remembering, ending_on, finish,
    input, messages, new_run, quiet, said, start, start_by, subagent, thread,
};

fn open() -> ThreadInput {
    let mut input = input("t", KIM)
        .messages([said("m", "Send")])
        .client_tools([]);
    input.submission = Some(ResponseSubmission {
        user_ids: vec!["m".into()],
        ..ResponseSubmission::default()
    });
    input
}

fn resume(answers: Vec<Answer>) -> ThreadInput {
    let mut input = open();
    input.delegated = Some(RunRef::threadless("child"));
    input
        .submission
        .as_mut()
        .unwrap()
        .answers
        .clone_from(&answers);
    input.answers = answers;
    input
}

async fn waiting(h: &Harness) -> ResponseEnd {
    assert!(h.store.supports_delegated_approvals());
    h.store
        .record_response(open(), AGENT.into(), "parent".into(), &quiet)
        .await
        .unwrap();
    let mut parent = start(h, "t", "parent").await;
    parent.call(&*h.store, "request", &["delegate"]).await;
    parent.park(&*h.store, vec![subagent("delegate")]).await;
    let parent = parent
        .finish(&*h.store, finish(RunStatus::Succeeded))
        .await
        .run;
    let child = RunRef::threadless("child");
    let mut request = new_run("child", "child", OTHER_AGENT, Some(KIM));
    request.scope = child.scope.clone();
    request.messages.push(said("task", "Send"));
    request.request.subagent_parent = Some(SubagentParent::new(
        parent.scope.clone(),
        parent.run_id.clone(),
        "delegate".into(),
        SubagentContext::Task,
    ));
    h.store.request_run(request, &quiet).await.unwrap();
    let StartOutcome::Started(run) = h.store.start_run(&child, start_by(POD_1)).await.unwrap()
    else {
        panic!("child did not start");
    };
    let mut writer = Writer::of(&run);
    writer.call(&*h.store, "private", &["send", "check"]).await;
    let mut questions = vec![
        approval_remembering("send", "mail", false),
        approval("check"),
    ];
    for q in &mut questions {
        q.body.origin.thread = Some("t".into());
        q.body.origin.subagent = Some(child.run_id.clone());
        q.body.origin.path = vec![AGENT.into(), OTHER_AGENT.into()];
    }
    writer.finish(&*h.store, ending_on(questions)).await;
    ResponseEnd {
        parent: parent.run_id,
        through_seq: parent.last_event_seq.unwrap(),
        child: Some(child),
        interrupts: vec!["send".into(), "check".into()],
    }
}

fn approved() -> ThreadInput {
    resume(vec![
        Answer::approve("send").remember(Remember::Thread),
        Answer::approve("check"),
    ])
}

/// The same request on two connections commits one private answer and carries
/// the public parent. Rechecking a now closed question cannot mask a replay.
pub async fn concurrent_resume_is_one_answer_and_one_parent_receipt(h: &Harness) {
    let end = waiting(h).await;
    let t = thread("t");
    let before = messages(h, "t").await;
    let (one, two) = tokio::join!(
        h.store
            .record_response(approved(), AGENT.into(), "B".into(), &quiet),
        h.second
            .record_response(approved(), AGENT.into(), "B".into(), &quiet),
    );
    let (one, two) = (one.unwrap(), two.unwrap());
    assert_eq!(one.request_runs, ["parent"]);
    assert_eq!(one.request_runs, two.request_runs);
    let queued: Vec<_> = one
        .input
        .continued
        .iter()
        .chain(&two.input.continued)
        .collect();
    assert_eq!(queued.len(), 1);
    let child = end.child.as_ref().unwrap();
    assert_eq!(queued[0].scope, child.scope);
    assert_eq!(queued[0].continues.as_ref(), Some(&child.run_id));
    let mut replay = approved();
    replay.answers.clear();
    let again = h
        .second
        .record_response(replay.clone(), AGENT.into(), "B".into(), &quiet)
        .await
        .unwrap();
    assert_eq!(again.request_runs, ["parent"]);
    assert!(again.input.continued.is_empty());
    let prior = h
        .second
        .response_boundary(&t, &"B".into())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(prior.resume_parent.as_ref(), Some(&end.parent));
    assert!(prior.interrupts.is_empty());
    assert_eq!(
        h.store
            .record_response(replay, AGENT.into(), "C".into(), &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::QuestionNotPending
    );
    let mut changed = approved();
    changed.submission.as_mut().unwrap().answers[0] = Answer::reject("send");
    let mut wrong_child = approved();
    wrong_child.delegated = Some(RunRef::threadless("other"));
    for other in [changed, wrong_child, approved().by(LEE)] {
        assert_eq!(
            h.store
                .record_response(other, AGENT.into(), "B".into(), &quiet)
                .await
                .unwrap_err()
                .code(),
            ErrorCode::InvalidArgument
        );
    }
    assert_eq!(messages(h, "t").await, before);
    assert_eq!(
        h.store
            .runs(&RunQuery::new(&child.scope))
            .await
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        h.store
            .grants(&GrantQuery::new().thread(&"t".into()))
            .await
            .unwrap()
            .len(),
        1
    );
    // A never sealed the card. A device that answered before this read wins.
    assert_eq!(
        h.store
            .finish_response(&t, &"parent".into(), end)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::QuestionNotPending
    );
    assert!(
        h.store
            .response_boundary(&t, &"parent".into())
            .await
            .unwrap()
            .unwrap()
            .end
            .is_none()
    );
}

/// An invalid second answer, wrong agent and mixed new message must roll
/// back even the first grant and leave no receipt for the failed POST.
pub async fn invalid_resume_cannot_leave_a_partial_effect(h: &Harness) {
    let child = waiting(h).await.child.unwrap();
    let t = thread("t");
    let before = messages(h, "t").await;
    let invalid = resume(vec![
        Answer::approve("send").remember(Remember::Thread),
        Answer::approve("check").remember(Remember::Thread),
    ]);
    let mut other_run = approved();
    other_run.delegated = Some(RunRef::standalone_child("child", "unrelated"));
    for (input, agent, code) in [
        (invalid, AGENT, ErrorCode::RememberNotOffered),
        (
            approved().messages([said("new", "Something else")]),
            AGENT,
            ErrorCode::InvalidArgument,
        ),
        // The message ID belongs to an assistant message in the parent, not an echo.
        (
            approved().messages([said("request", "Not an echo")]),
            AGENT,
            ErrorCode::InvalidArgument,
        ),
        (approved(), OTHER_AGENT, ErrorCode::InvalidArgument),
        (other_run, AGENT, ErrorCode::InvalidArgument),
    ] {
        let error = h
            .store
            .record_response(input, agent.into(), "B".into(), &quiet)
            .await
            .unwrap_err();
        assert_eq!(error.code(), code);
        assert!(
            h.second
                .response_boundary(&t, &"B".into())
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            h.second
                .questions(&QuestionQuery::new(&child.scope).status(QuestionStatus::Pending))
                .await
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            h.store
                .runs(&RunQuery::new(&child.scope))
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(
            h.second
                .grants(&GrantQuery::new())
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(messages(h, "t").await, before);
    }
    h.second
        .record_response(approved(), AGENT.into(), "B".into(), &quiet)
        .await
        .unwrap();
}

/// Two devices can initially disagree about visibility. Only the first
/// decision is stored. Neither a later resume nor a late writer replaces it.
pub async fn first_end_wins_even_after_another_worker_answers(h: &Harness) {
    let visible = waiting(h).await;
    let t = thread("t");
    let request = visible.parent.clone();
    let mut hidden = visible.clone();
    hidden.interrupts.clear();
    let mut invalid = visible.clone();
    invalid.interrupts = vec!["foreign".into()];
    assert_eq!(
        h.store
            .finish_response(&t, &request, invalid)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::QuestionNotPending
    );
    let (a, b) = tokio::join!(
        h.store.finish_response(&t, &request, visible.clone()),
        h.second.finish_response(&t, &request, hidden.clone()),
    );
    let first = a.unwrap();
    assert_eq!(first, b.unwrap());
    assert!(first == visible || first == hidden);
    h.store
        .record_response(approved(), AGENT.into(), "B".into(), &quiet)
        .await
        .unwrap();
    assert_eq!(
        h.second
            .finish_response(&t, &request, visible)
            .await
            .unwrap(),
        first
    );
    assert_eq!(
        h.store.finish_response(&t, &request, hidden).await.unwrap(),
        first
    );
    let replay = h
        .second
        .record_response(open(), AGENT.into(), request.clone(), &quiet)
        .await
        .unwrap();
    assert_eq!(replay.request_runs, ["parent"]);
    let boundary = h
        .store
        .response_boundary(&t, &request)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(boundary.end, Some(first));
}

/// A separate account owner may approve. Neither the response nor its replay
/// can carry the parent's text or any other pending card to that approver.
pub async fn approval_by_another_author_is_always_acknowledged_privately(h: &Harness) {
    let end = waiting(h).await;
    let t = thread("t");
    let request = RunId::from("viewer");
    let mut other = open().by(LEE);
    other.messages.clear();
    other.submission = Some(ResponseSubmission::default());
    h.store
        .record_response(other, AGENT.into(), request.clone(), &quiet)
        .await
        .unwrap();
    assert_eq!(
        h.store
            .finish_response(&t, &request, end)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );

    let wire = RunId::from("owner");
    let outcome = h
        .store
        .record_response(approved().by(LEE), AGENT.into(), wire.clone(), &quiet)
        .await
        .unwrap();
    assert!(outcome.request_runs.is_empty());
    assert_eq!(outcome.input.continued.len(), 1);
    assert_eq!(
        outcome.input.continued[0]
            .requested_by
            .as_ref()
            .unwrap()
            .id(),
        KIM
    );
    let original = h
        .second
        .response_boundary(&t, &wire)
        .await
        .unwrap()
        .unwrap();
    assert!(original.resume_parent.is_none());
    assert!(original.interrupts.is_empty());
    assert!(original.blocked_elsewhere.is_empty());
    let again = h
        .second
        .record_response(approved().by(LEE), AGENT.into(), wire, &quiet)
        .await
        .unwrap();
    assert!(again.request_runs.is_empty());
    assert!(again.input.continued.is_empty());
}

/// A response cannot newly expose an expired child merely because the
/// background sweeper has not yet closed its questions.
pub async fn stale_end_is_ignored_even_before_the_sweep(h: &Harness) {
    let end = waiting(h).await;
    let t = thread("t");
    let request = end.parent.clone();
    h.advance(super::build::SUBAGENT_TIMEOUT + std::time::Duration::from_secs(1));
    assert_eq!(
        h.store
            .finish_response(&t, &request, end)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::QuestionNotPending
    );
    assert!(
        h.store
            .response_boundary(&t, &request)
            .await
            .unwrap()
            .unwrap()
            .end
            .is_none()
    );
}
