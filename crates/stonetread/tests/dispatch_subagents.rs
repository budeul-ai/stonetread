//! A dispatch step whose agent hands work to a sub-agent (docs/design/subagents.md "실행 계획
//! 안의 `delegate_task`"), over both Store implementations: the plan keeps working while the
//! sub-agent does, goes on to its next step only after the step's agent has read the result,
//! and a stop of the plan stops the sub-agent.
//!
//! Lint allowances for the tests: `clippy::unwrap_used`.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use stonetread::prelude::*;
use stonetread::store::{QuestionQuery, RunQuery, ToolCallQuery};
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use stonetread::{
    ExecutionScope, MessageId, Outcome, RunStatus,
    dispatch::{DispatchPlan, DispatchStatus, StepStatus},
};
use stonetread::{QuestionStatus, Store, ToolCallStatus};
use stonetread_store::testing::TestDatabase;

fn input(id: &str) -> Message {
    Message::user("Write the brief.")
        .id(id)
        .author(Author::user("sam"))
}

fn plan() -> DispatchPlan {
    DispatchPlan::start("lead").then_on_success("summary")
}

fn agent(key: &str) -> stonetread::AgentBuilder {
    Agent::builder(key).model(format!("scripted:{key}"))
}

async fn host(store: Arc<dyn Store>, model: &ScriptedProvider) -> Runtime {
    Runtime::builder()
        .store(store)
        .model_provider(model.clone())
        .worker(crate::support::test_worker())
        .agent(
            agent("lead")
                .tool(support::approval_tool("publish"))
                .subagent(Subagent::new("researcher").description("Finds sources."))
                .build()
                .unwrap(),
        )
        .agent(agent("researcher").build().unwrap())
        .agent(agent("summary").build().unwrap())
        .build()
        .await
        .unwrap()
}

fn delegate() -> Reply {
    Reply::call(
        "delegate_task",
        json!({ "agent": "researcher", "task": "Find the sources." }),
    )
}

/// The step's agent delegates; the plan is `running` while the sub-agent works, its handle
/// keeps waiting, and the next step starts after the run that read the result.
async fn the_plan_goes_on_after_the_sub_agent(store: Arc<dyn Store>) {
    let thread = ThreadId::generate();
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [delegate(), Reply::text("The brief, with sources.")],
        )
        .script(
            "researcher",
            [Reply::text("Two sources.").pause_after(0, pause.clone())],
        )
        .script("summary", [Reply::text("Summed up.")]);
    let rt = host(store.clone(), &model).await;
    let job = rt.dispatch(&thread, input("m1"), plan()).await.unwrap();

    // While the sub-agent works: nobody is asked anything, so the plan is not waiting for
    // input, and its second step has not started.
    pause.entered().await;
    support::wait_until("the lead's run has parked its call", || async {
        rt.thread_activity(&thread).await.unwrap().subagents_pending
            && store
                .runs(&RunQuery::new(&thread))
                .await
                .unwrap()
                .iter()
                .any(|run| run.status == RunStatus::Succeeded)
    })
    .await;
    let working = job.snapshot().await.unwrap();
    assert_eq!(working.status, DispatchStatus::Running);
    assert_eq!(working.steps[0].status, StepStatus::Running);
    assert_eq!(working.steps[1].status, StepStatus::Pending);
    let parked = working.steps[0].run_id.clone().unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(150), job.wait())
            .await
            .is_err(),
        "the plan's wait must not return while only a sub-agent is waited for"
    );
    pause.release();

    let done = job.wait().await.unwrap();
    assert_eq!(done.status, DispatchStatus::Succeeded);
    assert_eq!(done.final_message.as_ref().unwrap().content, "Summed up.");
    assert_eq!(done.steps[0].status, StepStatus::Succeeded);
    assert_eq!(done.steps[1].status, StepStatus::Succeeded);
    // The step ended with the run that carried the parked run on, and that run is the plan's.
    let carrier = done.steps[0].run_id.clone().unwrap();
    assert_ne!(carrier, parked);
    let runs = store.runs(&RunQuery::new(&thread)).await.unwrap();
    let carrier = runs.iter().find(|run| run.run_id == carrier).unwrap();
    assert_eq!(carrier.continues.as_ref(), Some(&parked));
    assert_eq!(
        carrier.request.dispatch_id.as_ref().map(MessageId::as_str),
        Some("m1")
    );
    assert_eq!(runs.len(), 3, "the parked run, its carrier, the summary");
    // The lead read the sub-agent's answer before the summary started.
    let lead_requests = model.requests_for("lead");
    assert_eq!(lead_requests.len(), 2);
    assert!(
        lead_requests[1]
            .messages()
            .iter()
            .any(|message| message.text().contains("Two sources.")),
        "the lead reads the sub-agent's answer"
    );
    assert!(rt.thread_activity(&thread).await.unwrap().is_idle());
    model.assert_done();
    rt.shutdown().await;
}

