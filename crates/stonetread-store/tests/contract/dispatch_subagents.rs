//! A dispatch step whose run parks `delegate_task` calls (subagents.md "실행 계획 안의 delegate"):
//! which run the plan follows, what it reports while it waits, and how every close of a parked
//! call (a stop, an archive, a failed run, a park that lands after a stop) ends the plan.
//! Each ordering is fixed by the transaction boundary, without sleeping.

use std::time::Duration;

use stonetread_core::{
    Answer, Author, CancelTarget, DispatchPlan, DispatchSnapshot, DispatchStatus, QuestionStatus,
    RunStatus, StepStatus, ToolCallStatus,
};

use super::Harness;
use super::build::{
    AGENT, CLIENT_TOOL_TIMEOUT, KIM, OTHER_AGENT, Writer, answer_message, answering, approval,
    call_of, client_tool, delegated, delivering, ending_on, finish, input, none, posted,
    question_of, queued_runs, quiet, run, running, said, start, subagent, thread,
};

/// A two-step plan in thread `t`, its first step's run started.
async fn launch(h: &Harness) -> Writer {
    let first = h
        .store
        .record_dispatch(
            &"t".into(),
            said("plan", "start").author(Author::new(KIM)),
            DispatchPlan::start(AGENT).then_on_success(OTHER_AGENT),
            &quiet,
        )
        .await
        .unwrap()
        .queued
        .unwrap();
    start(h, "t", first.run_id.as_str()).await
}

async fn plan(h: &Harness) -> DispatchSnapshot {
    h.store
        .dispatch_snapshot(&"t".into(), &"plan".into())
        .await
        .unwrap()
}

/// The plan's first step, as (plan status, step status, the step's run).
async fn step(h: &Harness) -> (DispatchStatus, StepStatus, String) {
    let plan = plan(h).await;
    let step = &plan.steps[0];
    (
        plan.status,
        step.status,
        step.run_id.as_ref().unwrap().to_string(),
    )
}

async fn deliver(h: &Harness, call: &str) -> Vec<stonetread_core::RunRecord> {
    h.store
        .record_input(
            delivering(
                "t",
                vec![delegated(call, ToolCallStatus::Succeeded, "found")],
            ),
            &quiet,
        )
        .await
        .unwrap()
        .continued
}

async fn subagents_pending(h: &Harness) -> bool {
    h.store
        .thread_activity(&thread("t"))
        .await
        .unwrap()
        .subagents_pending
}

/// C1, C4: a result that comes in while the asking run still runs reserves the carrier, but
/// the step stays with the asking run until its finish. An approval of the same step is then
/// asked, answered, and the one carrier goes on.
pub async fn a_result_before_the_asking_runs_finish_leaves_the_step_with_that_run(h: &Harness) {
    let mut writer = launch(h).await;
    let asking = writer.run.run_id.to_string();
    writer.call(&*h.store, "m-1", &["sub", "pay"]).await;
    writer.park(&*h.store, vec![subagent("sub")]).await;
    let reserved = deliver(h, "sub").await;
    assert_eq!(reserved.len(), 1, "the last result reserves the carrier");
    assert_eq!(reserved[0].request.dispatch_id, Some("plan".into()));
    assert_eq!(
        step(h).await,
        (DispatchStatus::Running, StepStatus::Running, asking.clone())
    );
    none(&h.store.startable_runs(4).await.unwrap());

    writer
        .finish(&*h.store, ending_on(vec![approval("pay")]))
        .await;
    assert_eq!(
        step(h).await,
        (
            DispatchStatus::WaitingInput,
            StepStatus::WaitingInput,
            asking
        )
    );
    let mut continued = h
        .store
        .record_input(answering("t", KIM, vec![Answer::approve("pay")]), &quiet)
        .await
        .unwrap()
        .continued;
    assert_eq!(continued.len(), 1);
    let carrier = continued.remove(0);
    assert_eq!(carrier.run_id, reserved[0].run_id);
    assert_eq!(
        step(h).await,
        (
            DispatchStatus::Running,
            StepStatus::Ready,
            carrier.run_id.to_string()
        )
    );
    assert_eq!(
        h.store.startable_runs(4).await.unwrap(),
        [carrier.run_ref()]
    );
    assert_eq!(queued_runs(h, "t").await.len(), 1);
}

