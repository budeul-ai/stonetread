//! Runs AG-UI scenarios against the real engine with a scripted model.
//! `Engines::finish` checks that the script was used as expected and that the streams verified.
#![allow(clippy::unwrap_used, clippy::too_many_lines)]

mod support;

use std::sync::{Arc, Mutex};

use futures::FutureExt;
use serde_json::{Value, json};
use stonetread_core::{
    Agent, AgentBuilder, Answer, AppGateFn, Author, ErrorCode, ExecutionScope, MayAnswerFn,
    Message, Outcome, PendingQuestion, PermissionDecision, QuestionQuery, QuestionStatus,
    RunRequest, RunStatus, Subscribe, ToolCallQuery, ToolCallStatus, ToolSpec, tools::ask_user,
};
use stonetread_engine::RunHandle;
use stonetread_model_provider::scripted::{Pause, Reply};
use support::engines::{
    Engines, Hold, Mailbox, Model, Setup, approval_tool, body, finishes, gated_tool, held_tool,
    interrupt_ids, interrupts_of, read,
};
use support::{Backend, check, client, digest, events, json as as_json, to_end, types, until};

fn thread(id: &str) -> ExecutionScope {
    ExecutionScope::from(id)
}

/// A person's message.
fn said(id: &str, text: &str) -> Message {
    Message::user(text).id(id).author(Author::user("1"))
}

/// An agent with a script of its own (`scripted:{key}`).
fn agent(key: &str) -> Agent {
    Agent::builder(key)
        .model(format!("scripted:{key}"))
        .build()
        .unwrap()
}

/// An agent with a script of its own, still to be built.
fn agent_with(key: &str) -> AgentBuilder {
    Agent::builder(key).model(format!("scripted:{key}"))
}

fn minsu() -> Author {
    Author::user("1").name("Minsu")
}

/// The run's result, 5 s at most.
async fn wait(run: &RunHandle) -> stonetread_core::RunResult {
    tokio::time::timeout(std::time::Duration::from_secs(5), run.wait())
        .await
        .unwrap_or_else(|_| panic!("{} did not end within 5 s", run.run_ref().run_id))
        .unwrap()
}

/// The interrupts of a run that ended interrupted.
async fn interrupted(run: &RunHandle) -> Vec<PendingQuestion> {
    match wait(run).await.outcome {
        Outcome::Interrupted(asks) => asks,
        other => panic!("not interrupted: {other:?}"),
    }
}

/// A client tool the screen offers.
fn page() -> ToolSpec {
    ToolSpec::builder("open_page")
        .description("Opens a page of the app.")
        .parameters(json!({ "type": "object", "properties": { "path": { "type": "string" } } }))
        .build()
}

/// Every frame of a new subscription from the beginning up to the thread's head.
async fn whole(e: &Engines, pod: usize, t: &ExecutionScope) -> Vec<stonetread_agui::Frame> {
    let mut subscription = e.pods[pod]
        .subscriptions
        .subscribe(t, Subscribe::beginning())
        .await
        .unwrap();
    until(&mut subscription, e.head(t).await).await
}

/// The frames from a run's `RUN_STARTED` to its end.
fn run_frames<'a>(frames: &'a [stonetread_agui::Frame], run: &str) -> &'a [stonetread_agui::Frame] {
    let start = frames
        .iter()
        .position(
            |frame| matches!(&frame.known_event(), ag_ui::Event::RunStarted(s) if s.run_id.as_str() == run),
        )
        .unwrap_or_else(|| panic!("no RUN_STARTED of {run}: {:?}", types(frames)));
    let end = frames[start..]
        .iter()
        .position(|frame| {
            matches!(
                frame.known_event(),
                ag_ui::Event::RunFinished(_) | ag_ui::Event::RunError(_)
            )
        })
        .map_or(frames.len(), |end| start + end + 1);
    &frames[start..end]
}

/// The `CUSTOM stonetread.message` values of these frames.
fn message_news(frames: &[stonetread_agui::Frame]) -> Vec<Value> {
    frames
        .iter()
        .filter_map(|frame| match &frame.known_event() {
            ag_ui::Event::Custom(custom) if custom.name == "stonetread.message" => {
                Some(custom.value.clone())
            }
            _ => None,
        })
        .collect()
}

/// The question cards (`ACTIVITY_SNAPSHOT` of `stonetread.question`) of these frames, as JSON.
fn cards(frames: &[stonetread_agui::Frame]) -> Vec<Value> {
    frames
        .iter()
        .map(|frame| as_json(&frame.known_event()))
        .filter(|event| {
            event["type"] == "ACTIVITY_SNAPSHOT" && event["activityType"] == "stonetread.question"
        })
        .collect()
}

/// What the store holds equals what a screen holds after `frames`, seeded with `before`.
async fn holds_the_store(
    e: &Engines,
    t: &ExecutionScope,
    before: &[ag_ui::Message],
    frames: &[stonetread_agui::Frame],
) {
    let screen = client(before, &events(frames));
    assert_eq!(digest(screen.messages()), digest(&e.conversation(t).await));
}

// ---- group A ----

