//! Parked `delegate_task` calls and their sub-agents' results: SP1 and SP2 (`park_subagents`), A11
//! (`record_input`), how O3, C1, X1, X2 and V4 treat a pending `subagent` question, and D2 (a
//! sub-agent's scope goes with its parent's).

use stonetread_core::{
    Answer, CancelTarget, ClientToolResult, ErrorCode, ExecutionScope, MessageQuery, NewRun,
    NotStartable, QuestionKind, QuestionQuery, QuestionStatus, RequestOutcome, Role, RunId, RunRef,
    RunStatus, StartOutcome, SubagentContext, SubagentParent, ThreadNews, ToolCallStatus,
};

use super::Harness;
use super::build::{
    AGENT, CLIENT_TOOL_TIMEOUT, KIM, LEE, OTHER_AGENT, POD_1, Recorder, SUBAGENT_TIMEOUT, Writer,
    answering, approval, call_of, delegated, delivering, ending_on, events, finish, input,
    messages, new_run, none, parked, question_of, queued, queued_runs, quiet, run, run_ref,
    running, said, start, start_by, subagent, thread,
};

use ToolCallStatus::{AwaitingSubagent, Cancelled, Expired, Failed, Pending, Succeeded};

/// SP1: parking moves each call from `pending` to `awaiting_subagent`, stores a pending
/// blocking `subagent` question asked by the run with its time, and appends the events.
pub async fn sp1_parking_waits_for_the_sub_agents_with_their_questions(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "m-1", &["call-1", "call-2"]).await;
    let before = events(h, "t-1").await.len();
    let now = h.store.now().await.unwrap();
    writer
        .park(&*h.store, vec![subagent("call-1"), subagent("call-2")])
        .await;

    for call in ["call-1", "call-2"] {
        assert_eq!(call_of(h, "t-1", call).await.status, AwaitingSubagent);
        let question = question_of(h, "t-1", call).await;
        assert_eq!(question.kind, QuestionKind::Subagent);
        assert!(question.blocking);
        assert!(!question.gates_call);
        assert_eq!(question.status, QuestionStatus::Pending);
        assert_eq!(question.run_id, "r-1");
        assert_eq!(question.agent, AGENT);
        let waited = question.expires_at.unwrap() - now;
        assert!(waited >= SUBAGENT_TIMEOUT && waited <= SUBAGENT_TIMEOUT + time::Duration::SECOND);
        assert!(!question.is_interrupt());
    }
    let written = events(h, "t-1").await;
    assert_eq!(written.len(), before + 1);
    assert_eq!(written[before].event_type, "SUBAGENT_STARTED");
    assert_eq!(
        written[before]
            .run_id
            .as_ref()
            .map(stonetread_core::RunId::as_str),
        Some("r-1")
    );

    // SP1: parking again (a lost reply) writes no question twice and leaves the calls.
    writer.park(&*h.store, vec![subagent("call-1")]).await;
    let asked = h
        .store
        .questions(&QuestionQuery::new("t-1").kind(QuestionKind::Subagent))
        .await
        .unwrap();
    assert_eq!(asked.len(), 2);
}

/// SP2: a question that is not a parked sub-agent's, or names a call the thread does not have,
/// is `INVALID_ARGUMENT`, and nothing is written.
pub async fn sp2_only_a_sub_agents_question_for_a_known_call_is_parked(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "m-1", &["call-1"]).await;
    let not_blocking = stonetread_core::NewQuestion {
        blocking: false,
        ..subagent("call-1")
    };
    let no_time = stonetread_core::NewQuestion {
        expires_in: None,
        ..subagent("call-1")
    };
    for (bad, why) in [
        (vec![approval("call-1")], "an approval"),
        (vec![not_blocking], "not blocking"),
        (vec![no_time], "no expiry"),
        (
            vec![subagent("call-1"), subagent("call-404")],
            "an unknown call",
        ),
    ] {
        let park = stonetread_core::SubagentPark {
            questions: bad,
            events: Vec::new(),
        };
        let refused = h
            .store
            .park_subagents(&writer.run, writer.fence, park)
            .await
            .unwrap_err();
        assert_eq!(refused.code(), ErrorCode::InvalidArgument, "{why}");
        assert_eq!(call_of(h, "t-1", "call-1").await.status, Pending, "{why}");
        none(&h.store.questions(&QuestionQuery::new("t-1")).await.unwrap());
    }
}

