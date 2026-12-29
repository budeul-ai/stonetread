//! A first, approved attempt went out. The host reconciles a later retry
//! with an independent observation, never with a decision in the user's name.

use std::time::Duration;

use serde_json::json;
use stonetread_core::{
    Answer, Author, CallOrigin, CancelTarget, ErrorCode, ExecutionScope, GrantQuery, MessageQuery,
    QuestionQuery, QuestionStatus, RunRef, RunStatus, RunsOn, StartOutcome, TeamLink, TeamRecord,
    ThreadInput, ThreadNews, ToolCallQuery, ToolCallStart, ToolCallStarted, ToolCallStatus,
    ToolCallUpdate,
    store::{RetryTarget, ToolObservation, VerifiedToolObservation},
};

use super::Harness;
use super::build::{
    AGENT, CLIENT_TOOL_TIMEOUT, KIM, LEE, POD_1, Recorder, Writer, answering, approval,
    by_approval, call_of, client_tool, draft, ending_on, messages, new_run, none, question_of,
    quiet, result, retry, said, start, start_by, step_with_calls,
};

const CALL: &str = "reserve";
const RETRY: &str = "reserve:retry";

fn observation() -> ToolObservation {
    ToolObservation::new(
        "catalog:edition-3",
        "The reading room has reserved this volume.",
    )
    .unwrap()
}

async fn first_run(h: &Harness, id: &str, private: bool) -> RunRef {
    if !private {
        return h
            .store
            .request_run(new_run(id, "original", AGENT, Some(KIM)), &quiet)
            .await
            .unwrap()
            .run
            .run_ref();
    }
    let mut request = new_run(id, id, AGENT, Some(KIM));
    request.scope = ExecutionScope::standalone(&request.run_id);
    request.messages.push(said("request", "Reserve a volume"));
    request.request.team = Some(TeamLink {
        thread: "reader".into(),
        root: id.into(),
        task: id.into(),
        instance: id.into(),
    });
    let teams = h.store.team_store().unwrap();
    let now = h.store.now().await.unwrap().unix_timestamp() * 1000;
    let team = TeamRecord {
        thread: "reader".into(),
        root: id.into(),
        version: 0,
        active: true,
        state: json!({"jobs":{(id):{
            "run":id, "deadline":now + 60_000, "deadline_cap":now + 60_000,
            "pauses":{"since":now,"total":0},
            "view":{"id":id,"root_id":id,"instance_id":id,"status":"waiting_input",
                    "agent":AGENT,"requested_by":KIM}
        }}}),
    };
    assert!(teams.save_team(team, vec![], &quiet).await.unwrap());
    teams
        .admit_team_run(request, 1, &quiet)
        .await
        .unwrap()
        .unwrap()
        .run
        .run_ref()
}

async fn writer(h: &Harness, run: &RunRef, mode: Mode) -> Writer {
    let StartOutcome::Started(record) = h.store.start_run(run, start_by(POD_1)).await.unwrap()
    else {
        panic!("run remained blocked")
    };
    let mut w = Writer::of(&record);
    if mode.observes() {
        prepare_register(h, &mut w, mode.owner()).await;
    }
    w
}

#[derive(Clone, Copy)]
enum Mode {
    Direct,
    Private,
    Observation,
    Delegated,
}

impl Mode {
    fn observes(self) -> bool {
        matches!(self, Self::Observation | Self::Delegated)
    }
    fn owner(self) -> &'static str {
        if matches!(self, Self::Delegated) {
            LEE
        } else {
            KIM
        }
    }
}