/// a3: one message, two agents: one run request stream holds x's run, then y's.
#[tokio::test]
async fn a3_runs_follow_each_other_and_never_overlap() {
    let model = Model::new();
    model
        .then_for("x", Reply::text("x answers"))
        .then_for("y", Reply::text("y answers"));
    let e = Setup::new(1, &model)
        .agent(agent("x"))
        .agent(agent("y"))
        .memory()
        .await;
    let t = thread("t");
    let before = e.head(&t).await;
    let x = e
        .a()
        .engine
        .run(RunRequest::new(&t, "x").message(said("u1", "both of you")))
        .await
        .unwrap();
    let y = e.a().engine.run(RunRequest::new(&t, "y")).await.unwrap();
    let mut stream = e
        .a()
        .subscriptions
        .subscribe(&t, Subscribe::after(before).until_idle())
        .await
        .unwrap();
    let frames = to_end(&mut stream).await;
    wait(&x).await;
    wait(&y).await;
    let starts: Vec<String> = events(&frames)
        .iter()
        .filter_map(|event| match event {
            // The person's message went out first, in a wrapping run (no run was running yet).
            ag_ui::Event::RunStarted(started) if !started.run_id.as_str().starts_with("news ") => {
                Some(started.run_id.to_string())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        starts,
        [
            x.run_ref().run_id.to_string(),
            y.run_ref().run_id.to_string()
        ]
    );
    let shown = types(&frames);
    let x_end = shown
        .iter()
        .rposition(|kind| *kind == "RUN_FINISHED")
        .unwrap();
    let y_start = shown
        .iter()
        .rposition(|kind| *kind == "RUN_STARTED")
        .unwrap();
    let x_start = shown[..y_start]
        .iter()
        .rposition(|kind| *kind == "RUN_STARTED")
        .unwrap();
    assert!(
        shown[x_start..y_start].contains(&"RUN_FINISHED") && x_end > y_start,
        "the runs overlap: {shown:?}"
    );
    check(&[], &events(&frames), false);
    holds_the_store(&e, &t, &[], &frames).await;
    e.finish().await;
}

/// a12: a run that calls a client tool ends; the run request stream ends after its
/// `RUN_FINISHED` once the observers were tried, with no `TOOL_CALL_RESULT`.
#[tokio::test]
async fn a12_a_run_request_stream_ends_when_the_thread_waits_for_the_client() {
    let model = Model::new();
    model.then_for(
        "x",
        Reply::call("open_page", json!({ "path": "/projects/p1" })),
    );
    let e = Setup::new(1, &model)
        .agent(agent("x"))
        .observer()
        .memory()
        .await;
    let t = thread("t");
    let run = e
        .a()
        .engine
        .run(
            RunRequest::new(&t, "x")
                .message(said("u1", "open it"))
                .client_tools([page()]),
        )
        .await
        .unwrap();
    let mut stream = e
        .a()
        .subscriptions
        .subscribe(&t, Subscribe::join().until_idle())
        .await
        .unwrap();
    let frames = to_end(&mut stream).await;
    let result = wait(&run).await;
    assert_eq!(result.client_tool_calls.len(), 1);
    let shown = types(&frames);
    assert_eq!(shown.last(), Some(&"RUN_FINISHED"), "{shown:?}");
    assert!(!shown.contains(&"TOOL_CALL_RESULT"), "{shown:?}");
    let ag_ui::Event::RunFinished(finished) = events(&frames).last().unwrap().clone() else {
        unreachable!()
    };
    assert_eq!(
        serde_json::to_value(&finished).unwrap()["outcome"]["type"],
        "success"
    );
    assert!(
        e.observer.count() >= 1,
        "the observers were tried before the end"
    );
    assert_eq!(e.status(&run.run_ref()).await, RunStatus::Succeeded);
    check(&[], &events(&frames), true);
    e.finish().await;
}

// ---- group C ----

/// c2 [M][Y]: a run streams on pod A; pod B appends a person's message: one `CUSTOM
/// stonetread.message` inside the run, on both pods.
async fn c2_a_persons_message_during_a_run_is_custom_stonetread_message(backend: Backend) {
    let model = Model::new();
    let pause = Pause::new();
    model.then_for(
        "x",
        Reply::text("hello world")
            .in_pieces(5)
            .pause_after(1, pause.clone()),
    );
    let Some(e) = Setup::new(2, &model).agent(agent("x")).on(backend).await else {
        return;
    };
    let t = thread("t");
    let run = e
        .a()
        .engine
        .run(RunRequest::new(&t, "x").message(said("u1", "go")))
        .await
        .unwrap();
    pause.entered().await;
    e.b()
        .engine
        .append(&t, vec![said("u2", "one more thing")])
        .await
        .unwrap();
    pause.release();
    wait(&run).await;
    for pod in 0..2 {
        let frames = whole(&e, pod, &t).await;
        let inside = run_frames(&frames, run.run_ref().run_id.as_str());
        let news = message_news(inside);
        assert_eq!(news.len(), 1, "pod {pod}: {:?}", types(&frames));
        assert_eq!(news[0]["id"], "u2");
        assert_eq!(message_news(&frames).len(), 1);
        check(&[], &events(&frames), false);
        holds_the_store(&e, &t, &[], &frames).await;
    }
    e.finish().await;
}

/// c13, through the engine: the stored tool message keeps the screen's id `tm-1`, and so does
/// the news; the same request again stores nothing and still gets its stream; a later join
/// holds `tm-1` once, after its call.
#[tokio::test]
async fn c13_a_client_tool_result_keeps_the_screens_message_id_through_the_engine() {
    let model = Model::new();
    model
        .then_for("x", Reply::call("open_page", json!({ "path": "/p1" })))
        .then_for("x", Reply::text("The page is open."));
    let e = Setup::new(1, &model).agent(agent("x")).memory().await;
    let t = thread("t");
    let first = e
        .a()
        .engine
        .run(
            RunRequest::new(&t, "x")
                .message(said("u1", "open p1"))
                .client_tools([page()]),
        )
        .await
        .unwrap();
    let call = wait(&first).await.client_tool_calls[0].id.clone();
    let request = body(
        &t,
        json!([
            { "id": "u1", "role": "user", "content": "open p1" },
            { "id": "tm-1", "role": "tool", "toolCallId": call.as_str(), "content": "p1 is open" },
        ]),
        json!([]),
    );
    let before = e.head(&t).await;
    let incoming = read(e.a().store.as_ref(), &t, &request).await.unwrap();
    assert_eq!(incoming.tool_results.len(), 1);
    let received = e.a().engine.receive(&t, incoming, &minsu()).await.unwrap();
    let mut stream = e
        .a()
        .subscriptions
        .subscribe(&t, Subscribe::after(before).until_idle())
        .await
        .unwrap();
    let frames = to_end(&mut stream).await;
    wait(&received.continued[0]).await;
    let carried: Vec<String> = events(&frames)
        .iter()
        .flat_map(|event| match event {
            ag_ui::Event::RunStarted(started) => started
                .input
                .iter()
                .flat_map(|input| input.messages.iter().map(|m| m.id().as_str().to_owned()))
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        })
        .chain(
            message_news(&frames)
                .iter()
                .map(|m| m["id"].as_str().unwrap().to_owned()),
        )
        .collect();
    assert!(carried.contains(&"tm-1".to_owned()), "{carried:?}");
    let stored = e
        .base
        .messages(&stonetread_core::MessageQuery::new(&t))
        .await
        .unwrap();
    let tool_message = stored
        .iter()
        .find(|m| m.message.tool_call_id.as_ref() == Some(&call))
        .unwrap();
    assert_eq!(tool_message.message.id.as_str(), "tm-1");
    let result_seq = |calls: &[stonetread_core::ToolCallRecord]| {
        calls
            .iter()
            .find(|c| c.tool_call_id == call)
            .unwrap()
            .result_seq
    };
    let calls = e.base.tool_calls(&ToolCallQuery::new(&t)).await.unwrap();
    let first_result = result_seq(&calls);

    // The same request again: the call no longer waits, so it reaches the store as nothing.
    let again = e.head(&t).await;
    let incoming = read(e.a().store.as_ref(), &t, &request).await.unwrap();
    assert_eq!(incoming.tool_results, []);
    let received = e.a().engine.receive(&t, incoming, &minsu()).await.unwrap();
    assert!(received.continued.is_empty());
    let mut stream = e
        .a()
        .subscriptions
        .subscribe(&t, Subscribe::after(again).until_idle())
        .await
        .unwrap();
    let repeated = to_end(&mut stream).await;
    assert_eq!(
        types(&repeated).first(),
        Some(&"RUN_STARTED"),
        "{:?}",
        types(&repeated)
    );
    assert_eq!(e.head(&t).await, again, "nothing stored");
    let now = e
        .base
        .messages(&stonetread_core::MessageQuery::new(&t))
        .await
        .unwrap();
    assert_eq!(now.len(), stored.len());
    let calls = e.base.tool_calls(&ToolCallQuery::new(&t)).await.unwrap();
    assert_eq!(result_seq(&calls), first_result);

    let shown = e.conversation(&t).await;
    let ids: Vec<&str> = shown.iter().map(|m| m.id().as_str()).collect();
    assert_eq!(ids.iter().filter(|id| **id == "tm-1").count(), 1, "{ids:?}");
    let asked = shown
        .iter()
        .position(|m| matches!(m, ag_ui::Message::Assistant(a) if a.tool_calls.iter().flatten().any(|c| c.id.as_str() == call.as_str())))
        .unwrap();
    assert!(ids.iter().position(|id| *id == "tm-1").unwrap() > asked);
    // The screen's own result carries no `allowedBy`.
    let screen_result = tool_message_of(&shown, call.as_str());
    assert!(
        screen_result["metadata"]["stonetread"]
            .get("allowedBy")
            .is_none(),
        "{screen_result}"
    );
    e.finish().await;
}

/// The application's gate: open; the second check of a `tool` call (the check right before an
/// approved call runs, in its carrier) waits at `hold` first.
fn holding_second_check(tool: &'static str, hold: &Hold) -> Arc<AppGateFn> {
    let hold = hold.clone();
    let calls = Arc::new(Mutex::new(0usize));
    Arc::new(move |call, _cx| {
        let n = {
            let mut calls = calls.lock().unwrap();
            if call.name == tool {
                *calls += 1;
            }
            *calls
        };
        let hold = hold.clone();
        async move {
            if n == 2 {
                hold.wait().await;
            }
            Ok(PermissionDecision::Open)
        }
        .boxed()
    })
}

/// c14: x's step posts a card and calls a tool that needs an approval; the approval is answered
/// and the carrier is held before the call runs; the carrier is stopped. Inside the carrier's
/// run the card goes out `cancelled`, then `RUN_FINISHED{cancelled}`; the call never runs and no
/// run starts afterwards (review-store A.1, A.3).
#[tokio::test]
async fn c14_stopping_a_carrier_closes_the_asking_runs_questions_inside_the_carrier() {
    let (mail, sent) = approval_tool("send_mail");
    let hold = Hold::new();
    let model = Model::new();
    model.then_for(
        "x",
        Reply::call(
            "ask_user",
            json!({ "question": "Which day?", "wait": false }),
        )
        .and_call("send_mail", json!({ "to": "kim" })),
    );
    let e = Setup::new(1, &model)
        .agent(agent_with("x").tool(ask_user()).tool(mail).build().unwrap())
        .gate(holding_second_check("send_mail", &hold))
        .memory()
        .await;
    let t = thread("t");
    let asking = e
        .a()
        .engine
        .run(
            RunRequest::new(&t, "x")
                .message(said("u1", "mail kim and ask me"))
                .requested_by(minsu()),
        )
        .await
        .unwrap();
    let asks = interrupted(&asking).await;
    let carrier = e
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    hold.entered().await;
    e.a().engine.cancel(&carrier.run_ref()).await.unwrap();
    hold.release();
    assert_eq!(wait(&carrier).await.outcome, Outcome::Cancelled);
    e.a().sweep().await;
    e.a().sweep().await;
    let frames = whole(&e, 0, &t).await;
    let inside = run_frames(&frames, carrier.run_ref().run_id.as_str());
    let closed = cards(inside);
    assert_eq!(closed.len(), 1, "{:?}", types(inside));
    assert_eq!(closed[0]["content"]["status"], "cancelled");
    let end = as_json(&inside.last().unwrap().known_event());
    assert_eq!(end["type"], "RUN_FINISHED");
    assert_eq!(end["outcome"]["type"], "cancelled", "{end}");
    assert_eq!(sent.get(), 0, "the approved call never runs");
    let runs = e
        .base
        .runs(&stonetread_core::RunQuery::new(&t))
        .await
        .unwrap();
    assert_eq!(runs.len(), 2, "no run starts afterwards: {runs:?}");
    check(&[], &events(&frames), false);
    holds_the_store(&e, &t, &[], &frames).await;
    e.finish().await;
}

on_both_stores!(c2_a_persons_message_during_a_run_is_custom_stonetread_message);

// ---- group D ----

/// The interrupts on the last `RUN_FINISHED` of a `join().until_idle()` stream on pod 0.
async fn open_on_the_wire(e: &Engines, t: &ExecutionScope) -> Vec<Value> {
    let mut stream = e
        .a()
        .subscriptions
        .subscribe(t, Subscribe::join().until_idle())
        .await
        .unwrap();
    let frames = to_end(&mut stream).await;
    interrupts_of(&finishes(&frames).last().unwrap().clone())
}

/// d1: a toolset approval with an account and its owner, remembered for any requester.
#[tokio::test]
async fn d1_an_approval_interrupt_carries_what_is_approved() {
    let model = Model::new();
    model.then_for("x", Reply::call("mail__send", json!({ "to": "kim" })));
    let e = Setup::new(1, &model)
        .agent(agent_with("x").toolset(Mailbox).build().unwrap())
        .memory()
        .await;
    let t = thread("t");
    let mut watcher = e
        .a()
        .subscriptions
        .subscribe(&t, Subscribe::beginning())
        .await
        .unwrap();
    let run = e
        .a()
        .engine
        .run(
            RunRequest::new(&t, "x")
                .message(said("u1", "mail kim"))
                .requested_by(minsu()),
        )
        .await
        .unwrap();
    let asks = interrupted(&run).await;
    let shown = open_on_the_wire(&e, &t).await;
    assert_eq!(shown.len(), 1);
    let interrupt = &shown[0];
    // A screen that watched the run end holds the same interrupt as one that joined after.
    let live = until(&mut watcher, e.head(&t).await).await;
    let ended = finishes(&live).last().cloned().unwrap();
    assert_eq!(interrupts_of(&ended), shown);
    // The snapshot's pending question names the requester with the name too.
    let snapshot = stonetread_agui::snapshot(e.base.as_ref(), &t)
        .await
        .unwrap();
    let pending = serde_json::to_value(&snapshot).unwrap()["pendingQuestions"][0].clone();
    assert_eq!(
        pending["requestedBy"],
        json!({ "id": "user:1", "name": "Minsu" }),
        "{pending}"
    );
    assert_eq!(interrupt["id"], asks[0].id.as_str());
    assert_eq!(interrupt["reason"], "approval");
    assert_eq!(interrupt["message"], "Send this mail?");
    assert_eq!(
        interrupt["metadata"]["stonetread"]["remember"],
        pending["remember"]
    );
    assert_eq!(
        interrupt["toolCallId"],
        asks[0].tool_call_id.as_ref().unwrap().as_str()
    );
    assert_eq!(
        interrupt["metadata"]["stonetread"],
        json!({
            "agent": "x",
            "runId": run.run_ref().run_id.as_str(),
            // The display name given with the request (`StoredRunRequest::requested_by_name`).
            "requestedBy": { "id": "user:1", "name": "Minsu" },
            "tool": "mail__send",
            "arguments": r#"{"to":"kim"}"#,
            "toolset": "mail",
            "account": "work",
            "accountOwner": { "id": "user:2", "name": "Jiyoung" },
            "remember": { "key": "mail.send", "anyRequester": true, "upto": "thread" },
        })
    );
    e.finish().await;
}

/// d2: a call an approval allowed was running when its engine died; the taker asks whether to
/// run it again: `reason: "retry"`, the same fields, no `remember`.
#[tokio::test]
async fn d2_a_retry_interrupt_offers_no_remember() {
    let hold = Hold::new();
    let (tool, ran) = held_tool("transfer", &hold, false);
    let tool =
        tool.gate(|_args, _cx| PermissionDecision::approval("Transfer?").remember("bank.transfer"));
    let model = Model::new();
    model.then_for("x", Reply::call("transfer", json!({})));
    let e = Setup::new(2, &model)
        .agent(agent_with("x").tool(tool).build().unwrap())
        .memory()
        .await;
    let t = thread("t");
    let asking = e
        .a()
        .engine
        .run(
            RunRequest::new(&t, "x")
                .message(said("u1", "pay"))
                .requested_by(minsu()),
        )
        .await
        .unwrap();
    let asks = interrupted(&asking).await;
    let carrier = e
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    hold.entered().await;
    e.take_over(0, 1).await;
    hold.release();
    let retry = interrupted(&carrier).await;
    assert_eq!(ran.get(), 1);
    let shown = open_on_the_wire(&e, &t).await;
    assert_eq!(shown.len(), 1, "{shown:?}");
    assert_eq!(shown[0]["id"], retry[0].id.as_str());
    assert_eq!(shown[0]["reason"], "retry");
    let stonetread = &shown[0]["metadata"]["stonetread"];
    assert_eq!(stonetread["agent"], "x");
    assert_eq!(stonetread["tool"], "transfer");
    assert_eq!(stonetread["requestedBy"]["id"], "user:1");
    assert!(stonetread.get("remember").is_none(), "{stonetread}");
    e.finish().await;
}

/// d3: a gate's input with an object schema, and a waiting `ask_user` with choices.
#[tokio::test]
async fn d3_an_input_interrupt_carries_its_schema_and_choices() {
    let schema = json!({ "type": "object", "properties": { "env": { "type": "string" } } });
    let wanted = schema.clone();
    let (deploy, _) = gated_tool("deploy", move |_args, _cx| {
        PermissionDecision::input("Which environment?", wanted.clone())
    });
    let model = Model::new();
    model
        .then_for("x", Reply::call("deploy", json!({})))
        .then_for(
            "y",
            Reply::call(
                "ask_user",
                json!({ "question": "Which day?", "choices": ["Mon", "Tue"], "wait": true }),
            ),
        );
    let e = Setup::new(1, &model)
        .agent(agent_with("x").tool(deploy).build().unwrap())
        .agent(agent_with("y").tool(ask_user()).build().unwrap())
        .memory()
        .await;
    let (t1, t2) = (thread("t1"), thread("t2"));
    let x = e
        .a()
        .engine
        .run(RunRequest::new(&t1, "x").message(said("u1", "deploy")))
        .await
        .unwrap();
    interrupted(&x).await;
    let shown = open_on_the_wire(&e, &t1).await;
    assert_eq!(shown[0]["reason"], "input");
    assert_eq!(shown[0]["responseSchema"], schema);
    let y = e
        .a()
        .engine
        .run(RunRequest::new(&t2, "y").message(said("u1", "book it")))
        .await
        .unwrap();
    interrupted(&y).await;
    let shown = open_on_the_wire(&e, &t2).await;
    assert_eq!(shown[0]["reason"], "input");
    assert_eq!(shown[0]["message"], "Which day?");
    assert_eq!(
        shown[0]["metadata"]["stonetread"]["choices"],
        json!(["Mon", "Tue"])
    );
    e.finish().await;
}

/// d4: an approval that expires carries `expiresAt` in RFC 3339 UTC.
#[tokio::test]
async fn d4_expires_at_is_rfc3339_utc() {
    let (tool, _) = gated_tool("transfer", |_args, _cx| {
        PermissionDecision::approval("Transfer?").expires_in(std::time::Duration::from_hours(1))
    });
    let model = Model::new();
    model.then_for("x", Reply::call("transfer", json!({})));
    let e = Setup::new(1, &model)
        .agent(agent_with("x").tool(tool).build().unwrap())
        .memory()
        .await;
    let t = thread("t");
    let run = e
        .a()
        .engine
        .run(RunRequest::new(&t, "x").message(said("u1", "pay")))
        .await
        .unwrap();
    interrupted(&run).await;
    let shown = open_on_the_wire(&e, &t).await;
    let expires = shown[0]["expiresAt"].as_str().unwrap();
    assert!(expires.ends_with('Z'), "{expires}");
    time::OffsetDateTime::parse(expires, &time::format_description::well_known::Rfc3339).unwrap();
    e.finish().await;
}

/// The agent `x` asks a question that does not wait, then answers "asked".
/// `then` is the reply of the run that reads the answer, when the test answers.
async fn asks_a_card(
    model: &Model,
    pods: usize,
    backend: Backend,
    then: Option<Reply>,
) -> Option<(Engines, ExecutionScope, String)> {
    model
        .then_for(
            "x",
            Reply::call(
                "ask_user",
                json!({ "question": "Which day?", "choices": ["Mon", "Tue"], "wait": false }),
            ),
        )
        .then_for("x", Reply::text("Asked."));
    if let Some(then) = then {
        model.then_for("x", then);
    }
    let e = Setup::new(pods, model)
        .agent(agent_with("x").tool(ask_user()).build().unwrap())
        .on(backend)
        .await?;
    let t = thread("t");
    let run = e
        .a()
        .engine
        .run(
            RunRequest::new(&t, "x")
                .message(said("u1", "plan it"))
                .requested_by(minsu()),
        )
        .await
        .unwrap();
    let result = wait(&run).await;
    assert_eq!(result.outcome, Outcome::Succeeded);
    let question = result.pending_questions[0].id.to_string();
    Some((e, t, question))
}

/// d5: `ask_user(wait=false)` is a card, an activity message with the question; it is not on
/// `RUN_FINISHED`.
#[tokio::test]
async fn d5_a_card_is_an_activity_message_with_the_question() {
    let model = Model::new();
    let (e, t, question) = asks_a_card(&model, 1, Backend::Memory, None).await.unwrap();
    let frames = whole(&e, 0, &t).await;
    let shown = cards(&frames);
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0]["messageId"], format!("card-{question}"));
    let content = &shown[0]["content"];
    assert_eq!(content["questionId"], question.as_str());
    assert_eq!(content["message"], "Which day?");
    assert_eq!(content["choices"], json!(["Mon", "Tue"]));
    assert_eq!(content["status"], "pending");
    assert_eq!(content["agent"], "x");
    assert!(content["runId"].is_string());
    assert_eq!(
        content["requestedBy"],
        json!({ "id": "user:1", "name": "Minsu" })
    );
    // A joiner's snapshot holds the same card as the watcher.
    let mut joiner = e
        .a()
        .subscriptions
        .subscribe(&t, Subscribe::join())
        .await
        .unwrap();
    let caught_up = until(&mut joiner, e.head(&t).await).await;
    let ag_ui::Event::MessagesSnapshot(snapshot) = &caught_up[1].known_event() else {
        panic!("{:?}", types(&caught_up))
    };
    let joined_card = snapshot
        .messages
        .iter()
        .map(|message| serde_json::to_value(message).unwrap())
        .find(|message| message["id"] == shown[0]["messageId"])
        .unwrap();
    assert_eq!(&joined_card["content"], content);
    for finished in finishes(&frames) {
        assert!(
            interrupt_ids(&finished).is_empty(),
            "{:?}",
            as_json(&finished)
        );
    }
    check(&[], &events(&frames), false);
    holds_the_store(&e, &t, &[], &frames).await;
    e.finish().await;
}

