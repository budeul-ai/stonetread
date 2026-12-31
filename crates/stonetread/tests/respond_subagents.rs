//! The response to one AG-UI 1.0 request (`Runtime::respond` without a cursor) follows the work
//! to its answer when the run parks `delegate_task` calls (docs/design/subagents.md "AG-UI"): the
//! stream stays open while the sub-agents work and goes on with the run that reads their
//! results, one run on the wire in which each sub-agent is started once and ended once. Every
//! stream passes the AG-UI verifier, over both Store implementations.
//!
//! Lint allowances for the tests: `clippy::unwrap_used`, `clippy::too_many_lines`.

#![allow(clippy::unwrap_used, clippy::too_many_lines)]

mod support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use stonetread::agui::{Event, RunAgentInput, StreamCheck};
use stonetread::prelude::*;
use stonetread::store::{QuestionQuery, RunQuery, ToolCallQuery};
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use stonetread::{ExecutionScope, RunStatus, Subscription};
use stonetread::{Store, ToolCallStatus, agui::Frame};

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
                .subagent(Subagent::new("reviewer").description("Reads a draft."))
                .build()
                .unwrap(),
        )
        .agent(agent("researcher").build().unwrap())
        .agent(agent("reviewer").build().unwrap())
        .build()
        .await
        .unwrap()
}

fn delegate(to: &str, task: &str) -> Reply {
    Reply::call("delegate_task", json!({ "agent": to, "task": task }))
}

fn sam() -> Author {
    Author::user("sam")
}

/// An AG-UI 1.0 request without a cursor: `respond` answers it with its own run.
#[allow(clippy::needless_pass_by_value)]
fn post(
    thread: &ThreadId,
    id: &str,
    messages: Value,
    resume: Value,
    tools: Value,
) -> RunAgentInput {
    let body = json!({
        "protocolVersion": "1.0", "threadId": thread.as_str(), "runId": id, "state": {},
        "messages": messages, "tools": tools, "context": [], "forwardedProps": {},
        "resume": resume,
    });
    stonetread::agui::decode(body.to_string().as_bytes()).unwrap()
}

fn user(id: &str, text: &str) -> Value {
    json!({ "id": id, "role": "user", "content": text })
}

/// The whole response, read in a task of its own (10 s at most), so the test can act while it
/// is open.
fn read(mut stream: Subscription) -> tokio::task::JoinHandle<Vec<Frame>> {
    tokio::spawn(async move {
        tokio::time::timeout(Duration::from_secs(10), async {
            let mut frames = Vec::new();
            while let Some(frame) = stream.next().await {
                frames.push(frame.unwrap());
            }
            frames
        })
        .await
        .expect("the response ended within 10 s")
    })
}

async fn respond(rt: &Runtime, thread: &ThreadId, request: &RunAgentInput) -> Vec<Frame> {
    read(
        rt.respond(thread, "lead", request, &sam(), None)
            .await
            .unwrap(),
    )
    .await
    .unwrap()
}

fn as_json(event: &Event) -> Value {
    serde_json::to_value(event).unwrap()
}

fn kind(event: &Event) -> String {
    as_json(event)["type"].as_str().unwrap().to_owned()
}

/// The response passes the AG-UI verifier as a client that held `history`, and ends between
/// runs; it is one run on the wire.
fn verified(history: &[stonetread::agui::Message], frames: &[Frame]) {
    let mut check = StreamCheck::new(history);
    for frame in frames {
        check.observe(&frame.known_event()).unwrap_or_else(|error| {
            panic!(
                "{error}\nstream: {:?}",
                frames
                    .iter()
                    .map(|f| kind(&f.known_event()))
                    .collect::<Vec<_>>()
            )
        });
    }
    check.finish(false).unwrap();
    let starts = frames
        .iter()
        .filter(|frame| matches!(frame.known_event(), Event::RunStarted(_)))
        .count();
    assert_eq!(starts, 1, "one run on the wire");
}

/// How the response ended: its `RUN_FINISHED`'s outcome type.
fn outcome(frames: &[Frame]) -> String {
    let last = frames
        .last()
        .map(|frame| as_json(&frame.known_event()))
        .unwrap();
    assert_eq!(last["type"], "RUN_FINISHED", "{last}");
    last["outcome"]["type"].as_str().unwrap().to_owned()
}

