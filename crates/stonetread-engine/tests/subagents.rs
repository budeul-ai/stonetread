//! Sub-agents (subagents.md): `delegate_task` parks its call, the child runs in a standalone scope of
//! its own, its result comes back through the engine's own observer, and the run that carries
//! the parent on reads it. The parent and the child talk to two scripted providers with names of
//! their own.

#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc,
    clippy::too_many_lines
)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::json;
use stonetread_core::{
    Agent, AgentKey, Answer, Author, ClientToolResult, ErrorCode, ExecutionScope, Message,
    MessageQuery, ModelError, ModelProvider, ModelRequest, ModelSpec, ModelStream, NewGrant,
    Outcome, QuestionKind, QuestionStatus, Role, RunId, RunRef, RunStatus, Subagent,
    SubagentContext, SubagentParent, Tool, ToolCallStatus, ToolError, tools::ask_user,
};
use stonetread_model_provider::scripted::{Pause, Reply, ScriptedProvider};
use support::*;

/// A scripted provider under a name of its own, so the child's model calls are told apart
/// from the parent's.
#[derive(Clone)]
struct Named {
    name: &'static str,
    inner: ScriptedProvider,
}

impl ModelProvider for Named {
    fn name(&self) -> &str {
        self.name
    }

    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        self.inner.stream(request)
    }

    fn model_spec(&self, model: &str) -> Option<ModelSpec> {
        self.inner.model_spec(model)
    }
}

const LEAD: &str = "lead";
const RESEARCHER: &str = "researcher";
const DESCRIPTION: &str = "Finds sources and sums them up.";

fn minsu() -> Author {
    person("minsu").name("Minsu")
}

fn delegate(agent: &str, task: &str) -> Reply {
    Reply::call("delegate_task", json!({ "agent": agent, "task": task }))
}

/// The lead, on the parent's provider, with the researcher as its sub-agent.
fn lead(subagent: Subagent) -> stonetread_core::AgentBuilder {
    Agent::builder(LEAD)
        .name("Lead")
        .model(format!("scripted:{LEAD}"))
        .subagent(subagent)
}

fn researcher_subagent() -> Subagent {
    Subagent::new(RESEARCHER).description(DESCRIPTION)
}

/// The researcher, on the child's provider.
fn researcher() -> stonetread_core::AgentBuilder {
    Agent::builder(RESEARCHER)
        .name("Researcher")
        .model(format!("worker:{RESEARCHER}"))
}

/// The two providers: the parent's (the harness's own) and the child's.
fn providers(parent: Vec<Reply>, child: Vec<Reply>) -> (ScriptedProvider, Named) {
    let parent = ScriptedProvider::new().script(LEAD, parent);
    let child = Named {
        name: "worker",
        inner: ScriptedProvider::new().script(RESEARCHER, child),
    };
    (parent, child)
}

fn parts(parent: &ScriptedProvider, child: &Named, agents: Vec<Agent>) -> Parts {
    let mut parts = Parts::new(parent).provider(Arc::new(child.clone()));
    for agent in agents {
        parts = parts.agent(agent);
    }
    parts
}

fn child_ref(child: &RunId) -> RunRef {
    RunRef {
        scope: ExecutionScope::standalone(child),
        run_id: child.clone(),
    }
}

/// The child of the parked `delegate_task` call `call`, from its question.
async fn child_of(h: &Harness, t: &ExecutionScope, call: &stonetread_core::ToolCallId) -> RunId {
    h.questions(t)
        .await
        .into_iter()
        .find(|question| question.tool_call_id.as_ref() == Some(call))
        .and_then(|question| question.body.subagent)
        .expect("the call has a sub-agent question")
        .run_id
}

/// Waits until every run of the thread and every child has ended.
async fn settled(h: &Harness, t: &ExecutionScope) {
    wait_until("the parent's runs to end", || async {
        let runs = h.runs(t).await;
        !runs.is_empty() && runs.iter().all(|run| run.status.is_finished())
    })
    .await;
}

fn result_of(request: &stonetread_model_provider::scripted::ScriptedRequest, call: &str) -> String {
    results(request)
        .into_iter()
        .find(|(id, _)| id == call)
        .unwrap_or_else(|| panic!("no result for {call} in {:?}", texts(request)))
        .1
}

fn event_types_of(events: &[stonetread_core::StoredEvent], run: &RunId) -> Vec<String> {
    events
        .iter()
        .filter(|event| event.run_id.as_ref() == Some(run))
        .map(|event| event.event_type.clone())
        .collect()
}

// ---- 1. One delegate ----

async fn one_delegate_parks_runs_the_child_and_carries_the_parent_on(backend: Backend) {
    let (parent, child) = providers(
        vec![
            delegate(RESEARCHER, "Find the 2025 revenue of ACME."),
            Reply::text("ACME made 10 billion."),
        ],
        vec![Reply::text("Revenue 2025: 10 billion (annual report).")],
    );
    let resolved = TestResolver::with(vec![researcher().build().unwrap()]);
    let mut parts = parts(
        &parent,
        &child,
        vec![lead(researcher_subagent()).build().unwrap()],
    );
    parts = parts.resolver(resolved.clone());
    let Some(h) = Setup::new(1)
        .agents(parts)
        .observer("app")
        .on(backend)
        .await
    else {
        return;
    };
    let t = thread("t");
    let handle = h
        .a()
        .engine
        .run(ask(&t, LEAD).message(Message::user("ACME?").author(minsu())))
        .await
        .unwrap();
    // `wait` follows the parked run to the run that read the sub-agent's result.
    let result = handle.wait().await.unwrap();
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert_eq!(
        result.messages.last().unwrap().content,
        "ACME made 10 billion."
    );
    settled(&h, &t).await;

    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    let child_id = child_of(&h, &t, &call.tool_call_id).await;
    assert!(child_id.as_str().starts_with("sub-"));
    assert_eq!(child_id.as_str().len(), 4 + 32);
    let question = h
        .question(
            &t,
            &stonetread_core::QuestionId::for_call(&call.tool_call_id),
        )
        .await;
    assert_eq!(question.kind, QuestionKind::Subagent);
    assert_eq!(question.status, QuestionStatus::Answered);
    assert!(question.blocking && !question.gates_call);

    // The child: its own standalone run, marked with its parent.
    let child_run = h.run(&child_ref(&child_id)).await;
    assert_eq!(child_run.status, RunStatus::Succeeded);
    assert_eq!(child_run.agent.as_str(), RESEARCHER);
    assert_eq!(
        child_run.requested_by.as_ref().map(Author::id),
        Some(minsu().id())
    );
    let parent_mark: &SubagentParent = child_run.request.subagent_parent.as_ref().unwrap();
    assert_eq!(parent_mark.scope(), &t);
    assert_eq!(parent_mark.run_id(), &handle.run_id);
    assert_eq!(parent_mark.tool_call_id(), &call.tool_call_id);
    assert_eq!(parent_mark.context(), SubagentContext::Task);
    // The resolver saw the parent in the child's start.
    let starts = resolved.calls.lock().unwrap().clone();
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0].subagent_parent(), Some(parent_mark));

    // 15a: the child reads the system message and the task alone, from the lead.
    let asked = child.inner.requests_for(RESEARCHER);
    assert_eq!(asked.len(), 1);
    assert_eq!(texts(&asked[0]), ["[Lead] Find the 2025 revenue of ACME."]);
    assert!(asked[0].instructions().ends_with(
        "You are doing a task that another agent gave you. Your final answer goes back to that agent as a tool result and may be visible to the user. Include the information the agent needs and omit private details."
    ));
    assert!(!asked[0].tool_names().contains(&"delegate_task"));

    // The parent's second request reads the child's answer as the call's result.
    let lead_asked = parent.requests_for(LEAD);
    assert_eq!(lead_asked.len(), 2);
    assert!(lead_asked[0].tool_names().contains(&"delegate_task"));
    assert_eq!(
        result_of(&lead_asked[1], call.tool_call_id.as_str()),
        "Revenue 2025: 10 billion (annual report)."
    );
    // The stored result: the server's id made from the child's, from the lead.
    let stored = h
        .messages(&t)
        .await
        .into_iter()
        .find(|stored| Some(stored.seq) == call.result_seq)
        .unwrap();
    assert_eq!(
        stored.message.id.as_str(),
        format!("st-msg-{child_id}").as_str()
    );
    assert_eq!(stored.message.role, Role::Tool);
    assert_eq!(stored.message.author.as_ref().map(Author::id), Some(LEAD));

    // Two runs of the parent: the one that parked, and the one that carried it on.
    let runs = h.runs(&t).await;
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].status, RunStatus::Succeeded);
    assert_eq!(runs[1].continues.as_ref(), Some(&runs[0].run_id));

    // The events: started and suspended in the parking run; started again, finished and the
    // result in the run that carried it on.
    let events = h.events(&t).await;
    let first = event_types_of(&events, &runs[0].run_id);
    let started = first.iter().position(|e| e == "SUBAGENT_STARTED").unwrap();
    let suspended = first.iter().position(|e| e == "SUBAGENT_FINISHED").unwrap();
    assert!(started < suspended);
    assert_eq!(first.last().unwrap(), "RUN_FINISHED");
    let second = event_types_of(&events, &runs[1].run_id);
    let again: Vec<&str> = second
        .iter()
        .map(String::as_str)
        .filter(|e| e.starts_with("SUBAGENT") || *e == "TOOL_RESULT")
        .collect();
    assert_eq!(
        again,
        ["SUBAGENT_STARTED", "SUBAGENT_FINISHED", "TOOL_RESULT"]
    );
    let payloads = payloads(&events, "SUBAGENT_FINISHED");
    assert_eq!(payloads[0]["end"]["type"], "suspended");
    assert_eq!(payloads[1]["end"]["type"], "succeeded");

    // The application's observer is told of the child too, with its parent.
    wait_until("the observer to hear of three runs", || async {
        h.observer.count() == 3
    })
    .await;
    let finished = h.observer.calls();
    let told = finished.iter().find(|run| run.run_id == child_id).unwrap();
    assert_eq!(told.parent(), Some(parent_mark));
    assert!(
        finished
            .iter()
            .filter(|run| run.run_id != child_id)
            .all(|run| run.parent().is_none())
    );
    child.inner.assert_done();
}
both!(one_delegate_parks_runs_the_child_and_carries_the_parent_on);

/// A lead and a researcher on two providers, on `backend`, one engine unless said otherwise.
async fn harness(
    backend: Backend,
    engines: usize,
    parent: &ScriptedProvider,
    child: &Named,
    agents: Vec<Agent>,
    setup: impl FnOnce(Setup) -> Setup,
) -> Option<Harness> {
    setup(Setup::new(engines).agents(parts(parent, child, agents)))
        .on(backend)
        .await
}

/// The parent's first run, started by Minsu's message.
async fn start(h: &Harness, t: &ExecutionScope, text: &str) -> stonetread_engine::RunHandle {
    h.a()
        .engine
        .run(ask(t, LEAD).message(Message::user(text).author(minsu())))
        .await
        .unwrap()
}

/// The first request each child made, by its run.
fn child_messages(child: &Named) -> Vec<Vec<String>> {
    child
        .inner
        .requests_for(RESEARCHER)
        .iter()
        .map(texts)
        .collect()
}

// ---- 2. Three delegates in one step ----