/// The person answers the card through a request: a message naming it.
async fn answer_the_card(
    e: &Engines,
    pod: usize,
    t: &ExecutionScope,
    question: &str,
) -> Vec<RunHandle> {
    let request = body(
        t,
        json!([{
            "id": "a1", "role": "user", "content": "Tue",
            "metadata": { "stonetread": { "questionId": question } },
        }]),
        json!([]),
    );
    let incoming = read(e.pods[pod].store.as_ref(), t, &request).await.unwrap();
    e.pods[pod]
        .engine
        .receive(t, incoming, &minsu())
        .await
        .unwrap()
        .continued
}

/// d6: after the answer, the card in a join's snapshot is `answered`, with who answered.
#[tokio::test]
async fn d6_a_card_in_the_snapshot_shows_its_current_status() {
    let model = Model::new();
    let reads = Reply::text("Tuesday it is.");
    let (e, t, question) = asks_a_card(&model, 1, Backend::Memory, Some(reads))
        .await
        .unwrap();
    let mut watcher = e
        .a()
        .subscriptions
        .subscribe(&t, Subscribe::join())
        .await
        .unwrap();
    for run in answer_the_card(&e, 0, &t, &question).await {
        wait(&run).await;
    }
    let shown = e.conversation(&t).await;
    let card = shown
        .iter()
        .find(|m| m.id().as_str() == format!("card-{question}"))
        .unwrap();
    let ag_ui::Message::Activity(card) = card else {
        panic!("not an activity: {card:?}")
    };
    assert_eq!(card.content["status"], "answered");
    // Who answered, with the name the answer's author carries: the same on a screen that
    // watched the answer come and on one that joins later (probe r12).
    assert_eq!(
        card.content["answeredBy"],
        json!({ "id": "user:1", "name": "Minsu" })
    );
    assert_eq!(
        card.content["requestedBy"],
        json!({ "id": "user:1", "name": "Minsu" })
    );
    let live = until(&mut watcher, e.head(&t).await).await;
    holds_the_store(&e, &t, &[], &live).await;
    e.finish().await;
}