/// Each sub-agent's events, by child run, in order: `STARTED`, then `FINISHED:<outcome>` or
/// `ERROR:<code>`.
fn subagents(frames: &[Frame]) -> BTreeMap<String, Vec<String>> {
    let mut told: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for frame in frames {
        let event = as_json(&frame.known_event());
        let said = match event["type"].as_str().unwrap() {
            "SUBAGENT_STARTED" => "STARTED".to_owned(),
            "SUBAGENT_FINISHED" => format!(
                "FINISHED:{}",
                event["outcome"]["type"].as_str().unwrap_or("success")
            ),
            "SUBAGENT_ERROR" => format!("ERROR:{}", event["code"].as_str().unwrap_or("")),
            _ => continue,
        };
        told.entry(event["subagentRunId"].as_str().unwrap().to_owned())
            .or_default()
            .push(said);
    }
    told
}

/// The `TOOL_CALL_RESULT`s of the response, by call: how many, and the last content.
fn results(frames: &[Frame]) -> BTreeMap<String, (usize, String)> {
    let mut found: BTreeMap<String, (usize, String)> = BTreeMap::new();
    for frame in frames {
        let event = as_json(&frame.known_event());
        if event["type"] == "TOOL_CALL_RESULT" {
            let entry = found
                .entry(event["toolCallId"].as_str().unwrap().to_owned())
                .or_default();
            entry.0 += 1;
            event["content"].as_str().unwrap().clone_into(&mut entry.1);
        }
    }
    found
}

fn text(frames: &[Frame]) -> String {
    frames
        .iter()
        .filter_map(|frame| match &frame.known_event() {
            Event::TextMessageContent(content) => Some(content.delta.clone()),
            _ => None,
        })
        .collect()
}

async fn delegate_calls(store: &Arc<dyn Store>, thread: &ThreadId) -> Vec<String> {
    store
        .tool_calls(&ToolCallQuery::new(thread))
        .await
        .unwrap()
        .into_iter()
        .filter(|call| call.name == "delegate_task")
        .map(|call| call.tool_call_id.to_string())
        .collect()
}

async fn runs(store: &Arc<dyn Store>, thread: &ThreadId) -> Vec<stonetread::store::RunRecord> {
    store.runs(&RunQuery::new(thread)).await.unwrap()
}

/// What a client holds of the conversation now, as the snapshot gives it.
async fn held(rt: &Runtime, thread: &ThreadId) -> Vec<stonetread::agui::Message> {
    let snapshot = serde_json::to_value(rt.snapshot(thread).await.unwrap()).unwrap();
    serde_json::from_value(snapshot["messages"].clone()).unwrap()
}

/// Waits until the lead's first run has ended `succeeded` with its calls parked.
async fn parked(store: &Arc<dyn Store>, thread: &ThreadId) -> RunRef {
    support::wait_until("the lead's run to park its calls", || async {
        let questions = store.questions(&QuestionQuery::new(thread)).await.unwrap();
        !questions.is_empty()
            && runs(store, thread)
                .await
                .first()
                .is_some_and(|run| run.status == RunStatus::Succeeded)
    })
    .await;
    runs(store, thread).await[0].run_ref()
}

// ---- One sub-agent ----