/// C4: when the asking run then just succeeds, the step is not done: it goes on with the
/// reserved carrier, which the finish reports as queued, and the next step has no run.
pub async fn a_finish_after_the_last_result_goes_on_with_the_reserved_carrier(h: &Harness) {
    let mut writer = launch(h).await;
    writer.call(&*h.store, "m-1", &["sub"]).await;
    writer.park(&*h.store, vec![subagent("sub")]).await;
    let reserved = deliver(h, "sub").await;
    let finished = writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    assert_eq!(
        step(h).await,
        (
            DispatchStatus::Running,
            StepStatus::Ready,
            reserved[0].run_id.to_string()
        )
    );
    let queued: Vec<_> = finished.queued.iter().map(|run| &run.run_id).collect();
    assert_eq!(queued, [&reserved[0].run_id]);
    assert_eq!(plan(h).await.steps[1].status, StepStatus::Pending);
    assert_eq!(
        h.store.startable_runs(4).await.unwrap(),
        [reserved[0].run_ref()]
    );
}

/// F6, C4: a failing run whose sub-agent's result had already reserved the carrier ends the
/// plan, and that carrier with it: nothing would start it.
pub async fn a_failed_asking_run_cancels_the_carrier_its_result_reserved(h: &Harness) {
    let mut writer = launch(h).await;
    writer.call(&*h.store, "m-1", &["sub"]).await;
    writer.park(&*h.store, vec![subagent("sub")]).await;
    let reserved = deliver(h, "sub").await;
    assert_eq!(reserved.len(), 1, "the last result reserves the carrier");
    let finished = writer.finish(&*h.store, finish(RunStatus::Failed)).await;
    none(&finished.queued);
    assert_eq!(plan(h).await.status, DispatchStatus::Failed);
    assert_eq!(
        run(h, "t", reserved[0].run_id.as_str()).await.status,
        RunStatus::Cancelled
    );
    none(&queued_runs(h, "t").await);
}

/// C3, C4: an answer the finishing run did not read goes to the carrier its sub-agent's result
/// reserved, not to a second run beside the plan.
pub async fn an_unread_answer_at_the_finish_is_read_by_the_reserved_carrier(h: &Harness) {
    let mut writer = launch(h).await;
    writer.call(&*h.store, "m-1", &["ask", "sub"]).await;
    writer.post(&*h.store, posted("ask", 1)).await;
    writer.park(&*h.store, vec![subagent("sub")]).await;
    let reserved = deliver(h, "sub").await;
    assert_eq!(reserved.len(), 1, "the last result reserves the carrier");
    // The person answers while the run works on its last step, which never reads it.
    let mut reply = input("t", KIM);
    reply
        .messages
        .push(answer_message("reply", "ask:q1", "yes"));
    h.store.record_input(reply, &quiet).await.unwrap();
    let finished = writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    let carrier = run(h, "t", reserved[0].run_id.as_str()).await;
    assert_eq!(
        finished.queued,
        std::slice::from_ref(&carrier),
        "one run, once"
    );
    assert_eq!(queued_runs(h, "t").await, std::slice::from_ref(&carrier));
    assert_eq!(carrier.request.dispatch_id, Some("plan".into()));
    assert_eq!(
        step(h).await,
        (
            DispatchStatus::Running,
            StepStatus::Ready,
            carrier.run_id.to_string()
        )
    );
}