/// d7 [M][Y]: two pods; the answer on pod A; both pods' screens get the answered card.
async fn d7_an_answer_on_one_screen_closes_the_card_on_another_at_once(backend: Backend) {
    let model = Model::new();
    let reads = Reply::text("Tuesday it is.");
    let Some((e, t, question)) = asks_a_card(&model, 2, backend, Some(reads)).await else {
        return;
    };
    let head = e.head(&t).await;
    let mut screens = Vec::new();
    for pod in &e.pods {
        screens.push(
            pod.subscriptions
                .subscribe(&t, Subscribe::after(head))
                .await
                .unwrap(),
        );
    }
    for run in answer_the_card(&e, 0, &t, &question).await {
        wait(&run).await;
    }
    let end = e.head(&t).await;
    for (pod, screen) in screens.iter_mut().enumerate() {
        let frames = until(screen, end).await;
        let answered = cards(&frames);
        assert_eq!(answered.len(), 1, "pod {pod}: {:?}", types(&frames));
        assert_eq!(answered[0]["content"]["status"], "answered");
    }
    e.finish().await;
}

on_both_stores!(d7_an_answer_on_one_screen_closes_the_card_on_another_at_once);

// ---- group R, part 2 ----

/// x and y each wait for an approval of their own call.
async fn two_approvals(e: &Engines, t: &ExecutionScope) -> (PendingQuestion, PendingQuestion) {
    let x = e
        .a()
        .engine
        .run(
            RunRequest::new(t, "x")
                .message(said("u1", "mail kim"))
                .requested_by(minsu()),
        )
        .await
        .unwrap();
    let x_ask = interrupted(&x).await.remove(0);
    let y = e
        .a()
        .engine
        .run(RunRequest::new(t, "y").requested_by(minsu()))
        .await
        .unwrap();
    let y_ask = interrupted(&y).await.remove(0);
    (x_ask, y_ask)
}

/// x and y, each with a `send_mail` that needs an approval.
fn mailers(model: &Model, x_after: Option<Reply>) -> (Setup, Counter, Counter) {
    let (x_mail, x_sent) = approval_tool("send_mail");
    let (y_mail, y_sent) = approval_tool("send_mail");
    model
        .then_for("x", Reply::call("send_mail", json!({ "to": "kim" })))
        .then_for("y", Reply::call("send_mail", json!({ "to": "lee" })));
    if let Some(after) = x_after {
        model.then_for("x", after);
    }
    let setup = Setup::new(1, model)
        .agent(agent_with("x").tool(x_mail).build().unwrap())
        .agent(agent_with("y").tool(y_mail).build().unwrap());
    (setup, x_sent, y_sent)
}

use support::engines::Counter;

/// rv24: x's and y's approvals are open; a person answers x through `resume` with `[x resolved,
/// y cancelled]`, and may not answer y: x's carrier runs, y's question stays open and rides on
/// the stream's `RUN_FINISHED`, and nothing is refused.
#[tokio::test]
async fn rv24_answering_one_of_two_agents_approvals_keeps_the_other() {
    let model = Model::new();
    let (setup, x_sent, y_sent) = mailers(&model, Some(Reply::text("Sent.")));
    let may_answer: Arc<MayAnswerFn> = Arc::new(|question, _answer, by| {
        let allowed = !(question.agent.as_str() == "y" && by.id() == "user:1");
        futures::future::ready(Ok(allowed)).boxed()
    });
    let e = setup.may_answer(may_answer).memory().await;
    let t = thread("t");
    let (x_ask, y_ask) = two_approvals(&e, &t).await;
    let head = e.head(&t).await;
    let request = body(
        &t,
        json!([]),
        json!([
            { "interruptId": x_ask.id.as_str(), "status": "resolved", "payload": { "approved": true } },
            { "interruptId": y_ask.id.as_str(), "status": "cancelled" },
        ]),
    );
    let incoming = read(e.a().store.as_ref(), &t, &request).await.unwrap();
    assert_eq!(incoming.answers.len(), 1);
    let received = e.a().engine.receive(&t, incoming, &minsu()).await.unwrap();
    let mut stream = e
        .a()
        .subscriptions
        .subscribe(&t, Subscribe::after(head).until_idle())
        .await
        .unwrap();
    let frames = to_end(&mut stream).await;
    for run in &received.continued {
        wait(run).await;
    }
    assert_eq!(x_sent.get(), 1, "x's carrier ran the call");
    assert_eq!(y_sent.get(), 0);
    let y_question = e
        .base
        .questions(&QuestionQuery::new(&t))
        .await
        .unwrap()
        .into_iter()
        .find(|q| q.question_id == y_ask.id)
        .unwrap();
    assert_eq!(y_question.status, QuestionStatus::Pending);
    let ends = finishes(&frames);
    assert_ne!(ends.len(), 0);
    for end in &ends {
        assert_eq!(
            interrupt_ids(end),
            [y_ask.id.to_string()],
            "{:?}",
            as_json(end)
        );
    }
    e.finish().await;
}

/// A route like examples/server.md's `/runs`: the body through `Input`, `receive`, then the
/// stream from the client's position until idle.
fn route(e: &Engines) -> axum::Router {
    let engine = e.a().engine.clone();
    let store = e.a().store.clone();
    let subscriptions = e.a().subscriptions.clone();
    axum::Router::new().route(
        "/threads/{thread}/runs",
        axum::routing::post(
            move |axum::extract::Path(thread): axum::extract::Path<String>,
                  axum::extract::Query(query): axum::extract::Query<
                std::collections::HashMap<String, u64>,
            >,
                  stonetread_agui::Input(request): stonetread_agui::Input| {
                let engine = engine.clone();
                let store = store.clone();
                let subscriptions = subscriptions.clone();
                async move {
                    let thread = ExecutionScope::from(thread.as_str());
                    let read = stonetread_agui::read_request(store.as_ref(), &thread, &request)
                        .await
                        .unwrap();
                    let incoming = stonetread_engine::Incoming {
                        answers: read.answers,
                        tool_results: read.tool_results,
                        messages: read.messages,
                        client_tools: read.client_tools,
                    };
                    engine.receive(&thread, incoming, &minsu()).await.unwrap();
                    let at = query
                        .get("after")
                        .map_or_else(Subscribe::join, |after| Subscribe::after(*after));
                    stonetread_agui::sse(
                        subscriptions
                            .subscribe(&thread, at.until_idle())
                            .await
                            .unwrap(),
                    )
                }
            },
        ),
    )
}

/// What an SSE body holds: `(id, data)` per event.
fn sse_lines(body: &str) -> Vec<(Option<u64>, String)> {
    body.split("\n\n")
        .filter(|block| !block.is_empty() && !block.starts_with(':'))
        .map(|block| {
            let mut id = None;
            let mut data = String::new();
            for line in block.lines() {
                if let Some(value) = line.strip_prefix("id: ") {
                    id = value.parse().ok();
                } else if let Some(value) = line.strip_prefix("data: ") {
                    data.push_str(value);
                }
            }
            (id, data)
        })
        .collect()
}