/// The response stays open while the sub-agent works, and goes on with the run that reads its
/// result: the call's result and the answer are in it. Read again after everything finished,
/// from the stored history and from a history pruned away, it passes the verifier too.
async fn one_sub_agent_and_the_response_read_again(store: Arc<dyn Store>) {
    let thread = ThreadId::generate();
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [delegate("researcher", "Find it."), Reply::text("It is X.")],
        )
        .script(
            "researcher",
            [Reply::text("X, from the report.").pause_after(0, pause.clone())],
        );
    let rt = host(store.clone(), &model).await;
    let request = post(
        &thread,
        "req-1",
        json!([user("m1", "What is it?")]),
        json!([]),
        json!([]),
    );
    let reader = read(
        rt.respond(&thread, "lead", &request, &sam(), None)
            .await
            .unwrap(),
    );
    pause.entered().await;
    parked(&store, &thread).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !reader.is_finished(),
        "the response waits for the sub-agent"
    );
    pause.release();
    let frames = reader.await.unwrap();
    verified(&[], &frames);
    assert_eq!(outcome(&frames), "success");
    let told = subagents(&frames);
    assert_eq!(told.len(), 1);
    assert_eq!(
        told.values().next().unwrap(),
        &["STARTED", "FINISHED:success"]
    );
    let call = delegate_calls(&store, &thread).await.remove(0);
    assert_eq!(
        results(&frames)[&call],
        (1, "X, from the report.".to_owned())
    );
    assert_eq!(text(&frames), "It is X.");

    // The same request again (a retry): the response is read from the stored history.
    let again = respond(&rt, &thread, &request).await;
    verified(&[], &again);
    assert_eq!(outcome(&again), "success");
    assert_eq!(subagents(&again), told);
    assert_eq!(results(&again)[&call].0, 1);
    assert_eq!(text(&again), "It is X.");

    // With the history pruned away, the response restores the messages and still passes.
    store
        .prune_events(&ExecutionScope::from(&thread), Duration::ZERO, 10_000)
        .await
        .unwrap();
    let restored = respond(&rt, &thread, &request).await;
    verified(&[], &restored);
    assert_eq!(outcome(&restored), "success");
    let snapshot = restored
        .iter()
        .rev()
        .find_map(|frame| match &frame.known_event() {
            Event::MessagesSnapshot(snapshot) => {
                Some(as_json(&Event::MessagesSnapshot(snapshot.clone())))
            }
            _ => None,
        })
        .expect("a restored response has a snapshot");
    assert!(
        snapshot.to_string().contains("It is X."),
        "the restored messages hold the answer: {snapshot}"
    );
    assert!(
        snapshot["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|msg| msg["role"] == "tool"
                && msg["toolCallId"] == call
                && msg["content"] == "X, from the report."),
        "missing child result {snapshot}"
    );
    assert_eq!(model.requests_for("lead").len(), 2);
    model.assert_done();
    rt.shutdown().await;
}

// ---- Two sub-agents, the second to start finishing first ----

async fn two_sub_agents_finishing_in_the_other_order(store: Arc<dyn Store>) {
    let thread = ThreadId::generate();
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                delegate("researcher", "Find it.").and_call(
                    "delegate_task",
                    json!({ "agent": "reviewer", "task": "Read it." }),
                ),
                Reply::text("Both are in."),
            ],
        )
        .script(
            "researcher",
            [Reply::text("found").pause_after(0, pause.clone())],
        )
        .script("reviewer", [Reply::text("read")]);
    let rt = host(store.clone(), &model).await;
    let request = post(
        &thread,
        "req-2",
        json!([user("m1", "Go.")]),
        json!([]),
        json!([]),
    );
    let reader = read(
        rt.respond(&thread, "lead", &request, &sam(), None)
            .await
            .unwrap(),
    );
    pause.entered().await;
    support::wait_until("the reviewer's result", || async {
        store
            .tool_calls(&ToolCallQuery::new(&thread))
            .await
            .unwrap()
            .iter()
            .any(|call| call.status == ToolCallStatus::Succeeded)
    })
    .await;
    assert!(!reader.is_finished(), "one sub-agent still works");
    pause.release();
    let frames = reader.await.unwrap();
    verified(&[], &frames);
    assert_eq!(outcome(&frames), "success");
    let told = subagents(&frames);
    assert_eq!(told.len(), 2);
    for story in told.values() {
        assert_eq!(story, &["STARTED", "FINISHED:success"]);
    }
    let found = results(&frames);
    let calls = delegate_calls(&store, &thread).await;
    assert_eq!(calls.len(), 2);
    let mut contents: Vec<&str> = calls
        .iter()
        .map(|call| {
            assert_eq!(found[call].0, 1, "one result for {call}");
            found[call].1.as_str()
        })
        .collect();
    contents.sort_unstable();
    assert_eq!(contents, ["found", "read"]);
    assert_eq!(text(&frames), "Both are in.");
    model.assert_done();
    rt.shutdown().await;
}

// ---- A chain of two delegations ----