/// SP1, SP2: a call waits for a sub-agent under its own question id, only while it is
/// `pending`; a question of that id that is not its `subagent` question is not a parked call
/// to skip. Only `park_subagents` writes a `subagent` question: `finish_run` and
/// `post_question` refuse one.
pub async fn sp2_only_a_pending_call_parks_under_its_own_question(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer
        .call(&*h.store, "m-1", &["call-1", "call-2", "call-3"])
        .await;
    let park = |questions| stonetread_core::SubagentPark {
        questions,
        events: Vec::new(),
    };
    // Another id than the call's own.
    let other_id = stonetread_core::NewQuestion {
        question_id: "call-1:sub".into(),
        ..subagent("call-1")
    };
    let refused = h
        .store
        .park_subagents(&writer.run, writer.fence, park(vec![other_id]))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    // A call that is running.
    writer
        .start_calls(&*h.store, vec![super::build::by_gate("call-1")])
        .await;
    let refused = h
        .store
        .park_subagents(&writer.run, writer.fence, park(vec![subagent("call-1")]))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    // A question of the call's id that is not its `subagent` question.
    let mut taken = super::build::posted("call-2", 1);
    taken.question.question_id = "call-2".into();
    writer.post(&*h.store, taken).await;
    let refused = h
        .store
        .park_subagents(&writer.run, writer.fence, park(vec![subagent("call-2")]))
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert_eq!(call_of(h, "t-1", "call-2").await.status, Pending);
    // A `subagent` question anywhere but `park_subagents`.
    let mut posted = super::build::posted("call-3", 1);
    posted.question.kind = QuestionKind::Subagent;
    let refused = h
        .store
        .post_question(&writer.run, writer.fence, posted)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    let refused = h
        .store
        .finish_run(
            &writer.run,
            writer.fence,
            ending_on(vec![subagent("call-3")]),
            &quiet,
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert_eq!(call_of(h, "t-1", "call-3").await.status, Pending);
    // The call's own, parked once, is skipped when parked again.
    writer.park(&*h.store, vec![subagent("call-3")]).await;
    writer.park(&*h.store, vec![subagent("call-3")]).await;
    assert_eq!(call_of(h, "t-1", "call-3").await.status, AwaitingSubagent);
}

/// F6: a finish's plan is told, as news, the run's parked calls a stop closed while it ran, and
/// nothing of a call still parked; a stop after the finish tells its own, outside any run.
pub async fn f6_a_finish_tells_the_parked_calls_a_stop_closed_while_it_ran(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "m-1", &["call-1"]).await;
    writer.park(&*h.store, vec![subagent("call-1")]).await;
    let stop = Recorder::default();
    h.store
        .cancel(
            CancelTarget::Run(run_ref("t-1", "r-1")),
            CLIENT_TOOL_TIMEOUT,
            &stop.news(),
        )
        .await
        .unwrap();
    // Told inside the running run, which has not suspended it yet.
    assert_eq!(stop.moment().running_run.as_ref().unwrap(), "r-1");
    let finished = Recorder::default();
    h.store
        .finish_run(
            &writer.run,
            writer.fence,
            finish(RunStatus::Succeeded),
            &finished.news(),
        )
        .await
        .unwrap();
    let told: Vec<_> = finished
        .moment()
        .news
        .into_iter()
        .map(|news| match news {
            ThreadNews::Closed { question, status } => (question.id.to_string(), status),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(told, [("call-1".to_owned(), QuestionStatus::Cancelled)]);

    // A finish whose parked call still waits tells nothing; the stop after it tells its own.
    let mut writer = running(h, "t-2", "r-2", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "m-2", &["call-2"]).await;
    writer.park(&*h.store, vec![subagent("call-2")]).await;
    let finished = Recorder::default();
    h.store
        .finish_run(
            &writer.run,
            writer.fence,
            finish(RunStatus::Succeeded),
            &finished.news(),
        )
        .await
        .unwrap();
    none(&finished.moment().news);
    let stop = Recorder::default();
    h.store
        .cancel(
            CancelTarget::Run(run_ref("t-2", "r-2")),
            CLIENT_TOOL_TIMEOUT,
            &stop.news(),
        )
        .await
        .unwrap();
    let moment = stop.moment();
    assert!(moment.running_run.is_none());
    assert!(matches!(
        moment.news.as_slice(),
        [ThreadNews::Closed { question, status: QuestionStatus::Cancelled }] if question.id == "call-2"
    ));
}

/// K6: archiving closes the thread's parked calls and their questions in the same write, tells
/// them through the plan and lists them; the thread is idle, nothing expires later and no run is
/// queued to carry the parent on. SP3: a run that parks in an archived thread parks closed.
pub async fn k6_archiving_closes_the_parked_calls(h: &Harness) {
    parked(h, "t-1", "r-1", Some(KIM), &["call-1", "call-2"]).await;
    let recorder = Recorder::default();
    let outcome = h
        .store
        .archive_thread(&thread("t-1"), &recorder.news())
        .await
        .unwrap();
    assert_eq!(outcome.closed_questions, ["call-1", "call-2"]);
    assert_eq!(outcome.cancelled_calls, ["call-1", "call-2"]);
    none(&outcome.requested);
    none(&outcome.cancelled);
    for call in ["call-1", "call-2"] {
        assert_eq!(call_of(h, "t-1", call).await.status, Cancelled);
        assert_eq!(
            question_of(h, "t-1", call).await.status,
            QuestionStatus::Cancelled
        );
    }
    let closed: Vec<_> = recorder
        .moment()
        .news
        .into_iter()
        .filter_map(|news| match news {
            ThreadNews::Closed { question, status } => Some((question.id.to_string(), status)),
            _ => None,
        })
        .collect();
    assert_eq!(
        closed,
        [
            ("call-1".to_owned(), QuestionStatus::Cancelled),
            ("call-2".to_owned(), QuestionStatus::Cancelled)
        ]
    );
    assert!(
        !h.store
            .thread_activity(&thread("t-1"))
            .await
            .unwrap()
            .subagents_pending
    );
    h.advance(std::time::Duration::from_hours(1));
    for call in ["call-1", "call-2"] {
        let expired = h
            .store
            .expire_question(&thread("t-1"), &call.into(), CLIENT_TOOL_TIMEOUT, &quiet)
            .await
            .unwrap();
        assert!(expired.is_none(), "{call}");
    }
    none(&queued_runs(h, "t-1").await);
    // A result that comes now is refused with the thread (K5).
    let late = h
        .store
        .record_input(
            delivering("t-1", vec![delegated("call-1", Succeeded, "늦었다")]),
            &quiet,
        )
        .await
        .unwrap_err();
    assert_eq!(late.code(), ErrorCode::ThreadArchived);
    // Archiving again closes nothing more.
    let again = h
        .store
        .archive_thread(&thread("t-1"), &quiet)
        .await
        .unwrap();
    none(&again.closed_questions);

    // SP3: a run that was running when its thread was archived parks closed.
    let mut writer = running(h, "t-2", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "m-1", &["call-1"]).await;
    h.store
        .archive_thread(&thread("t-2"), &quiet)
        .await
        .unwrap();
    writer.park(&*h.store, vec![subagent("call-1")]).await;
    assert_eq!(call_of(h, "t-2", "call-1").await.status, Cancelled);
    assert_eq!(
        question_of(h, "t-2", "call-1").await.status,
        QuestionStatus::Cancelled
    );
    assert!(
        !h.store
            .thread_activity(&thread("t-2"))
            .await
            .unwrap()
            .subagents_pending
    );
}

/// A11: a sub-agent's result moves its call to the result's status with the tool message as
/// the call's result, and answers the question; the news names the answered question.
pub async fn a11_a_sub_agents_result_closes_its_call_and_question(h: &Harness) {
    parked(h, "t-1", "r-1", Some(KIM), &["call-1"]).await;
    let recorder = Recorder::default();
    let outcome = h
        .store
        .record_input(
            delivering("t-1", vec![delegated("call-1", Succeeded, "찾았다")]),
            &recorder.news(),
        )
        .await
        .unwrap();

    assert_eq!(outcome.answered, ["call-1"]);
    let call = call_of(h, "t-1", "call-1").await;
    assert_eq!(call.status, Succeeded);
    assert!(call.finished_at.is_some());
    assert_eq!(call.error, None);
    let stored = messages(h, "t-1")
        .await
        .into_iter()
        .find(|message| Some(message.seq) == call.result_seq)
        .unwrap();
    assert_eq!(stored.id, "st-msg-sub-call-1");
    assert_eq!(stored.role, Role::Tool);
    assert_eq!(stored.content, "찾았다");
    assert_eq!(
        stored.author.as_ref().map(stonetread_core::Author::id),
        Some(AGENT)
    );
    let question = question_of(h, "t-1", "call-1").await;
    assert_eq!(question.status, QuestionStatus::Answered);
    assert_eq!(
        question
            .answered_by
            .as_ref()
            .map(stonetread_core::Author::id),
        Some(OTHER_AGENT)
    );
    assert_eq!(
        question.answer,
        Some(Answer::reply("call-1", serde_json::Value::Null).to_stored())
    );
    let news = recorder.moment().news;
    assert!(matches!(
        news.as_slice(),
        [ThreadNews::Answered { question, answer_message: None }] if question.id == "call-1"
    ));
}

/// A11: a failed or a stopped sub-agent leaves its call `failed` or `cancelled`, with the error.
pub async fn a11_a_failed_or_stopped_sub_agent_leaves_its_status_and_error(h: &Harness) {
    parked(h, "t-1", "r-1", Some(KIM), &["call-1", "call-2"]).await;
    h.store
        .record_input(
            delivering(
                "t-1",
                vec![
                    delegated("call-1", Failed, "The sub-agent failed"),
                    delegated("call-2", Cancelled, "The sub-agent was stopped"),
                ],
            ),
            &quiet,
        )
        .await
        .unwrap();

    let failed = call_of(h, "t-1", "call-1").await;
    assert_eq!(failed.status, Failed);
    assert_eq!(failed.error.as_deref(), Some("The sub-agent failed"));
    assert_eq!(call_of(h, "t-1", "call-2").await.status, Cancelled);
}

/// A11: a result delivered again finds its question closed: it is listed in
/// `ignored_tool_results` and nothing more is stored or queued.
pub async fn a11_a_result_delivered_twice_is_taken_once(h: &Harness) {
    parked(h, "t-1", "r-1", Some(KIM), &["call-1"]).await;
    let send = || delivering("t-1", vec![delegated("call-1", Succeeded, "찾았다")]);
    let first = h.store.record_input(send(), &quiet).await.unwrap();
    assert_eq!(first.continued.len(), 1);
    let again = h.store.record_input(send(), &quiet).await.unwrap();

    assert_eq!(again.ignored_tool_results, ["call-1"]);
    none(&again.answered);
    none(&again.continued);
    let results = messages(h, "t-1")
        .await
        .into_iter()
        .filter(|message| message.role == Role::Tool)
        .count();
    assert_eq!(results, 1);
    assert_eq!(queued_runs(h, "t-1").await.len(), 1);
}

/// A11, C1: the run that carries the parent on is picked by the result that closes its last
/// pending `subagent` question, and only then.
pub async fn a11_the_last_result_picks_the_run_that_carries_on(h: &Harness) {
    parked(h, "t-1", "r-1", Some(KIM), &["call-1", "call-2", "call-3"]).await;
    for call in ["call-2", "call-1"] {
        let outcome = h
            .store
            .record_input(
                delivering("t-1", vec![delegated(call, Succeeded, "찾았다")]),
                &quiet,
            )
            .await
            .unwrap();
        none(&outcome.continued);
        none(&queued_runs(h, "t-1").await);
    }
    let last = h
        .store
        .record_input(
            delivering("t-1", vec![delegated("call-3", Succeeded, "찾았다")]),
            &quiet,
        )
        .await
        .unwrap();

    let [carrier] = last.continued.as_slice() else {
        panic!("one run carries on: {:?}", last.continued);
    };
    assert_eq!(
        carrier
            .continues
            .as_ref()
            .map(stonetread_core::RunId::as_str),
        Some("r-1")
    );
    assert_eq!(carrier.agent, AGENT);
    assert_eq!(
        carrier
            .requested_by
            .as_ref()
            .map(stonetread_core::Author::id),
        Some(KIM)
    );
    assert_eq!(carrier.status, RunStatus::Queued);
}

/// A11: a result for a call that gave no sub-agent a task is `TOOL_CALL_NOT_FOUND`; one that is
/// not a tool message for its call, or has a status a call cannot end in, is
/// `INVALID_ARGUMENT`; nothing is stored either way.
pub async fn a11_a_result_that_does_not_fit_is_refused(h: &Harness) {
    parked(h, "t-1", "r-1", Some(KIM), &["call-1"]).await;
    let before = messages(h, "t-1").await.len();
    let unknown = delegated("call-404", Succeeded, "?");
    let mut not_tool = delegated("call-1", Succeeded, "?");
    not_tool.message.role = Role::Assistant;
    let mut other_call = delegated("call-1", Succeeded, "?");
    other_call.message.tool_call_id = Some("call-2".into());
    let mut pending = delegated("call-1", Succeeded, "?");
    pending.status = AwaitingSubagent;
    // A11: the result's id is the server's.
    let mut client_id = delegated("call-1", Succeeded, "?");
    client_id.message.id = "sub-call-1".into();
    for (bad, code) in [
        (unknown, ErrorCode::ToolCallNotFound),
        (not_tool, ErrorCode::InvalidArgument),
        (other_call, ErrorCode::InvalidArgument),
        (pending, ErrorCode::InvalidArgument),
        (client_id, ErrorCode::InvalidArgument),
    ] {
        let refused = h
            .store
            .record_input(delivering("t-1", vec![bad]), &quiet)
            .await
            .unwrap_err();
        assert_eq!(refused.code(), code);
    }
    assert_eq!(messages(h, "t-1").await.len(), before);
    assert_eq!(call_of(h, "t-1", "call-1").await.status, AwaitingSubagent);

    // A call with no `subagent` question (a client tool's) is not a sub-agent's either.
    let mut writer = running(h, "t-2", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "m-1", &["call-1"]).await;
    writer
        .finish(
            &*h.store,
            ending_on(vec![super::build::client_tool("call-1")]),
        )
        .await;
    let refused = h
        .store
        .record_input(
            delivering("t-2", vec![delegated("call-1", Succeeded, "?")]),
            &quiet,
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::ToolCallNotFound);
}

/// A6: a client's result never reaches a parked call: `TOOL_CALL_NOT_FOUND`, nothing stored.
/// A8: an answer to a `subagent` question is `INVALID_ARGUMENT`.
pub async fn a6_a8_only_the_engine_gives_a_parked_call_its_result(h: &Harness) {
    parked(h, "t-1", "r-1", Some(KIM), &["call-1"]).await;
    let before = messages(h, "t-1").await.len();
    let mut forged = input("t-1", KIM);
    forged
        .tool_results
        .push(ClientToolResult::new("call-1", "가짜 결과"));
    let refused = h.store.record_input(forged, &quiet).await.unwrap_err();
    assert_eq!(refused.code(), ErrorCode::ToolCallNotFound);

    for answer in [
        Answer::approve("call-1"),
        Answer::reply("call-1", serde_json::json!("가짜")),
        Answer::reject("call-1"),
    ] {
        let refused = h
            .store
            .record_input(answering("t-1", KIM, vec![answer]), &quiet)
            .await
            .unwrap_err();
        assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    }
    assert_eq!(messages(h, "t-1").await.len(), before);
    assert_eq!(call_of(h, "t-1", "call-1").await.status, AwaitingSubagent);
    assert_eq!(
        question_of(h, "t-1", "call-1").await.status,
        QuestionStatus::Pending
    );
}

/// O3: a pending `subagent` question holds back every run of its agent in the thread, like any
/// blocking question; another agent's run starts. A step that asked for an approval and parked
/// a sub-agent carries on only once both are closed: the approval picks the carrier, the same
/// person's next message is absorbed into it (R3), and the result frees it. V4: the thread says
/// a sub-agent is pending until then.
pub async fn o3_v4_a_sub_agent_holds_back_every_run_of_its_agent(h: &Harness) {
    // A step that asked for an approval and parked a sub-agent ends interrupted.
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "m-1", &["call-1", "call-2"]).await;
    writer.park(&*h.store, vec![subagent("call-2")]).await;
    writer
        .finish(&*h.store, ending_on(vec![approval("call-1")]))
        .await;
    let activity = h.store.thread_activity(&thread("t-1")).await.unwrap();
    assert!(activity.subagents_pending);
    assert!(!activity.startable);

    // The approval picks the carrier, which waits for the sub-agent.
    let approved = h
        .store
        .record_input(
            answering("t-1", KIM, vec![Answer::approve("call-1")]),
            &quiet,
        )
        .await
        .unwrap();
    let carrier = approved.continued[0].run_id.clone();
    let held = |run: &'static str| async move {
        h.store
            .start_run(&run_ref("t-1", run), start_by(POD_1))
            .await
            .unwrap()
    };
    let waits = StartOutcome::NotStartable(NotStartable::AgentWaitsForAnswer);
    assert_eq!(
        h.store
            .start_run(&run_ref("t-1", carrier.as_str()), start_by(POD_1))
            .await
            .unwrap(),
        waits
    );

    // The same person writes again: the message waits in the carrier.
    let again = h
        .store
        .request_run(
            stonetread_core::NewRun {
                messages: vec![super::build::said("m-again", "그리고 이것도")],
                ..super::build::new_run("t-1", "r-3", AGENT, Some(KIM))
            },
            &quiet,
        )
        .await
        .unwrap();
    assert_eq!(again.how, stonetread_core::RequestOutcome::Absorbed);
    assert_eq!(again.run.run_id, carrier);

    // The agent's run for someone else waits too; another agent's run starts.
    queued(h, "t-1", "r-2", AGENT, Some(LEE)).await;
    assert_eq!(held("r-2").await, waits);
    let startable = h.store.startable_runs(10).await.unwrap();
    assert!(
        !startable
            .iter()
            .any(|r| r.run_id == carrier || r.run_id == "r-2"),
        "{startable:?}"
    );
    let activity = h.store.thread_activity(&thread("t-1")).await.unwrap();
    assert!(activity.subagents_pending && !activity.startable);
    let mut other = running(h, "t-1", "r-4", OTHER_AGENT, Some(KIM)).await;
    other
        .finish(&*h.store, super::build::finish(RunStatus::Succeeded))
        .await;

    // The result frees the carrier; the same run carries on, with the message.
    let delivered = h
        .store
        .record_input(
            delivering("t-1", vec![delegated("call-2", Succeeded, "찾았다")]),
            &quiet,
        )
        .await
        .unwrap();
    assert_eq!(delivered.continued[0].run_id, carrier);
    let activity = h.store.thread_activity(&thread("t-1")).await.unwrap();
    assert!(!activity.subagents_pending);
    assert!(activity.startable);
    start(h, "t-1", carrier.as_str()).await;
    assert_eq!(
        run(h, "t-1", carrier.as_str())
            .await
            .continues
            .as_ref()
            .map(stonetread_core::RunId::as_str),
        Some("r-1")
    );
}