async fn prepare_register(h: &Harness, w: &mut Writer, owner: &str) {
    let mut agent = super::build::snapshot(AGENT);
    let mut listing = stonetread_core::ToolsetSnapshot {
        name: "catalog".into(),
        account: Some("reader-card".into()),
        owner_id: Some(owner.into()),
        target: None,
        policy_fingerprint: "v1".into(),
        stale: false,
        revision: None,
        unavailable: false,
        tools: vec![
            stonetread_core::ToolsetTool::builder("reserve")
                .observe_only_on_unknown()
                .build(),
        ],
    };
    listing.forbid_unknown_retry();
    agent.toolsets.push(listing);
    let preparation = stonetread_core::RunPreparation {
        model: agent.model.clone(),
        agent_snapshot: agent,
        hidden_messages: vec![],
    };
    let saved = h
        .store
        .prepare_run(&w.run, w.fence, preparation)
        .await
        .unwrap();
    assert!(matches!(saved, stonetread_core::Fenced::Applied(_)));
    w.fence = w.fence.next();
}

async fn waiting(h: &Harness, id: &str, mode: Mode, siblings: bool) -> RetryTarget {
    let private = !matches!(mode, Mode::Direct);
    let first = first_run(h, id, private).await;
    let scope = &first.scope;
    let mut w = writer(h, &first, mode).await;
    let mut request = approval(CALL);
    let mut step = step_with_calls("request-step", &[CALL], RunsOn::Server);
    step.tool_calls[0].name = "reserve_volume".into();
    step.tool_calls[0].arguments = r#"{"volume":"atlas"}"#.into();
    let mut execute = by_approval(CALL);
    request.body.origin = CallOrigin::direct(scope, &AGENT.into());
    if private {
        request.body.origin.thread = Some("reader".into());
        request.body.origin.task = Some(id.into());
        request.body.toolset = Some("catalog".into());
        request.body.account_owner = Some(Author::new(mode.owner()));
        request.body.account = Some("reader-card".into());
        execute.account.clone_from(&request.body.account);
        execute
            .account_owner
            .clone_from(&request.body.account_owner);
        step.tool_calls[0].runs_on = RunsOn::Toolset;
        step.tool_calls[0].name = "catalog__reserve".into();
    }
    request.body.requested_by = Some(Author::new(KIM));
    request.body.tool = Some(step.tool_calls[0].name.clone());
    request.body.arguments = Some(step.tool_calls[0].arguments.clone());
    request.body.authorization_fingerprint = Some("a".repeat(64));
    w.write_step(&*h.store, step).await;
    let mut again = retry(CALL);
    again.body = request.body.clone();
    again.body.message = "Send the request again?".into();
    if mode.observes() {
        again.body.wait_for_observation();
    }
    again.expires_in = Some(Duration::from_mins(3));
    w.finish(&*h.store, ending_on(vec![request])).await;
    let mut answer = ThreadInput::new(scope)
        .by(mode.owner())
        .answers([Answer::approve(CALL)]);
    if private {
        answer.delegated = Some(first.clone());
    }
    let carrier = h
        .store
        .record_input(answer, &quiet)
        .await
        .unwrap()
        .continued[0]
        .run_ref();
    if private {
        let teams = h.store.team_store().unwrap();
        let mut current = teams.team(id).await.unwrap().unwrap();
        current.state["jobs"][id]["run"] = json!(carrier.run_id);
        assert!(teams.save_team(current, vec![], &quiet).await.unwrap());
    }
    let mut w = writer(h, &carrier, mode).await;
    assert_eq!(
        w.start_calls(&*h.store, vec![execute]).await,
        [ToolCallStarted::Started]
    );
    let lost = ToolCallUpdate {
        result: None,
        error: Some("remote reply lost".into()),
        ..result(CALL, &[ToolCallStatus::Running], ToolCallStatus::Unknown)
    };
    assert_eq!(w.update_calls(&*h.store, vec![lost]).await, [true]);
    let mut pending = vec![again];
    if siblings {
        w.call(&*h.store, "other", &["sibling"]).await;
        w.write_step(
            &*h.store,
            step_with_calls("client-only", &["client"], RunsOn::Client),
        )
        .await;
        pending.extend([approval("sibling"), client_tool("client")]);
    }
    w.finish(&*h.store, ending_on(pending)).await;
    let queries = h.store.questions(&QuestionQuery::new(scope)).await.unwrap();
    let calls = h
        .store
        .tool_calls(&ToolCallQuery::new(scope))
        .await
        .unwrap();
    RetryTarget::from_records(
        &h.store.run(&first).await.unwrap().unwrap(),
        &h.store.run(&carrier).await.unwrap().unwrap(),
        queries.iter().find(|q| q.question_id == CALL).unwrap(),
        queries.iter().find(|q| q.question_id == RETRY).unwrap(),
        calls.iter().find(|call| call.tool_call_id == CALL).unwrap(),
    )
    .unwrap()
}