/// F6: a run that fails closes its parked calls, and its plan fails.
pub async fn a_failed_asking_run_closes_its_parked_calls(h: &Harness) {
    let mut writer = launch(h).await;
    writer.call(&*h.store, "m-1", &["sub", "late"]).await;
    writer
        .park(&*h.store, vec![subagent("sub"), subagent("late")])
        .await;
    writer.finish(&*h.store, finish(RunStatus::Failed)).await;
    assert_eq!(plan(h).await.status, DispatchStatus::Failed);
    for call in ["sub", "late"] {
        assert_eq!(
            question_of(h, "t", call).await.status,
            QuestionStatus::Cancelled
        );
        assert_eq!(
            call_of(h, "t", call).await.status,
            ToolCallStatus::Cancelled
        );
    }
    assert!(!subagents_pending(h).await);
    none(&deliver(h, "sub").await);
    none(&queued_runs(h, "t").await);

    // An ordinary run: the same close, and a late result changes nothing.
    let mut writer = running(h, "t", "plain", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "m-2", &["plain-sub"]).await;
    writer.park(&*h.store, vec![subagent("plain-sub")]).await;
    writer.finish(&*h.store, finish(RunStatus::Failed)).await;
    assert_eq!(
        question_of(h, "t", "plain-sub").await.status,
        QuestionStatus::Cancelled
    );
    assert_eq!(
        call_of(h, "t", "plain-sub").await.status,
        ToolCallStatus::Cancelled
    );
    none(&deliver(h, "plain-sub").await);
}