/// O3, C1: a person's message to the agent while its sub-agents work is stored and its run
/// stays queued; the last result picks that run to carry the step on, so one run reads the
/// results and the message together.
pub async fn o3_c1_a_message_while_sub_agents_work_waits_for_them(h: &Harness) {
    parked(h, "t-1", "r-1", Some(KIM), &["call-1"]).await;
    let asked = h
        .store
        .request_run(
            stonetread_core::NewRun {
                messages: vec![super::build::said("m-news", "소식 있어?")],
                ..super::build::new_run("t-1", "r-2", AGENT, Some(KIM))
            },
            &quiet,
        )
        .await
        .unwrap();
    assert_eq!(asked.how, stonetread_core::RequestOutcome::Queued);
    assert_eq!(asked.stored.len(), 1, "the message is stored");
    assert_eq!(
        h.store
            .start_run(&run_ref("t-1", "r-2"), start_by(POD_1))
            .await
            .unwrap(),
        StartOutcome::NotStartable(NotStartable::AgentWaitsForAnswer)
    );
    none(&h.store.startable_runs(10).await.unwrap());

    let delivered = h
        .store
        .record_input(
            delivering("t-1", vec![delegated("call-1", Succeeded, "찾았다")]),
            &quiet,
        )
        .await
        .unwrap();
    let [carrier] = delivered.continued.as_slice() else {
        panic!("one run carries on: {:?}", delivered.continued);
    };
    assert_eq!(carrier.run_id, "r-2");
    assert_eq!(
        carrier
            .continues
            .as_ref()
            .map(stonetread_core::RunId::as_str),
        Some("r-1")
    );
    assert_eq!(queued_runs(h, "t-1").await.len(), 1);
    start(h, "t-1", "r-2").await;
}