pub async fn delegated_observation_preserves_the_requester_and_owner(h: &Harness) {
    let target = waiting(h, "delegated", Mode::Delegated, false).await;
    assert_eq!(target.approved_by, Author::new(LEE));
    assert_eq!(target.approval.requested_by, Some(Author::new(KIM)));
    assert_eq!(target.retry.account_owner, Some(Author::new(LEE)));
    assert!(target.retry.is_observation_only());
    let proof = observation();
    let mut stale = vec![target.clone(); 4];
    stale[0].approved_by = Author::new(KIM);
    stale[1].approval.requested_by = Some(Author::new(LEE));
    stale[2].retry.account_owner = Some(Author::new(KIM));
    stale[3].retry.account = Some("other-card".into());
    for changed in stale {
        assert_eq!(
            h.second
                .reconcile_retry(&changed, &proof, CLIENT_TOOL_TIMEOUT, &quiet)
                .await
                .unwrap(),
            (false, None)
        );
    }
    let first = h
        .store
        .reconcile_retry(&target, &proof, CLIENT_TOOL_TIMEOUT, &quiet);
    let duplicate = h
        .second
        .reconcile_retry(&target, &proof, CLIENT_TOOL_TIMEOUT, &quiet);
    let (left, right) = tokio::join!(first, duplicate);
    let ((accepted, first), (replayed, second)) = (left.unwrap(), right.unwrap());
    assert!(accepted && replayed);
    assert_ne!(first.is_some(), second.is_some());
    let resumed = first.or(second).unwrap();
    assert_eq!(resumed.requested_by, Some(Author::new(KIM)));
    assert_eq!(resumed.continues, Some(target.retry.run_id.clone()));
    let queries = h
        .store
        .questions(&QuestionQuery::new(&target.run.scope))
        .await
        .unwrap();
    let approval = queries.iter().find(|q| q.question_id == CALL).unwrap();
    assert_eq!(approval.answered_by, Some(Author::new(LEE)));
    let retry = queries.iter().find(|q| q.question_id == RETRY).unwrap();
    assert!(retry.answered_by.is_none() && retry.answer.is_none());
    let calls = h
        .store
        .tool_calls(&ToolCallQuery::new(&target.run.scope))
        .await
        .unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].status, ToolCallStatus::Unknown);
    assert_eq!(calls[0].retries, 0);

    let original = h.store.run(&target.run).await.unwrap().unwrap();
    let carrier = RunRef::new(&target.run.scope, &target.retry.run_id);
    let current = h.store.run(&carrier).await.unwrap().unwrap();
    let record =
        |first, second| RetryTarget::from_records(first, second, approval, retry, &calls[0]);
    assert_eq!(record(&original, &current), Some(target));
    let mut changed = original.clone();
    changed.agent_snapshot.as_mut().unwrap().toolsets[0].owner_id = Some(KIM.into());
    assert!(record(&changed, &current).is_none());
    let mut changed = current.clone();
    changed.agent_snapshot.as_mut().unwrap().toolsets[0].account = Some("other-card".into());
    assert!(record(&original, &changed).is_none());
}