async fn three_delegates_run_side_by_side_and_the_parent_goes_on_after_the_last(backend: Backend) {
    let pause = Pause::new();
    let (parent, child) = providers(
        vec![
            delegate(RESEARCHER, "Task A")
                .and_call(
                    "delegate_task",
                    json!({ "agent": RESEARCHER, "task": "Task B" }),
                )
                .and_call(
                    "delegate_task",
                    json!({ "agent": RESEARCHER, "task": "Task C" }),
                ),
            Reply::text("All three are in."),
        ],
        vec![
            Reply::text("held answer").pause_after(0, pause.clone()),
            Reply::text("second answer"),
            Reply::text("third answer"),
        ],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent().context(SubagentContext::Conversation))
                .build()
                .unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let handle = start(&h, &t, "Split it in three.").await;
    pause.entered().await;
    // Two children are done; the third works: nothing carries the parent on yet.
    wait_until("two results", || async {
        calls_named(&h, &t, "delegate_task")
            .await
            .iter()
            .filter(|call| call.status == ToolCallStatus::Succeeded)
            .count()
            == 2
    })
    .await;
    // Child deliveries and the parent's finish commit independently. Keep
    // the last child held until both deliveries and that finish are visible.
    h.wait_status(&handle.run_ref(), RunStatus::Succeeded).await;
    let runs = h.runs(&t).await;
    assert_eq!(
        runs.len(),
        1,
        "no run carries the parent on before the last"
    );
    assert_eq!(runs[0].status, RunStatus::Succeeded);
    // 11 (V4): the thread is not idle while a sub-agent works.
    assert!(h.base.thread_activity(&t).await.unwrap().subagents_pending);
    pause.release();
    let result = handle.wait().await.unwrap();
    assert_eq!(result.messages.last().unwrap().content, "All three are in.");
    settled(&h, &t).await;
    assert!(!h.base.thread_activity(&t).await.unwrap().subagents_pending);

    let calls = calls_named(&h, &t, "delegate_task").await;
    assert_eq!(calls.len(), 3);
    let mut children = Vec::new();
    for call in &calls {
        assert_eq!(call.status, ToolCallStatus::Succeeded);
        children.push(child_of(&h, &t, &call.tool_call_id).await);
    }
    children.sort();
    children.dedup();
    assert_eq!(children.len(), 3, "a child of its own for each call");
    let lead_asked = parent.requests_for(LEAD);
    let read: Vec<String> = calls
        .iter()
        .map(|call| result_of(&lead_asked[1], call.tool_call_id.as_str()))
        .collect();
    let mut sorted = read.clone();
    sorted.sort();
    assert_eq!(sorted, ["held answer", "second answer", "third answer"]);
    // 15d: every child of the step has the same background, copied once.
    let firsts = child_messages(&child);
    assert_eq!(firsts.len(), 3);
    for first in &firsts {
        assert_eq!(first.len(), 2);
        assert_eq!(first[0], firsts[0][0]);
        assert_eq!(
            first[0],
            "The conversation this task comes from, copied for background. It is not addressed to you; your task is the message after it.\n\n[Minsu] Split it in three."
        );
    }
    let mut tasks: Vec<&str> = firsts.iter().map(|first| first[1].as_str()).collect();
    tasks.sort_unstable();
    assert_eq!(tasks, ["[Lead] Task A", "[Lead] Task B", "[Lead] Task C"]);
    // One run carried it on.
    let runs = h.runs(&t).await;
    assert_eq!(runs.len(), 2);
    child.inner.assert_done();
}
both!(three_delegates_run_side_by_side_and_the_parent_goes_on_after_the_last);

// ---- 3. A server tool beside a delegate ----

async fn a_server_tool_in_the_same_step_runs_and_only_the_delegate_is_parked(backend: Backend) {
    let (lookup, looked) = support::tools::counting("lookup");
    let (parent, child) = providers(
        vec![
            delegate(RESEARCHER, "Look it up.").and_call("lookup", json!({})),
            Reply::text("Both are back."),
        ],
        vec![Reply::text("child answer")],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).tool(lookup).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let handle = start(&h, &t, "Go.").await;
    let result = handle.wait().await.unwrap();
    assert_eq!(result.messages.last().unwrap().content, "Both are back.");
    assert_eq!(looked.get(), 1);
    let runs = h.runs(&t).await;
    let lookup = calls_named(&h, &t, "lookup").await.remove(0);
    assert_eq!(lookup.status, ToolCallStatus::Succeeded);
    assert_eq!(
        lookup.run_id, runs[0].run_id,
        "run in the parking run's step"
    );
    let delegated = calls_named(&h, &t, "delegate_task").await.remove(0);
    let lead_asked = parent.requests_for(LEAD);
    assert_eq!(
        result_of(&lead_asked[1], delegated.tool_call_id.as_str()),
        "child answer"
    );
    assert_ne!(result_of(&lead_asked[1], lookup.tool_call_id.as_str()), "");
    child.inner.assert_done();
}
both!(a_server_tool_in_the_same_step_runs_and_only_the_delegate_is_parked);

// ---- 4. A child that fails, and one that is stopped ----

async fn a_failed_child_fails_the_call_with_its_error(backend: Backend) {
    let (parent, child) = providers(
        vec![delegate(RESEARCHER, "Try."), Reply::text("It failed.")],
        vec![Reply::fails(model_down())],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let result = start(&h, &t, "Go.").await.wait().await.unwrap();
    assert_eq!(result.messages.last().unwrap().content, "It failed.");
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Failed);
    let child_run = h
        .run(&child_ref(&child_of(&h, &t, &call.tool_call_id).await))
        .await;
    assert_eq!(child_run.status, RunStatus::Failed);
    let code = child_run.error.as_ref().unwrap().code();
    let read = result_of(&parent.requests_for(LEAD)[1], call.tool_call_id.as_str());
    assert!(
        read.starts_with(&format!("The sub-agent failed ({}): ", code.as_str())),
        "{read}"
    );
    let finished = payloads(&h.events(&t).await, "SUBAGENT_FINISHED");
    let last = finished.last().unwrap();
    assert_eq!(last["end"]["type"], "failed");
    assert_eq!(last["end"]["code"], code.as_str());
    child.inner.assert_done();
}
both!(a_failed_child_fails_the_call_with_its_error);

/// A child whose error is as long as an error can be: the call's error is cut to fit, so the
/// delivery is taken and the parent goes on (it never fails for the text's length).
async fn a_child_with_a_long_error_is_delivered(backend: Backend) {
    let long = "x".repeat(70_000);
    let (parent, child) = providers(
        vec![delegate(RESEARCHER, "Try."), Reply::text("It failed.")],
        vec![Reply::fails(stonetread_core::ModelError::Transport(long))],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let result = start(&h, &t, "Go.").await.wait().await.unwrap();
    assert_eq!(result.messages.last().unwrap().content, "It failed.");
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Failed);
    let error = call.error.unwrap();
    assert!(error.len() <= stonetread_core::limits::MAX_ERROR_TEXT_LEN);
    assert!(
        error.starts_with("The sub-agent failed ("),
        "{}",
        &error[..80]
    );
    let read = result_of(&parent.requests_for(LEAD)[1], call.tool_call_id.as_str());
    assert!(read.starts_with("The sub-agent failed ("));
    child.inner.assert_done();
}
both!(a_child_with_a_long_error_is_delivered);

/// A child the store refuses to admit fails its call at once (subagents.md "접수하지 못할 때"):
/// the model reads why, the parent goes on without waiting for the expiry, and no child exists.
async fn a_child_that_cannot_be_admitted_fails_its_call_at_once(backend: Backend) {
    let (parent, child) = providers(
        vec![
            delegate(RESEARCHER, "Find it."),
            Reply::text("It could not start."),
        ],
        Vec::new(),
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    // The parent's own request passes; its child's is refused.
    h.a()
        .store
        .fault_later("request_run", 1, Fault::Refuse(ErrorCode::InvalidArgument));
    let handle = start(&h, &t, "Go.").await;
    let result = handle.wait().await.unwrap();
    assert_eq!(
        result.messages.last().unwrap().content,
        "It could not start."
    );
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Failed);
    let read = result_of(&parent.requests_for(LEAD)[1], call.tool_call_id.as_str());
    assert_eq!(
        read,
        "The sub-agent could not be started: request_run: refused by the test"
    );
    let child_id = child_of(&h, &t, &call.tool_call_id).await;
    let store: &dyn stonetread_core::Store = &*h.a().store;
    assert!(store.run(&child_ref(&child_id)).await.unwrap().is_none());
    // The parked run and the run that read the failure; the announcement closes as failed.
    let runs = h.runs(&t).await;
    assert_eq!(runs.len(), 2);
    let finished = payloads(&h.events(&t).await, "SUBAGENT_FINISHED");
    assert_eq!(finished.last().unwrap()["end"]["type"], "failed");
    assert_empty(&child.inner.requests());
}
both!(a_child_that_cannot_be_admitted_fails_its_call_at_once);

/// A `Conversation` child whose copy of the conversation is larger than a message can be is not
/// admitted: its call fails at once with the reason.
async fn a_child_whose_background_is_too_large_fails_its_call(backend: Backend) {
    if backend != Backend::Memory {
        // Seventeen megabytes of conversation: the rule is the engine's, the store's part is
        // the message bound both stores share.
        return;
    }
    let (parent, child) = providers(
        vec![delegate(RESEARCHER, "Summarise."), Reply::text("Too much.")],
        Vec::new(),
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent().context(SubagentContext::Conversation))
                .build()
                .unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let page = "y".repeat(1024 * 1024 - 64);
    let pages: Vec<Message> = (0..17)
        .map(|i| {
            Message::user(page.clone())
                .id(format!("page-{i}"))
                .author(minsu())
        })
        .collect();
    h.a().engine.append(&t, pages).await.unwrap();
    let result = start(&h, &t, "Go.").await.wait().await.unwrap();
    assert_eq!(result.messages.last().unwrap().content, "Too much.");
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Failed);
    let read = result_of(&parent.requests_for(LEAD)[1], call.tool_call_id.as_str());
    assert!(
        read.starts_with("The sub-agent could not be started: "),
        "{}",
        &read[..read.len().min(200)]
    );
    assert_empty(&child.inner.requests());
}
both!(a_child_whose_background_is_too_large_fails_its_call);

async fn a_stopped_child_cancels_the_call(backend: Backend) {
    let pause = Pause::new();
    let (parent, child) = providers(
        vec![
            delegate(RESEARCHER, "Take your time."),
            Reply::text("It was stopped."),
        ],
        vec![Reply::text("never").pause_after(0, pause.clone())],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let handle = start(&h, &t, "Go.").await;
    pause.entered().await;
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    let child_id = child_of(&h, &t, &call.tool_call_id).await;
    h.a().engine.cancel(&child_ref(&child_id)).await.unwrap();
    let result = handle.wait().await.unwrap();
    assert_eq!(result.messages.last().unwrap().content, "It was stopped.");
    assert_eq!(
        h.run(&child_ref(&child_id)).await.status,
        RunStatus::Cancelled
    );
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Cancelled);
    assert_eq!(
        result_of(&parent.requests_for(LEAD)[1], call.tool_call_id.as_str()),
        "The sub-agent was stopped before it finished."
    );
    pause.release();
    h.overdrawn_ok();
}
both!(a_stopped_child_cancels_the_call);

// ---- 5. Expiry ----

async fn an_expired_sub_agent_is_stopped_and_its_late_result_dropped(backend: Backend) {
    let pause = Pause::new();
    let (parent, child) = providers(
        vec![
            delegate(RESEARCHER, "Slow work."),
            Reply::text("Gave up on it."),
        ],
        vec![Reply::text("too late").pause_after(0, pause.clone())],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent().timeout(Duration::from_secs(5)))
                .build()
                .unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let handle = start(&h, &t, "Go.").await;
    pause.entered().await;
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    let child_id = child_of(&h, &t, &call.tool_call_id).await;
    h.advance(Duration::from_secs(6));
    h.a().tick_sweep().await;
    let result = handle.wait().await.unwrap();
    assert_eq!(result.messages.last().unwrap().content, "Gave up on it.");
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Expired);
    assert_eq!(
        result_of(&parent.requests_for(LEAD)[1], call.tool_call_id.as_str()),
        "The sub-agent did not finish in time."
    );
    // The child was asked to stop; its end, when it comes, changes nothing.
    h.wait_status(&child_ref(&child_id), RunStatus::Cancelled)
        .await;
    pause.release();
    // The late result is delivered, and the store drops it: the question is closed.
    let late = call.tool_call_id.clone();
    wait_until("the late delivery to be dropped", || async {
        h.a()
            .store
            .inputs()
            .iter()
            .any(|outcome| outcome.ignored_tool_results.contains(&late))
    })
    .await;
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Expired);
    assert_eq!(
        h.runs(&t).await.len(),
        2,
        "nothing more carries the parent on"
    );
    let events = h.events(&t).await;
    let errors: Vec<_> = payloads(&events, "SUBAGENT_FINISHED")
        .into_iter()
        .map(|payload| payload["end"].clone())
        .collect();
    assert_eq!(errors[0]["type"], "suspended");
    // E9: an expiry is told apart from a failure (`SUBAGENT_ERROR` with code `EXPIRED`).
    assert_eq!(errors[1]["type"], "expired");
    assert_eq!(
        errors[1]["message"],
        "The sub-agent did not finish in time."
    );
    h.overdrawn_ok();
}
both!(an_expired_sub_agent_is_stopped_and_its_late_result_dropped);

// ---- 6. The parent stopped ----