/// X2: an expired `subagent` question expires its parked call; the expiry that leaves the
/// asking run without a pending sub-agent picks the run that carries on. A result after it is
/// dropped.
pub async fn x2_an_expired_sub_agent_expires_its_call_and_the_last_carries_on(h: &Harness) {
    parked(h, "t-1", "r-1", Some(KIM), &["call-1", "call-2"]).await;
    h.advance(SUBAGENT_TIMEOUT + std::time::Duration::from_secs(1));
    let mut found = h.store.expired_questions(10).await.unwrap();
    found.sort_by(|a, b| a.1.cmp(&b.1));
    assert_eq!(
        found,
        vec![
            (thread("t-1"), "call-1".into()),
            (thread("t-1"), "call-2".into())
        ]
    );
    let expire = |id: &'static str| async move {
        h.store
            .expire_question(&thread("t-1"), &id.into(), CLIENT_TOOL_TIMEOUT, &quiet)
            .await
            .unwrap()
            .unwrap()
    };
    let first = expire("call-1").await;
    assert_eq!(first.question.kind, QuestionKind::Subagent);
    assert_eq!(first.continued, None);
    assert_eq!(call_of(h, "t-1", "call-1").await.status, Expired);

    let last = expire("call-2").await;
    let carrier = last.continued.expect("the last expiry picks the carrier");
    assert_eq!(
        carrier
            .continues
            .as_ref()
            .map(stonetread_core::RunId::as_str),
        Some("r-1")
    );
    assert_eq!(call_of(h, "t-1", "call-2").await.status, Expired);

    let late = h
        .store
        .record_input(
            delivering("t-1", vec![delegated("call-2", Succeeded, "늦었다")]),
            &quiet,
        )
        .await
        .unwrap();
    assert_eq!(late.ignored_tool_results, ["call-2"]);
    assert_eq!(call_of(h, "t-1", "call-2").await.status, Expired);
    assert_eq!(call_of(h, "t-1", "call-2").await.result_seq, None);
}