/// SP3: a park that lands after a stop of its run stores the calls closed, so nothing waits
/// for a sub-agent that the stop will never let anyone read.
pub async fn a_park_after_a_stop_is_stored_closed(h: &Harness) {
    let mut writer = launch(h).await;
    writer.call(&*h.store, "m-1", &["sub"]).await;
    h.store
        .cancel(
            CancelTarget::Dispatch(thread("t"), "plan".into()),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();
    writer.park(&*h.store, vec![subagent("sub")]).await;
    assert_eq!(
        question_of(h, "t", "sub").await.status,
        QuestionStatus::Cancelled
    );
    assert_eq!(
        call_of(h, "t", "sub").await.status,
        ToolCallStatus::Cancelled
    );
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    assert_eq!(plan(h).await.status, DispatchStatus::Cancelled);
    assert!(!subagents_pending(h).await);
    none(&deliver(h, "sub").await);
    none(&queued_runs(h, "t").await);

    // An ordinary run asked to stop: the same.
    let mut writer = running(h, "t", "plain", AGENT, Some(KIM)).await;
    writer.call(&*h.store, "m-2", &["plain-sub"]).await;
    h.store
        .cancel(
            CancelTarget::Run(writer.run.clone()),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();
    writer.park(&*h.store, vec![subagent("plain-sub")]).await;
    assert_eq!(
        question_of(h, "t", "plain-sub").await.status,
        QuestionStatus::Cancelled
    );
    assert!(!subagents_pending(h).await);
}

/// K6: archiving closes a parked step's calls, and with them the plan: nothing will carry
/// the step on. Both stores then agree that nothing is left to stop.
pub async fn archiving_a_parked_step_cancels_the_plan(h: &Harness) {
    let mut writer = launch(h).await;
    writer.call(&*h.store, "m-1", &["sub"]).await;
    writer.park(&*h.store, vec![subagent("sub")]).await;
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    assert_eq!(plan(h).await.status, DispatchStatus::Running);
    h.store.archive_thread(&thread("t"), &quiet).await.unwrap();
    let archived = plan(h).await;
    assert_eq!(archived.status, DispatchStatus::Cancelled);
    assert_eq!(archived.steps[0].status, StepStatus::Cancelled);
    assert_eq!(archived.steps[1].status, StepStatus::Skipped);
    let again = h
        .store
        .cancel(
            CancelTarget::Thread(thread("t")),
            CLIENT_TOOL_TIMEOUT,
            &quiet,
        )
        .await
        .unwrap();
    none(&again.closed_questions);
    assert_eq!(plan(h).await.status, DispatchStatus::Cancelled);
}

/// K6, X2: archiving ends the plan together with the carrier an answer had reserved for the
/// parked step, and a wait of that step that expires afterwards just expires.
pub async fn archiving_a_parked_step_cancels_its_reserved_carrier(h: &Harness) {
    let mut writer = launch(h).await;
    writer
        .call(&*h.store, "m-1", &["sub", "pay", "screen"])
        .await;
    writer.park(&*h.store, vec![subagent("sub")]).await;
    writer
        .finish(
            &*h.store,
            ending_on(vec![approval("pay"), client_tool("screen")]),
        )
        .await;
    h.store
        .record_input(answering("t", KIM, vec![Answer::approve("pay")]), &quiet)
        .await
        .unwrap();
    let reserved = queued_runs(h, "t").await;
    assert_eq!(reserved.len(), 1, "the answer reserves the carrier");

    h.store.archive_thread(&thread("t"), &quiet).await.unwrap();
    assert_eq!(plan(h).await.status, DispatchStatus::Cancelled);
    assert_eq!(
        run(h, "t", reserved[0].run_id.as_str()).await.status,
        RunStatus::Cancelled
    );
    none(&queued_runs(h, "t").await);

    h.advance(CLIENT_TOOL_TIMEOUT + Duration::from_secs(1));
    h.store
        .expire_question(&thread("t"), &"screen".into(), CLIENT_TOOL_TIMEOUT, &quiet)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        question_of(h, "t", "screen").await.status,
        QuestionStatus::Expired
    );
    assert_eq!(plan(h).await.status, DispatchStatus::Cancelled);
    none(&queued_runs(h, "t").await);
}

/// SP3, K6: a step that parks in a thread archived meanwhile has its calls closed, so its
/// run's success is not the step's: the plan is cancelled, not succeeded.
pub async fn a_park_in_an_archived_thread_does_not_let_the_step_succeed(h: &Harness) {
    let mut writer = launch(h).await;
    writer.call(&*h.store, "m-1", &["sub"]).await;
    h.store.archive_thread(&thread("t"), &quiet).await.unwrap();
    writer.park(&*h.store, vec![subagent("sub")]).await;
    writer.finish(&*h.store, finish(RunStatus::Succeeded)).await;
    let ended = plan(h).await;
    assert_eq!(ended.status, DispatchStatus::Cancelled);
    assert_eq!(ended.steps[0].status, StepStatus::Cancelled);
    assert!(ended.final_message.is_none());
}

/// X2: when the client tool of a step expires and only its sub-agent is still waited for,
/// the plan is working again, not waiting for input; the last result then readies the carrier.
pub async fn an_expired_client_wait_leaves_the_plan_working_on_its_sub_agent(h: &Harness) {
    let mut writer = launch(h).await;
    let asking = writer.run.run_id.to_string();
    writer.call(&*h.store, "m-1", &["sub", "screen"]).await;
    writer.park(&*h.store, vec![subagent("sub")]).await;
    writer
        .finish(&*h.store, ending_on(vec![client_tool("screen")]))
        .await;
    assert_eq!(
        step(h).await,
        (
            DispatchStatus::WaitingInput,
            StepStatus::WaitingInput,
            asking.clone()
        )
    );
    h.advance(CLIENT_TOOL_TIMEOUT + Duration::from_secs(1));
    h.store
        .expire_question(&thread("t"), &"screen".into(), CLIENT_TOOL_TIMEOUT, &quiet)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        step(h).await,
        (DispatchStatus::Running, StepStatus::Running, asking)
    );
    let carrier = deliver(h, "sub").await;
    assert_eq!(carrier.len(), 1);
    assert_eq!(
        step(h).await,
        (
            DispatchStatus::Running,
            StepStatus::Ready,
            carrier[0].run_id.to_string()
        )
    );
    assert_eq!(run(h, "t", carrier[0].run_id.as_str()).await, carrier[0]);
}