pub async fn observation_only_rejects_a_resend_under_the_store_lock(h: &Harness) {
    let target = waiting(h, "return", Mode::Observation, false).await;
    assert!(target.retry.is_observation_only());
    let mut input = ThreadInput::new(&target.run.scope)
        .by(KIM)
        .answers([Answer::approve(RETRY)]);
    input.delegated = Some(RunRef::new(&target.run.scope, &target.retry.run_id));
    let err = h.second.record_input(input, &quiet).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidArgument);
    let proof = observation();
    let (won, next) = h
        .store
        .reconcile_retry(&target, &proof, CLIENT_TOOL_TIMEOUT, &quiet)
        .await
        .unwrap();
    assert!(won);
    assert_eq!(next.unwrap().continues.as_ref(), Some(&target.retry.run_id));
    assert_eq!(
        h.second
            .reconcile_retry(&target, &proof, CLIENT_TOOL_TIMEOUT, &quiet)
            .await
            .unwrap(),
        (true, None)
    );
    let rows = h
        .second
        .tool_calls(&ToolCallQuery::new(&target.run.scope))
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].status, rows[0].retries),
        (ToolCallStatus::Unknown, 0)
    );
}

pub async fn observation_preserves_the_original_decision_and_sibling_waits(h: &Harness) {
    let target = waiting(h, "t", Mode::Direct, true).await;
    let proof = observation();
    let original = question_of(h, "t", CALL).await;
    let sibling = question_of(h, "t", "sibling").await;
    let client = question_of(h, "t", "client").await;
    let prior = call_of(h, "t", CALL).await;
    assert_ne!(target.run.run_id, target.retry.run_id);
    let news = Recorder::default();
    let (won, next) = h
        .store
        .reconcile_retry(&target, &proof, CLIENT_TOOL_TIMEOUT, &news.news())
        .await
        .unwrap();
    assert!(won);
    let next = next.unwrap();
    assert_eq!(next.continues.as_ref(), Some(&target.retry.run_id));
    assert_eq!(next.status, RunStatus::Queued);
    let moment = news.moment();
    assert!(matches!(
        moment.news.as_slice(),
        [ThreadNews::Closed {question, status: QuestionStatus::Cancelled}]
        if question == &target.retry
    ));
    assert_eq!(moment.open_interrupts, [sibling.to_pending()]);
    assert_eq!(question_of(h, "t", CALL).await, original);
    assert_eq!(question_of(h, "t", "sibling").await, sibling);
    assert_eq!(question_of(h, "t", "client").await, client);
    assert!(client.expires_at.is_none());
    let closed = question_of(h, "t", RETRY).await;
    assert_eq!(closed.status, QuestionStatus::Cancelled);
    assert!(
        closed.answer.is_none() && closed.answered_by.is_none() && closed.answered_at.is_none()
    );
    let call = call_of(h, "t", CALL).await;
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert_eq!(call.retries, 0);
    assert_eq!(call.started_at, prior.started_at);
    assert_eq!(call.allowed_by, prior.allowed_by);
    assert_eq!(call.error, prior.error);
    none(&h.store.grants(&GrantQuery::new()).await.unwrap());
    let records = messages(h, "t").await;
    let row = records.last().unwrap();
    assert!(!row.visible && row.run_id.is_none());
    let checked = VerifiedToolObservation::from_message(target.clone(), &call, row).unwrap();
    assert_eq!(checked.observation, proof);
    assert!(
        h.store
            .messages(&MessageQuery::new("t").visible_only())
            .await
            .unwrap()
            .iter()
            .all(|m| m.seq != row.seq)
    );
    let continuation = h
        .second
        .record_input(
            answering("t", KIM, vec![Answer::approve("sibling")]),
            &quiet,
        )
        .await
        .unwrap();
    assert_eq!(continuation.continued[0].run_id, next.run_id);
    assert!(question_of(h, "t", "client").await.expires_at.is_some());
    assert_eq!(
        h.store
            .start_run(&next.run_ref(), start_by(POD_1))
            .await
            .unwrap(),
        StartOutcome::NotStartable(stonetread_core::NotStartable::AgentWaitsForAnswer)
    );
}