/// X1: stopping the asking run cancels its pending `subagent` questions and its parked calls;
/// a result that comes after the stop changes nothing.
pub async fn x1_a_stop_cancels_parked_calls_and_their_questions(h: &Harness) {
    parked(h, "t-1", "r-1", Some(KIM), &["call-1"]).await;
    let stopped = h
        .store
        .cancel(
            CancelTarget::Run(run_ref("t-1", "r-1")),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();
    assert_eq!(stopped.closed_questions, ["call-1"]);
    assert_eq!(stopped.cancelled_calls, ["call-1"]);
    assert_eq!(call_of(h, "t-1", "call-1").await.status, Cancelled);
    assert_eq!(
        question_of(h, "t-1", "call-1").await.status,
        QuestionStatus::Cancelled
    );
    let late = h
        .store
        .record_input(
            delivering("t-1", vec![delegated("call-1", Succeeded, "늦었다")]),
            &quiet,
        )
        .await
        .unwrap();
    assert_eq!(late.ignored_tool_results, ["call-1"]);
    none(&late.continued);
    assert_eq!(run(h, "t-1", "r-1").await.status, RunStatus::Succeeded);

    // `cancel_thread` does the same.
    parked(h, "t-2", "r-1", Some(KIM), &["call-1"]).await;
    h.store
        .cancel(
            CancelTarget::Thread(thread("t-2")),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();
    assert_eq!(call_of(h, "t-2", "call-1").await.status, Cancelled);
}

/// RD: questions are read by kind and by the run that asked.
pub async fn rd_questions_are_read_by_kind_and_asking_run(h: &Harness) {
    parked(h, "t-1", "r-1", Some(KIM), &["call-1"]).await;
    // Another agent's run: the asking agent's own wait for its sub-agent (O3).
    let mut writer = running(h, "t-1", "r-2", OTHER_AGENT, Some(KIM)).await;
    writer.call(&*h.store, "m-2", &["call-2"]).await;
    writer
        .finish(&*h.store, ending_on(vec![approval("call-2")]))
        .await;
    let read = |query: QuestionQuery| async move {
        h.store
            .questions(&query)
            .await
            .unwrap()
            .into_iter()
            .map(|question| question.question_id.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        read(QuestionQuery::new("t-1").kind(QuestionKind::Subagent)).await,
        ["call-1"]
    );
    assert_eq!(read(QuestionQuery::new("t-1").run("r-2")).await, ["call-2"]);
    none(
        &read(
            QuestionQuery::new("t-1")
                .run("r-2")
                .kind(QuestionKind::Subagent),
        )
        .await,
    );
}

// ---- D2: a sub-agent's scope goes with its parent's ----

/// The request for sub-agent run `child`, which `run`'s call `call` in `parent` delegated to.
fn child_of(parent: &ExecutionScope, run: &str, call: &str, child: &str) -> NewRun {
    let mut request = new_run(child, child, OTHER_AGENT, Some(KIM));
    request.scope = ExecutionScope::standalone(&request.run_id);
    request
        .messages
        .push(said(&format!("task-{child}"), "근거를 찾아라"));
    request.request.subagent_parent = Some(SubagentParent::new(
        parent.clone(),
        run.into(),
        call.into(),
        SubagentContext::Task,
    ));
    request
}

/// A sub-agent's run, by its id.
fn child_ref(child: &str) -> RunRef {
    RunRef::threadless(RunId::from(child))
}

/// What is left of a sub-agent's scope: its run, and its messages.
async fn child_left(h: &Harness, child: &str) -> (bool, usize) {
    let run = h.store.run(&child_ref(child)).await.unwrap().is_some();
    let scope = ExecutionScope::standalone(&RunId::from(child));
    let messages = h
        .store
        .messages(&MessageQuery::new(&scope))
        .await
        .unwrap()
        .len();
    (run, messages)
}

/// D2: a sub-agent's run is taken only in a standalone scope of its own, while its parent's
/// scope is open and still waiting for this call.
pub async fn d2_a_sub_agent_is_taken_only_while_its_parent_is_there(h: &Harness) {
    let unknown = h
        .store
        .request_run(child_of(&thread("t-404"), "r-1", "call-1", "sub-0"), &quiet)
        .await
        .unwrap_err();
    assert_eq!(unknown.code(), ErrorCode::ThreadNotFound);

    parked(h, "t-1", "r-1", Some(KIM), &["call-1", "call-2"]).await;
    let mut in_a_conversation = child_of(&thread("t-1"), "r-1", "call-1", "sub-1");
    in_a_conversation.scope = thread("t-9");
    let refused = h
        .store
        .request_run(in_a_conversation, &quiet)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);

    let taken = h
        .store
        .request_run(child_of(&thread("t-1"), "r-1", "call-1", "sub-1"), &quiet)
        .await
        .unwrap();
    assert_eq!(taken.how, RequestOutcome::Queued);
    assert_eq!(
        h.second
            .run_event_range(&taken.run.run_ref(), &KIM.into())
            .await
            .unwrap(),
        None
    );
    h.store
        .archive_thread(&thread("t-1"), &quiet)
        .await
        .unwrap();
    let archived = h
        .second
        .request_run(child_of(&thread("t-1"), "r-1", "call-2", "sub-2"), &quiet)
        .await
        .unwrap_err();
    assert_eq!(archived.code(), ErrorCode::ThreadArchived);
    assert_eq!(child_left(h, "sub-2").await, (false, 0));
    h.store.delete_thread(&thread("t-1"), &quiet).await.unwrap();
    for child in ["sub-1", "sub-2"] {
        let call = if child == "sub-1" { "call-1" } else { "call-2" };
        let refused = h
            .second
            .request_run(child_of(&thread("t-1"), "r-1", call, child), &quiet)
            .await
            .unwrap_err();
        assert_eq!(refused.code(), ErrorCode::ThreadDeleted, "{child}");
    }
}

/// D2: a stop or a deadline between the engine's read and admission leaves no child.
pub async fn d2_new_child_needs_its_own_open_wait(h: &Harness) {
    let parent = thread("t-1");
    parked(h, "t-1", "r-1", Some(KIM), &["call-1", "call-2"]).await;
    let child = child_of(&parent, "r-1", "call-1", "sub-1");
    h.store.request_run(child.clone(), &quiet).await.unwrap();
    h.store
        .record_input(
            delivering("t-1", vec![delegated("call-1", Succeeded, "끝")]),
            &quiet,
        )
        .await
        .unwrap();
    let replay = h.second.request_run(child, &quiet).await.unwrap();
    assert_eq!(replay.how, RequestOutcome::Existing);
    for (run, call) in [("r-2", "call-2"), ("r-1", "call-1"), ("r-1", "unknown")] {
        let error = h
            .second
            .request_run(child_of(&parent, run, call, "sub-2"), &quiet)
            .await
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::QuestionNotPending);
    }
    h.store
        .cancel(
            CancelTarget::Run(run_ref("t-1", "r-1")),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();
    let error = h
        .second
        .request_run(child_of(&parent, "r-1", "call-2", "sub-2"), &quiet)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::QuestionNotPending);
    assert_eq!(child_left(h, "sub-2").await, (false, 0));

    parked(h, "t-2", "r-2", Some(KIM), &["call-3"]).await;
    h.advance(SUBAGENT_TIMEOUT);
    let error = h
        .second
        .request_run(child_of(&thread("t-2"), "r-2", "call-3", "sub-3"), &quiet)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::QuestionNotPending);
    assert_eq!(child_left(h, "sub-3").await, (false, 0));
}

