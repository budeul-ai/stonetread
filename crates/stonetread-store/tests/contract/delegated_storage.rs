//! Private journals accept answers only while the owner still waits.

use std::time::Duration;

use serde_json::json;
use stonetread_core::{
    Answer, CancelTarget, ErrorCode, ExecutionScope, GrantQuery, QuestionQuery, QuestionStatus,
    Remember, RunRef, RunStatus, StartOutcome, SubagentContext, SubagentParent, TeamLink,
    TeamRecord, ThreadInput, ToolCallQuery, ToolCallStatus, store::SUBAGENT_OBSERVER,
};

use super::Harness;
use super::build::{
    AGENT, CLIENT_TOOL_TIMEOUT, KIM, OBSERVER_HOLD, OTHER_AGENT, POD_1, Writer,
    approval_remembering, ending_on, new_run, none, parked, quiet, said, start_by, thread,
};

async fn waiting(h: &Harness, child: &RunRef, task: bool, calls: &[&str]) {
    let StartOutcome::Started(started) = h.store.start_run(child, start_by(POD_1)).await.unwrap()
    else {
        panic!("private run did not start")
    };
    let mut writer = Writer::of(&started);
    writer.call(&*h.store, "decision", calls).await;
    let mut finish = ending_on(
        calls
            .iter()
            .map(|id| {
                let mut q = approval_remembering(id, "send", false);
                q.body.origin.thread = Some("original".into());
                if task {
                    q.body.origin.task = Some("task".to_owned());
                } else {
                    q.body.origin.subagent = Some(child.run_id.clone());
                }
                q.expires_in = Some(Duration::from_mins(5));
                q
            })
            .collect(),
    );
    if !task {
        finish.observers = vec![SUBAGENT_OBSERVER.into(), "app".into()];
    }
    writer.finish(&*h.store, finish).await;
}

async fn delegate(h: &Harness, calls: &[&str]) -> RunRef {
    let parent = parked(h, "original", "parent", Some(KIM), &["delegate"]).await;
    let mut new = new_run("child", "child", OTHER_AGENT, Some(KIM));
    new.scope = ExecutionScope::standalone(&new.run_id);
    new.messages.push(said("task", "Deliver mail"));
    new.request.subagent_parent = Some(SubagentParent::new(
        parent.scope,
        parent.run_id,
        "delegate".into(),
        SubagentContext::Task,
    ));
    let child = h
        .store
        .request_run(new, &quiet)
        .await
        .unwrap()
        .run
        .run_ref();
    waiting(h, &child, false, calls).await;
    child
}

fn approve(run: &RunRef, question: &str) -> ThreadInput {
    let mut input = ThreadInput::new(&run.scope)
        .by(KIM)
        .answers([Answer::approve(question).remember(Remember::Thread)]);
    input.delegated = Some(run.clone());
    input
}

async fn one_cancellation(h: &Harness, child: &RunRef, expected: &RunRef) {
    for _ in 0..2 {
        h.store
            .cancel(
                CancelTarget::Run(child.clone()),
                CLIENT_TOOL_TIMEOUT,
                &quiet,
            )
            .await
            .unwrap();
    }
    let due = h
        .second
        .due_observers_for(&[SUBAGENT_OBSERVER.into()], 10)
        .await
        .unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(&due[0].run, expected);
    assert_eq!(
        h.store.run(expected).await.unwrap().unwrap().status,
        RunStatus::Cancelled
    );
    let calls = h
        .store
        .tool_calls(&ToolCallQuery::new(&child.scope))
        .await
        .unwrap();
    assert!(calls.iter().all(|c| c.status == ToolCallStatus::Cancelled));
}

pub async fn child_interrupt_waits_for_final_delivery(h: &Harness) {
    let child = delegate(h, &["q"]).await;
    h.advance(OBSERVER_HOLD);
    let due = h.second.due_observers(10).await.unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].observer, "app");
    one_cancellation(h, &child, &child).await;
    assert_eq!(
        h.second
            .record_input(approve(&child, "q"), &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::QuestionNotPending
    );
}