pub async fn lost_observation_reply_recovers_exactly_once_and_rolls_back_bad_news(h: &Harness) {
    let target = waiting(h, "t", Mode::Direct, false).await;
    let proof = observation();
    let before = messages(h, "t").await;
    let invalid = h
        .store
        .reconcile_retry(&target, &proof, CLIENT_TOOL_TIMEOUT, &|_| {
            vec![draft(&"Z".repeat(512))]
        })
        .await
        .unwrap_err();
    assert_eq!(invalid.code(), ErrorCode::InvalidArgument);
    assert_eq!(messages(h, "t").await, before);
    assert_eq!(
        question_of(h, "t", RETRY).await.status,
        QuestionStatus::Pending
    );
    assert_eq!(call_of(h, "t", CALL).await.result_seq, None);
    assert!(
        h.second
            .first_continuation(&target.run.scope, &target.retry.agent, &target.retry.run_id)
            .await
            .unwrap()
            .is_none()
    );
    let (first, second) = tokio::join!(
        h.store
            .reconcile_retry(&target, &proof, CLIENT_TOOL_TIMEOUT, &quiet),
        h.second
            .reconcile_retry(&target, &proof, CLIENT_TOOL_TIMEOUT, &quiet),
    );
    let (accepted, one) = first.unwrap();
    let (replayed, other) = second.unwrap();
    assert!(accepted && replayed);
    assert_ne!(one.is_some(), other.is_some());
    let after = messages(h, "t").await;
    assert_eq!(after.len(), before.len() + 1);
    h.advance(Duration::from_mins(5));
    let replay = Recorder::default();
    assert_eq!(
        h.second
            .reconcile_retry(&target, &proof, CLIENT_TOOL_TIMEOUT, &replay.news())
            .await
            .unwrap(),
        (true, None)
    );
    for change in [
        ToolObservation::new("later", &proof.content).unwrap(),
        ToolObservation::new(&proof.revision, "A different observation").unwrap(),
    ] {
        assert_eq!(
            h.store
                .reconcile_retry(&target, &change, CLIENT_TOOL_TIMEOUT, &replay.news())
                .await
                .unwrap(),
            (false, None)
        );
    }
    none(&replay.moments());
    assert_eq!(messages(h, "t").await, after);
    let next = one.or(other).unwrap();
    let call = call_of(h, "t", CALL).await;
    let mut w = start(h, "t", next.run_id.as_str()).await;
    let again = ToolCallStart {
        retry: true,
        ..by_approval(CALL)
    };
    assert_eq!(
        w.start_calls(&*h.store, vec![again]).await,
        [ToolCallStarted::WrongStatus(ToolCallStatus::Unknown)]
    );
    assert_eq!(call_of(h, "t", CALL).await, call);
}