/// A stop of the plan while the sub-agent works closes the parked call, stops the sub-agent
/// and skips the rest of the plan.
async fn a_stop_of_the_plan_stops_the_sub_agent(store: Arc<dyn Store>) {
    let thread = ThreadId::generate();
    let pause = Pause::new();
    let model = ScriptedProvider::new().script("lead", [delegate()]).script(
        "researcher",
        [Reply::text("Two sources.").pause_after(0, pause.clone())],
    );
    let rt = host(store.clone(), &model).await;
    let job = rt.dispatch(&thread, input("m1"), plan()).await.unwrap();
    pause.entered().await;
    support::wait_until("the lead's run has parked its call", || async {
        rt.thread_activity(&thread).await.unwrap().subagents_pending
            && job.snapshot().await.unwrap().steps[0].status == StepStatus::Running
            && store
                .runs(&RunQuery::new(&thread))
                .await
                .unwrap()
                .iter()
                .any(|run| run.status == RunStatus::Succeeded)
    })
    .await;
    let children = rt.subagent_runs(&thread).await.unwrap();
    assert_eq!(children.len(), 1);

    job.cancel().await.unwrap();
    let stopped = job.wait().await.unwrap();
    assert_eq!(stopped.status, DispatchStatus::Cancelled);
    assert_eq!(stopped.steps[0].status, StepStatus::Cancelled);
    assert_eq!(stopped.steps[1].status, StepStatus::Skipped);
    let scope = ExecutionScope::from(&thread);
    let calls = store
        .tool_calls(&ToolCallQuery::new(scope.clone()))
        .await
        .unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].status, ToolCallStatus::Cancelled);
    let questions = store.questions(&QuestionQuery::new(scope)).await.unwrap();
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].status, QuestionStatus::Cancelled);
    pause.release();
    let child = rt.run_handle(&children[0].run).await.unwrap();
    let ended = child.wait().await.unwrap();
    assert!(
        matches!(ended.outcome, Outcome::Cancelled),
        "{:?}",
        ended.outcome
    );
    support::wait_until("the conversation is idle", || async {
        rt.thread_activity(&thread).await.unwrap().is_idle()
    })
    .await;
    // The summary never ran, and the lead was not asked again.
    assert_eq!(model.requests_for("summary").len(), 0);
    assert_eq!(model.requests_for("lead").len(), 1);
    assert_eq!(store.runs(&RunQuery::new(&thread)).await.unwrap().len(), 1);
    rt.shutdown().await;
}

/// A step that asks for an approval and delegates: the plan waits for input only while the
/// approval is open, works on while the sub-agent does, and its step goes on once both are
/// closed, in either order.
async fn an_approval_beside_a_delegate(store: Arc<dyn Store>, approve_first: bool) {
    let thread = ThreadId::generate();
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                delegate().and_call("publish", json!({})),
                Reply::text("Published, with sources."),
            ],
        )
        .script(
            "researcher",
            [Reply::text("Two sources.").pause_after(0, pause.clone())],
        )
        .script("summary", [Reply::text("Summed up.")]);
    let rt = host(store.clone(), &model).await;
    let job = rt.dispatch(&thread, input("m1"), plan()).await.unwrap();
    pause.entered().await;
    let waiting = job.wait().await.unwrap();
    assert_eq!(waiting.status, DispatchStatus::WaitingInput);
    let asking = waiting.steps[0].run_id.clone().unwrap();
    let handle = rt
        .run_handle(&RunRef::new(&thread, asking.clone()))
        .await
        .unwrap();
    let Outcome::Interrupted(asks) = handle.wait().await.unwrap().outcome else {
        panic!("the approval is asked")
    };
    assert_eq!(asks.len(), 1, "the sub-agent's wait asks nobody: {asks:?}");
    let sam = Author::user("sam");
    if approve_first {
        rt.answer(&thread, [Answer::approve(&asks[0].id)], &sam)
            .await
            .unwrap();
        // Only the sub-agent is waited for now: the plan works, and its step still belongs to
        // the run that asked.
        let working = job.snapshot().await.unwrap();
        assert_eq!(working.status, DispatchStatus::Running);
        assert_eq!(working.steps[0].status, StepStatus::Running);
        assert_eq!(working.steps[0].run_id.as_ref(), Some(&asking));
        assert_eq!(model.requests_for("lead").len(), 1);
        pause.release();
    } else {
        pause.release();
        support::wait_until("the sub-agent's result is in", || async {
            !rt.thread_activity(&thread).await.unwrap().subagents_pending
        })
        .await;
        // The approval is still open: the plan waits for it, and the lead has not gone on.
        let paused = job.snapshot().await.unwrap();
        assert_eq!(paused.status, DispatchStatus::WaitingInput);
        assert_eq!(model.requests_for("lead").len(), 1);
        rt.answer(&thread, [Answer::approve(&asks[0].id)], &sam)
            .await
            .unwrap();
    }
    let done = job.wait().await.unwrap();
    assert_eq!(done.status, DispatchStatus::Succeeded);
    assert_eq!(done.final_message.as_ref().unwrap().content, "Summed up.");
    let carrier = done.steps[0].run_id.clone().unwrap();
    assert_ne!(carrier, asking);
    let runs = store.runs(&RunQuery::new(&thread)).await.unwrap();
    assert_eq!(runs.len(), 3, "the asking run, one carrier, the summary");
    let lead_requests = model.requests_for("lead");
    assert_eq!(lead_requests.len(), 2);
    let read = lead_requests[1]
        .messages()
        .iter()
        .map(|message| message.text().to_owned())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(read.contains("Two sources."), "{read}");
    assert!(read.contains("done"), "the approved call ran: {read}");
    model.assert_done();
    rt.shutdown().await;
}

async fn both(store: Arc<dyn Store>) {
    the_plan_goes_on_after_the_sub_agent(store.clone()).await;
    a_stop_of_the_plan_stops_the_sub_agent(store.clone()).await;
    an_approval_beside_a_delegate(store.clone(), true).await;
    an_approval_beside_a_delegate(store, false).await;
}

#[tokio::test]
async fn memory() {
    tokio::time::timeout(
        Duration::from_secs(30),
        Box::pin(both(Arc::new(MemoryStore::new()))),
    )
    .await
    .unwrap();
}

#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
#[tokio::test]
async fn mysql() {
    let db = TestDatabase::create("st_dispatch_subagents").await.unwrap();
    tokio::time::timeout(
        Duration::from_secs(60),
        Box::pin(both(Arc::new(db.store()))),
    )
    .await
    .unwrap();
}