/// rv25: a request whose `resume` entries are all `cancelled` and that brings nothing new gets
/// its stream: one run whose `RUN_FINISHED` carries the open interrupts; nothing is stored.
#[tokio::test]
async fn rv25_a_request_that_brings_nothing_gets_its_stream() {
    let model = Model::new();
    let (setup, _, _) = mailers(&model, None);
    let e = setup.memory().await;
    let t = thread("t");
    let (x_ask, y_ask) = two_approvals(&e, &t).await;
    let head = e.head(&t).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = route(&e);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let request = body(
        &t,
        json!([]),
        json!([
            { "interruptId": x_ask.id.as_str(), "status": "cancelled" },
            { "interruptId": y_ask.id.as_str(), "status": "cancelled" },
        ]),
    );
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        reqwest::Client::new()
            .post(format!("http://{address}/threads/t/runs?after={head}"))
            .body(request.to_string())
            .send(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(response.status(), 200);
    let text = tokio::time::timeout(std::time::Duration::from_secs(5), response.text())
        .await
        .unwrap()
        .unwrap();
    let lines = sse_lines(&text);
    let events: Vec<Value> = lines
        .iter()
        .map(|(_, data)| serde_json::from_str(data).unwrap())
        .collect();
    let kinds: Vec<&str> = events
        .iter()
        .map(|event| event["type"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["RUN_STARTED", "RUN_FINISHED"], "{events:?}");
    let mut open: Vec<&str> = events[1]["outcome"]["interrupts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|interrupt| interrupt["id"].as_str().unwrap())
        .collect();
    open.sort_unstable();
    let mut asked = vec![x_ask.id.as_str(), y_ask.id.as_str()];
    asked.sort_unstable();
    assert_eq!(open, asked);
    assert_eq!(lines.last().unwrap().0, Some(head));
    assert_eq!(e.head(&t).await, head, "nothing stored");
    e.finish().await;
}

/// rv26 (F16): x's approval is open; y's run succeeds, and another y run is stopped: both
/// `RUN_FINISHED`s carry x's interrupt.
#[tokio::test]
async fn rv26_every_run_finished_carries_the_open_interrupts() {
    let (mail, _) = approval_tool("send_mail");
    let pause = Pause::new();
    let model = Model::new();
    model
        .then_for("x", Reply::call("send_mail", json!({ "to": "kim" })))
        .then_for("y", Reply::text("Done."))
        .then_for(
            "y",
            Reply::text("this takes a while")
                .in_pieces(4)
                .pause_after(1, pause.clone()),
        );
    let e = Setup::new(1, &model)
        .agent(agent_with("x").tool(mail).build().unwrap())
        .agent(agent("y"))
        .memory()
        .await;
    let t = thread("t");
    let x = e
        .a()
        .engine
        .run(RunRequest::new(&t, "x").message(said("u1", "mail kim")))
        .await
        .unwrap();
    let x_ask = interrupted(&x).await.remove(0);
    let first = e
        .a()
        .engine
        .run(RunRequest::new(&t, "y").message(said("u2", "hi y")))
        .await
        .unwrap();
    assert_eq!(wait(&first).await.outcome, Outcome::Succeeded);
    let second = e
        .a()
        .engine
        .run(RunRequest::new(&t, "y").message(said("u3", "again")))
        .await
        .unwrap();
    pause.entered().await;
    e.a().engine.cancel(&second.run_ref()).await.unwrap();
    pause.release();
    assert_eq!(wait(&second).await.outcome, Outcome::Cancelled);
    let frames = whole(&e, 0, &t).await;
    for run in [&first, &second] {
        let inside = run_frames(&frames, run.run_ref().run_id.as_str());
        let end = &inside.last().unwrap().known_event();
        assert_eq!(
            interrupt_ids(end),
            [x_ask.id.to_string()],
            "{:?}",
            as_json(end)
        );
    }
    check(&[], &events(&frames), false);
    holds_the_store(&e, &t, &[], &frames).await;
    e.finish().await;
}

/// rv27 (Q1): the application lets no one but user:1 answer; user:2's request carries the tool
/// message of a waiting client call: `ANSWER_NOT_ALLOWED`, nothing stored, the call still waits.
#[tokio::test]
async fn rv27_a_client_tool_result_from_someone_who_may_not_answer_is_refused() {
    let model = Model::new();
    model.then_for("x", Reply::call("open_page", json!({ "path": "/p1" })));
    let may_answer: Arc<MayAnswerFn> =
        Arc::new(|_question, _answer, by| futures::future::ready(Ok(by.id() == "user:1")).boxed());
    let e = Setup::new(1, &model)
        .agent(agent("x"))
        .may_answer(may_answer)
        .memory()
        .await;
    let t = thread("t");
    let run = e
        .a()
        .engine
        .run(
            RunRequest::new(&t, "x")
                .message(said("u1", "open p1"))
                .client_tools([page()]),
        )
        .await
        .unwrap();
    let call = wait(&run).await.client_tool_calls[0].id.clone();
    let head = e.head(&t).await;
    let request = body(
        &t,
        json!([{ "id": "tm-1", "role": "tool", "toolCallId": call.as_str(), "content": "open" }]),
        json!([]),
    );
    let incoming = read(e.a().store.as_ref(), &t, &request).await.unwrap();
    assert_eq!(incoming.tool_results.len(), 1);
    let error = e
        .a()
        .engine
        .receive(&t, incoming, &Author::user("2"))
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::AnswerNotAllowed);
    assert_eq!(e.head(&t).await, head, "nothing stored");
    let calls = e.base.tool_calls(&ToolCallQuery::new(&t)).await.unwrap();
    let waiting = calls.iter().find(|c| c.tool_call_id == call).unwrap();
    assert_eq!(waiting.status, ToolCallStatus::AwaitingClient);
    e.finish().await;
}

// ---- what the engine's review changed, as screens see it ----

/// A stop while the finish waits for the paced text: the run's approval is never asked; on the
/// wire the rest of the text, then `RUN_FINISHED{cancelled}` with no interrupt.
#[tokio::test]
async fn a_stop_while_the_finish_waits_shows_cancelled_and_no_question() {
    let (mail, sent) = approval_tool("send_mail");
    let model = Model::new();
    model.then_for(
        "x",
        Reply::text("a".repeat(40)).and_call("send_mail", json!({ "to": "kim" })),
    );
    let e = Setup::new(1, &model)
        .agent(
            agent_with("x")
                .tool(mail)
                .output_speed(stonetread_core::OutputSpeed::chars_per_sec(5))
                .build()
                .unwrap(),
        )
        .memory()
        .await;
    let t = thread("t");
    let mut watcher = e
        .a()
        .subscriptions
        .subscribe(&t, Subscribe::beginning())
        .await
        .unwrap();
    let run = e
        .a()
        .engine
        .run(RunRequest::new(&t, "x").message(said("u1", "write, then mail")))
        .await
        .unwrap();
    let mut seen = Vec::new();
    while !seen.iter().any(|frame: &stonetread_agui::Frame| {
        matches!(frame.known_event(), ag_ui::Event::TextMessageContent(_))
    }) {
        let next = tokio::time::timeout(std::time::Duration::from_secs(5), watcher.next())
            .await
            .expect("some text within 5 s");
        seen.push(next.unwrap().unwrap());
    }
    e.a().engine.cancel(&run.run_ref()).await.unwrap();
    assert_eq!(wait(&run).await.outcome, Outcome::Cancelled);
    let asked = e.base.questions(&QuestionQuery::new(&t)).await.unwrap();
    assert_eq!(asked.len(), 0, "{asked:?}");
    assert_eq!(sent.get(), 0);
    seen.extend(until(&mut watcher, e.head(&t).await).await);
    let inside = run_frames(&seen, run.run_ref().run_id.as_str());
    let end = as_json(&inside.last().unwrap().known_event());
    assert_eq!(end["outcome"]["type"], "cancelled", "{end}");
    assert!(end["outcome"].get("interrupts").is_none());
    let text: String = inside
        .iter()
        .filter_map(|frame| match &frame.known_event() {
            ag_ui::Event::TextMessageContent(content) => Some(content.delta.clone()),
            _ => None,
        })
        .collect();
    let stored = e.conversation(&t).await;
    let message = stored
        .iter()
        .find_map(|m| match m {
            ag_ui::Message::Assistant(a) => a.content.clone(),
            _ => None,
        })
        .unwrap();
    assert_eq!(text, message, "the screen holds the stored text");
    check(&[], &events(&seen), false);
    holds_the_store(&e, &t, &[], &seen).await;
    e.finish().await;
}

/// A carrier that fails with `INTERNAL` (an answer the store cannot read back): `RUN_ERROR` with
/// its code; a join afterwards still works and holds the store.
#[tokio::test]
async fn a_run_that_fails_with_internal_is_run_error_and_the_thread_stays_joinable() {
    let (mail, _) = approval_tool("send_mail");
    let model = Model::new();
    model.then_for("x", Reply::call("send_mail", json!({ "to": "kim" })));
    let e = Setup::new(1, &model)
        .agent(agent_with("x").tool(mail).build().unwrap())
        .probe()
        .memory()
        .await;
    let t = thread("t");
    let asking = e
        .a()
        .engine
        .run(
            RunRequest::new(&t, "x")
                .message(said("u1", "mail kim"))
                .requested_by(minsu()),
        )
        .await
        .unwrap();
    let asks = interrupted(&asking).await;
    e.a().probe.as_ref().unwrap().corrupt_answers();
    let carrier = e
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    let Outcome::Failed(error) = wait(&carrier).await.outcome else {
        panic!("the carrier did not fail")
    };
    assert_eq!(error.code(), ErrorCode::Internal);
    let frames = whole(&e, 0, &t).await;
    let inside = run_frames(&frames, carrier.run_ref().run_id.as_str());
    let end = as_json(&inside.last().unwrap().known_event());
    assert_eq!(end["type"], "RUN_ERROR");
    assert_eq!(end["code"], "INTERNAL");
    check(&[], &events(&frames), false);
    let mut joiner = e
        .a()
        .subscriptions
        .subscribe(&t, Subscribe::join())
        .await
        .unwrap();
    let caught_up = until(&mut joiner, e.head(&t).await).await;
    assert_eq!(types(&caught_up)[..2], ["RUN_STARTED", "MESSAGES_SNAPSHOT"]);
    holds_the_store(&e, &t, &[], &caught_up).await;
    e.finish().await;
}

/// A run whose engines keep dying fails with `TOO_MANY_ATTEMPTS`: a watcher sees one
/// `RUN_STARTED`, the cut text closed, and `RUN_ERROR{TOO_MANY_ATTEMPTS}`.
#[tokio::test]
async fn too_many_attempts_is_run_error_after_one_run_started() {
    let pauses: Vec<Pause> = (0..2).map(|_| Pause::new()).collect();
    let model = Model::new();
    for pause in &pauses {
        model.then_for(
            "x",
            Reply::text("hello world")
                .in_pieces(5)
                .pause_after(1, pause.clone()),
        );
    }
    let e = Setup::new(3, &model)
        .agent(agent("x"))
        .manual()
        .settings(|settings| settings.worker.max_attempts = 2)
        .memory()
        .await;
    let t = thread("t");
    let mut watcher = e.pods[2]
        .subscriptions
        .subscribe(&t, Subscribe::beginning())
        .await
        .unwrap();
    let run = e
        .a()
        .engine
        .run(RunRequest::new(&t, "x").message(said("u1", "go")))
        .await
        .unwrap();
    pauses[0].entered().await;
    e.a().tick().await;
    e.take_over(0, 1).await;
    pauses[1].entered().await;
    e.b().tick().await;
    e.take_over(1, 2).await;
    let Outcome::Failed(error) = wait(&run).await.outcome else {
        panic!("the run did not fail")
    };
    assert_eq!(error.code(), ErrorCode::TooManyAttempts);
    for pause in &pauses {
        pause.release();
    }
    let frames = until(&mut watcher, e.head(&t).await).await;
    let inside = run_frames(&frames, run.run_ref().run_id.as_str());
    let shown = types(inside);
    assert_eq!(
        shown.iter().filter(|kind| **kind == "RUN_STARTED").count(),
        1,
        "{shown:?}"
    );
    let end = as_json(&inside.last().unwrap().known_event());
    assert_eq!(end["type"], "RUN_ERROR", "{shown:?}");
    assert_eq!(end["code"], "TOO_MANY_ATTEMPTS");
    check(&[], &events(&frames), false);
    holds_the_store(&e, &t, &[], &frames).await;
    e.finish().await;
}

// ---- group F ----

/// The closing events in the library's order.
const CLOSING: [&str; 5] = [
    "TEXT_MESSAGE_END",
    "TOOL_CALL_END",
    "REASONING_MESSAGE_END",
    "REASONING_END",
    "STEP_FINISHED",
];

/// The cut reply of `taken_over`: reasoning, a call of `search` (open until the response
/// ends), then "hello wor" of "hello world", and the stream stops there.
fn cut_with_text_open(pause: &Pause) -> Reply {
    Reply::call("search", json!({ "q": "x" }))
        .and_text("hello world")
        .reasoning("thinking it over")
        .in_pieces(9)
        .pause_after(5, pause.clone())
}

/// The same, but the text "hello wor" ends (the call starts) before the stream stops.
fn cut_after_the_text(pause: &Pause) -> Reply {
    Reply::text("hello wor")
        .reasoning("thinking it over")
        .and_call("search", json!({ "q": "x" }))
        .and_text("ld")
        .pause_after(4, pause.clone())
}

/// Pod A streams `cut(pause)`, writes it, and dies at the pause; pod B takes the run over and
/// answers "done". The frames are a watcher's on pod B from the start.
async fn taken_over(
    backend: Backend,
    cut: fn(&Pause) -> Reply,
) -> Option<(
    Engines,
    ExecutionScope,
    RunHandle,
    Vec<stonetread_agui::Frame>,
)> {
    let (search, _) = gated_tool("search", |_args, _cx| PermissionDecision::Open);
    let pause = Pause::new();
    let model = Model::new();
    model
        .then_for("x", cut(&pause))
        .then_for("x", Reply::text("done"));
    let e = Setup::new(2, &model)
        .agent(agent_with("x").tool(search).build().unwrap())
        .manual()
        .on(backend)
        .await?;
    let t = thread("t");
    let mut watcher = e
        .b()
        .subscriptions
        .subscribe(&t, Subscribe::beginning())
        .await
        .unwrap();
    let run = e
        .a()
        .engine
        .run(RunRequest::new(&t, "x").message(said("u1", "go")))
        .await
        .unwrap();
    pause.entered().await;
    e.a().tick().await;
    e.take_over(0, 1).await;
    pause.release();
    assert_eq!(wait(&run).await.outcome, Outcome::Succeeded);
    let frames = until(&mut watcher, e.head(&t).await).await;
    Some((e, t, run, frames))
}

/// f1 [M][Y]: a watcher on the taker sees what was open closed, in the library's order, then
/// the new message and `RUN_FINISHED`; one `RUN_STARTED`, no `MESSAGES_SNAPSHOT`; the cut
/// messages' ends say `incomplete`, and the screen holds it.
async fn f1_a_subscriber_sees_a_takeover_close_what_was_open_and_go_on(backend: Backend) {
    let Some((e, t, run, frames)) = taken_over(backend, cut_with_text_open).await else {
        return;
    };
    let inside = run_frames(&frames, run.run_ref().run_id.as_str());
    let shown = types(inside);
    assert_eq!(
        shown.iter().filter(|kind| **kind == "RUN_STARTED").count(),
        1,
        "{shown:?}"
    );
    assert!(!shown.contains(&"MESSAGES_SNAPSHOT"), "{shown:?}");
    // The closing events come right after the cut text, before the taker's message starts.
    let cut = inside
        .iter()
        .position(|frame| matches!(&frame.known_event(), ag_ui::Event::TextMessageContent(c) if c.delta == "hello wor"))
        .unwrap_or_else(|| panic!("no cut text: {shown:?}"));
    let next_text = inside
        .iter()
        .rposition(|frame| matches!(frame.known_event(), ag_ui::Event::TextMessageStart(_)))
        .unwrap();
    let closing: Vec<&str> = shown[cut + 1..next_text]
        .iter()
        .copied()
        .filter(|kind| kind.ends_with("_END") || *kind == "STEP_FINISHED")
        .collect();
    let mut order = CLOSING.iter();
    for kind in &closing {
        assert!(
            order.any(|wanted| wanted == kind),
            "closing order {closing:?} is not the library's {CLOSING:?}"
        );
    }
    assert!(
        closing.contains(&"TEXT_MESSAGE_END") && closing.contains(&"TOOL_CALL_END"),
        "{shown:?}"
    );
    // The cut messages' ends carry `metadata.stonetread` whole, with `incomplete`.
    let cut_ends: Vec<Value> = inside[cut + 1..next_text]
        .iter()
        .map(|frame| as_json(&frame.known_event()))
        .filter(|event| {
            event["type"] == "TEXT_MESSAGE_END" || event["type"] == "REASONING_MESSAGE_END"
        })
        .collect();
    assert_ne!(cut_ends.len(), 0);
    for end in &cut_ends {
        assert_eq!(
            end["metadata"]["stonetread"],
            json!({ "author": "x", "incomplete": true }),
            "{end}"
        );
    }
    let text_end = cut_ends
        .iter()
        .find(|end| end["type"] == "TEXT_MESSAGE_END")
        .unwrap();
    let screen = client(&[], &events(&frames));
    let held = screen
        .message(&ag_ui::MessageId::from(
            text_end["messageId"].as_str().unwrap(),
        ))
        .unwrap();
    let held = serde_json::to_value(held).unwrap();
    assert_eq!(held["metadata"]["stonetread"]["incomplete"], true, "{held}");
    assert_eq!(held["content"], "hello wor");
    let last = as_json(&inside.last().unwrap().known_event());
    assert_eq!(last["type"], "RUN_FINISHED");
    check(&[], &events(&frames), false);
    // The store holds the same, but for the call that was open in the step never stored: it
    // stays on a watching screen until it joins again.
    let mut watched = digest(screen.messages());
    let cut_id = text_end["messageId"].as_str().unwrap();
    let with_call = watched.get(cut_id).cloned().unwrap();
    assert!(
        with_call.starts_with("assistant:hello wor|")
            && with_call.len() > "assistant:hello wor|".len()
    );
    watched.insert(cut_id.to_owned(), "assistant:hello wor|".to_owned());
    assert_eq!(watched, digest(&e.conversation(&t).await));
    e.finish().await;
}

/// f2: a join after the repair holds the cut message with `incomplete`.
#[tokio::test]
async fn f2_a_join_after_a_takeover_shows_the_incomplete_message() {
    let (e, t, _, _) = taken_over(Backend::Memory, cut_with_text_open)
        .await
        .unwrap();
    let mut joiner = e
        .b()
        .subscriptions
        .subscribe(&t, Subscribe::join())
        .await
        .unwrap();
    let caught_up = until(&mut joiner, e.head(&t).await).await;
    let ag_ui::Event::MessagesSnapshot(snapshot) = &caught_up[1].known_event() else {
        panic!("{:?}", types(&caught_up))
    };
    let cut = snapshot
        .messages
        .iter()
        .map(|message| serde_json::to_value(message).unwrap())
        .find(|message| message["content"] == "hello wor")
        .unwrap();
    assert_eq!(cut["metadata"]["stonetread"]["incomplete"], true, "{cut}");
    holds_the_store(&e, &t, &[], &caught_up).await;
    e.finish().await;
}

/// f1, the takeover's known limit: a message whose `END` went out before the kill
/// (its text was whole on the wire) but whose step was never stored is stored `incomplete` by
/// the taker; a watcher keeps it without `incomplete`, a later join shows it.
#[tokio::test]
async fn f1b_a_message_ended_before_the_kill_is_incomplete_only_in_the_store() {
    let (e, t, run, frames) = taken_over(Backend::Memory, cut_after_the_text)
        .await
        .unwrap();
    let inside = run_frames(&frames, run.run_ref().run_id.as_str());
    let shown = types(inside);
    // Only the call was open at the kill: the taker closes it alone.
    let cut = shown
        .iter()
        .position(|kind| *kind == "TOOL_CALL_ARGS")
        .unwrap();
    assert_eq!(shown[cut + 1], "TOOL_CALL_END", "{shown:?}");
    let watched = client(&[], &events(&frames));
    let held = watched
        .messages()
        .iter()
        .map(|message| serde_json::to_value(message).unwrap())
        .find(|message| message["content"] == "hello wor")
        .unwrap();
    assert!(
        held["metadata"]["stonetread"].get("incomplete").is_none(),
        "{held}"
    );
    let stored = e.conversation(&t).await;
    let cut_message = stored
        .iter()
        .map(|message| serde_json::to_value(message).unwrap())
        .find(|message| message["content"] == "hello wor")
        .unwrap();
    assert_eq!(cut_message["metadata"]["stonetread"]["incomplete"], true);
    check(&[], &events(&frames), false);
    e.finish().await;
}

/// f3: a stop while paced text waits: the rest goes out in one content, then the end (with
/// `incomplete` when the stored message is cut) and `RUN_FINISHED{cancelled}`.
#[tokio::test]
async fn f3_a_stop_lets_the_rest_out_then_closes() {
    let pause = Pause::new();
    let model = Model::new();
    model.then_for(
        "x",
        Reply::text("b".repeat(40))
            .in_pieces(10)
            .pause_after(2, pause.clone()),
    );
    let e = Setup::new(1, &model)
        .agent(
            agent_with("x")
                .output_speed(stonetread_core::OutputSpeed::chars_per_sec(5))
                .build()
                .unwrap(),
        )
        .memory()
        .await;
    let t = thread("t");
    let mut watcher = e
        .a()
        .subscriptions
        .subscribe(&t, Subscribe::beginning())
        .await
        .unwrap();
    let run = e
        .a()
        .engine
        .run(RunRequest::new(&t, "x").message(said("u1", "write")))
        .await
        .unwrap();
    pause.entered().await;
    let mut seen = Vec::new();
    while !seen.iter().any(|frame: &stonetread_agui::Frame| {
        matches!(frame.known_event(), ag_ui::Event::TextMessageContent(_))
    }) {
        let next = tokio::time::timeout(std::time::Duration::from_secs(5), watcher.next())
            .await
            .expect("some text within 5 s");
        seen.push(next.unwrap().unwrap());
    }
    let shown_before = seen.len();
    e.a().engine.cancel(&run.run_ref()).await.unwrap();
    pause.release();
    assert_eq!(wait(&run).await.outcome, Outcome::Cancelled);
    seen.extend(until(&mut watcher, e.head(&t).await).await);
    let after: Vec<Value> = seen[shown_before..]
        .iter()
        .map(|f| as_json(&f.known_event()))
        .collect();
    let kinds: Vec<&str> = after
        .iter()
        .map(|event| event["type"].as_str().unwrap())
        .collect();
    let end = kinds
        .iter()
        .position(|kind| *kind == "TEXT_MESSAGE_END")
        .unwrap();
    assert!(
        kinds[..end]
            .iter()
            .filter(|kind| **kind == "TEXT_MESSAGE_CONTENT")
            .count()
            <= 1,
        "the rest in one content: {kinds:?}"
    );
    let stored = e
        .base
        .messages(&stonetread_core::MessageQuery::new(&t))
        .await
        .unwrap()
        .into_iter()
        .find(|m| m.message.role == stonetread_core::Role::Assistant)
        .unwrap();
    if stored.message.incomplete {
        assert_eq!(
            after[end]["metadata"]["stonetread"]["incomplete"], true,
            "{}",
            after[end]
        );
    } else {
        assert!(after[end].get("metadata").is_none(), "{}", after[end]);
    }
    let last = after.last().unwrap();
    assert_eq!(last["type"], "RUN_FINISHED");
    assert_eq!(last["outcome"]["type"], "cancelled");
    check(&[], &events(&seen), false);
    holds_the_store(&e, &t, &[], &seen).await;
    e.finish().await;
}

on_both_stores!(f1_a_subscriber_sees_a_takeover_close_what_was_open_and_go_on);

// ---- group G, through the engine ----

/// g4 [Y], through the engine: pod A runs 20 runs while pod B appends a person's message during
/// each; a subscriber on each pod from the beginning gets the same seqs 1..H, no gap, no repeat.
async fn g4_delivery_is_gapless_and_in_order_across_two_engines(backend: Backend) {
    let model = Model::new();
    let pauses: Vec<Pause> = (0..20).map(|_| Pause::new()).collect();
    for pause in &pauses {
        model.then_for(
            "x",
            Reply::text("one two three")
                .in_pieces(4)
                .pause_after(1, pause.clone()),
        );
    }
    let Some(e) = Setup::new(2, &model).agent(agent("x")).on(backend).await else {
        return;
    };
    let t = thread("t");
    let mut watchers = Vec::new();
    for pod in &e.pods {
        watchers.push(
            pod.subscriptions
                .subscribe(&t, Subscribe::beginning())
                .await
                .unwrap(),
        );
    }
    for (n, pause) in pauses.iter().enumerate() {
        let run = e
            .a()
            .engine
            .run(RunRequest::new(&t, "x").message(said(&format!("q{n}"), "go on")))
            .await
            .unwrap();
        pause.entered().await;
        e.b()
            .engine
            .append(&t, vec![said(&format!("b{n}"), "meanwhile")])
            .await
            .unwrap();
        pause.release();
        wait(&run).await;
    }
    let head = e.head(&t).await;
    let mut seen = Vec::new();
    for watcher in &mut watchers {
        let frames = until(watcher, head).await;
        let seqs: Vec<u64> = frames.iter().filter_map(|frame| frame.seq).collect();
        assert_eq!(seqs, (1..=head).collect::<Vec<_>>());
        check(&[], &events(&frames), false);
        seen.push(seqs);
    }
    assert_eq!(seen[0], seen[1]);
    e.finish().await;
}

on_both_stores!(g4_delivery_is_gapless_and_in_order_across_two_engines);

// ---- ruling D1b: a request's `tools` can only narrow the asking run's client tools ----

/// x offers `asked_with` to the model, then waits for an approval. A request answers it through
/// `resume` and offers `offered` (AG-UI always sends `tools`): the carrier offers no client
/// tool; a call of `open_page` gets the engine's answer for a tool it does not have, and no
/// client tool question opens.
async fn d1b_the_carrier_offers_no_client_tool(asked_with: Vec<ToolSpec>, offered: Value) {
    let (mail, sent) = approval_tool("send_mail");
    let model = Model::new();
    model
        .then_for("x", Reply::call("send_mail", json!({ "to": "kim" })))
        .then_for(
            "x",
            Reply::call("open_page", json!({ "path": "/p1" })).allow_unoffered(),
        )
        .then_for("x", Reply::text("I cannot open pages here."));
    let e = Setup::new(1, &model)
        .agent(agent_with("x").tool(mail).build().unwrap())
        .memory()
        .await;
    let t = thread("t");
    let asking = e
        .a()
        .engine
        .run(
            RunRequest::new(&t, "x")
                .message(said("u1", "mail kim, then open p1"))
                .client_tools(asked_with.clone())
                .requested_by(minsu()),
        )
        .await
        .unwrap();
    let asks = interrupted(&asking).await;
    let requests = model.provider.requests_for("x");
    assert_eq!(
        requests[0].tool_names().contains(&"open_page"),
        !asked_with.is_empty(),
        "what the asking run offered: {:?}",
        requests[0].tool_names()
    );
    let mut request = body(
        &t,
        json!([]),
        json!([{ "interruptId": asks[0].id.as_str(), "status": "resolved", "payload": { "approved": true } }]),
    );
    request["tools"] = offered.clone();
    let incoming = read(e.a().store.as_ref(), &t, &request).await.unwrap();
    assert_eq!(
        incoming.client_tools.len(),
        offered.as_array().unwrap().len()
    );
    let received = e.a().engine.receive(&t, incoming, &minsu()).await.unwrap();
    assert_eq!(received.continued.len(), 1);
    assert_eq!(
        wait(&received.continued[0]).await.outcome,
        Outcome::Succeeded
    );
    assert_eq!(sent.get(), 1);
    let requests = model.provider.requests_for("x");
    for carried in &requests[1..] {
        assert!(
            !carried.tool_names().contains(&"open_page"),
            "the carrier offers no client tool: {:?}",
            carried.tool_names()
        );
    }
    let calls = e.base.tool_calls(&ToolCallQuery::new(&t)).await.unwrap();
    let opened = calls.iter().find(|call| call.name == "open_page").unwrap();
    assert_ne!(opened.status, ToolCallStatus::AwaitingClient);
    let questions = e.base.questions(&QuestionQuery::new(&t)).await.unwrap();
    assert!(
        questions
            .iter()
            .all(|question| question.kind != stonetread_core::QuestionKind::ClientTool),
        "{questions:?}"
    );
    let answered = requests[2]
        .messages()
        .iter()
        .find_map(|message| match message {
            stonetread_core::ChatMessage::Tool {
                tool_call_id,
                content,
                ..
            } if tool_call_id.as_str() == opened.tool_call_id.as_str() => Some(content.clone()),
            _ => None,
        })
        .expect("the call of open_page got a result");
    assert!(answered.contains("open_page"), "{answered}");
    e.finish().await;
}

/// The asking run offered `open_page`; the answer's request offers none (`tools: []`).
#[tokio::test]
async fn d1b_a_request_with_no_tools_gives_the_carrier_no_client_tool() {
    d1b_the_carrier_offers_no_client_tool(vec![page()], json!([])).await;
}

/// The asking run offered none; the answer's request offers `open_page`: the carrier's tools
/// can only narrow the asking run's (the lead's amendment of D1b).
#[tokio::test]
async fn d1b_a_request_cannot_add_a_client_tool_the_asking_run_did_not_offer() {
    let offered = json!([{
        "name": "open_page",
        "description": "Opens a page of the app.",
        "parameters": { "type": "object", "properties": { "path": { "type": "string" } } },
    }]);
    d1b_the_carrier_offers_no_client_tool(Vec::new(), offered).await;
}

// ---- a delete seen from the other process ----

/// D30 [M][Y]: pod A writes to a thread and deletes it before pod B's tailer has read the new
/// events (they are purged). B's screen gets `stonetread.closing` with reason
/// `thread_deleted`, as A's would, with no `STORE_FAILED` and no ERROR log; B's watch says
/// `deleted`.
async fn d30_a_delete_seen_from_the_other_process_says_closing(backend: Backend) {
    let model = Model::new();
    model.then_for("x", Reply::text("hello"));
    let Some(e) = Setup::new(2, &model)
        .agent(agent("x"))
        .manual_tailer()
        .on(backend)
        .await
    else {
        return;
    };
    let t = thread("t");
    let run = e
        .a()
        .engine
        .run(RunRequest::new(&t, "x").message(said("u1", "hi")))
        .await
        .unwrap();
    wait(&run).await;
    let mut screen = e
        .b()
        .subscriptions
        .subscribe(&t, Subscribe::join())
        .await
        .unwrap();
    let mut watch = e.b().subscriptions.watch(vec![t.clone()]).await.unwrap();
    let head = e.head(&t).await;
    e.b().tailer.wake(&t);
    e.b().tailer.tick().await;
    until(&mut screen, head).await;
    // New events B has not read, then the delete, which purges them.
    e.a()
        .engine
        .append(&t, vec![said("u2", "one more")])
        .await
        .unwrap();
    let captured = support::capture_errors();
    e.a().engine.delete_thread(&t).await.unwrap();
    for _ in 0..3 {
        e.b().tailer.wake(&t);
        e.b().tailer.tick().await;
    }
    let mut rest = Vec::new();
    loop {
        let next = tokio::time::timeout(std::time::Duration::from_secs(5), screen.next())
            .await
            .expect("the screen's stream ends within 5 s");
        match next {
            Some(frame) => rest.push(frame.expect("no STORE_FAILED for a delete")),
            None => break,
        }
    }
    let last = as_json(&rest.last().expect("a closing").known_event());
    assert_eq!(last["type"], "RUN_FINISHED", "{:?}", types(&rest));
    let closing = rest
        .iter()
        .map(|frame| as_json(&frame.known_event()))
        .find(|event| event["name"] == "stonetread.closing")
        .unwrap_or_else(|| panic!("no closing: {:?}", types(&rest)));
    assert_eq!(closing["value"]["reason"], "thread_deleted");
    let update = tokio::time::timeout(std::time::Duration::from_secs(5), watch.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(update.deleted, "{update:?}");
    assert_eq!(
        captured.errors(),
        Vec::<String>::new(),
        "no ERROR for a delete"
    );
    e.finish().await;
}

on_both_stores!(d30_a_delete_seen_from_the_other_process_says_closing);

// ---- decision F6: a model's deltas are one stored event per message per write cycle ----

/// On both stores, a reply of 200 multi-byte characters in pieces of
/// one; after one write cycle the watcher has one content frame for the 80 so far; a join and an
/// `after(n)` at that frame, then the rest: the text each holds equals the stored message, and the
/// watcher got one content frame per batch.
async fn a_live_watcher_a_join_and_a_reconnect_hold_the_same_text(backend: Backend) {
    let text: String = "가나다라마바사아자차카타파하🙂"
        .chars()
        .cycle()
        .take(200)
        .collect();
    let pause = Pause::new();
    let model = Model::new();
    model.then_for(
        "x",
        Reply::text(text.clone())
            .in_pieces(1)
            .pause_after(80, pause.clone()),
    );
    let Some(e) = Setup::new(1, &model)
        .agent(agent("x"))
        .manual()
        .on(backend)
        .await
    else {
        return;
    };
    let t = thread("t");
    let mut watcher = e
        .a()
        .subscriptions
        .subscribe(&t, Subscribe::beginning())
        .await
        .unwrap();
    let run = e
        .a()
        .engine
        .run(RunRequest::new(&t, "x").message(said("u1", "write")))
        .await
        .unwrap();
    pause.entered().await;
    e.a().tick().await;
    let mut a_frames = until(&mut watcher, e.head(&t).await).await;
    let contents = |frames: &[stonetread_agui::Frame]| -> Vec<(u64, String)> {
        frames
            .iter()
            .filter_map(|frame| match &frame.known_event() {
                ag_ui::Event::TextMessageContent(content) => {
                    Some((frame.seq.unwrap_or(0), content.delta.clone()))
                }
                _ => None,
            })
            .collect()
    };
    let first = contents(&a_frames);
    assert_eq!(first.len(), 1, "one content frame for the first batch");
    let so_far: String = text.chars().take(80).collect();
    assert_eq!(first[0].1, so_far);
    let at = first[0].0;
    let mut joiner = e
        .a()
        .subscriptions
        .subscribe(&t, Subscribe::join())
        .await
        .unwrap();
    let mut reconnect = e
        .a()
        .subscriptions
        .subscribe(&t, Subscribe::after(at))
        .await
        .unwrap();
    let a_at_n: Vec<stonetread_agui::Frame> = a_frames
        .iter()
        .take_while(|frame| frame.seq.is_none_or(|seq| seq <= at))
        .cloned()
        .collect();
    pause.release();
    assert_eq!(wait(&run).await.outcome, Outcome::Succeeded);
    let head = e.head(&t).await;
    a_frames.extend(until(&mut watcher, head).await);
    let b_frames = until(&mut joiner, head).await;
    let c_frames = until(&mut reconnect, head).await;
    let stored = e.conversation(&t).await;
    let answer = stored
        .iter()
        .find_map(|message| match message {
            ag_ui::Message::Assistant(assistant) => assistant.content.clone(),
            _ => None,
        })
        .unwrap();
    assert_eq!(answer, text);
    let text_of = |frames: &[stonetread_agui::Frame]| -> String {
        client(&[], &events(frames))
            .messages()
            .iter()
            .find_map(|message| match message {
                ag_ui::Message::Assistant(assistant) => assistant.content.clone(),
                _ => None,
            })
            .unwrap_or_default()
    };
    assert_eq!(text_of(&a_frames), text, "the watcher");
    assert_eq!(text_of(&b_frames), text, "the joiner");
    let mut reconnected = a_at_n.clone();
    reconnected.extend(c_frames.iter().cloned());
    assert_eq!(text_of(&reconnected), text, "the reconnect");
    // One content frame per batch: the cycle at the pause, then the finish's.
    assert_eq!(contents(&a_frames).len(), 2, "{:?}", types(&a_frames));
    check(&[], &events(&a_frames), false);
    holds_the_store(&e, &t, &[], &a_frames).await;
    holds_the_store(&e, &t, &[], &b_frames).await;
    e.finish().await;
}

on_both_stores!(a_live_watcher_a_join_and_a_reconnect_hold_the_same_text);

// ---- decisions.md 12: who let a call through, on its result ----

/// The tool message of `call` in a list of AG-UI messages, as JSON.
fn tool_message_of(messages: &[ag_ui::Message], call: &str) -> Value {
    messages
        .iter()
        .map(|message| serde_json::to_value(message).unwrap())
        .find(|message| message["role"] == "tool" && message["toolCallId"] == call)
        .unwrap_or_else(|| panic!("no tool message for {call}"))
}

/// On both stores, a call a person approved; a watcher's `TOOL_CALL_RESULT`
/// is the tool's own output with `allowedBy` and `approvedBy`, the screen's client holds them on
/// the tool message, and a join's snapshot says the same.
async fn the_live_result_and_the_snapshot_say_the_same_about_who_allowed_it(backend: Backend) {
    let (mail, sent) = approval_tool("send_mail");
    let model = Model::new();
    model
        .then_for("x", Reply::call("send_mail", json!({ "to": "kim" })))
        .then_for("x", Reply::text("Sent."));
    let Some(e) = Setup::new(1, &model)
        .agent(agent_with("x").tool(mail).build().unwrap())
        .on(backend)
        .await
    else {
        return;
    };
    let t = thread("t");
    let mut watcher = e
        .a()
        .subscriptions
        .subscribe(&t, Subscribe::beginning())
        .await
        .unwrap();
    let asking = e
        .a()
        .engine
        .run(
            RunRequest::new(&t, "x")
                .message(said("u1", "mail kim"))
                .requested_by(minsu()),
        )
        .await
        .unwrap();
    let asks = interrupted(&asking).await;
    let carrier = e
        .a()
        .engine
        .answer(&t, vec![Answer::approve(asks[0].id.clone())], &minsu())
        .await
        .unwrap();
    wait(&carrier).await;
    assert_eq!(sent.get(), 1);
    let frames = until(&mut watcher, e.head(&t).await).await;
    let result = frames
        .iter()
        .map(|frame| as_json(&frame.known_event()))
        .find(|event| event["type"] == "TOOL_CALL_RESULT")
        .unwrap();
    let call = result["toolCallId"].as_str().unwrap().to_owned();
    assert_eq!(
        result["content"], "sent",
        "the tool's own output, not a wrapper"
    );
    let marks = &result["metadata"]["stonetread"];
    assert_eq!(marks["allowedBy"], "approval", "{result}");
    assert_eq!(marks["approvedBy"]["id"], "user:1", "{result}");
    let held = tool_message_of(client(&[], &events(&frames)).messages(), &call);
    assert_eq!(
        held["metadata"]["stonetread"]["allowedBy"], "approval",
        "{held}"
    );
    assert_eq!(
        held["metadata"]["stonetread"]["approvedBy"],
        marks["approvedBy"]
    );
    let mut joiner = e
        .a()
        .subscriptions
        .subscribe(&t, Subscribe::join())
        .await
        .unwrap();
    let caught_up = until(&mut joiner, e.head(&t).await).await;
    let ag_ui::Event::MessagesSnapshot(snapshot) = &caught_up[1].known_event() else {
        panic!("{:?}", types(&caught_up))
    };
    let in_snapshot = tool_message_of(&snapshot.messages, &call);
    assert_eq!(in_snapshot["content"], "sent");
    assert_eq!(
        in_snapshot["metadata"]["stonetread"]["allowedBy"],
        "approval"
    );
    assert_eq!(
        in_snapshot["metadata"]["stonetread"]["approvedBy"],
        marks["approvedBy"]
    );
    check(&[], &events(&frames), false);
    holds_the_store(&e, &t, &[], &frames).await;
    e.finish().await;
}

on_both_stores!(the_live_result_and_the_snapshot_say_the_same_about_who_allowed_it);