/// A worker scanning the queue before the expiry sweep cannot start a late child.
pub async fn d2_queued_child_rechecks_its_deadline(h: &Harness) {
    parked(h, "t-1", "r-1", Some(KIM), &["call-1"]).await;
    let reserved = h
        .store
        .request_run(child_of(&thread("t-1"), "r-1", "call-1", "sub-1"), &quiet)
        .await
        .unwrap()
        .run
        .run_ref();
    assert_eq!(
        h.second.startable_runs(1).await.unwrap(),
        [child_ref("sub-1")]
    );
    assert!(
        h.second
            .thread_activity(&reserved.scope)
            .await
            .unwrap()
            .startable
    );
    h.advance(SUBAGENT_TIMEOUT);
    none(&h.second.startable_runs(1).await.unwrap());
    assert!(
        !h.second
            .thread_activity(&reserved.scope)
            .await
            .unwrap()
            .startable
    );
    assert_eq!(
        h.second
            .start_run(&reserved, start_by(POD_1))
            .await
            .unwrap(),
        StartOutcome::NotStartable(NotStartable::NotQueued)
    );
}

/// D1, D2: purging a deleted conversation closes each of its sub-agents' scopes (stopping their
/// runs as X1 does) and removes their contents before its own; the purge says there is more
/// while one has contents, and another process finishes a purge one left half done. Another
/// conversation's sub-agent stays.
pub async fn d2_purging_a_deleted_conversation_purges_its_sub_agents_first(h: &Harness) {
    parked(h, "t-1", "r-1", Some(KIM), &["call-1", "call-2"]).await;
    let parent = thread("t-1");
    h.store
        .request_run(child_of(&parent, "r-1", "call-1", "sub-a"), &quiet)
        .await
        .unwrap();
    h.store
        .request_run(child_of(&parent, "r-1", "call-2", "sub-b"), &quiet)
        .await
        .unwrap();
    let StartOutcome::Started(_) = h
        .store
        .start_run(&child_ref("sub-b"), start_by(POD_1))
        .await
        .unwrap()
    else {
        panic!("sub-b did not start");
    };
    parked(h, "t-2", "r-9", Some(KIM), &["call-9"]).await;
    h.store
        .request_run(child_of(&thread("t-2"), "r-9", "call-9", "sub-c"), &quiet)
        .await
        .unwrap();

    h.store.delete_thread(&parent, &quiet).await.unwrap();
    // One row: the first call closes both sub-agents and removes one row of theirs.
    assert!(h.store.purge_thread(&parent, 1).await.unwrap());
    let a = h.store.run(&child_ref("sub-a")).await.unwrap().unwrap();
    assert_eq!(a.status, RunStatus::Cancelled);
    let b = h.store.run(&child_ref("sub-b")).await.unwrap().unwrap();
    assert_eq!(b.status, RunStatus::Running);
    assert!(b.cancel_requested_at.is_some());
    assert!(run_exists(h, "t-1", "r-1").await);

    // A process that stops between calls leaves the rest to another: the parent's own rows go
    // only once its sub-agents' are gone.
    let mut rounds = 0;
    loop {
        let store = if rounds % 2 == 0 { &h.second } else { &h.store };
        let more = store.purge_thread(&parent, 1).await.unwrap();
        let children = [child_left(h, "sub-a").await, child_left(h, "sub-b").await];
        if children.iter().any(|(run, messages)| *run || *messages > 0) {
            assert!(run_exists(h, "t-1", "r-1").await, "round {rounds}");
            assert!(more);
        }
        if !more {
            break;
        }
        rounds += 1;
        assert!(rounds < 1000, "the purge never ends");
    }
    for child in ["sub-a", "sub-b"] {
        assert_eq!(child_left(h, child).await, (false, 0), "{child}");
    }
    assert!(!run_exists(h, "t-1", "r-1").await);
    assert!(!h.store.purge_thread(&parent, 100).await.unwrap());
    // Another conversation's sub-agent stays.
    assert_eq!(child_left(h, "sub-c").await, (true, 1));
    assert_eq!(
        h.store
            .run(&child_ref("sub-c"))
            .await
            .unwrap()
            .unwrap()
            .status,
        RunStatus::Queued
    );
}