pub async fn partial_answer_remembers_in_parent_and_cancels_only_the_carrier(h: &Harness) {
    let child = delegate(h, &["q1", "q2"]).await;
    let mut wrong = approve(&child, "q1");
    wrong.delegated = Some(RunRef::standalone_child("other", child.run_id.clone()));
    assert_eq!(
        h.second
            .record_input(wrong, &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::InvalidArgument
    );
    let answered = h
        .second
        .record_input(approve(&child, "q1"), &quiet)
        .await
        .unwrap();
    assert_eq!(answered.continued.len(), 1);
    let carrier = &answered.continued[0];
    assert_eq!(carrier.continues.as_ref(), Some(&child.run_id));
    assert_eq!(carrier.scope, child.scope);
    assert!(carrier.request.subagent_parent.is_some());
    none(&h.store.startable_runs(10).await.unwrap());
    let grants = h
        .store
        .grants(&GrantQuery::new().thread(&"original".into()))
        .await
        .unwrap();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].agent, OTHER_AGENT);
    one_cancellation(h, &child, &carrier.run_ref()).await;
}

pub async fn archived_owner_never_resumes_a_child(h: &Harness) {
    let child = delegate(h, &["q"]).await;
    h.second
        .archive_thread(&thread("original"), &quiet)
        .await
        .unwrap();
    assert_eq!(
        h.store
            .record_input(approve(&child, "q"), &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::ThreadArchived
    );
    h.advance(Duration::from_mins(6));
    assert!(
        h.store
            .expire_question(&child.scope, &"q".into(), CLIENT_TOOL_TIMEOUT, &quiet)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        h.second
            .questions(&QuestionQuery::new(&child.scope))
            .await
            .unwrap()[0]
            .status,
        QuestionStatus::Cancelled
    );
    none(&h.store.startable_runs(10).await.unwrap());
    none(&h.store.grants(&GrantQuery::new()).await.unwrap());
}

async fn task(h: &Harness) -> RunRef {
    task_with_parent(h, None).await
}

async fn task_with_parent(h: &Harness, parent_paused: Option<bool>) -> RunRef {
    let root = if parent_paused.is_some() {
        "root"
    } else {
        "task"
    };
    let now =
        i64::try_from(h.store.now().await.unwrap().unix_timestamp_nanos() / 1_000_000).unwrap();
    let mut team = TeamRecord {
        thread: "original".into(),
        root: root.into(),
        version: 0,
        active: true,
        state: json!({"jobs":{"task":{
            "run":"task","deadline":now + 60_000, "pauses":{"since":now,"total":0},
            "view":{"id":"task","root_id":root,"instance_id":"task",
                    "status":"waiting_input","agent":AGENT,"requested_by":KIM}
        }}}),
    };
    if let Some(paused) = parent_paused {
        team.state["jobs"]["task"]["view"]["parent_id"] = json!(root);
        team.state["jobs"][root] = json!({
            "run":"root", "deadline":now + 60_000,
            "pauses":{"since":paused.then_some(now),"total":0},
            "view":{"id":root,"root_id":root,"status":"waiting","requested_by":KIM}
        });
    }
    let teams = h.store.team_store().unwrap();
    assert!(teams.save_team(team, vec![], &quiet).await.unwrap());
    let mut new = new_run("task", "task", AGENT, Some(KIM));
    new.scope = ExecutionScope::standalone(&new.run_id);
    new.messages.push(said("task", "Deliver mail"));
    new.request.team = Some(TeamLink {
        thread: "original".into(),
        root: root.into(),
        task: "task".into(),
        instance: "task".into(),
    });
    let task = teams
        .admit_team_run(new, 1, &quiet)
        .await
        .unwrap()
        .unwrap()
        .run
        .run_ref();
    waiting(h, &task, true, &["q"]).await;
    task
}

pub async fn stopping_a_task_prevents_a_late_grant(h: &Harness) {
    let task = task(h).await;
    let teams = h.store.team_store().unwrap();
    let mut row = teams.team("task").await.unwrap().unwrap();
    // Cancellation can leave a team active until its journal has drained.
    row.state["jobs"]["task"]["view"]["status"] = json!("cancelled");
    assert!(teams.save_team(row, vec![], &quiet).await.unwrap());
    assert_eq!(
        h.second
            .record_input(approve(&task, "q"), &quiet)
            .await
            .unwrap_err()
            .code(),
        ErrorCode::QuestionNotPending
    );
    none(&h.store.grants(&GrantQuery::new()).await.unwrap());
    h.advance(Duration::from_mins(6));
    assert!(
        h.second
            .expire_question(&task.scope, &"q".into(), CLIENT_TOOL_TIMEOUT, &quiet)
            .await
            .unwrap()
            .is_none()
    );
    none(&h.store.startable_runs(10).await.unwrap());
}

pub async fn cancelling_the_first_team_run_reaches_its_approval_carrier(h: &Harness) {
    let task = task(h).await;
    let result = h
        .second
        .record_input(approve(&task, "q"), &quiet)
        .await
        .unwrap();
    assert_eq!(result.continued.len(), 1);
    let carrier = &result.continued[0];
    assert_eq!(carrier.request.team.as_ref().unwrap().task, "task");
    assert_eq!(
        h.store
            .grants(&GrantQuery::new().thread(&"original".into()))
            .await
            .unwrap()
            .len(),
        1
    );
    let stopped = h
        .store
        .cancel(CancelTarget::Run(task), CLIENT_TOOL_TIMEOUT, &quiet)
        .await
        .unwrap();
    assert_eq!(stopped.cancelled, [carrier.run_ref()]);
    assert_eq!(stopped.cancelled_calls, ["q"]);
    none(&h.second.startable_runs(10).await.unwrap());
}

/// Even the child planner's failure must leave both journals intact.
pub async fn archival_rolls_back_private_and_public_questions_together(h: &Harness) {
    let child = delegate(h, &["q"]).await;
    let parent = thread("original");
    assert!(
        h.store
            .archive_thread(&parent, &|moment| {
                if moment.scope == child.scope {
                    vec![super::build::draft("")]
                } else {
                    quiet(moment)
                }
            })
            .await
            .is_err()
    );
    for scope in [&child.scope, &parent] {
        let questions = h
            .second
            .questions(&QuestionQuery::new(scope))
            .await
            .unwrap();
        assert_eq!(questions[0].status, QuestionStatus::Pending);
    }
    assert!(
        h.store
            .thread(&parent)
            .await
            .unwrap()
            .unwrap()
            .archived_at
            .is_none()
    );
    let answer = h
        .second
        .record_input(approve(&child, "q"), &quiet)
        .await
        .unwrap();
    let queued = answer.continued[0].run_ref();
    h.store.archive_thread(&parent, &quiet).await.unwrap();
    assert_eq!(
        h.second.run(&queued).await.unwrap().unwrap().status,
        RunStatus::Cancelled
    );
    assert_eq!(
        h.store
            .tool_calls(&ToolCallQuery::new(&child.scope))
            .await
            .unwrap()[0]
            .status,
        ToolCallStatus::Cancelled
    );
}

pub async fn archive_racing_an_answer_leaves_no_private_resume(h: &Harness) {
    let task = task(h).await;
    let parent = thread("original");
    let (answer, archived) = tokio::join!(
        h.store.record_input(approve(&task, "q"), &quiet),
        h.second.archive_thread(&parent, &quiet),
    );
    archived.unwrap();
    match answer {
        Ok(answer) => {
            let queued = answer.continued[0].run_ref();
            assert_eq!(
                h.second.run(&queued).await.unwrap().unwrap().status,
                RunStatus::Cancelled
            );
        }
        Err(e) => assert_eq!(e.code(), ErrorCode::ThreadArchived),
    }
    none(&h.store.startable_runs(10).await.unwrap());
    assert_eq!(
        h.store
            .tool_calls(&ToolCallQuery::new(&task.scope))
            .await
            .unwrap()[0]
            .status,
        ToolCallStatus::Cancelled
    );
}

pub async fn a_private_run_cannot_open_a_question_after_owner_deletion(h: &Harness) {
    let parent = parked(h, "original", "parent", Some(KIM), &["delegate"]).await;
    let mut new = new_run("child", "child", OTHER_AGENT, Some(KIM));
    new.scope = ExecutionScope::standalone(&new.run_id);
    new.messages.push(said("task", "Deliver mail"));
    new.request.subagent_parent = Some(SubagentParent::new(
        parent.scope.clone(),
        parent.run_id,
        "delegate".into(),
        SubagentContext::Task,
    ));
    let child = h
        .store
        .request_run(new, &quiet)
        .await
        .unwrap()
        .run
        .run_ref();
    let StartOutcome::Started(run) = h.store.start_run(&child, start_by(POD_1)).await.unwrap()
    else {
        panic!("child did not start");
    };
    let mut writer = Writer::of(&run);
    writer.call(&*h.store, "question", &["q"]).await;
    h.second.delete_thread(&parent.scope, &quiet).await.unwrap();
    let result = writer
        .finish(&*h.store, ending_on(vec![super::build::approval("q")]))
        .await;
    assert_eq!(result.run.status, RunStatus::Cancelled);
    none(
        &h.store
            .questions(&QuestionQuery::new(&child.scope))
            .await
            .unwrap(),
    );
    assert_eq!(
        h.store
            .tool_calls(&ToolCallQuery::new(&child.scope))
            .await
            .unwrap()[0]
            .status,
        ToolCallStatus::Cancelled
    );
}

/// Recheck after a delegated carrier is already running. No other member
/// of the batch may be left marked running if cancellation wins this race.
pub async fn cancelled_parent_stops_an_approved_batch_before_start(h: &Harness) {
    let child = delegate(h, &["q"]).await;
    let answered = h
        .store
        .record_input(approve(&child, "q"), &quiet)
        .await
        .unwrap();
    let carrier = answered.continued[0].run_ref();
    let StartOutcome::Started(run) = h.store.start_run(&carrier, start_by(POD_1)).await.unwrap()
    else {
        panic!("carrier did not start");
    };
    let mut writer = Writer::of(&run);
    writer.call(&*h.store, "other-call", &["open"]).await;
    h.second
        .cancel(
            CancelTarget::Run(RunRef::new("original", "parent")),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();
    let starts = writer
        .start_calls(
            &*h.store,
            vec![
                super::build::by_gate("open"),
                super::build::by_approval("q"),
            ],
        )
        .await;
    assert_eq!(
        starts,
        vec![stonetread_core::ToolCallStarted::WrongStatus(ToolCallStatus::Cancelled); 2]
    );
    let calls = h
        .store
        .tool_calls(&ToolCallQuery::new(&child.scope))
        .await
        .unwrap();
    assert!(
        calls
            .iter()
            .all(|call| call.status == ToolCallStatus::Cancelled && call.started_at.is_none())
    );
}

/// A normal carrier is allowed to start the stored call once.
pub async fn the_same_child_can_continue_and_start_an_approved_call(h: &Harness) {
    let child = delegate(h, &["q"]).await;
    let answered = h
        .store
        .record_input(approve(&child, "q"), &quiet)
        .await
        .unwrap();
    let carrier = answered.continued[0].run_ref();
    let StartOutcome::Started(run) = h.store.start_run(&carrier, start_by(POD_1)).await.unwrap()
    else {
        panic!("carrier did not start");
    };
    let mut writer = Writer::of(&run);
    let call = super::build::by_approval("q");
    assert_eq!(
        writer.start_calls(&*h.store, vec![call.clone()]).await,
        [stonetread_core::ToolCallStarted::Started]
    );
    assert_eq!(
        writer.start_calls(&*h.store, vec![call]).await,
        [stonetread_core::ToolCallStarted::WrongStatus(
            ToolCallStatus::Running
        )]
    );
}

/// A sibling can still finish a wait-any. The parent therefore earns no
/// extension even though this child has a full day to wait on a person.
pub async fn expired_parent_prevents_a_grant_before_the_sweep(h: &Harness) {
    let child = task_with_parent(h, Some(false)).await;
    h.advance(Duration::from_mins(2));
    let error = h
        .second
        .record_input(approve(&child, "q"), &quiet)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::QuestionNotPending);
    none(&h.store.grants(&GrantQuery::new()).await.unwrap());
    none(&h.store.startable_runs(10).await.unwrap());
    assert_eq!(
        h.store
            .questions(&QuestionQuery::new(&child.scope))
            .await
            .unwrap()[0]
            .status,
        QuestionStatus::Pending
    );
}

pub async fn an_open_pause_extends_both_deadlines_at_commit(h: &Harness) {
    let child = task_with_parent(h, Some(true)).await;
    h.advance(Duration::from_mins(2));
    let accepted = h
        .second
        .record_input(approve(&child, "q"), &quiet)
        .await
        .unwrap();
    assert_eq!(accepted.continued.len(), 1);
    assert_eq!(h.store.grants(&GrantQuery::new()).await.unwrap().len(), 1);
}

/// The question and the child's pause are still valid when the root's
/// explicit wall-clock limit runs out. The scheduler has not swept it yet.
pub async fn a_fixed_root_deadline_fences_an_answer_during_a_pause(h: &Harness) {
    let child = task_with_parent(h, Some(true)).await;
    let teams = h.store.team_store().unwrap();
    let mut row = teams.team("root").await.unwrap().unwrap();
    let parent = &mut row.state["jobs"]["root"];
    parent["deadline_cap"] = parent["deadline"].clone();
    assert!(teams.save_team(row, vec![], &quiet).await.unwrap());
    h.advance(Duration::from_mins(2));
    let error = h
        .second
        .record_input(approve(&child, "q"), &quiet)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::QuestionNotPending);
    none(&h.store.grants(&GrantQuery::new()).await.unwrap());
    none(&h.store.startable_runs(10).await.unwrap());
}