async fn stopping_the_parent_stops_its_children(backend: Backend) {
    for by_thread in [false, true] {
        let pause = Pause::new();
        let (parent, child) = providers(
            vec![delegate(RESEARCHER, "Work.")],
            vec![Reply::text("never").pause_after(0, pause.clone())],
        );
        let Some(h) = harness(
            backend,
            1,
            &parent,
            &child,
            vec![
                lead(researcher_subagent()).build().unwrap(),
                researcher().build().unwrap(),
            ],
            |setup| setup,
        )
        .await
        else {
            return;
        };
        let t = thread("t");
        let handle = start(&h, &t, "Go.").await;
        pause.entered().await;
        let call = calls_named(&h, &t, "delegate_task").await.remove(0);
        let child_id = child_of(&h, &t, &call.tool_call_id).await;
        h.wait_status(&handle.run_ref(), RunStatus::Succeeded).await;
        if by_thread {
            h.a().engine.cancel_thread(&t).await.unwrap();
        } else {
            h.a().engine.cancel(&handle.run_ref()).await.unwrap();
        }
        h.wait_status(&child_ref(&child_id), RunStatus::Cancelled)
            .await;
        let call = calls_named(&h, &t, "delegate_task").await.remove(0);
        assert_eq!(
            call.status,
            ToolCallStatus::Cancelled,
            "by thread: {by_thread}"
        );
        // Nothing carries the parent on: `wait` returns the parked run's own result, stopped.
        let result = handle.wait().await.unwrap();
        assert_eq!(result.outcome, Outcome::Cancelled);
        assert_empty(&result.pending_questions);
        assert_eq!(h.runs(&t).await.len(), 1);
        pause.release();
        h.overdrawn_ok();
    }
}
both!(stopping_the_parent_stops_its_children);

// ---- 7. Takeovers ----

const PAST_THE_LEASE: Duration = Duration::from_secs(17);

/// 15e, 15f: the parent's worker dies after the park, before the child is admitted. The taker
/// admits the child once, from the snapshot's sub-agent (`Conversation`, though the agent is now
/// `Task`), with the same request.
async fn a_parent_that_dies_before_admitting_has_its_child_admitted_by_the_taker(backend: Backend) {
    let (parent, child) = providers(
        vec![
            delegate(RESEARCHER, "Find it."),
            Reply::text("Found by the child."),
        ],
        vec![Reply::text("it")],
    );
    let as_parked = lead(researcher_subagent().context(SubagentContext::Conversation))
        .build()
        .unwrap();
    let resolver = TestResolver::with(vec![as_parked, researcher().build().unwrap()]);
    let parts = Parts::new(&parent)
        .provider(Arc::new(child.clone()))
        .resolver(resolver.clone());
    let Some(h) = Setup::new(2).agents(parts).on(backend).await else {
        return;
    };
    let t = thread("t");
    // The parent's own request passes; the admission of its child waits here.
    let admitting = Hold::new();
    h.a()
        .store
        .fault_later("request_run", 1, Fault::Hold(admitting.clone()));
    let handle = start(&h, &t, "Please find it.").await;
    admitting.entered().await;
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::AwaitingSubagent);
    let child_id = child_of(&h, &t, &call.tool_call_id).await;
    assert!(h.base.run(&child_ref(&child_id)).await.unwrap().is_none());
    // The agent changes before the takeover: the snapshot decides.
    resolver.set(vec![
        lead(researcher_subagent()).build().unwrap(),
        researcher().build().unwrap(),
    ]);
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    let result = h
        .b()
        .engine
        .run_handle(&handle.run_ref())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(
        result.messages.last().unwrap().content,
        "Found by the child."
    );
    let children: Vec<_> = h
        .b()
        .store
        .calls_of("request_run")
        .into_iter()
        .filter(|call| call.ok)
        .collect();
    assert_eq!(children.len(), 1, "one admission");
    assert_eq!(child_messages(&child), [vec![
        "The conversation this task comes from, copied for background. It is not addressed to you; your task is the message after it.\n\n[Minsu] Please find it.".to_owned(),
        "[Lead] Find it.".to_owned(),
    ]]);
    assert_eq!(
        h.run(&child_ref(&child_id)).await.status,
        RunStatus::Succeeded
    );
    admitting.release();
    child.inner.assert_done();
}
both!(a_parent_that_dies_before_admitting_has_its_child_admitted_by_the_taker);

/// 15e: an admission whose reply is lost is made again with the same request, which the store
/// takes as the same admission (core R2): one child, no `INVALID_ARGUMENT`.
async fn an_admission_made_again_after_a_lost_reply_is_the_same_admission(backend: Backend) {
    let (parent, child) = providers(
        vec![delegate(RESEARCHER, "Find it."), Reply::text("Done.")],
        vec![Reply::text("it")],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent().context(SubagentContext::Conversation))
                .build()
                .unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    // The parent's own request passes; the admission of its child loses its reply.
    h.a()
        .store
        .fault_later("request_run", 1, Fault::AfterCommit);
    let result = start(&h, &t, "Please find it.").await.wait().await.unwrap();
    assert_eq!(result.messages.last().unwrap().content, "Done.");
    let admissions: Vec<bool> = h
        .a()
        .store
        .calls_of("request_run")
        .iter()
        .map(|call| call.ok)
        .collect();
    assert_eq!(admissions[admissions.len() - 2..], [false, true]);
    assert_eq!(child_messages(&child).len(), 1);
    child.inner.assert_done();
}
both!(an_admission_made_again_after_a_lost_reply_is_the_same_admission);