/// D2: a standalone parent is purged with its sub-agents, and only once they are settled too;
/// a sub-agent of a live conversation can be purged on its own, and its parent's purge then
/// finds nothing of it.
pub async fn d2_a_standalone_parent_is_purged_with_its_settled_sub_agents(h: &Harness) {
    let root = RunId::from("op-1");
    let scope = ExecutionScope::standalone(&root);
    let mut request = new_run("op-1", "op-1", AGENT, Some(KIM));
    request.scope = scope.clone();
    request.messages.push(said("u-1", "조사해 줘"));
    h.store.request_run(request, &quiet).await.unwrap();
    let StartOutcome::Started(started) = h
        .store
        .start_run(&RunRef::threadless(&root), start_by(POD_1))
        .await
        .unwrap()
    else {
        panic!("op-1 did not start");
    };
    let mut writer = Writer::of(&started);
    writer.call(&*h.store, "m-op", &["call-1"]).await;
    writer.park(&*h.store, vec![subagent("call-1")]).await;
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    h.store
        .request_run(child_of(&scope, "op-1", "call-1", "sub-p"), &quiet)
        .await
        .unwrap();
    let cutoff = h.store.now().await.unwrap() + time::Duration::DAY;
    // The parent waits for its sub-agent.
    assert!(!h.store.purge_standalone(&root, cutoff, 100).await.unwrap());
    // Its question closed, the parent is settled, but its sub-agent is not.
    h.store
        .cancel(
            CancelTarget::Run(RunRef::threadless(&root)),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();
    assert!(!h.store.purge_standalone(&root, cutoff, 100).await.unwrap());
    assert_eq!(child_left(h, "sub-p").await, (true, 1));
    h.store
        .cancel(
            CancelTarget::Run(child_ref("sub-p")),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();
    // Queued cancellation is durable. The delivery must settle before either scope goes.
    assert!(!h.second.purge_standalone(&root, cutoff, 1).await.unwrap());
    h.second
        .observer_delivered(
            &child_ref("sub-p"),
            stonetread_core::store::SUBAGENT_OBSERVER,
        )
        .await
        .unwrap();
    while h.second.purge_standalone(&root, cutoff, 1).await.unwrap() {}
    assert_eq!(child_left(h, "sub-p").await, (false, 0));
    assert!(
        h.store
            .run(&RunRef::threadless(&root))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        h.store
            .request_run(child_of(&scope, "op-1", "call-1", "sub-p"), &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::ThreadDeleted
    );

    // A live conversation keeps its settled sub-agent until the application purges it.
    parked(h, "t-1", "r-1", Some(KIM), &["call-1"]).await;
    h.store
        .request_run(child_of(&thread("t-1"), "r-1", "call-1", "sub-l"), &quiet)
        .await
        .unwrap();
    h.store
        .cancel(
            CancelTarget::Run(child_ref("sub-l")),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();
    h.second
        .observer_delivered(
            &child_ref("sub-l"),
            stonetread_core::store::SUBAGENT_OBSERVER,
        )
        .await
        .unwrap();
    let child = RunId::from("sub-l");
    while h.store.purge_standalone(&child, cutoff, 1).await.unwrap() {}
    assert_eq!(child_left(h, "sub-l").await, (false, 0));
    assert!(run_exists(h, "t-1", "r-1").await);
    h.store.delete_thread(&thread("t-1"), &quiet).await.unwrap();
    while h.store.purge_thread(&thread("t-1"), 1).await.unwrap() {}
    assert!(!run_exists(h, "t-1", "r-1").await);
}

async fn run_exists(h: &Harness, thread: &str, run: &str) -> bool {
    h.store.run(&run_ref(thread, run)).await.unwrap().is_some()
}

/// A11, K4: a client cannot take a sub-agent's result's id first: a person's message under the
/// server's id is refused, and one under the child run's bare id is another message that leaves
/// the delivery alone.
pub async fn a11_a_clients_message_cannot_take_the_results_id(h: &Harness) {
    parked(h, "t-1", "r-1", Some(KIM), &["call-1"]).await;
    let mut taken = input("t-1", KIM);
    taken.messages.push(said("st-msg-sub-call-1", "먼저 썼다"));
    let refused = h.store.record_input(taken, &quiet).await.unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    let mut bare = input("t-1", KIM);
    bare.messages.push(said("sub-call-1", "자식의 id로 썼다"));
    h.store.record_input(bare, &quiet).await.unwrap();
    let delivered = h
        .store
        .record_input(
            delivering("t-1", vec![delegated("call-1", Succeeded, "찾았다")]),
            &quiet,
        )
        .await
        .unwrap();
    none(&delivered.ignored_tool_results);
    let call = call_of(h, "t-1", "call-1").await;
    assert_eq!(call.status, Succeeded);
    let stored = messages(h, "t-1").await;
    let result = stored
        .iter()
        .find(|message| Some(message.seq) == call.result_seq)
        .unwrap();
    assert_eq!(result.id, "st-msg-sub-call-1");
    assert_eq!(result.content, "찾았다");
    assert!(stored.iter().any(|message| message.id == "sub-call-1"));
}

// ---- the rules together ----

/// A11, X2: one result, then the other call's expiry: the expiry closes the asking run's last
/// pending `subagent` question and picks the carrier; the result stays as it was.
pub async fn a11_x2_one_result_and_one_expiry_carry_on_once(h: &Harness) {
    parked(h, "t-1", "r-1", Some(KIM), &["call-1", "call-2"]).await;
    let first = h
        .store
        .record_input(
            delivering("t-1", vec![delegated("call-1", Succeeded, "찾았다")]),
            &quiet,
        )
        .await
        .unwrap();
    none(&first.continued);
    h.advance(SUBAGENT_TIMEOUT + std::time::Duration::from_secs(1));
    let found = h.store.expired_questions(10).await.unwrap();
    assert_eq!(found, vec![(thread("t-1"), "call-2".into())]);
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
    let carrier = expired.continued.expect("the expiry picks the carrier");
    assert_eq!(carrier.continues.as_ref().map(RunId::as_str), Some("r-1"));
    assert_eq!(call_of(h, "t-1", "call-1").await.status, Succeeded);
    assert_eq!(call_of(h, "t-1", "call-2").await.status, Expired);
    assert_eq!(queued_runs(h, "t-1").await.len(), 1);
    start(h, "t-1", carrier.run_id.as_str()).await;
}

/// A11, C4, F6: a result closes its call immediately. A running ordinary parent chooses
/// the carrier at its finish so that failure cannot leave an automatic continuation.
pub async fn a11_a_result_while_the_asking_run_runs_waits_for_its_finish(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "m-1", &["call-1"]).await;
    writer.park(&*h.store, vec![subagent("call-1")]).await;
    let delivered = h
        .store
        .record_input(
            delivering("t-1", vec![delegated("call-1", Succeeded, "빨랐다")]),
            &quiet,
        )
        .await
        .unwrap();
    none(&delivered.continued);
    none(&queued_runs(h, "t-1").await);
    assert_eq!(call_of(h, "t-1", "call-1").await.status, Succeeded);
    let finished = writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    let [carrier] = finished.queued.as_slice() else {
        panic!("one carrier: {:?}", finished.queued);
    };
    assert_eq!(carrier.continues.as_ref().map(RunId::as_str), Some("r-1"));
    let started = start(h, "t-1", carrier.run_id.as_str()).await;
    assert_eq!(started.run.run_id, carrier.run_id);
}

/// A11, X2: a late result has exactly the effect of a sweep, including before the parent
/// finishes. A replay cannot add a tool message or choose another carrier.
pub async fn a11_late_result_expires_before_the_sweep(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "m-1", &["call-1"]).await;
    writer.park(&*h.store, vec![subagent("call-1")]).await;
    h.advance(SUBAGENT_TIMEOUT);
    let late = delivering("t-1", vec![delegated("call-1", Succeeded, "늦었다")]);
    let recorder = Recorder::default();
    let delivered = h
        .second
        .record_input(late.clone(), &recorder.news())
        .await
        .unwrap();
    assert_eq!(delivered.ignored_tool_results, ["call-1"]);
    none(&delivered.continued);
    assert!(matches!(
        recorder.moment().news.as_slice(),
        [ThreadNews::Closed {
            status: QuestionStatus::Expired,
            ..
        }]
    ));
    let call = call_of(h, "t-1", "call-1").await;
    assert_eq!(call.status, Expired);
    assert!(call.result_seq.is_none());
    assert_eq!(
        question_of(h, "t-1", "call-1").await.status,
        QuestionStatus::Expired
    );
    let finished = writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    assert_eq!(finished.queued.len(), 1);
    let replay = h.second.record_input(late, &quiet).await.unwrap();
    none(&replay.continued);
    assert_eq!(queued_runs(h, "t-1").await.len(), 1);
}

/// F6: the failed finish must leave an independent request untouched, even if the child
/// finished first. The new request should never inherit a failed run's continuation.
pub async fn f6_early_result_preserves_user_input_on_parent_failure(h: &Harness) {
    let mut writer = running(h, "t-1", "r-1", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "m-1", &["call-1"]).await;
    writer.park(&*h.store, vec![subagent("call-1")]).await;
    let mut request = new_run("t-1", "r-2", AGENT, Some(KIM));
    request.messages.push(said("m-2", "새 메시지"));
    h.store.request_run(request, &quiet).await.unwrap();
    h.second
        .record_input(
            delivering("t-1", vec![delegated("call-1", Succeeded, "결과")]),
            &quiet,
        )
        .await
        .unwrap();
    writer.finish(&*h.store, finish(RunStatus::Failed)).await;
    let waiting = queued_runs(h, "t-1").await;
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].run_id, "r-2");
    assert!(waiting[0].continues.is_none());
    start(h, "t-1", "r-2").await;
}