pub async fn a_stale_target_never_selects_the_call_by_its_key_alone(h: &Harness) {
    let target = waiting(h, "book", Mode::Private, false).await;
    let proof = observation();
    let mut stale = vec![target.clone(); 8];
    stale[0].approved_by = Author::new(LEE);
    stale[1].retry.account_owner = Some(Author::new(LEE));
    stale[2].approval.arguments = Some("{}".into());
    stale[3].retry.account = Some("other".into());
    stale[4].retry.run_id = target.run.run_id.clone();
    stale[5].started_at += time::Duration::nanoseconds(1);
    stale[6].revision.push('0');
    stale[7].retry.origin.task = Some("unrelated".into());
    for other in stale {
        assert_eq!(
            h.second
                .reconcile_retry(&other, &proof, CLIENT_TOOL_TIMEOUT, &quiet)
                .await
                .unwrap(),
            (false, None)
        );
    }
    let mut malformed = proof.clone();
    malformed.content.clear();
    assert_eq!(
        h.second
            .reconcile_retry(&target, &malformed, CLIENT_TOOL_TIMEOUT, &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );
    let (won, next) = h
        .store
        .reconcile_retry(&target, &proof, CLIENT_TOOL_TIMEOUT, &quiet)
        .await
        .unwrap();
    assert!(won);
    let next = next.unwrap();
    assert_eq!(next.request.team.unwrap().task, "book");
    assert_eq!(next.continues, Some(target.retry.run_id.clone()));
    none(&messages(h, "reader").await);
    assert_eq!(
        h.second
            .reconcile_retry(&target, &proof, CLIENT_TOOL_TIMEOUT, &quiet)
            .await
            .unwrap(),
        (true, None)
    );
}

pub async fn closed_or_overdue_waits_cannot_be_reconciled(h: &Harness) {
    for id in [
        "cancel",
        "archive",
        "deleted",
        "expired",
        "task-deadline",
        "task-stop",
    ] {
        let mode = if id.starts_with("task") {
            Mode::Private
        } else {
            Mode::Direct
        };
        let target = waiting(h, id, mode, false).await;
        let scope = &target.run.scope;
        let asking = RunRef::new(scope, &target.retry.run_id);
        match id {
            "archive" => {
                h.store.archive_thread(scope, &quiet).await.unwrap();
            }
            "deleted" => {
                h.store.delete_thread(scope, &quiet).await.unwrap();
            }
            "cancel" => {
                h.store
                    .cancel(
                        CancelTarget::Run(asking.clone()),
                        CLIENT_TOOL_TIMEOUT,
                        &quiet,
                    )
                    .await
                    .unwrap();
            }
            "task-stop" => {
                let teams = h.store.team_store().unwrap();
                let mut row = teams.team(id).await.unwrap().unwrap();
                row.state["jobs"][id]["view"]["status"] = json!("cancelled");
                assert!(teams.save_team(row, vec![], &quiet).await.unwrap());
            }
            "task-deadline" => h.advance(Duration::from_secs(61)),
            "expired" => h.advance(Duration::from_mins(4)),
            _ => unreachable!(),
        }
        assert_eq!(
            h.second
                .reconcile_retry(&target, &observation(), CLIENT_TOOL_TIMEOUT, &quiet)
                .await
                .unwrap(),
            (false, None),
            "{id}"
        );
        assert!(
            h.store
                .first_continuation(scope, &AGENT.into(), &asking.run_id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            h.store
                .tool_calls(&ToolCallQuery::new(scope))
                .await
                .unwrap()
                .iter()
                .all(|c| c.result_seq.is_none())
        );
    }
}

pub async fn a_real_answer_and_an_observation_cannot_both_win(h: &Harness) {
    let proof = observation();
    for id in ["approve", "decline"] {
        let target = waiting(h, id, Mode::Direct, false).await;
        let decision = if id == "approve" {
            Answer::approve(RETRY)
        } else {
            Answer::reject(RETRY)
        };
        let input = answering(id, KIM, vec![decision]);
        let (observed, answered) = if id == "approve" {
            let (answered, observed) = tokio::join!(
                biased;
                h.store.record_input(input,&quiet),
                h.second.reconcile_retry(&target,&proof,CLIENT_TOOL_TIMEOUT,&quiet),
            );
            (observed, answered)
        } else {
            tokio::join!(
                biased;
                h.second.reconcile_retry(&target,&proof,CLIENT_TOOL_TIMEOUT,&quiet),
                h.store.record_input(input,&quiet),
            )
        };
        let ((won, next), answer) = (observed.unwrap(), answered.unwrap());
        assert_eq!(answer.answered.is_empty(), won);
        assert_eq!(usize::from(next.is_some()) + answer.continued.len(), 1);
        let closed = question_of(h, id, RETRY).await;
        let call = call_of(h, id, CALL).await;
        assert_eq!(call.result_seq.is_some(), won);
        assert_eq!(
            closed.status,
            if won {
                QuestionStatus::Cancelled
            } else {
                QuestionStatus::Answered
            }
        );
        assert_eq!(closed.answered_by.is_none(), won);
        assert_eq!(call.retries, 0);
        assert_eq!(
            h.second
                .reconcile_retry(&target, &proof, CLIENT_TOOL_TIMEOUT, &quiet)
                .await
                .unwrap(),
            (won, None)
        );
    }
}