async fn a_chain_of_two_delegations(store: Arc<dyn Store>) {
    let thread = ThreadId::generate();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                delegate("researcher", "One."),
                delegate("researcher", "Two."),
                Reply::text("Both rounds done."),
            ],
        )
        .script("researcher", [Reply::text("1"), Reply::text("2")]);
    let rt = host(store.clone(), &model).await;
    let request = post(
        &thread,
        "req-3",
        json!([user("m1", "Go on.")]),
        json!([]),
        json!([]),
    );
    let frames = respond(&rt, &thread, &request).await;
    verified(&[], &frames);
    assert_eq!(outcome(&frames), "success");
    let told = subagents(&frames);
    assert_eq!(told.len(), 2, "two sub-agents, one per round");
    for story in told.values() {
        assert_eq!(story, &["STARTED", "FINISHED:success"]);
    }
    let found = results(&frames);
    for call in delegate_calls(&store, &thread).await {
        assert_eq!(found[&call].0, 1);
    }
    assert_eq!(text(&frames), "Both rounds done.");
    assert_eq!(runs(&store, &thread).await.len(), 3);
    model.assert_done();
    rt.shutdown().await;
}

// ---- A stop while the child works ----

/// The parked call is closed and nothing carries the run on: the response closes the sub-agent
/// as stopped (`SUBAGENT_ERROR` with code `CANCELLED`) and ends `cancelled`.
async fn a_stop_while_the_child_works(store: Arc<dyn Store>) {
    let thread = ThreadId::generate();
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .script("lead", [delegate("researcher", "Take your time.")])
        .script(
            "researcher",
            [Reply::text("never").pause_after(0, pause.clone())],
        );
    let rt = host(store.clone(), &model).await;
    let request = post(
        &thread,
        "req-4",
        json!([user("m1", "Go.")]),
        json!([]),
        json!([]),
    );
    let reader = read(
        rt.respond(&thread, "lead", &request, &sam(), None)
            .await
            .unwrap(),
    );
    pause.entered().await;
    let parent = parked(&store, &thread).await;
    rt.run_handle(&parent)
        .await
        .unwrap()
        .cancel()
        .await
        .unwrap();
    let frames = reader.await.unwrap();
    verified(&[], &frames);
    assert_eq!(outcome(&frames), "cancelled");
    let told = subagents(&frames);
    assert_eq!(told.len(), 1);
    assert_eq!(
        told.values().next().unwrap(),
        &["STARTED", "ERROR:CANCELLED"]
    );
    let error = frames
        .iter()
        .map(|frame| as_json(&frame.known_event()))
        .find(|event| event["type"] == "SUBAGENT_ERROR")
        .unwrap();
    assert_eq!(
        error["message"],
        "The sub-agent was stopped before it finished."
    );
    assert!(results(&frames).is_empty());
    pause.release();
    rt.shutdown().await;
}

fn lead_that_looks(entered: Arc<tokio::sync::Notify>, release: Arc<tokio::sync::Notify>) -> Agent {
    let slow = stonetread::Tool::builder("look")
        .description("Looks for a while.")
        .input_schema(json!({ "type": "object" }))
        .function(move |_cx, _args| {
            let (entered, release) = (entered.clone(), release.clone());
            async move {
                entered.notify_one();
                release.notified().await;
                Ok::<_, stonetread::ToolError>("looked")
            }
        });
    agent("lead")
        .subagent(Subagent::new("researcher").description("Finds sources and sums them up."))
        .tool(slow)
        .build()
        .unwrap()
}

/// If a stop reaches both runs while a sibling server tool runs, the parent's own terminal
/// frame is cancelled. The answer must still close the child before that frame.
async fn cancel_before_parent_finishes(store: Arc<dyn Store>) {
    let thread = ThreadId::generate();
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [delegate("researcher", "Work.").and_call("look", json!({}))],
        )
        .script(
            "researcher",
            [Reply::text("never").pause_after(0, pause.clone())],
        );
    let rt = Runtime::builder()
        .store(store.clone())
        .model_provider(model.clone())
        .worker(crate::support::test_worker())
        .agent(lead_that_looks(entered.clone(), release.clone()))
        .agent(agent("researcher").build().unwrap())
        .build()
        .await
        .unwrap();
    let request = post(
        &thread,
        "req-stop",
        json!([user("m1", "Go.")]),
        json!([]),
        json!([]),
    );
    let reader = read(
        rt.respond(&thread, "lead", &request, &sam(), None)
            .await
            .unwrap(),
    );
    entered.notified().await;
    pause.entered().await;
    rt.cancel_thread(&thread).await.unwrap();
    release.notify_one();
    let frames = reader.await.unwrap();
    pause.release();
    rt.shutdown().await;
    verified(&[], &frames);
    assert_eq!(outcome(&frames), "cancelled");
    let told = subagents(&frames);
    assert_eq!(
        told.values().next().unwrap(),
        &["STARTED", "ERROR:CANCELLED"]
    );
}