/// X1: a stop after some sub-agents are done closes only the calls that still wait; those done
/// keep their results, and nothing carries the parent on.
pub async fn x1_a_stop_after_some_sub_agents_are_done_closes_the_rest(h: &Harness) {
    parked(h, "t-1", "r-1", Some(KIM), &["call-1", "call-2"]).await;
    h.store
        .record_input(
            delivering("t-1", vec![delegated("call-1", Succeeded, "찾았다")]),
            &quiet,
        )
        .await
        .unwrap();
    let stopped = h
        .store
        .cancel(
            CancelTarget::Run(run_ref("t-1", "r-1")),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();
    assert_eq!(stopped.closed_questions, ["call-2"]);
    assert_eq!(stopped.cancelled_calls, ["call-2"]);
    let done = call_of(h, "t-1", "call-1").await;
    assert_eq!(done.status, Succeeded);
    assert!(done.result_seq.is_some());
    assert_eq!(
        question_of(h, "t-1", "call-1").await.status,
        QuestionStatus::Answered
    );
    assert_eq!(call_of(h, "t-1", "call-2").await.status, Cancelled);
    none(&queued_runs(h, "t-1").await);
    assert!(
        !h.store
            .thread_activity(&thread("t-1"))
            .await
            .unwrap()
            .subagents_pending
    );
}

/// D1, X1: deleting a thread with parked calls closes them as a stop does and lists them.
pub async fn d1_deleting_a_thread_closes_its_parked_calls(h: &Harness) {
    parked(h, "t-1", "r-1", Some(KIM), &["call-1"]).await;
    let recorder = Recorder::default();
    let deleted = h
        .store
        .delete_thread(&thread("t-1"), &recorder.news())
        .await
        .unwrap();
    assert_eq!(deleted.closed_questions, ["call-1"]);
    assert_eq!(deleted.cancelled_calls, ["call-1"]);
    assert_eq!(call_of(h, "t-1", "call-1").await.status, Cancelled);
    assert!(recorder.moment().news.iter().any(|news| matches!(
        news,
        ThreadNews::Closed { question, status: QuestionStatus::Cancelled }
            if question.id.as_str() == "call-1"
    )));
    let late = h
        .store
        .record_input(
            delivering("t-1", vec![delegated("call-1", Succeeded, "늦었다")]),
            &quiet,
        )
        .await
        .unwrap_err();
    assert_eq!(late.code(), ErrorCode::ThreadDeleted);
    while h.store.purge_thread(&thread("t-1"), 100).await.unwrap() {}
}

/// SP1, A11, C1, X1, D2 in a standalone scope: an operation without a conversation parks its
/// calls, takes their results, is carried on by a run of its own scope, is stopped, and is
/// purged.
pub async fn sp1_a_standalone_parent_parks_carries_on_stops_and_is_purged(h: &Harness) {
    let root = RunId::from("op-2");
    let scope = ExecutionScope::standalone(&root);
    let mut request = new_run("op-2", "op-2", AGENT, Some(KIM));
    request.scope = scope.clone();
    request.messages.push(said("u-1", "둘을 찾아 줘"));
    h.store.request_run(request, &quiet).await.unwrap();
    let StartOutcome::Started(started) = h
        .store
        .start_run(&RunRef::threadless(&root), start_by(POD_1))
        .await
        .unwrap()
    else {
        panic!("op-2 did not start");
    };
    let mut writer = Writer::of(&started);
    writer.call(&*h.store, "m-op", &["call-1", "call-2"]).await;
    writer
        .park(&*h.store, vec![subagent("call-1"), subagent("call-2")])
        .await;
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    let deliver = |call: &'static str| {
        let scope = scope.clone();
        async move {
            let input = stonetread_core::ThreadInput::new(scope)
                .by(stonetread_core::Author::new(OTHER_AGENT))
                .closed(stonetread_core::ClosedQuestions::Skip)
                .client_tool_timeout(CLIENT_TOOL_TIMEOUT)
                .subagent_results(vec![delegated(call, Succeeded, "찾았다")]);
            h.store.record_input(input, &quiet).await.unwrap()
        }
    };
    none(&deliver("call-1").await.continued);
    let last = deliver("call-2").await;
    let [carrier] = last.continued.as_slice() else {
        panic!("one carrier: {:?}", last.continued);
    };
    assert_eq!(carrier.scope, scope);
    assert_eq!(carrier.continues.as_ref(), Some(&root));
    assert_eq!(
        h.second
            .first_continuation(&scope, &carrier.agent, &root)
            .await
            .unwrap()
            .as_ref(),
        Some(&carrier.run_id)
    );
    let carrier_ref = RunRef::new(scope.clone(), carrier.run_id.clone());
    let StartOutcome::Started(running) = h
        .store
        .start_run(&carrier_ref, start_by(POD_1))
        .await
        .unwrap()
    else {
        panic!("the carrier did not start");
    };
    let stopped = h
        .store
        .cancel(
            CancelTarget::Run(carrier_ref.clone()),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();
    assert_eq!(stopped.requested, std::slice::from_ref(&carrier_ref));
    Writer::of(&running)
        .finish(&*h.store, finish(RunStatus::Cancelled))
        .await;
    let cutoff = h.store.now().await.unwrap() + time::Duration::DAY;
    while h.store.purge_standalone(&root, cutoff, 2).await.unwrap() {}
    assert!(h.store.run(&carrier_ref).await.unwrap().is_none());
    assert!(
        h.store
            .run(&RunRef::threadless(&root))
            .await
            .unwrap()
            .is_none()
    );
}