/// A child whose worker dies is taken over like any run, and its result still reaches the
/// parent.
async fn a_child_whose_worker_dies_is_taken_over(backend: Backend) {
    let pause = Pause::new();
    let (parent, child) = providers(
        vec![delegate(RESEARCHER, "Work."), Reply::text("Got it.")],
        vec![
            Reply::text("cut").pause_after(0, pause.clone()),
            Reply::text("taken over answer"),
        ],
    );
    let Some(h) = harness(
        backend,
        2,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let handle = start(&h, &t, "Go.").await;
    pause.entered().await;
    h.wait_status(&handle.run_ref(), RunStatus::Succeeded).await;
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    let result = h
        .b()
        .engine
        .run_handle(&handle.run_ref())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(result.messages.last().unwrap().content, "Got it.");
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_eq!(
        result_of(&parent.requests_for(LEAD)[1], call.tool_call_id.as_str()),
        "taken over answer"
    );
    pause.release();
    child.inner.assert_done();
}
both!(a_child_whose_worker_dies_is_taken_over);

/// A result delivered twice is taken once: the second delivery finds the question closed.
async fn a_result_delivered_twice_is_taken_once(backend: Backend) {
    let (parent, child) = providers(
        vec![delegate(RESEARCHER, "Work."), Reply::text("Once.")],
        vec![Reply::text("answer")],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    // The first delivery is made, but its row is not marked delivered: it comes again.
    h.a().store.fault_next("observer_delivered", Fault::Before);
    let result = start(&h, &t, "Go.").await.wait().await.unwrap();
    assert_eq!(result.messages.last().unwrap().content, "Once.");
    h.advance(Duration::from_secs(31));
    h.a()
        .sweep_until("the second delivery", || async {
            h.a()
                .store
                .inputs()
                .iter()
                .any(|input| !input.ignored_tool_results.is_empty())
        })
        .await;
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    let results = h
        .messages(&t)
        .await
        .into_iter()
        .filter(|stored| stored.message.tool_call_id.as_ref() == Some(&call.tool_call_id))
        .count();
    assert_eq!(results, 1);
    assert_eq!(h.runs(&t).await.len(), 2);
    child.inner.assert_done();
}
both!(a_result_delivered_twice_is_taken_once);

// ---- 8. A client cannot give a sub-agent's result ----

async fn a_client_cannot_answer_for_a_sub_agent(backend: Backend) {
    let pause = Pause::new();
    let (parent, child) = providers(
        vec![delegate(RESEARCHER, "Work."), Reply::text("Real.")],
        vec![Reply::text("real answer").pause_after(0, pause.clone())],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let handle = start(&h, &t, "Go.").await;
    pause.entered().await;
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    let forged = h
        .a()
        .engine
        .submit_tool_results(
            &t,
            vec![ClientToolResult::new(call.tool_call_id.clone(), "forged")],
        )
        .await
        .unwrap_err();
    assert_eq!(forged.code(), ErrorCode::ToolCallNotFound);
    let answered = h
        .a()
        .engine
        .answer(
            &t,
            vec![Answer::approve(stonetread_core::QuestionId::for_call(
                &call.tool_call_id,
            ))],
            &minsu(),
        )
        .await
        .unwrap_err();
    assert_eq!(answered.code(), ErrorCode::InvalidArgument);
    pause.release();
    let result = handle.wait().await.unwrap();
    assert_eq!(result.messages.last().unwrap().content, "Real.");
    assert_eq!(
        result_of(&parent.requests_for(LEAD)[1], call.tool_call_id.as_str()),
        "real answer"
    );
    child.inner.assert_done();
}
both!(a_client_cannot_answer_for_a_sub_agent);

// ---- 9, 13. What a sub-agent may do ----

async fn a_sub_agent_cannot_ask_and_uses_a_grant_of_its_parents_conversation(backend: Backend) {
    let (push, pushed) = support::tools::push();
    let parents: Arc<Mutex<Vec<Option<SubagentParent>>>> = Arc::default();
    let seen = parents.clone();
    let note = Tool::builder("note")
        .description("Notes where it runs.")
        .input_schema(json!({ "type": "object" }))
        .function(move |cx, _args| {
            seen.lock().unwrap().push(cx.subagent_parent().cloned());
            async move { Ok::<_, ToolError>("noted") }
        });
    let (parent, child) = providers(
        vec![
            delegate(RESEARCHER, "Push both."),
            Reply::text("Pushed one."),
        ],
        vec![
            Reply::call("push", json!({ "repo": "acme/site", "branch": "feature" }))
                .and_call("push", json!({ "repo": "acme/other", "branch": "feature" }))
                .and_call("note", json!({})),
            Reply::text("one pushed, one needs approval"),
        ],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher()
                .tool(push)
                .tool(note)
                .tool(ask_user())
                .subagent(Subagent::new(LEAD).description("Not for a sub-agent."))
                .build()
                .unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    h.a()
        .engine
        .append(&t, vec![Message::user("Hello.").author(minsu())])
        .await
        .unwrap();
    h.a()
        .engine
        .grant(
            NewGrant::new(RESEARCHER, "github.push:acme/site")
                .requested_by(minsu())
                .thread(&stonetread_core::ThreadId::from("t"))
                .granted_by(minsu()),
        )
        .await
        .unwrap();
    let result = start(&h, &t, "Push.").await.wait().await.unwrap();
    assert_eq!(result.messages.last().unwrap().content, "Pushed one.");
    let asked = child.inner.requests_for(RESEARCHER);
    let offered = asked[0].tool_names();
    assert!(!offered.contains(&"delegate_task") && !offered.contains(&"ask_user"));
    assert!(offered.contains(&"push") && offered.contains(&"note"));
    assert!(!asked[0].instructions().contains("need a person's approval"));
    assert_eq!(pushed.get(), 1, "the call the grant covers runs");
    let read = results(&asked[1]);
    assert_eq!(
        read[1].1,
        "Not run: this call needs a person's approval, and a sub-agent cannot ask for one. Report this to the agent that gave you the task."
    );
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    let child_id = child_of(&h, &t, &call.tool_call_id).await;
    let child_scope = ExecutionScope::standalone(&child_id);
    assert!(
        h.questions(&child_scope).await.is_empty(),
        "nobody was asked"
    );
    let child_run = h.run(&child_ref(&child_id)).await;
    assert_eq!(child_run.status, RunStatus::Succeeded);
    // 13: the tool read its parent.
    let noted = parents.lock().unwrap().clone();
    assert_eq!(noted.len(), 1);
    assert_eq!(
        noted[0].as_ref(),
        child_run.request.subagent_parent.as_ref()
    );
    child.inner.assert_done();
}
both!(a_sub_agent_cannot_ask_and_uses_a_grant_of_its_parents_conversation);

/// A sub-agent's tool cannot post a question either: the tool gets an error, and nothing is
/// stored or shown.
async fn a_sub_agents_tool_cannot_post_a_question(backend: Backend) {
    let refused: Arc<Mutex<Option<String>>> = Arc::default();
    let seen = refused.clone();
    let ask_later = Tool::builder("ask_later")
        .description("Leaves a question for a person.")
        .input_schema(json!({ "type": "object" }))
        .function(move |cx, _args| {
            let seen = seen.clone();
            async move {
                let posted = cx
                    .post_question(stonetread_core::Question::new("Which year?"))
                    .await;
                *seen.lock().unwrap() = posted.err().map(|error| error.message().to_owned());
                Ok::<_, ToolError>("asked")
            }
        });
    let (parent, child) = providers(
        vec![delegate(RESEARCHER, "Ask them."), Reply::text("Done.")],
        vec![
            Reply::call("ask_later", json!({})),
            Reply::text("could not ask"),
        ],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().tool(ask_later).build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    start(&h, &t, "Go.").await.wait().await.unwrap();
    assert_eq!(
        refused.lock().unwrap().as_deref(),
        Some("a sub-agent cannot ask a person, so no question can be posted")
    );
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    let child_id = child_of(&h, &t, &call.tool_call_id).await;
    let child_scope = ExecutionScope::standalone(&child_id);
    assert_empty(&h.questions(&child_scope).await);
    assert!(
        h.messages(&child_scope)
            .await
            .iter()
            .all(|stored| stored.message.role != Role::Activity),
        "no card"
    );
    child.inner.assert_done();
}
both!(a_sub_agents_tool_cannot_post_a_question);

/// A sub-agent's call a grant of its parent's conversation allowed, cut off by its worker's
/// death, is checked again by the taker against the same grant there, and runs again.
async fn a_sub_agents_granted_call_is_checked_again_in_its_parents_conversation(backend: Backend) {
    let hold = Hold::new();
    let ran = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (cut_off, count) = (hold.clone(), ran.clone());
    let push = Tool::builder("push")
        .description("Pushes a branch.")
        .input_schema(json!({ "type": "object" }))
        .function(move |_cx, _args| {
            let first = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
            let cut_off = cut_off.clone();
            async move {
                if first {
                    cut_off.wait().await;
                }
                Ok::<_, ToolError>("pushed")
            }
        })
        .gate(|_args, _cx| {
            stonetread_core::PermissionDecision::approval("Push?").remember("github.push:acme")
        })
        .idempotent();
    let (parent, child) = providers(
        vec![
            delegate(RESEARCHER, "Push it."),
            Reply::text("It is pushed."),
        ],
        vec![Reply::call("push", json!({})), Reply::text("pushed it")],
    );
    let Some(h) = harness(
        backend,
        2,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().tool(push).build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    h.a()
        .engine
        .append(&t, vec![Message::user("Hello.").author(minsu())])
        .await
        .unwrap();
    h.a()
        .engine
        .grant(
            NewGrant::new(RESEARCHER, "github.push:acme")
                .requested_by(minsu())
                .thread(&stonetread_core::ThreadId::from("t"))
                .granted_by(minsu()),
        )
        .await
        .unwrap();
    let handle = start(&h, &t, "Push.").await;
    hold.entered().await;
    h.wait_status(&handle.run_ref(), RunStatus::Succeeded).await;
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    let result = h
        .b()
        .engine
        .run_handle(&handle.run_ref())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(result.messages.last().unwrap().content, "It is pushed.");
    assert_eq!(
        ran.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "run again"
    );
    let asked = child.inner.requests_for(RESEARCHER);
    assert_eq!(results(&asked[1])[0].1, "pushed");
    hold.release();
    child.inner.assert_done();
}
both!(a_sub_agents_granted_call_is_checked_again_in_its_parents_conversation);

/// The application's gate on `delegate_task`: an allow runs the sub-agent, a refusal refuses the
/// call, and a decision that needs a person is refused as for any tool that cannot ask
/// (subagents.md "선언"): the call is never parked on an approval.
async fn an_application_gate_on_delegate_allows_refuses_or_cannot_ask(backend: Backend) {
    use stonetread_core::PermissionDecision;
    for (decision, read) in [
        (PermissionDecision::Open, "the answer".to_owned()),
        (
            PermissionDecision::deny("not today"),
            "Not allowed: not today. A rule refused this call; no person decided it. Do not try to do the same thing in another way.".to_owned(),
        ),
        (
            PermissionDecision::approval("Hand it over?"),
            "Not allowed: approval cannot be asked for this tool. A rule refused this call; no person decided it. Do not try to do the same thing in another way.".to_owned(),
        ),
    ] {
        let opens = decision == PermissionDecision::Open;
        let (parent, child) = providers(
            vec![delegate(RESEARCHER, "Work."), Reply::text("Next.")],
            if opens {
                vec![Reply::text("the answer")]
            } else {
                Vec::new()
            },
        );
        let agents = vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ];
        let gate = decision.clone();
        let parts = parts(&parent, &child, agents).gate(move |call, _cx| {
            Ok(if call.name == "delegate_task" {
                gate.clone()
            } else {
                PermissionDecision::Open
            })
        });
        let Some(h) = Setup::new(1).agents(parts).on(backend).await else {
            return;
        };
        let t = thread("t");
        let result = start(&h, &t, "Go.").await.wait().await.unwrap();
        assert_eq!(result.outcome, Outcome::Succeeded, "{decision:?}");
        assert_eq!(result.messages.last().unwrap().content, "Next.");
        let call = calls_named(&h, &t, "delegate_task").await.remove(0);
        assert_eq!(
            result_of(&parent.requests_for(LEAD)[1], call.tool_call_id.as_str()),
            read
        );
        let expected = if opens {
            ToolCallStatus::Succeeded
        } else {
            ToolCallStatus::Denied
        };
        assert_eq!(call.status, expected, "{decision:?}");
        let questions = h.questions(&t).await;
        assert_eq!(questions.len(), usize::from(opens), "{questions:?}");
        child.inner.assert_done();
    }
}
both!(an_application_gate_on_delegate_allows_refuses_or_cannot_ask);

// ---- 10. Limits and refusals ----

async fn calls_past_the_limit_unknown_agents_and_empty_tasks_fail(backend: Backend) {
    let (parent, child) = providers(
        vec![
            delegate(RESEARCHER, "One.")
                .and_call(
                    "delegate_task",
                    json!({ "agent": RESEARCHER, "task": "Two." }),
                )
                .and_call(
                    "delegate_task",
                    json!({ "agent": RESEARCHER, "task": "Three." }),
                )
                .and_call(
                    "delegate_task",
                    json!({ "agent": "nobody", "task": "Four." }),
                )
                .and_call(
                    "delegate_task",
                    json!({ "agent": RESEARCHER, "task": "   " }),
                ),
            Reply::text("Two ran."),
        ],
        vec![Reply::text("a"), Reply::text("b")],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup.settings(|settings| settings.limits.max_subagents_per_step = 2),
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let result = start(&h, &t, "Go.").await.wait().await.unwrap();
    assert_eq!(result.messages.last().unwrap().content, "Two ran.");
    let calls = calls_named(&h, &t, "delegate_task").await;
    let statuses: Vec<ToolCallStatus> = calls.iter().map(|call| call.status).collect();
    assert_eq!(
        statuses,
        [
            ToolCallStatus::Succeeded,
            ToolCallStatus::Succeeded,
            ToolCallStatus::Failed,
            ToolCallStatus::Failed,
            ToolCallStatus::Failed,
        ]
    );
    let lead_asked = parent.requests_for(LEAD);
    assert_eq!(
        result_of(&lead_asked[1], calls[2].tool_call_id.as_str()),
        "Not run: at most 2 sub-agents can be started in one step."
    );
    assert_eq!(
        result_of(&lead_asked[1], calls[3].tool_call_id.as_str()),
        "Not run: there is no sub-agent named `nobody`. The agents you can hand a task to are: researcher."
    );
    assert_eq!(
        result_of(&lead_asked[1], calls[4].tool_call_id.as_str()),
        "Not run: `task` is empty. Write the whole task for the other agent in it."
    );
    child.inner.assert_done();
}
both!(calls_past_the_limit_unknown_agents_and_empty_tasks_fail);

#[tokio::test]
async fn a_tool_named_delegate_task_beside_sub_agents_is_refused() {
    // The agent's own tool: when the agent is built, before any run.
    let (named_delegate, _) = support::tools::counting("delegate_task");
    let refused = lead(researcher_subagent())
        .tool(named_delegate)
        .build()
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    // A client tool of that name is known only when a run is put together: that run fails.
    let t = thread("t");
    let (parent, child) = providers(Vec::new(), Vec::new());
    let h = harness(
        Backend::Memory,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    .unwrap();
    let client = stonetread_core::ToolSpec::builder("delegate_task")
        .description("The screen's.")
        .parameters(json!({ "type": "object" }))
        .build();
    let result = h
        .a()
        .engine
        .run(
            ask(&t, LEAD)
                .message(Message::user("Again.").author(minsu()))
                .client_tools(vec![client]),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(failure(&result).code(), ErrorCode::ToolNameConflict);
}

#[tokio::test]
async fn an_application_observer_cannot_have_the_engines_prefix() {
    let refused = stonetread_engine::Engine::builder()
        .store(Arc::new(stonetread_store::MemoryStore::new()))
        .translator(Arc::new(TestTranslator::default()))
        .observer("stonetread.mine", Arc::new(TestObserver::default()))
        .body(Arc::new(ScriptedBody::default()))
        .manual_ticks()
        .start()
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    assert!(refused.message().contains("stonetread.mine"));
}

// ---- An approval beside a delegate ----

/// The carrier of a step that asked for an approval and parked a sub-agent starts only once both
/// are closed; the same person's next message waits in it and is read with the results.
async fn an_approval_beside_a_delegate_interrupts_and_its_carrier_waits_for_the_child(
    backend: Backend,
) {
    let pause = Pause::new();
    let (mail, sent) = support::tools::send_mail();
    let (parent, child) = providers(
        vec![
            delegate(RESEARCHER, "Draft it.").and_call(
                "send_mail",
                json!({ "to": "kim", "subject": "s", "body": "b" }),
            ),
            Reply::text("Mailed and drafted."),
        ],
        vec![Reply::text("the draft").pause_after(0, pause.clone())],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).tool(mail).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let handle = start(&h, &t, "Go.").await;
    // `wait` returns at once with the approval, while the child still works.
    let result = handle.wait().await.unwrap();
    assert_eq!(
        calls_named(&h, &t, "delegate_task").await[0].status,
        ToolCallStatus::AwaitingSubagent
    );
    // The interrupt is the approval alone; the sub-agent's question is not the client's.
    let asks = interrupts(&result);
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].kind, QuestionKind::Approval);
    assert!(
        result
            .pending_questions
            .iter()
            .all(|question| question.kind != QuestionKind::Subagent)
    );
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    // The carrier waits for the sub-agent (core O3).
    h.a().tick_sweep().await;
    assert_eq!(h.run(&carrier.run_ref()).await.status, RunStatus::Queued);
    assert_eq!(sent.get(), 0);
    // The same person writes meanwhile: the message waits in the carrier (core R3).
    let again = h
        .a()
        .engine
        .run(ask(&t, LEAD).message(Message::user("Cc Lee too.").author(minsu())))
        .await
        .unwrap();
    assert_eq!(again.run_id, carrier.run_id);
    h.a().tick_sweep().await;
    assert_eq!(h.run(&carrier.run_ref()).await.status, RunStatus::Queued);
    assert_eq!(parent.requests_for(LEAD).len(), 1);
    pause.release();
    let after = carrier.wait().await.unwrap();
    assert_eq!(
        after.messages.last().unwrap().content,
        "Mailed and drafted."
    );
    assert_eq!(sent.get(), 1);
    // One run carried the step on and read the draft, the mail's result and the message.
    let lead_asked = parent.requests_for(LEAD);
    assert_eq!(lead_asked.len(), 2);
    let delegated = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_eq!(
        result_of(&lead_asked[1], delegated.tool_call_id.as_str()),
        "the draft"
    );
    assert!(
        texts(&lead_asked[1])
            .iter()
            .any(|text| text == "[Minsu] Cc Lee too."),
        "{:?}",
        texts(&lead_asked[1])
    );
    assert_eq!(h.runs(&t).await.len(), 2);
    child.inner.assert_done();
}
both!(an_approval_beside_a_delegate_interrupts_and_its_carrier_waits_for_the_child);

/// A step that calls a client tool and `delegate_task`: `wait` gives the caller the client tool call
/// at once (the run's own result, without the sub-agent's question), and the handle
/// `submit_tool_results` returns waits for the carrier, which starts once the sub-agent is done
/// too.
async fn a_client_tool_beside_a_delegate_is_handed_to_the_caller_at_once(backend: Backend) {
    let pause = Pause::new();
    let (parent, child) = providers(
        vec![
            delegate(RESEARCHER, "Look it up.").and_call("locate", json!({})),
            Reply::text("Both are in."),
        ],
        vec![Reply::text("child answer").pause_after(0, pause.clone())],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let locate = stonetread_core::ToolSpec::builder("locate")
        .description("Where the screen is.")
        .parameters(json!({ "type": "object" }))
        .build();
    let handle = h
        .a()
        .engine
        .run(
            ask(&t, LEAD)
                .message(Message::user("Go.").author(minsu()))
                .client_tools(vec![locate]),
        )
        .await
        .unwrap();
    let result = handle.wait().await.unwrap();
    assert_eq!(result.outcome, Outcome::Succeeded);
    let [located] = result.client_tool_calls.as_slice() else {
        panic!("one client tool call: {:?}", result.client_tool_calls);
    };
    assert_eq!(located.name, "locate");
    assert!(
        result
            .pending_questions
            .iter()
            .all(|question| question.kind != QuestionKind::Subagent),
        "{:?}",
        result.pending_questions
    );
    // The child still works.
    let delegated = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_eq!(delegated.status, ToolCallStatus::AwaitingSubagent);
    let mut handles = h
        .a()
        .engine
        .submit_tool_results(&t, vec![ClientToolResult::new(located.id.clone(), "Seoul")])
        .await
        .unwrap();
    assert_eq!(handles.len(), 1);
    let carrier = handles.remove(0);
    h.a().tick_sweep().await;
    assert_eq!(h.run(&carrier.run_ref()).await.status, RunStatus::Queued);
    assert_eq!(parent.requests_for(LEAD).len(), 1);
    pause.release();
    let after = carrier.wait().await.unwrap();
    assert_eq!(after.messages.last().unwrap().content, "Both are in.");
    let lead_asked = parent.requests_for(LEAD);
    assert_eq!(lead_asked.len(), 2);
    assert_eq!(
        result_of(&lead_asked[1], delegated.tool_call_id.as_str()),
        "child answer"
    );
    assert_eq!(result_of(&lead_asked[1], located.id.as_str()), "Seoul");
    // The parked run's handle, waited again, follows the carrier now.
    assert_eq!(handle.wait().await.unwrap().messages, after.messages);
    child.inner.assert_done();
}
both!(a_client_tool_beside_a_delegate_is_handed_to_the_caller_at_once);

/// A store that fails while `wait` follows a parked run does not end the wait: it reads again.
/// The fault comes while the child still works, when the wait looks at the parked run's
/// questions; once the store heals and the child is done, the wait follows the carrier.
async fn a_store_that_fails_while_a_wait_follows_does_not_end_it(backend: Backend) {
    let pause = Pause::new();
    let (parent, child) = providers(
        vec![delegate(RESEARCHER, "Work."), Reply::text("Done.")],
        vec![Reply::text("ok").pause_after(0, pause.clone())],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let handle = start(&h, &t, "Go.").await;
    pause.entered().await;
    h.wait_status(&handle.run_ref(), RunStatus::Succeeded).await;
    // The child works: the wait looks at the parked run's questions, and those reads fail.
    h.a().store.fault_always("questions", Fault::Before);
    let failed_before = h
        .a()
        .store
        .calls_of("questions")
        .iter()
        .filter(|call| !call.ok)
        .count();
    let waiting = tokio::spawn({
        let handle = handle.clone();
        async move { handle.wait().await }
    });
    wait_until("the wait to fail to read the questions twice", || async {
        h.a()
            .store
            .calls_of("questions")
            .iter()
            .filter(|call| !call.ok)
            .count()
            >= failed_before + 2
    })
    .await;
    assert!(!waiting.is_finished(), "the wait goes on");
    assert_eq!(
        calls_named(&h, &t, "delegate_task").await[0].status,
        ToolCallStatus::AwaitingSubagent,
        "the child still works"
    );
    h.a().store.heal();
    pause.release();
    let result = waiting.await.unwrap().unwrap();
    assert_eq!(result.messages.last().unwrap().content, "Done.");
    assert_eq!(handle.wait().await.unwrap().messages, result.messages);
    child.inner.assert_done();
}
both!(a_store_that_fails_while_a_wait_follows_does_not_end_it);

/// `max_steps` bounds a chain of delegations: the run that carries the lead on after its
/// sub-agent starts from the steps of the run it continues (subagents.md "단계 한도"), so a
/// model that delegates at every step is stopped with `TOO_MANY_STEPS` once its third model call
/// is spent, as one run of three steps would be.
async fn max_steps_bounds_a_chain_of_delegations(backend: Backend) {
    let (parent, child) = providers(
        vec![
            delegate(RESEARCHER, "One."),
            delegate(RESEARCHER, "Two."),
            delegate(RESEARCHER, "Three."),
        ],
        vec![Reply::text("1"), Reply::text("2"), Reply::text("3")],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).max_steps(3).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let result = start(&h, &t, "Go on and on.").await.wait().await.unwrap();
    assert_eq!(failure(&result).code(), ErrorCode::TooManySteps);
    assert_eq!(parent.requests_for(LEAD).len(), 3, "three model calls");
    settled(&h, &t).await;
    let runs = h.runs(&t).await;
    let statuses: Vec<RunStatus> = runs.iter().map(|run| run.status).collect();
    assert_eq!(
        statuses,
        [
            RunStatus::Succeeded,
            RunStatus::Succeeded,
            RunStatus::Succeeded,
            RunStatus::Failed
        ]
    );
    // Each run carries the one before it on, and counts its own steps only.
    for pair in runs.windows(2) {
        assert_eq!(pair[1].continues.as_ref(), Some(&pair[0].run_id));
    }
    let own: Vec<u32> = runs
        .iter()
        .map(|run| run.totals.map_or(0, |totals| totals.steps))
        .collect();
    assert_eq!(own, [1, 1, 1, 0]);
    // The parked calls keep the steps taken so far.
    let mut steps: Vec<u32> = h
        .questions(&t)
        .await
        .into_iter()
        .filter_map(|question| question.body.subagent.map(|task| task.steps))
        .collect();
    steps.sort_unstable();
    assert_eq!(steps, [1, 2, 3]);
    child.inner.assert_done();
}
both!(max_steps_bounds_a_chain_of_delegations);

/// Each parked call's closing events appear once: a later run that continues the asking run (the
/// reader of an answer to a question that did not wait) neither announces its sub-agent again
/// nor writes its result again.
async fn a_later_run_that_continues_the_asking_run_does_not_announce_again(backend: Backend) {
    let (parent, child) = providers(
        vec![
            Reply::call(
                "ask_user",
                json!({ "question": "Which year?", "wait": false }),
            )
            .and_call(
                "delegate_task",
                json!({ "agent": RESEARCHER, "task": "Find it." }),
            ),
            Reply::text("The result is in."),
            Reply::text("Noted the year."),
        ],
        vec![Reply::text("found")],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent())
                .tool(ask_user())
                .build()
                .unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let handle = start(&h, &t, "Go.").await;
    let carried = handle.wait().await.unwrap();
    assert_eq!(
        carried.messages.last().unwrap().content,
        "The result is in."
    );
    settled(&h, &t).await;
    let posted = h
        .questions(&t)
        .await
        .into_iter()
        .find(|question| !question.blocking)
        .unwrap();
    let reader = h
        .a()
        .engine
        .answer(
            &t,
            vec![Answer::reply(posted.question_id.clone(), json!("2024"))],
            &minsu(),
        )
        .await
        .unwrap();
    let read = reader.wait().await.unwrap();
    assert_eq!(read.messages.last().unwrap().content, "Noted the year.");
    let runs = h.runs(&t).await;
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[1].continues.as_ref(), Some(&runs[0].run_id));
    assert_eq!(runs[2].continues.as_ref(), Some(&runs[0].run_id));
    let events = h.events(&t).await;
    let told = |run: &RunId| -> Vec<String> {
        event_types_of(&events, run)
            .into_iter()
            .filter(|e| e.starts_with("SUBAGENT") || e == "TOOL_RESULT")
            .collect()
    };
    assert_eq!(
        told(&runs[1].run_id),
        ["SUBAGENT_STARTED", "SUBAGENT_FINISHED", "TOOL_RESULT"]
    );
    assert_empty(&told(&runs[2].run_id));
    assert_eq!(payloads(&events, "SUBAGENT_STARTED").len(), 2);
    child.inner.assert_done();
}
both!(a_later_run_that_continues_the_asking_run_does_not_announce_again);

/// The result's id is the server's: a client cannot send a message under it first, and a
/// message under the child run's bare id leaves the delivery alone.
async fn a_clients_message_cannot_take_the_results_id(backend: Backend) {
    let pause = Pause::new();
    let (parent, child) = providers(
        vec![delegate(RESEARCHER, "Work."), Reply::text("Read it.")],
        vec![Reply::text("the answer").pause_after(0, pause.clone())],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let handle = start(&h, &t, "Go.").await;
    pause.entered().await;
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    let child_id = child_of(&h, &t, &call.tool_call_id).await;
    let refused = h
        .a()
        .engine
        .run(
            ask(&t, LEAD).message(
                Message::user("first!")
                    .id(format!("st-msg-{child_id}"))
                    .author(minsu()),
            ),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument);
    let meanwhile = h
        .a()
        .engine
        .run(
            ask(&t, LEAD).message(
                Message::user("Same id as the child.")
                    .id(child_id.as_str())
                    .author(minsu()),
            ),
        )
        .await
        .unwrap();
    pause.release();
    let result = handle.wait().await.unwrap();
    assert_eq!(result.messages.last().unwrap().content, "Read it.");
    assert_eq!(meanwhile.wait().await.unwrap().messages, result.messages);
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    assert_eq!(
        result_of(&parent.requests_for(LEAD)[1], call.tool_call_id.as_str()),
        "the answer"
    );
    child.inner.assert_done();
}
both!(a_clients_message_cannot_take_the_results_id);

// ---- 15b, 15c, 15g: what the child reads ----

async fn a_conversation_child_reads_the_people_and_answers_before_the_call(backend: Backend) {
    let (lookup, _) = support::tools::counting("lookup");
    let (parent, child) = providers(
        vec![
            Reply::call("lookup", json!({})).reasoning("Let me think."),
            Reply::text("I will check."),
            delegate(RESEARCHER, "Check ACME's 2024 revenue."),
            Reply::text("Checked."),
        ],
        vec![Reply::text("2024: 9 billion")],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent().context(SubagentContext::Conversation))
                .tool(lookup)
                .build()
                .unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let jiyoung = person("jiyoung").name("Jiyoung");
    h.a()
        .engine
        .run(
            ask(&t, LEAD)
                .message(Message::user("Please look into ACME.").author(minsu()))
                .message(Message::user("Also check 2024.").author(jiyoung.clone())),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let mut hidden = Message::user("a hidden note").author(minsu());
    hidden.visible = false;
    let mut cut = Message::assistant("cut off").author(Author::new(LEAD).name("Lead"));
    cut.incomplete = true;
    h.a()
        .engine
        .append(
            &t,
            vec![
                hidden,
                Message::user("for the other agent")
                    .author(minsu())
                    .for_agent("other"),
                cut,
                Message::developer("a developer note"),
            ],
        )
        .await
        .unwrap();
    let result = start(&h, &t, "Delegate now.").await.wait().await.unwrap();
    assert_eq!(result.messages.last().unwrap().content, "Checked.");
    assert_eq!(child_messages(&child), [vec![
        "The conversation this task comes from, copied for background. It is not addressed to you; your task is the message after it.\n\n[Minsu] Please look into ACME.\n\n[Jiyoung] Also check 2024.\n\n[Lead] I will check.\n\n[Minsu] Delegate now.".to_owned(),
        "[Lead] Check ACME's 2024 revenue.".to_owned(),
    ]]);
    // The background is stored with the child, as the developer's message before the task.
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    let child_id = child_of(&h, &t, &call.tool_call_id).await;
    let stored = h.messages(&ExecutionScope::standalone(&child_id)).await;
    assert_eq!(stored[0].message.role, Role::Developer);
    assert_eq!(stored[0].message.author, None);
    assert_eq!(stored[1].message.role, Role::User);
    assert_eq!(
        stored[1].message.author.as_ref().map(Author::id),
        Some(LEAD)
    );
    child.inner.assert_done();
}
both!(a_conversation_child_reads_the_people_and_answers_before_the_call);

async fn a_conversation_child_reads_the_parents_summary_first(backend: Backend) {
    let parent = ScriptedProvider::new()
        .spec(ModelSpec::new().context_window(2_000))
        .script(
            LEAD,
            [
                Reply::text("The summary of the start."),
                delegate(RESEARCHER, "Go on from here."),
                Reply::text("Done."),
            ],
        );
    let child = Named {
        name: "worker",
        inner: ScriptedProvider::new().script(RESEARCHER, [Reply::text("went on")]),
    };
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent().context(SubagentContext::Conversation))
                .build()
                .unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let long: Vec<Message> = (1..=30)
        .map(|i| Message::user(format!("{i}: {}", "가".repeat(100))).author(minsu()))
        .collect();
    h.a().engine.append(&t, long).await.unwrap();
    let result = h
        .a()
        .engine
        .run(ask(&t, LEAD).requested_by(minsu()))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(result.messages.last().unwrap().content, "Done.");
    let firsts = child_messages(&child);
    let background = &firsts[0][0];
    assert!(background.starts_with(
        "The conversation this task comes from, copied for background. It is not addressed to you; your task is the message after it.\n\nThe conversation before this point, summarized:\nThe summary of the start.\n\n[Minsu] 11: "
    ), "{background}");
    assert!(!background.contains("[Minsu] 10: "));
    assert!(background.ends_with(&format!("[Minsu] 30: {}", "가".repeat(100))));
    child.inner.assert_done();
}
both!(a_conversation_child_reads_the_parents_summary_first);

async fn a_child_is_requested_by_whom_the_parent_was(backend: Backend) {
    let (parent, child) = providers(
        vec![delegate(RESEARCHER, "Anyone's."), Reply::text("Done.")],
        vec![Reply::text("ok")],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    // Nobody asked: the parent's run has no requester, and neither has its child, though the
    // child's task is a user message from the lead.
    let handle = h.a().engine.run(ask(&t, LEAD)).await.unwrap();
    handle.wait().await.unwrap();
    assert_eq!(h.run(&handle.run_ref()).await.requested_by, None);
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    let child_run = h
        .run(&child_ref(&child_of(&h, &t, &call.tool_call_id).await))
        .await;
    assert_eq!(child_run.requested_by, None);
    child.inner.assert_done();
}
both!(a_child_is_requested_by_whom_the_parent_was);

/// Archiving or deleting the parent's conversation stops its children too.
async fn archiving_or_deleting_the_conversation_stops_its_children(backend: Backend) {
    for delete in [false, true] {
        let pause = Pause::new();
        let (parent, child) = providers(
            vec![delegate(RESEARCHER, "Work.")],
            vec![Reply::text("never").pause_after(0, pause.clone())],
        );
        let Some(h) = harness(
            backend,
            1,
            &parent,
            &child,
            vec![
                lead(researcher_subagent()).build().unwrap(),
                researcher().build().unwrap(),
            ],
            |setup| setup,
        )
        .await
        else {
            return;
        };
        let t = thread("t");
        let handle = start(&h, &t, "Go.").await;
        pause.entered().await;
        h.wait_status(&handle.run_ref(), RunStatus::Succeeded).await;
        let call = calls_named(&h, &t, "delegate_task").await.remove(0);
        let child_id = child_of(&h, &t, &call.tool_call_id).await;
        let child_run = child_ref(&child_id);
        if delete {
            // The purge fails once, as a process that dies after marking the thread would
            // leave it: the child's scope is still there, and deleting again finishes it.
            h.a().store.fault_next("purge_thread", Fault::Before);
            assert!(h.a().engine.delete_thread(&t).await.is_err());
            let stopped = h.run(&child_run).await;
            assert!(stopped.cancel_requested_at.is_some());
            h.a().engine.delete_thread(&t).await.unwrap();
            // The conversation's purge took its sub-agent's scope with it (core D2).
            let store: &dyn stonetread_core::Store = &*h.a().store;
            assert!(store.run(&child_run).await.unwrap().is_none());
            assert_empty(
                &store
                    .messages(&MessageQuery::new(&child_run.scope))
                    .await
                    .unwrap(),
            );
        } else {
            h.a().engine.archive_thread(&t).await.unwrap();
            h.wait_status(&child_run, RunStatus::Cancelled).await;
            // The parked call is closed with the thread (core K6): the thread is idle, and the
            // parked run's handle returns, stopped.
            let call = calls_named(&h, &t, "delegate_task").await.remove(0);
            assert_eq!(call.status, ToolCallStatus::Cancelled);
            let store: &dyn stonetread_core::Store = &*h.a().store;
            assert!(!store.thread_activity(&t).await.unwrap().subagents_pending);
            assert_eq!(handle.wait().await.unwrap().outcome, Outcome::Cancelled);
            // Its time passes and nothing carries the parent on.
            h.advance(Duration::from_hours(3));
            h.a().tick_sweep().await;
            h.a().tick_sweep().await;
            assert_eq!(h.runs(&t).await.len(), 1);
        }
        pause.release();
        h.overdrawn_ok();
    }
}
both!(archiving_or_deleting_the_conversation_stops_its_children);

/// A run whose thread is archived while it writes a `delegate_task` call parks it closed (core SP3):
/// no child is admitted and the handle returns, stopped.
async fn a_delegate_in_a_thread_archived_meanwhile_starts_no_child(backend: Backend) {
    let pause = Pause::new();
    let (parent, child) = providers(
        vec![delegate(RESEARCHER, "Work.").pause_after(0, pause.clone())],
        Vec::new(),
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let handle = start(&h, &t, "Go.").await;
    pause.entered().await;
    h.a().engine.archive_thread(&t).await.unwrap();
    pause.release();
    assert_eq!(handle.wait().await.unwrap().outcome, Outcome::Cancelled);
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Cancelled);
    let child_id = child_of(&h, &t, &call.tool_call_id).await;
    let store: &dyn stonetread_core::Store = &*h.a().store;
    assert!(store.run(&child_ref(&child_id)).await.unwrap().is_none());
    assert_empty(&child.inner.requests());
}
both!(a_delegate_in_a_thread_archived_meanwhile_starts_no_child);

/// A child stopped while it waits in the queue ends without a finish of its own: its end is
/// delivered all the same.
async fn a_child_stopped_in_the_queue_is_delivered_as_stopped(backend: Backend) {
    let (parent, child) = providers(
        vec![
            delegate(RESEARCHER, "Wait your turn."),
            Reply::text("It never ran."),
        ],
        Vec::new(),
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup.settings(|settings| settings.worker.max_concurrent_runs = 1),
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let handle = start(&h, &t, "Go.").await;
    h.wait_status(&handle.run_ref(), RunStatus::Succeeded).await;
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    let child_id = child_of(&h, &t, &call.tool_call_id).await;
    assert_eq!(h.run(&child_ref(&child_id)).await.status, RunStatus::Queued);
    h.a().engine.cancel(&child_ref(&child_id)).await.unwrap();
    let result = handle.wait().await.unwrap();
    assert_eq!(result.messages.last().unwrap().content, "It never ran.");
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Cancelled);
    assert_eq!(
        result_of(&parent.requests_for(LEAD)[1], call.tool_call_id.as_str()),
        "The sub-agent was stopped before it finished."
    );
    assert_empty(&child.inner.requests());
}
both!(a_child_stopped_in_the_queue_is_delivered_as_stopped);

/// The parent's worker dies after its step is saved and before the call is parked: the taker
/// checks the call again and parks it; one child does the task.
async fn a_parent_that_dies_before_parking_has_its_call_parked_by_the_taker(backend: Backend) {
    let (parent, child) = providers(
        vec![delegate(RESEARCHER, "Find it."), Reply::text("Found.")],
        vec![Reply::text("it")],
    );
    let Some(h) = harness(
        backend,
        2,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let parking = h.a().store.hold_next("park_subagents");
    let handle = start(&h, &t, "Please find it.").await;
    parking.entered().await;
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_ne!(call.status, ToolCallStatus::AwaitingSubagent);
    assert_empty(&h.questions(&t).await);
    h.a().kill();
    h.advance(PAST_THE_LEASE);
    h.b().tick_sweep().await;
    let result = h
        .b()
        .engine
        .run_handle(&handle.run_ref())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(result.messages.last().unwrap().content, "Found.");
    assert_eq!(
        parent.requests_for(LEAD).len(),
        2,
        "the model was not asked again"
    );
    assert_eq!(child_messages(&child), [vec!["[Lead] Find it.".to_owned()]]);
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    parking.release();
    child.inner.assert_done();
}
both!(a_parent_that_dies_before_parking_has_its_call_parked_by_the_taker);

/// A person writes while the sub-agent works: the message is stored and its run waits (core
/// O3: a pending `subagent` question holds back every run of its agent). The last result picks
/// that run to carry the parked run on, and its one model request reads the result and the
/// message together.
async fn a_message_while_the_child_works_waits_and_is_read_with_the_result(backend: Backend) {
    let pause = Pause::new();
    let (parent, child) = providers(
        vec![
            delegate(RESEARCHER, "Work."),
            Reply::text("It is in, and I saw your note."),
        ],
        vec![Reply::text("the answer").pause_after(0, pause.clone())],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let handle = start(&h, &t, "Go.").await;
    pause.entered().await;
    h.wait_status(&handle.run_ref(), RunStatus::Succeeded).await;
    let meanwhile = h
        .a()
        .engine
        .run(ask(&t, LEAD).message(Message::user("Any news?").author(minsu())))
        .await
        .unwrap();
    // Its run waits for the sub-agent, however often the queue looks.
    h.a().tick_sweep().await;
    h.a().tick_sweep().await;
    assert_eq!(h.run(&meanwhile.run_ref()).await.status, RunStatus::Queued);
    assert_eq!(parent.requests_for(LEAD).len(), 1);
    assert!(
        h.messages(&t)
            .await
            .iter()
            .any(|stored| stored.message.content == "Any news?"),
        "the message is stored"
    );
    pause.release();
    let result = meanwhile.wait().await.unwrap();
    assert_eq!(
        result.messages.last().unwrap().content,
        "It is in, and I saw your note."
    );
    // The parked run's handle follows the same run.
    let followed = handle.wait().await.unwrap();
    assert_eq!(followed.messages, result.messages);
    let lead_asked = parent.requests_for(LEAD);
    assert_eq!(lead_asked.len(), 2);
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_eq!(
        result_of(&lead_asked[1], call.tool_call_id.as_str()),
        "the answer"
    );
    assert!(
        texts(&lead_asked[1])
            .iter()
            .any(|text| text == "[Minsu] Any news?"),
        "{:?}",
        texts(&lead_asked[1])
    );
    let runs = h.runs(&t).await;
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[1].run_id, meanwhile.run_id);
    assert_eq!(runs[1].continues.as_ref(), Some(&runs[0].run_id));
    child.inner.assert_done();
}
both!(a_message_while_the_child_works_waits_and_is_read_with_the_result);

/// The parent run fails while its child works (the store refuses its finish, and it is
/// finished again as failed): nothing would carry it on, so its parked call is closed and the
/// child is stopped.
async fn a_parent_that_fails_while_its_child_works_stops_the_child(backend: Backend) {
    let pause = Pause::new();
    let (parent, child) = providers(
        vec![delegate(RESEARCHER, "Work.")],
        vec![Reply::text("never").pause_after(0, pause.clone())],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    // Without a barrier the parent may fail before the worker starts.
    // Cancellation then correctly prevents it from ever reaching the pause.
    let finish = Hold::new();
    h.a().store.fault_next(
        "finish_run",
        Fault::HoldThenRefuse(finish.clone(), ErrorCode::InvalidArgument),
    );
    let handle = start(&h, &t, "Go.").await;
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(finish.entered(), pause.entered());
    })
    .await
    .expect("the parent is finishing while its child is executing");
    finish.release();
    h.wait_status(&handle.run_ref(), RunStatus::Failed).await;
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    let child_id = child_of(&h, &t, &call.tool_call_id).await;
    h.wait_status(&child_ref(&child_id), RunStatus::Cancelled)
        .await;
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Cancelled);
    assert_eq!(h.runs(&t).await.len(), 1, "nothing carries the parent on");
    pause.release();
    h.overdrawn_ok();
}
both!(a_parent_that_fails_while_its_child_works_stops_the_child);

/// E5: a stop that a second engine sends between the step's save and the park (the park is
/// held): the store parks the calls closed (core SP3), so no child is admitted or left running,
/// nothing carries the parent on, `wait` reads it stopped, and the same person's next message
/// starts an ordinary run, not held back by the closed calls.
async fn a_stop_between_the_save_and_the_park_admits_no_child(backend: Backend) {
    let (parent, child) = providers(
        vec![delegate(RESEARCHER, "Work."), Reply::text("Hello again.")],
        vec![],
    );
    let Some(h) = harness(
        backend,
        2,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let park = h.a().store.hold_next("park_subagents");
    let handle = start(&h, &t, "Go.").await;
    park.entered().await;
    // The step is saved; its calls are not parked yet. The other engine stops the run.
    assert_eq!(calls_named(&h, &t, "delegate_task").await.len(), 1);
    h.b().engine.cancel(&handle.run_ref()).await.unwrap();
    park.release();
    let result = handle.wait().await.unwrap();
    assert_eq!(result.outcome, Outcome::Cancelled);
    settled(&h, &t).await;
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Cancelled);
    let question = h.questions(&t).await.remove(0);
    assert_eq!(question.status, QuestionStatus::Cancelled);
    let child_id = question.body.subagent.unwrap().run_id;
    assert!(
        h.base.run(&child_ref(&child_id)).await.unwrap().is_none(),
        "no child is admitted"
    );
    assert_eq!(h.runs(&t).await.len(), 1, "nothing carries the parent on");

    let next = h
        .a()
        .engine
        .run(ask(&t, LEAD).message(Message::user("Hello?").author(minsu())))
        .await
        .unwrap();
    let answered = tokio::time::timeout(Duration::from_secs(5), next.wait())
        .await
        .expect("the next message's run is not held back")
        .unwrap();
    assert_eq!(answered.outcome, Outcome::Succeeded);
    assert_eq!(answered.messages.last().unwrap().content, "Hello again.");
    let runs = h.runs(&t).await;
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[1].run_id, next.run_id);
    assert_eq!(runs[1].continues, None, "an ordinary run");
    assert_eq!(parent.requests_for(LEAD).len(), 2);
    child.inner.assert_done();
}
both!(a_stop_between_the_save_and_the_park_admits_no_child);

/// E4: a stop is idempotent for the children. The first stop closes the parked call but its
/// follow-up fails (the child's own stop, or the read of the questions), so the child works on;
/// the same stop made again stops it. Made once more, it leaves the child that ended alone.
async fn a_stop_made_again_stops_the_child_the_first_one_missed(backend: Backend) {
    for (by_thread, failing) in [
        (false, "cancel"),
        (true, "cancel"),
        (false, "questions"),
        (true, "questions"),
    ] {
        let pause = Pause::new();
        let (parent, child) = providers(
            vec![delegate(RESEARCHER, "Work.")],
            vec![Reply::text("never").pause_after(0, pause.clone())],
        );
        let Some(h) = harness(
            backend,
            1,
            &parent,
            &child,
            vec![
                lead(researcher_subagent()).build().unwrap(),
                researcher().build().unwrap(),
            ],
            |setup| setup,
        )
        .await
        else {
            return;
        };
        let t = thread("t");
        let handle = start(&h, &t, "Go.").await;
        pause.entered().await;
        h.wait_status(&handle.run_ref(), RunStatus::Succeeded).await;
        let call = calls_named(&h, &t, "delegate_task").await.remove(0);
        let child_id = child_of(&h, &t, &call.tool_call_id).await;
        let stop = || async {
            if by_thread {
                h.a().engine.cancel_thread(&t).await.unwrap();
            } else {
                h.a().engine.cancel(&handle.run_ref()).await.unwrap();
            }
        };
        if failing == "cancel" {
            // The stop's own write goes through; the child's stop fails.
            h.a().store.fault_later("cancel", 1, Fault::Before);
        } else {
            h.a().store.fault_always("questions", Fault::Before);
        }
        stop().await;
        let case = format!("by thread: {by_thread}, failing: {failing}");
        assert_eq!(
            calls_named(&h, &t, "delegate_task").await[0].status,
            ToolCallStatus::Cancelled,
            "{case}"
        );
        assert_eq!(
            h.run(&child_ref(&child_id)).await.status,
            RunStatus::Running,
            "{case}: the first stop missed the child"
        );
        h.a().store.heal();
        stop().await;
        h.wait_status(&child_ref(&child_id), RunStatus::Cancelled)
            .await;
        // The child's own end applies its stop once more (as any stopped run's does); let it
        // land before counting.
        let names_child = |calls: &[Call]| {
            calls
                .iter()
                .filter(|call| call.ok && call.runs.iter().any(|(run, _)| run.run_id == child_id))
                .count()
        };
        wait_until("the child's end to apply its stop", || async {
            names_child(&h.a().store.calls_of("cancel")) >= 2
        })
        .await;
        // Once more: the child that ended is not asked to stop again.
        let before = h.a().store.calls_of("cancel").len();
        stop().await;
        let cancels = h.a().store.calls_of("cancel");
        assert_eq!(
            cancels.len(),
            before + 1,
            "{case}: the stop's own write alone"
        );
        assert!(
            cancels[before..]
                .iter()
                .flat_map(|call| call.runs.iter())
                .all(|(run, _)| run.run_id != child_id),
            "{case}"
        );
        let result = handle.wait().await.unwrap();
        assert_eq!(result.outcome, Outcome::Cancelled, "{case}");
        pause.release();
        h.overdrawn_ok();
    }
}
both!(a_stop_made_again_stops_the_child_the_first_one_missed);

/// E7: `delegate_task`'s arguments are checked against its declared schema, as any tool's are,
/// before the sub-agent is named: a `task` that is not text and a property the schema does not
/// have fail the call as invalid arguments, and no child is started.
async fn delegate_arguments_off_its_schema_fail_the_call(backend: Backend) {
    let (parent, child) = providers(
        vec![
            Reply::call(
                "delegate_task",
                json!({ "agent": RESEARCHER, "task": 5, "x": 1 }),
            ),
            Reply::text("It did not run."),
        ],
        vec![],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let result = start(&h, &t, "Go.").await.wait().await.unwrap();
    assert_eq!(result.messages.last().unwrap().content, "It did not run.");
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Failed);
    let content = result_of(&parent.requests_for(LEAD)[1], call.tool_call_id.as_str());
    assert!(
        content.starts_with("The arguments are not valid JSON ("),
        "{content}"
    );
    assert_empty(&h.questions(&t).await);
    assert_eq!(h.runs(&t).await.len(), 1);
    child.inner.assert_done();
}
both!(delegate_arguments_off_its_schema_fail_the_call);

// ---- Admission, early results and the parent’s terminal status ----

async fn deadline_before_sweep(backend: Backend) {
    let pause = Pause::new();
    let (parent, child) = providers(
        vec![
            delegate(RESEARCHER, "Slow work."),
            Reply::text("Gave up on it."),
        ],
        vec![Reply::text("too late").pause_after(0, pause.clone())],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent().timeout(Duration::from_secs(5)))
                .build()
                .unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let handle = start(&h, &t, "Go.").await;
    pause.entered().await;
    h.advance(Duration::from_secs(6));
    pause.release();
    h.wait_status(&handle.run_ref(), RunStatus::Succeeded).await;
    wait_until("late result delivered", || async {
        !h.a().store.inputs().is_empty()
    })
    .await;
    let result = handle.wait().await.unwrap();
    assert_eq!(result.messages.last().unwrap().content, "Gave up on it.");
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    assert_eq!(
        call.status,
        ToolCallStatus::Expired,
        "deadline 5 s, answer after 6 s, before next sweep"
    );
}
both!(deadline_before_sweep);

async fn archive_after_approval_closes_continuation(backend: Backend) {
    let pause = Pause::new();
    let (mail, sent) = support::tools::send_mail();
    let (parent, child) = providers(
        vec![
            delegate(RESEARCHER, "Draft it.").and_call(
                "send_mail",
                json!({ "to": "kim", "subject": "s", "body": "b" }),
            ),
            Reply::text("Mailed and drafted."),
        ],
        vec![Reply::text("the draft").pause_after(0, pause.clone())],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).tool(mail).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let handle = start(&h, &t, "Go.").await;
    // `wait` returns at once with the approval, while the child still works.
    let result = handle.wait().await.unwrap();
    let asks = interrupts(&result);
    let carrier = h
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    // The carrier waits for the sub-agent (core O3).
    h.a().tick_sweep().await;
    assert_eq!(h.run(&carrier.run_ref()).await.status, RunStatus::Queued);
    assert_eq!(sent.get(), 0);
    h.overdrawn_ok();
    h.a().engine.archive_thread(&t).await.unwrap();
    h.a().tick_sweep().await;
    pause.release();
    assert_eq!(h.run(&carrier.run_ref()).await.status, RunStatus::Cancelled);
    assert_eq!(handle.wait().await.unwrap().outcome, Outcome::Cancelled);
    assert_eq!(carrier.wait().await.unwrap().outcome, Outcome::Cancelled);
    assert_eq!(sent.get(), 0);
}
both!(archive_after_approval_closes_continuation);

async fn failed_parent_has_no_continuation(backend: Backend) {
    let hold = Hold::new();
    let (lookup, _) = support::tools::held("lookup", &hold);
    let (parent, child) = providers(
        vec![
            delegate(RESEARCHER, "Look it up.").and_call("lookup", json!({})),
            Reply::text("Both are back."),
        ],
        vec![Reply::text("child answer")],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).tool(lookup).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let handle = start(&h, &t, "Go.").await;
    hold.entered().await;
    wait_until("subagent result", || async {
        calls_named(&h, &t, "delegate_task").await[0].status == ToolCallStatus::Succeeded
    })
    .await;
    h.a()
        .store
        .fault_next("finish_run", Fault::Refuse(ErrorCode::InvalidArgument));
    hold.release();
    h.overdrawn_ok();
    let first = handle.wait().await.unwrap();
    h.a().tick_sweep().await;
    settled(&h, &t).await;
    assert!(matches!(first.outcome, Outcome::Failed(_)));
    assert_eq!(
        parent.requests_for(LEAD).len(),
        1,
        "additional model request after parent failure"
    );
}
both!(failed_parent_has_no_continuation);

async fn archive_between_check_and_admission(backend: Backend) {
    let (side_effect, count) = support::tools::counting("count");
    let (parent, child) = providers(
        vec![delegate(RESEARCHER, "Work.")],
        vec![Reply::call("count", json!({})), Reply::text("Done.")],
    );
    let Some(h) = harness(
        backend,
        2,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().tool(side_effect).build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let admitting = Hold::new();
    h.a()
        .store
        .fault_later("request_run", 1, Fault::Hold(admitting.clone()));
    let handle = start(&h, &t, "Request").await;
    admitting.entered().await;
    h.b().engine.archive_thread(&t).await.unwrap();
    assert_eq!(h.questions(&t).await[0].status, QuestionStatus::Cancelled);
    let child_id = h.questions(&t).await[0]
        .body
        .subagent
        .as_ref()
        .unwrap()
        .run_id
        .clone();
    admitting.release();
    assert_eq!(handle.wait().await.unwrap().outcome, Outcome::Cancelled);
    assert!(h.base.run(&child_ref(&child_id)).await.unwrap().is_none());
    assert_empty(&child.inner.requests());
    assert_eq!(count.get(), 0);
}
both!(archive_between_check_and_admission);

mod delegation_lifecycle {
    use super::*;

    async fn original_cancel_stops_continuation(backend: Backend) {
        let pause = Pause::new();
        let (parent, child) = providers(
            vec![
                delegate(RESEARCHER, "One."),
                delegate(RESEARCHER, "Two."),
                Reply::text("Should stop").pause_after(0, pause.clone()),
            ],
            vec![Reply::text("1"), Reply::text("2")],
        );
        let Some(h) = harness(
            backend,
            1,
            &parent,
            &child,
            vec![
                lead(researcher_subagent()).build().unwrap(),
                researcher().build().unwrap(),
            ],
            |setup| setup,
        )
        .await
        else {
            return;
        };
        h.overdrawn_ok();
        let t = thread("t");
        let handle = start(&h, &t, "Start").await;
        pause.entered().await;
        assert_eq!(h.runs(&t).await.len(), 3);
        h.a().engine.cancel(&handle.run_ref()).await.unwrap();
        h.wait_status(
            &h.runs(&t).await.last().unwrap().run_ref(),
            RunStatus::Cancelled,
        )
        .await;
        pause.release();
        assert_eq!(handle.wait().await.unwrap().outcome, Outcome::Cancelled);
    }
    both!(original_cancel_stops_continuation);

    async fn queued_cancel_delivery_retries(backend: Backend) {
        let (parent, child) = providers(
            vec![
                delegate(RESEARCHER, "Wait your turn."),
                Reply::text("It never ran."),
            ],
            Vec::new(),
        );
        let Some(h) = harness(
            backend,
            2,
            &parent,
            &child,
            vec![
                lead(researcher_subagent()).build().unwrap(),
                researcher().build().unwrap(),
            ],
            |setup| setup.settings(|settings| settings.worker.max_concurrent_runs = 1),
        )
        .await
        else {
            return;
        };
        let t = thread("t");
        let handle = start(&h, &t, "Go.").await;
        h.wait_status(&handle.run_ref(), RunStatus::Succeeded).await;
        let call = calls_named(&h, &t, "delegate_task").await.remove(0);
        let child_id = child_of(&h, &t, &call.tool_call_id).await;
        assert_eq!(h.run(&child_ref(&child_id)).await.status, RunStatus::Queued);
        h.a().store.fault_next("record_input", Fault::Before);
        h.a().engine.cancel(&child_ref(&child_id)).await.unwrap();
        wait_until("the failed delivery to schedule a retry", || async {
            h.a().store.count("observer_failed") == 1
        })
        .await;
        assert_eq!(
            h.run(&child_ref(&child_id)).await.status,
            RunStatus::Cancelled
        );
        // A repeated stop must not add another row. Another process can finish the delivery.
        h.a().engine.cancel(&child_ref(&child_id)).await.unwrap();
        h.a().kill();
        h.advance(Duration::from_secs(2));
        h.b().tick_sweep().await;
        let call = calls_named(&h, &t, "delegate_task").await.remove(0);
        assert_eq!(call.status, ToolCallStatus::Cancelled);
        let handle = h.b().engine.run_handle(&handle.run_ref()).await.unwrap();
        assert_eq!(handle.wait().await.unwrap().text(), "It never ran.");
        assert_eq!(h.runs(&t).await.len(), 2);
        assert_empty(&child.inner.requests());
    }
    both!(queued_cancel_delivery_retries);

    async fn conversation_stops_at_the_parent_model_input(backend: Backend) {
        let pause = Pause::new();
        let (parent, child) = providers(
            vec![
                delegate(RESEARCHER, "Look it up.").pause_after(0, pause.clone()),
                Reply::text("Done."),
            ],
            vec![Reply::text("Found.")],
        );
        let Some(h) = harness(
            backend,
            1,
            &parent,
            &child,
            vec![
                lead(researcher_subagent().context(SubagentContext::Conversation))
                    .read_messages_while_running(false)
                    .build()
                    .unwrap(),
                researcher().build().unwrap(),
            ],
            |setup| setup,
        )
        .await
        else {
            return;
        };
        let t = thread("t");
        let handle = start(&h, &t, "Original request").await;
        pause.entered().await;
        h.a()
            .engine
            .append(&t, vec![Message::user("Later note").author(minsu())])
            .await
            .unwrap();
        pause.release();
        handle.wait().await.unwrap();
        let parent_input = texts(&parent.requests_for(LEAD)[0]);
        let child_input = child_messages(&child);
        assert!(!parent_input.iter().any(|s| s.contains("Later note")));
        assert!(
            child_input[0]
                .iter()
                .any(|s| s.contains("Original request"))
        );
        assert!(!child_input[0].iter().any(|s| s.contains("Later note")));
    }
    both!(conversation_stops_at_the_parent_model_input);
}

/// SP1: losing the acknowledgment does not duplicate a parked question, its
/// start event or the child. The writer retries with the original fence.
async fn lost_park_ack_does_not_repeat_the_handoff(backend: Backend) {
    let (parent, child) = providers(
        vec![delegate(RESEARCHER, "Verify."), Reply::text("Done.")],
        vec![Reply::text("Verified.")],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent()).build().unwrap(),
            researcher().build().unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    h.a().store.fault_next("park_subagents", Fault::AfterCommit);
    let handle = start(&h, &t, "Review.").await;
    let result = tokio::time::timeout(Duration::from_secs(15), handle.wait())
        .await
        .expect("the child reports to its parent after a lost park acknowledgment")
        .unwrap();
    assert_eq!(result.messages.last().unwrap().content, "Done.");
    let writes = h.a().store.calls_of("park_subagents");
    assert_eq!(writes.len(), 2);
    assert_eq!(writes[0].runs, writes[1].runs);
    assert_eq!(h.questions(&t).await.len(), 1);
    assert_eq!(child.inner.requests_for(RESEARCHER).len(), 1);
    assert_eq!(parent.requests_for(LEAD).len(), 2);
    assert_eq!(h.runs(&t).await.len(), 2);
    let events = h.events(&t).await;
    let first = event_types_of(&events, &handle.run_id);
    assert_eq!(
        first
            .iter()
            .filter(|x| x.as_str() == "SUBAGENT_STARTED")
            .count(),
        1
    );
    let calls = calls_named(&h, &t, "delegate_task").await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].status, ToolCallStatus::Succeeded);
    assert_eq!(
        result_of(
            &parent.requests_for(LEAD)[1],
            calls[0].tool_call_id.as_str()
        ),
        "Verified."
    );
    child.inner.assert_done();
}
both!(lost_park_ack_does_not_repeat_the_handoff);

both!(a_child_uses_only_its_own_skill_grant_in_the_parent_thread);
async fn a_child_uses_only_its_own_skill_grant_in_the_parent_thread(backend: Backend) {
    use stonetread_core::{Approval, Skill, ThreadId};
    let skill = |name: &str| {
        Skill::builder(name)
            .description("Notes")
            .body(format!("private-{name}"))
            .approval(Approval::new().remember_by_name())
            .build()
    };
    let (parent, child) = providers(
        vec![delegate(RESEARCHER, "Read both."), Reply::text("done")],
        vec![
            Reply::call("read_skill", json!({"name":"selected"}))
                .and_call("read_skill", json!({"name":"shared"})),
            Reply::text("Only shared."),
        ],
    );
    let Some(h) = harness(
        backend,
        1,
        &parent,
        &child,
        vec![
            lead(researcher_subagent())
                .skill(skill("selected"))
                .build()
                .unwrap(),
            researcher()
                .skills([skill("selected"), skill("shared")])
                .build()
                .unwrap(),
        ],
        |setup| setup,
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    h.a()
        .engine
        .append(&t, vec![Message::user("Hi").author(minsu())])
        .await
        .unwrap();
    for (agent, name) in [(LEAD, "selected"), (RESEARCHER, "shared")] {
        h.a()
            .engine
            .grant(
                NewGrant::new(agent, format!("skill.{name}"))
                    .requested_by(minsu())
                    .thread(&ThreadId::from("t"))
                    .granted_by(minsu()),
            )
            .await
            .unwrap();
    }
    let run = h
        .a()
        .engine
        .run(
            ask(&t, LEAD)
                .skill("selected")
                .message(Message::user("Read.").author(minsu())),
        )
        .await
        .unwrap();
    assert_eq!(run.wait().await.unwrap().outcome, Outcome::Succeeded);
    let requests = child.inner.requests_for(RESEARCHER);
    assert!(!requests[0].instructions().contains("private-selected"));
    let read = results(&requests[1]);
    assert!(read[0].1.contains("sub-agent cannot ask"));
    assert!(!read[0].1.contains("private-selected"));
    assert!(read[1].1.contains("private-shared"));
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    let child_id = child_of(&h, &t, &call.tool_call_id).await;
    assert_empty(&h.questions(&ExecutionScope::standalone(&child_id)).await);
}

async fn approval_engine(h: &Harness, parts: &Parts) -> stonetread_engine::Engine {
    parts
        .apply(
            stonetread_engine::Engine::builder()
                .store(h.base.clone())
                .translator(h.translator.clone())
                .clock(h.clock.clone())
                .delegated_approvals(true)
                .settings(stonetread_engine::EngineSettings {
                    worker: stonetread_engine::WorkerSettings {
                        lease_duration: Duration::from_hours(1),
                        flush_interval: Duration::from_millis(2),
                        ..stonetread_engine::WorkerSettings::default()
                    },

                    ..stonetread_engine::EngineSettings::default()
                }),
        )
        .start()
        .await
        .unwrap()
}

/// A second request by the same person can surface the pending question.
/// The real result arrives after the carrier of the child's answer fails.
async fn a_child_approval_keeps_its_requester_and_delivers_the_final_error(backend: Backend) {
    let Some(h) = Harness::on(backend, 0).await else {
        return;
    };
    let (mail, sent) = support::tools::send_mail();
    let (parent, child) = providers(
        vec![
            delegate(RESEARCHER, "Send it."),
            Reply::text("The model failed."),
        ],
        vec![
            Reply::call("send_mail", json!({"to":"kim", "subject":"s", "body":"b"})),
            Reply::fails(model_down()),
        ],
    );
    let engine = approval_engine(
        &h,
        &parts(
            &parent,
            &child,
            vec![
                lead(researcher_subagent()).build().unwrap(),
                researcher().tool(mail).build().unwrap(),
            ],
        ),
    )
    .await;
    let t = thread("delegate-approval");
    let request = |by: Author| ask(&t, LEAD).message(Message::user("Send.").author(by));
    let first = engine.run(request(minsu())).await.unwrap();
    let pending = tokio::time::timeout(PATIENCE, first.wait())
        .await
        .unwrap()
        .unwrap();
    let questions = interrupts(&pending);
    assert_eq!(pending.pending_questions, questions);
    assert_eq!(questions.len(), 1);
    let q = &questions[0];
    let root = q.origin.subagent.clone().unwrap();
    assert_eq!(
        q.origin.path,
        [AgentKey::from(LEAD), AgentKey::from(RESEARCHER)]
    );
    assert_eq!(q.run_id, root);
    assert_eq!(q.requested_by, Some(minsu()));
    assert_eq!(sent.get(), 0);
    let offered = &parent.requests_for(LEAD)[0].request.tools;
    let description = &offered
        .iter()
        .find(|tool| tool.name == "delegate_task")
        .unwrap()
        .description;
    assert!(description.contains("when you have the tool yourself"));
    let other = engine.run(request(person("other"))).await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), other.wait())
            .await
            .is_err()
    );
    engine.cancel(&other.run_ref()).await.unwrap();
    let same = engine.run(request(minsu())).await.unwrap();
    let again = tokio::time::timeout(PATIENCE, same.wait())
        .await
        .unwrap()
        .unwrap();
    assert_empty(&again.messages);
    assert_eq!(interrupts(&again), questions);

    let resumed = engine
        .answer(&t, vec![Answer::approve(q.id.clone())], &minsu())
        .await
        .unwrap();
    assert_eq!(resumed.run_ref(), first.run_ref());
    let done = tokio::time::timeout(PATIENCE, resumed.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done.text(), "The model failed.");
    assert_eq!(sent.get(), 1);
    let events = payloads(&h.events(&t).await, "SUBAGENT_FINISHED");
    let finish = events.last().unwrap();
    assert_eq!(finish["end"]["code"], ErrorCode::ModelFailed.as_str());
    let call = calls_named(&h, &t, "delegate_task").await.remove(0);
    let result = h
        .messages(&t)
        .await
        .into_iter()
        .find(|m| Some(m.seq) == call.result_seq)
        .unwrap();
    assert_eq!(result.message.id.as_str(), format!("st-msg-{root}"));
    assert_eq!(h.runs(&ExecutionScope::standalone(&root)).await.len(), 2);
    parent.assert_done();
    child.inner.assert_done();
    engine.shutdown().await;
}
both!(a_child_approval_keeps_its_requester_and_delivers_the_final_error);

/// Closing the parent while the approved call is being rechecked must
/// suppress the call even before the next lease or expiry sweep.
async fn a_child_rechecks_the_parent_after_an_approval_gate(backend: Backend) {
    let Some(h) = Harness::on(backend, 0).await else {
        return;
    };
    for expired in [false, true] {
        let (mail, sent) = support::tools::send_mail();
        let mut replies = vec![delegate(RESEARCHER, "Send mail")];
        if expired {
            replies.push(Reply::text("The deadline passed."));
        }
        let (parent, child) = providers(
            replies,
            vec![Reply::call(
                "send_mail",
                json!({"to":"kim", "subject":"s", "body":"b"}),
            )],
        );
        let paused = Hold::new();
        let check = paused.clone();
        let parts = parts(
            &parent,
            &child,
            vec![
                lead(researcher_subagent().timeout(Duration::from_mins(5)))
                    .build()
                    .unwrap(),
                researcher().tool(mail).build().unwrap(),
            ],
        )
        .async_gate(Arc::new(move |_, cx| {
            let check = check.clone();
            Box::pin(async move {
                if cx.approved_by().is_some() {
                    check.wait().await;
                }
                Ok(stonetread_core::PermissionDecision::Open)
            })
        }));
        let engine = approval_engine(&h, &parts).await;
        let t = thread(if expired { "expired" } else { "cancelled" });
        let first = engine
            .run(ask(&t, LEAD).message(Message::user("Send.").author(minsu())))
            .await
            .unwrap();
        let pending = tokio::time::timeout(PATIENCE, first.wait())
            .await
            .unwrap()
            .unwrap();
        let q = interrupts(&pending).remove(0);
        let child_scope = ExecutionScope::standalone(&q.run_id);
        engine
            .answer(&t, vec![Answer::approve(q.id)], &minsu())
            .await
            .unwrap();
        paused.entered().await;
        if expired {
            h.advance(Duration::from_secs(301));
        } else {
            engine.cancel(&first.run_ref()).await.unwrap();
        }
        paused.release();
        let done = tokio::time::timeout(PATIENCE, first.wait())
            .await
            .unwrap()
            .unwrap();
        if expired {
            assert_eq!(done.text(), "The deadline passed.");
            assert_eq!(
                calls_named(&h, &t, "delegate_task").await[0].status,
                ToolCallStatus::Expired
            );
        } else {
            assert_eq!(done.outcome, Outcome::Cancelled);
        }
        wait_until(
            "the interrupted child and its continuation settled",
            || async {
                h.runs(&child_scope)
                    .await
                    .iter()
                    .all(|run| run.status.is_finished())
            },
        )
        .await;
        assert_eq!(sent.get(), 0);
        assert!(
            h.calls(&child_scope)
                .await
                .iter()
                .all(|call| call.started_at.is_none())
        );
        parent.assert_done();
        child.inner.assert_done();
        engine.shutdown().await;
    }
}
both!(a_child_rechecks_the_parent_after_an_approval_gate);