// ---- A client tool beside the `delegate_task` ----

/// The run waits for the client too: the response ends at once with the client's call pending,
/// the sub-agent suspended before its end. The response to the request that brings the tool's
/// result shows the rest.
async fn a_client_tool_beside_the_delegate(store: Arc<dyn Store>) {
    let thread = ThreadId::generate();
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                delegate("researcher", "Find it.").and_call("pick", json!({})),
                Reply::text("Picked and found."),
            ],
        )
        .script(
            "researcher",
            [Reply::text("found").pause_after(0, pause.clone())],
        );
    let rt = host(store.clone(), &model).await;
    let pick = json!([{ "name": "pick", "description": "Picks on the screen.", "parameters": { "type": "object" } }]);
    let first = post(
        &thread,
        "req-5",
        json!([user("m1", "Go.")]),
        json!([]),
        pick.clone(),
    );
    let frames = respond(&rt, &thread, &first).await;
    verified(&[], &frames);
    assert_eq!(outcome(&frames), "success");
    let last = as_json(&frames.last().unwrap().known_event());
    let pending = last["outcome"]["pendingToolCallIds"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(pending.len(), 1);
    let told = subagents(&frames);
    assert_eq!(
        told.values().next().unwrap(),
        &["STARTED", "FINISHED:suspended"]
    );

    let history = held(&rt, &thread).await;
    let second = post(
        &thread,
        "req-6",
        json!([
            user("m1", "Go."),
            { "id": "t1", "role": "tool", "toolCallId": pending[0], "content": "blue" }
        ]),
        json!([]),
        pick,
    );
    let reader = read(
        rt.respond(&thread, "lead", &second, &sam(), None)
            .await
            .unwrap(),
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!reader.is_finished(), "the carrier waits for the sub-agent");
    pause.release();
    let rest = reader.await.unwrap();
    verified(&history, &rest);
    assert_eq!(outcome(&rest), "success");
    let told = subagents(&rest);
    assert_eq!(
        told.values().next().unwrap(),
        &["STARTED", "FINISHED:success"]
    );
    let call = delegate_calls(&store, &thread).await.remove(0);
    assert_eq!(results(&rest)[&call], (1, "found".to_owned()));
    assert_eq!(text(&rest), "Picked and found.");

    // The first request read again, when every wait is long over: it ends where it ended
    // then, on the client's call, and does not run on into the carrier's answer.
    let again = respond(&rt, &thread, &first).await;
    verified(&[], &again);
    assert_eq!(
        subagents(&again).values().next().unwrap(),
        &["STARTED", "FINISHED:suspended"]
    );
    assert!(
        results(&again).is_empty(),
        "the result came in the next response"
    );
    assert_eq!(text(&again), "");

    // Pruning must preserve the same boundary. Only the request that supplied the
    // client result follows the carrier and includes its sub-agent's result.
    store
        .prune_events(&ExecutionScope::from(&thread), Duration::ZERO, 10_000)
        .await
        .unwrap();
    for (request, expected) in [(&first, false), (&second, true)] {
        let restored = respond(&rt, &thread, request).await;
        let snapshot = restored
            .iter()
            .rev()
            .find_map(|frame| match &frame.known_event() {
                Event::MessagesSnapshot(snapshot) => Some(snapshot.messages.clone()),
                _ => None,
            })
            .unwrap();
        let found = snapshot.iter().any(|m| {
            matches!(
                m, stonetread::agui::Message::Tool(tool) if tool.tool_call_id.as_str() == call
            )
        });
        assert_eq!(found, expected);
    }
    model.assert_done();
    rt.shutdown().await;
}

// ---- An approval beside the `delegate_task` ----

async fn an_approval_beside_the_delegate(store: Arc<dyn Store>) {
    let thread = ThreadId::generate();
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                delegate("researcher", "Find it.").and_call("publish", json!({})),
                Reply::text("Published and found."),
            ],
        )
        .script(
            "researcher",
            [Reply::text("found").pause_after(0, pause.clone())],
        );
    let rt = host(store.clone(), &model).await;
    let first = post(
        &thread,
        "req-7",
        json!([user("m1", "Go.")]),
        json!([]),
        json!([]),
    );
    let frames = respond(&rt, &thread, &first).await;
    verified(&[], &frames);
    assert_eq!(outcome(&frames), "interrupt");
    let last = as_json(&frames.last().unwrap().known_event());
    let interrupts = last["outcome"]["interrupts"].as_array().unwrap().clone();
    assert_eq!(interrupts.len(), 1, "the approval alone: {interrupts:?}");
    let told = subagents(&frames);
    assert_eq!(
        told.values().next().unwrap(),
        &["STARTED", "FINISHED:suspended"]
    );

    let parent = runs(&store, &thread).await[0].run_ref();
    let waiting = rt
        .run_handle(&parent)
        .await
        .unwrap()
        .progress(&sam())
        .await
        .unwrap();
    assert_eq!(waiting.current.status, RunStatus::Interrupted);
    let history = held(&rt, &thread).await;
    let second = post(
        &thread,
        "req-8",
        json!([user("m1", "Go.")]),
        json!([{ "interruptId": interrupts[0]["id"], "status": "resolved", "payload": { "approved": true } }]),
        json!([]),
    );
    let reader = read(
        rt.respond(&thread, "lead", &second, &sam(), None)
            .await
            .unwrap(),
    );
    support::wait_until("the partial answer reserved a carrier", || async {
        runs(&store, &thread).await.len() == 2
    })
    .await;
    let queued = runs(&store, &thread).await[1].run_ref();
    for handle in [&parent, &queued] {
        let progress = rt
            .run_handle(handle)
            .await
            .unwrap()
            .progress(&sam())
            .await
            .unwrap();
        assert_eq!(progress.current.run_ref(), parent);
        assert_eq!(progress.current.status, RunStatus::Running);
        assert_eq!(progress.usage, waiting.usage);
    }
    assert!(!reader.is_finished(), "the carrier waits for the sub-agent");
    pause.release();
    let rest = reader.await.unwrap();
    verified(&history, &rest);
    assert_eq!(outcome(&rest), "success");
    let told = subagents(&rest);
    assert_eq!(
        told.values().next().unwrap(),
        &["STARTED", "FINISHED:success"]
    );
    let call = delegate_calls(&store, &thread).await.remove(0);
    assert_eq!(results(&rest)[&call], (1, "found".to_owned()));
    assert_eq!(text(&rest), "Published and found.");
    let done = rt
        .run_handle(&parent)
        .await
        .unwrap()
        .progress(&sam())
        .await
        .unwrap();
    assert_eq!(done.current.run_ref(), queued);
    assert_eq!(done.current.status, RunStatus::Succeeded);
    model.assert_done();
    rt.shutdown().await;
}

macro_rules! on_both_stores {
    ($($name:ident),* $(,)?) => {
        $(
            mod $name {
                #[tokio::test]
                async fn memory() {
                    tokio::time::timeout(
                        std::time::Duration::from_secs(30),
                        Box::pin(super::$name(std::sync::Arc::new(stonetread::MemoryStore::new()))),
                    )
                    .await
                    .unwrap();
                }

                #[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
                #[tokio::test]
                async fn mysql() {
                    let Some(db) =
                        stonetread_store::testing::TestDatabase::create("st_respond_subagents").await
                    else {
                        return;
                    };
                    tokio::time::timeout(
                        std::time::Duration::from_secs(60),
                        Box::pin(super::$name(std::sync::Arc::new(db.store()))),
                    )
                    .await
                    .unwrap();
                }
            }
        )*
    };
}

on_both_stores!(
    one_sub_agent_and_the_response_read_again,
    two_sub_agents_finishing_in_the_other_order,
    a_chain_of_two_delegations,
    a_stop_while_the_child_works,
    cancel_before_parent_finishes,
    a_client_tool_beside_the_delegate,
    an_approval_beside_the_delegate,
);

#[path = "respond_subagents/approvals.rs"]
mod approvals;
