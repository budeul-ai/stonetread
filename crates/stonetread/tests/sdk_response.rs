//! The public SDK correlates completion with the ID of the HTTP request it sent.
#![allow(clippy::unwrap_used)]
#[path = "sdk_response/delegated.rs"]
mod delegated;
mod support;

use ag_ui::client::{RunEnd, Thread, transport::HttpTransport};
use axum::{Router, extract::State, http::StatusCode, routing::post};
use serde_json::json;
use stonetread::{ErrorCode, ExecutionScope};
use stonetread::{
    agui,
    prelude::*,
    testing::{Reply, ScriptedProvider},
};
use support::{approval_tool, builder, runs, scripted_agent, within};

async fn post_run(
    State(runtime): State<Runtime>,
    agui::Input(request): agui::Input,
) -> std::result::Result<agui::Sse, (StatusCode, String)> {
    agui::respond(
        &runtime,
        &ThreadId::from(request.thread_id.as_str()),
        "assistant",
        &request,
        &Author::user("sam"),
        None,
    )
    .await
    .map(agui::sse)
    .map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))
}

#[tokio::test]
async fn rust_sdk_reads_success_replay_and_approval_over_http() {
    let store = MemoryStore::new();
    let model = ScriptedProvider::new()
        .then_text("first")
        .then(Reply::call("send", json!({})))
        .then_text("sent");
    let runtime = builder(&store, &model)
        .agent(scripted_agent("assistant", vec![approval_tool("send")]))
        .build()
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/runs", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/runs", post(post_run))
        .with_state(runtime.clone());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    for id in ["req-a", "req-a", "req-b"] {
        let mut client = Thread::new(HttpTransport::new(&url).unwrap(), "t");
        client.set_next_run_id(id);
        let report = within(
            "SDK POST",
            client
                .send_message(ag_ui::Message::user("m1", "hello"))
                .unwrap()
                .collect_report(),
        )
        .await;
        assert!(matches!(report.end, RunEnd::Success { .. }), "{report:?}");
        assert!(report.diagnostics.is_empty(), "{report:?}");
        assert!(client.messages().iter().any(
            |m| matches!(m,ag_ui::Message::Assistant(a) if a.content.as_deref()==Some("first"))
        ));
    }
    assert_eq!(runs(&store, &ThreadId::from("t")).await.len(), 1);
    let mut client = Thread::new(HttpTransport::new(&url).unwrap(), "t");
    client.set_next_run_id("req-approval");
    let report = within(
        "SDK approval request",
        client.send("send please").unwrap().collect_report(),
    )
    .await;
    let RunEnd::Interrupted { interrupts } = report.end else {
        panic!("unexpected {report:?}")
    };
    assert_eq!(interrupts.len(), 1);
    let mut previous = Thread::new(HttpTransport::new(&url).unwrap(), "t");
    previous.set_next_run_id("another-delivery");
    let report = within(
        "replay during unrelated approval",
        previous
            .send_message(ag_ui::Message::user("m1", "hello"))
            .unwrap()
            .collect_report(),
    )
    .await;
    assert!(matches!(report.end, RunEnd::Success { .. }), "{report:?}");
    client.set_next_run_id("req-resume");
    let report = within(
        "SDK approval answer",
        client
            .resume(&interrupts[0], json!({"approved":true}))
            .unwrap()
            .collect_report(),
    )
    .await;
    assert!(matches!(report.end, RunEnd::Success { .. }), "{report:?}");
    assert!(report.diagnostics.is_empty(), "{report:?}");
    assert_eq!(runs(&store, &ThreadId::from("t")).await.len(), 3);
    // An unknown agent/model failure belongs to this request, even when no assistant text was emitted.
    let report = within(
        "SDK run failure",
        client.send("one more").unwrap().collect_report(),
    )
    .await;
    assert!(matches!(report.end, RunEnd::Failed { .. }), "{report:?}");
    assert!(
        !report.diagnostics.iter().any(|d| d.kind == "protocol"),
        "{report:?}"
    );
    assert_eq!(model.requests().len(), 4);
    task.abort();
    runtime.shutdown().await;
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn stored_post_receipts_follow_absorption_and_survive_another_connection()
-> anyhow::Result<()> {
    use stonetread::testing::Pause;
    use stonetread_store::testing::TestDatabase;
    let Some(db) = TestDatabase::create("st_sdk_receipts").await else {
        return Ok(());
    };
    let thread = ThreadId::from("t");
    let by = Author::user("sam");
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(Reply::text("busy").pause_after(0, pause.clone()))
        .then_text("both");
    let runtime = Runtime::builder()
        .store(db.store())
        .model_provider(model.clone())
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let first = runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .requested_by(Author::user("other"))
                .message(Message::user("already running")),
        )
        .await?;
    within("busy model", pause.entered()).await;
    let body = |wire_id: &str, msg_id: &str| {
        agui::decode(
            json!({"protocolVersion":"1.0",
        "threadId":"t","runId":wire_id,"state":{},"tools":[],"context":[],"forwardedProps":{},
        "messages":[{"role":"user","id":msg_id,"content":msg_id}]})
            .to_string()
            .as_bytes(),
        )
    };
    let _one = agui::respond_run(&runtime, &thread, "assistant", &body("r1", "u1")?, &by).await?;
    let _two = agui::respond_run(&runtime, &thread, "assistant", &body("r2", "u2")?, &by).await?;
    let conflict = agui::respond_run(&runtime, &thread, "assistant", &body("r1", "extra")?, &by)
        .await
        .unwrap_err();
    assert_eq!(conflict.code(), ErrorCode::InvalidArgument);
    assert!(
        !runtime
            .stored_messages(&thread)
            .await?
            .iter()
            .any(|m| m.id.as_str() == "extra")
    );
    pause.release();
    first.wait().await?;
    let reader = Runtime::builder()
        .store(db.second_store().await)
        .model_provider(model.clone())
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    for id in ["r1", "r2", "r3"] {
        let message = if id == "r1" { "u1" } else { "u2" };
        let mut replay =
            agui::respond_run(&reader, &thread, "assistant", &body(id, message)?, &by).await?;
        let mut events = Vec::new();
        within("durable receipt replay", async {
            while let Some(frame) = replay.next().await {
                events.push(frame.unwrap().known_event());
            }
        })
        .await;
        assert!(matches!(events.first(),Some(agui::Event::RunStarted(s)) if s.run_id.as_str()==id));
        assert!(matches!(events.last(),Some(agui::Event::RunFinished(s)) if s.run_id.as_str()==id));
        assert_eq!(support::sse::shown_text(events.iter()), "both");
    }
    model.assert_done();
    runtime.shutdown().await;
    reader.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_post_resuming_two_agents_keeps_both_new_interrupts() -> anyhow::Result<()> {
    let store = MemoryStore::new();
    let mut model = ScriptedProvider::new();
    for _ in 0..4 {
        model = model.then_call("send", json!({}));
    }
    let runtime = builder(&store, &model)
        .agent(scripted_agent("a", vec![approval_tool("send")]))
        .agent(scripted_agent("b", vec![approval_tool("send")]))
        .build()
        .await?;
    let thread = ThreadId::from("two");
    let author = Author::user("sam");
    for agent in ["a", "b"] {
        runtime
            .run(
                RunRequest::new(&thread, agent)
                    .requested_by(author.clone())
                    .message(Message::user("send").author(author.clone())),
            )
            .await?
            .wait()
            .await?;
    }
    let open = agui::snapshot(&runtime, &thread).await?.pending_questions;
    assert_eq!(open.len(), 2);
    let resume: Vec<_> = open
        .iter()
        .map(|q| {
            json!({
                "interruptId":q.id.as_str(),"status":"resolved","payload":{"approved":true}
            })
        })
        .collect();
    let request = agui::decode(
        json!({"threadId":"two","runId":"both",
        "protocolVersion":"1.0","state":{},"messages":[],"tools":[],"context":[],
        "forwardedProps":{},"resume":resume})
        .to_string()
        .as_bytes(),
    )?;
    let mut stream = agui::respond_run(&runtime, &thread, "a", &request, &author).await?;
    let mut ids = Vec::new();
    within("both carriers", async {
        while let Some(frame) = stream.next().await {
            match frame.unwrap().known_event() {
                agui::Event::RunFinished(end) => {
                    let Some(ag_ui::RunOutcome::Interrupt { interrupts }) = end.outcome else {
                        panic!("expected two interrupts, got {end:?}");
                    };
                    ids.extend(interrupts.into_iter().map(|q| q.id));
                }
                agui::Event::RunError(error) => panic!("request failed: {error:?}"),
                _ => {}
            }
        }
    })
    .await;
    ids.sort();
    let mut current: Vec<_> = agui::snapshot(&runtime, &thread)
        .await?
        .pending_questions
        .into_iter()
        .map(|q| q.id.to_string())
        .collect();
    current.sort();
    assert_eq!(ids.len(), 2);
    assert_eq!(ids, current);
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn replay_after_pruning_restores_only_the_requested_runs_material() -> anyhow::Result<()> {
    use std::time::Duration;
    use stonetread::Store;
    let store = MemoryStore::new();
    let model = ScriptedProvider::new()
        .then_text("own reply")
        .then_text("later reply");
    let runtime = builder(&store, &model)
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await?;
    let thread = ThreadId::from("t");
    let author = Author::user("sam");
    let make = |run: &str, user: &str| {
        agui::decode(json!({
        "protocolVersion":"1.0","threadId":"t","runId":run,"state":{},"tools":[],
        "context":[],"forwardedProps":{},"messages":[{"id":user,"role":"user","content":user}]
    }).to_string().as_bytes())
    };
    for (id, message) in [("first", "u1"), ("second", "u2")] {
        let mut response =
            agui::respond_run(&runtime, &thread, "assistant", &make(id, message)?, &author).await?;
        while let Some(frame) = response.next().await {
            frame?;
        }
    }
    let removed = store
        .prune_events(&ExecutionScope::from(&thread), Duration::ZERO, 1000)
        .await?;
    assert!(removed.removed > 0);
    let mut replay = agui::respond_run(
        &runtime,
        &thread,
        "assistant",
        &make("first", "u1")?,
        &author,
    )
    .await?;
    let mut snapshot = None;
    let mut success = false;
    while let Some(frame) = replay.next().await {
        match frame?.known_event() {
            agui::Event::MessagesSnapshot(value) => snapshot = Some(value.messages),
            agui::Event::RunFinished(value) => {
                success = matches!(value.outcome, Some(ag_ui::RunOutcome::Success));
            }
            agui::Event::RunError(error) => panic!("replay failed: {error:?}"),
            _ => {}
        }
    }
    let messages = snapshot.unwrap();
    assert_eq!(messages.len(), 2);
    assert!(
        matches!(&messages[1],agui::Message::Assistant(a) if a.content.as_deref()==Some("own reply"))
    );
    assert!(success);
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}

fn proof_request(
    id: &str,
    users: serde_json::Value,
    answers: serde_json::Value,
    tools: serde_json::Value,
) -> agui::RunAgentInput {
    let mut body = support::request(&ThreadId::from("proofs"), users, answers, tools);
    body.run_id = id.into();
    body
}

async fn drain_proof_post(runtime: &Runtime, body: &agui::RunAgentInput) -> anyhow::Result<()> {
    let mut sub = agui::respond_run(
        runtime,
        &ThreadId::from("proofs"),
        "assistant",
        body,
        &Author::user("sam"),
    )
    .await?;
    within("verified POST", async move {
        while let Some(frame) = sub.next().await {
            let _ = frame?;
        }
        Ok(())
    })
    .await
}

async fn proof_error(runtime: &Runtime, body: &agui::RunAgentInput, by: &Author) -> ErrorCode {
    agui::respond_run(runtime, &ThreadId::from("proofs"), "assistant", body, by)
        .await
        .unwrap_err()
        .code()
}

async fn verified_request_replays(builder: stonetread::RuntimeBuilder) -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then(Reply::call("send", json!({})))
        .then_text("approved")
        .then(Reply::call("screen", json!({})))
        .then_text("result accepted");
    let runtime = builder
        .model_provider(model.clone())
        .agent(scripted_agent("assistant", vec![approval_tool("send")]))
        .build()
        .await?;
    let by = Author::user("sam");
    let thread = ThreadId::from("proofs");
    let user = |id: &str, content: &str| json!({"id":id,"role":"user","content":content});
    let opening = proof_request("ask", json!([user("m1", "send")]), json!([]), json!([]));
    drain_proof_post(&runtime, &opening).await?;
    let q = agui::snapshot(&runtime, &thread).await?.pending_questions[0]
        .id
        .to_string();
    let answer = |id: &str, decision: bool| {
        proof_request(
            id,
            json!([user("m1", "history echo")]),
            json!([{"interruptId":q,"status":"resolved","payload":{"approved":decision}}]),
            json!([]),
        )
    };
    drain_proof_post(&runtime, &answer("approved", true)).await?;
    drain_proof_post(&runtime, &answer("approved", true)).await?;
    drain_proof_post(&runtime, &answer("approved-copy", true)).await?;
    for id in ["approved", "changed-answer"] {
        let err = agui::respond_run(&runtime, &thread, "assistant", &answer(id, false), &by)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidArgument);
    }
    assert_eq!(
        proof_error(&runtime, &answer("approved", true), &Author::user("other")).await,
        ErrorCode::InvalidArgument
    );
    let extra = proof_request(
        "approved",
        json!([]),
        json!([{"interruptId":"unknown","status":"resolved","payload":{"approved":true}}]),
        json!([]),
    );
    assert!(
        agui::respond_run(&runtime, &thread, "assistant", &extra, &by)
            .await
            .is_err()
    );
    let screen = proof_request(
        "screen",
        json!([user("m1", "earlier input"), user("m2", "show")]),
        json!([]),
        json!([{"name":"screen","description":"browser tool","parameters":{"type":"object"}}]),
    );
    drain_proof_post(&runtime, &screen).await?;
    let call = agui::snapshot(&runtime, &thread).await?.pending_questions[0]
        .id
        .to_string();
    let result = |id: &str, value: &str| {
        proof_request(
            id,
            json!([user("m1","echo"),user("m2","echo"),{"id":"client-output","role":"tool","toolCallId":call,"content":value}]),
            json!([]),
            json!([]),
        )
    };
    drain_proof_post(&runtime, &result("answer-screen", "blue")).await?;
    drain_proof_post(&runtime, &result("answer-screen", "blue")).await?;
    drain_proof_post(&runtime, &result("again-screen", "blue")).await?;
    for id in ["answer-screen", "conflicting-screen"] {
        assert_eq!(
            agui::respond_run(&runtime, &thread, "assistant", &result(id, "green"), &by)
                .await
                .unwrap_err()
                .code(),
            ErrorCode::InvalidArgument
        );
    }
    // An old request whose accepted user is absent cannot attach to an unrelated old message.
    let unrelated = proof_request("screen", json!([user("m1", "echo")]), json!([]), json!([]));
    assert_eq!(
        proof_error(&runtime, &unrelated, &by).await,
        ErrorCode::InvalidArgument
    );
    assert_eq!(model.requests().len(), 4);
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn verified_request_replays_on_memory() -> anyhow::Result<()> {
    Box::pin(verified_request_replays(
        Runtime::builder().store(MemoryStore::new()),
    ))
    .await
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn verified_request_replays_on_mysql() -> anyhow::Result<()> {
    let Some(db) = stonetread_store::testing::TestDatabase::create("st_receipt_proofs").await
    else {
        return Ok(());
    };
    Box::pin(verified_request_replays(
        Runtime::builder().store(db.store()),
    ))
    .await
}

/// Read a single tracked POST to its terminal frame, using a caller-chosen wire ID.
async fn card_post(
    rt: &Runtime,
    run: &str,
    messages: serde_json::Value,
    resume: serde_json::Value,
) -> Vec<serde_json::Value> {
    card_post_as(rt, run, messages, resume, "sam").await
}

async fn card_post_as(
    rt: &Runtime,
    run: &str,
    messages: serde_json::Value,
    resume: serde_json::Value,
    author: &str,
) -> Vec<serde_json::Value> {
    post_with_tools(rt, run, messages, resume, author, json!([])).await
}

async fn post_with_tools(
    rt: &Runtime,
    run: &str,
    messages: serde_json::Value,
    resume: serde_json::Value,
    author: &str,
    tools: serde_json::Value,
) -> Vec<serde_json::Value> {
    let request = agui::decode(
        json!({
            "protocolVersion":"1.0","threadId":"cards","runId":run,"state":{},
            "messages": messages, "tools":tools, "context":[], "forwardedProps":{}, "resume":resume,
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap();
    let mut stream = agui::respond(
        rt,
        &ThreadId::from("cards"),
        "assistant",
        &request,
        &Author::user(author),
        None,
    )
    .await
    .unwrap();
    within("the POST ends without a later answer", async {
        let mut events = vec![];
        while let Some(frame) = stream.next().await {
            events.push(serde_json::to_value(frame.unwrap().known_event()).unwrap());
        }
        assert_eq!(events[0]["type"], "RUN_STARTED");
        let end = events.last().unwrap();
        assert_eq!(end["type"], "RUN_FINISHED", "{events:?}");
        assert_eq!(end["runId"], run);
        events
    })
    .await
}

fn cards(events: &[serde_json::Value]) -> Vec<String> {
    events.last().unwrap()["outcome"]["interrupts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|i| i["id"].as_str().unwrap().to_owned())
        .collect()
}

async fn card_boundary(
    store: std::sync::Arc<dyn stonetread::Store>,
    clock: stonetread::ClockOffset,
    expire: bool,
) {
    use std::time::Duration;
    let model = ScriptedProvider::new()
        .then_call("send", json!({}))
        .then_text("continued");
    let rt = Runtime::builder()
        .store(store)
        .clock(clock.clone())
        .model_provider(model.clone())
        .limits(stonetread::ExecutionLimits {
            question_timeout: Some(Duration::from_mins(15)),
            ..stonetread::ExecutionLimits::default()
        })
        .agent(scripted_agent("assistant", vec![approval_tool("send")]))
        .build()
        .await
        .unwrap();
    let first = json!({"role":"user","id":"m1","content":"send"});
    let asked = card_post(&rt, "r1", json!([first]), json!([])).await;
    let ids = cards(&asked);
    assert_eq!(ids.len(), 1);
    let skip = json!([{"interruptId":ids[0],"status":"cancelled"}]);
    if expire {
        clock.advance(Duration::from_secs(901));
        let thread = ThreadId::from("cards");
        support::wait_until("the automatic continuation", || async {
            rt.stored_messages(&thread)
                .await
                .unwrap()
                .iter()
                .any(|m| m.content == "continued")
                && rt.thread_activity(&thread).await.unwrap().is_idle()
        })
        .await;
        let retry = card_post(&rt, "r2", json!([first]), skip).await;
        assert!(cards(&retry).is_empty(), "{retry:?}");
        assert!(retry.iter().any(|v| v["delta"] == "continued"), "{retry:?}");
    } else {
        let both = json!([first,{"role":"user","id":"m2","content":"status?"}]);
        let blocked = card_post(&rt, "r2", both.clone(), skip.clone()).await;
        assert_eq!(cards(&blocked), ids);
        let approved = card_post(
            &rt,
            "r3",
            both.clone(),
            json!([{"interruptId":ids[0],"status":"resolved","payload":{"approved":true}}]),
        )
        .await;
        assert!(
            approved.iter().any(|v| v["delta"] == "continued"),
            "{approved:?}"
        );
        let replay = card_post(&rt, "r2", both, skip).await;
        assert_eq!(replay, blocked);
    }
    let original = card_post(&rt, "r1", json!([first]), json!([])).await;
    assert_eq!(cards(&original), ids);
    rt.shutdown().await;
    model.assert_done();
}

/// Drive just one expiry, without letting a sweep expire the second card as well.
async fn one_of_two_expired(
    store: std::sync::Arc<dyn stonetread::Store>,
    clock: stonetread::ClockOffset,
) {
    use std::time::Duration;
    let model =
        ScriptedProvider::new().then(Reply::call("send", json!({})).and_call("post", json!({})));
    let rt = Runtime::builder()
        .store(store.clone())
        .clock(clock.clone())
        .manual_ticks()
        .model_provider(model.clone())
        .limits(stonetread::ExecutionLimits {
            question_timeout: Some(Duration::from_mins(15)),
            ..stonetread::ExecutionLimits::default()
        })
        .agent(scripted_agent(
            "assistant",
            vec![approval_tool("send"), approval_tool("post")],
        ))
        .build()
        .await
        .unwrap();
    let first = json!([{"role":"user","id":"both","content":"send and post"}]);
    let asked = card_post(&rt, "both", first.clone(), json!([])).await;
    let ids = cards(&asked);
    assert_eq!(ids.len(), 2);
    clock.advance(Duration::from_secs(901));
    let scope = stonetread::ExecutionScope::from(&ThreadId::from("cards"));
    store
        .expire_question(
            &scope,
            &ids[0].as_str().into(),
            Duration::from_secs(60),
            &|_| vec![],
        )
        .await
        .unwrap()
        .unwrap();
    let skip = json!([{"interruptId":ids[0],"status":"cancelled"},{"interruptId":ids[1],"status":"cancelled"}]);
    let reply = card_post(&rt, "partial", first.clone(), skip).await;
    assert_eq!(cards(&reply), ids[1..]);
    assert_eq!(cards(&card_post(&rt, "both", first, json!([])).await), ids);
    rt.shutdown().await;
    model.assert_done();
}

async fn other_requester(
    store: std::sync::Arc<dyn stonetread::Store>,
    clock: stonetread::ClockOffset,
) {
    let model = ScriptedProvider::new().then_call("send", json!({}));
    let rt = Runtime::builder()
        .store(store)
        .clock(clock)
        .model_provider(model.clone())
        .agent(scripted_agent("assistant", vec![approval_tool("send")]))
        .build()
        .await
        .unwrap();
    let input = json!([{"role":"user","id":"m1","content":"send"}]);
    let asked = card_post(&rt, "owner", input, json!([])).await;
    assert_eq!(cards(&asked).len(), 1);
    let newer = json!([{"role":"user","id":"m2","content":"hello"}]);
    let queued = card_post_as(&rt, "another", newer, json!([]), "pat").await;
    assert_eq!(queued.len(), 2, "{queued:?}");
    assert_eq!(cards(&queued), Vec::<String>::new());
    rt.shutdown().await;
    model.assert_done();
}

macro_rules! card_test {
    ($name:ident, $check:ident $(, $expire:expr)?) => {
        mod $name {
            use super::*;
            use stonetread::ClockOffset;
            use std::sync::Arc;
            #[tokio::test]
            async fn memory() {
                let clock = ClockOffset::new();
                $check(Arc::new(MemoryStore::with_clock(clock.clone())), clock $(, $expire)?).await;
            }
            #[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
            #[tokio::test]
            async fn mysql() {
                let clock = ClockOffset::new();
                let db = stonetread_store::testing::TestDatabase::create_with_clock(
                    "st_card", clock.clone(),
                ).await.unwrap();
                $check(Arc::new(db.store()), clock $(, $expire)?).await;
            }
        }
    }
}
card_test!(open_card, card_boundary, false);
card_test!(expired_card, card_boundary, true);
card_test!(partial_card, one_of_two_expired);
card_test!(private_card, other_requester);

async fn client_opening(rt: &Runtime) -> Vec<serde_json::Value> {
    client_post(rt, "first").await
}

async fn client_post(rt: &Runtime, run: &str) -> Vec<serde_json::Value> {
    post_with_tools(
        rt,
        run,
        json!([{"role":"user","id":"m1","content":"read"}]),
        json!([]),
        "sam",
        json!([support::client_tool("screen")]),
    )
    .await
}

async fn queued_behind_client(
    store: std::sync::Arc<dyn stonetread::Store>,
    clock: stonetread::ClockOffset,
    same_user: bool,
) {
    let model = ScriptedProvider::new()
        .then_call("screen", json!({}))
        .then_text("continued");
    let rt = Runtime::builder()
        .store(store)
        .clock(clock)
        .model_provider(model.clone())
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await
        .unwrap();
    let first = client_opening(&rt).await;
    let wire = &first.last().unwrap()["outcome"];
    let id = wire["pendingToolCallIds"][0].as_str().unwrap();
    assert_eq!(*wire, pending_call(id));
    let next = json!([{"role":"user","id":"m2","content":"hello"}]);
    let author = if same_user { "sam" } else { "pat" };
    let queued = card_post_as(&rt, "next", next.clone(), json!([]), author).await;
    assert_eq!(queued.len(), 2);
    if same_user {
        assert_eq!(queued[1]["outcome"], pending_call(id));
        let result = card_post(&rt, "finish", client_result(id), json!([])).await;
        assert!(
            result.iter().any(|e| e["delta"] == "continued"),
            "{result:?}"
        );
        assert_eq!(client_opening(&rt).await.last().unwrap()["outcome"], *wire);
        assert_eq!(
            card_post_as(&rt, "next", next, json!([]), author).await,
            queued
        );
        model.assert_done();
    } else {
        assert_eq!(queued[1]["outcome"], json!({"type":"success"}));
        assert!(!json!(queued).to_string().contains(id));
    }
    rt.shutdown().await;
}

fn pending_call(id: &str) -> serde_json::Value {
    json!({"type":"success","pendingToolCallIds":[id]})
}

fn approve(id: &str) -> serde_json::Value {
    json!([{"interruptId":id,"status":"resolved","payload":{"approved":true}}])
}

fn client_result(id: &str) -> serde_json::Value {
    json!([{"role":"tool","id":"result","toolCallId":id,"content":"blue"}])
}

#[derive(Clone, Copy)]
enum FirstReply {
    Approval,
    Client,
    OneOfTwo,
    Expired,
}

async fn partial_response(
    store: std::sync::Arc<dyn stonetread::Store>,
    clock: stonetread::ClockOffset,
    first: FirstReply,
) {
    let second = if matches!(first, FirstReply::OneOfTwo) {
        "save"
    } else {
        "screen"
    };
    let model = ScriptedProvider::new()
        .then(Reply::call("send", json!({})).and_call(second, json!({})))
        .then_text("continued");
    let rt = Runtime::builder()
        .store(store.clone())
        .clock(clock.clone())
        .manual_ticks()
        .limits(stonetread::ExecutionLimits {
            question_timeout: Some(std::time::Duration::from_mins(15)),
            ..stonetread::ExecutionLimits::default()
        })
        .model_provider(model.clone())
        .agent(scripted_agent(
            "assistant",
            vec![approval_tool("send"), approval_tool("save")],
        ))
        .build()
        .await
        .unwrap();
    let asked = client_opening(&rt).await;
    let ids = cards(&asked);
    let thread = ThreadId::from("cards");
    let questions = agui::snapshot(&rt, &thread)
        .await
        .unwrap()
        .pending_questions;
    assert_eq!(questions.len(), 2);
    let call = questions
        .iter()
        .find(|q| q.tool.as_deref() == Some(second))
        .unwrap();
    let id = call.tool_call_id.as_ref().unwrap().as_str();
    let empty = json!([]);
    let (message, answer, last_message, last_answer) = match first {
        FirstReply::Approval => (empty.clone(), approve(&ids[0]), client_result(id), empty),
        FirstReply::Client => (client_result(id), empty.clone(), empty, approve(&ids[0])),
        FirstReply::OneOfTwo => (empty.clone(), approve(&ids[0]), empty, approve(&ids[1])),
        FirstReply::Expired => {
            clock.advance(std::time::Duration::from_secs(901));
            store
                .expire_question(
                    &stonetread::ExecutionScope::from(&thread),
                    &ids[0].as_str().into(),
                    std::time::Duration::from_mins(1),
                    &|_| vec![],
                )
                .await
                .unwrap()
                .unwrap();
            let skip = json!([{"interruptId":ids[0],"status":"cancelled"}]);
            let history = json!([{"role":"user","id":"m1","content":"read"}]);
            (history, skip, client_result(id), empty)
        }
    };
    let partial = card_post(&rt, "partial", message.clone(), answer.clone()).await;
    match first {
        FirstReply::Approval | FirstReply::Expired => {
            assert_eq!(partial.last().unwrap()["outcome"], pending_call(id));
        }
        FirstReply::Client => assert_eq!(cards(&partial), ids),
        FirstReply::OneOfTwo => assert_eq!(cards(&partial), ids[1..]),
    }
    assert_eq!(model.requests().len(), 1);
    let done = card_post(&rt, "finish", last_message, last_answer).await;
    assert!(done.iter().any(|e| e["delta"] == "continued"), "{done:?}");
    assert_eq!(done.last().unwrap()["outcome"], json!({"type":"success"}));
    assert_eq!(card_post(&rt, "partial", message, answer).await, partial);
    assert_eq!(cards(&client_opening(&rt).await), ids);
    rt.shutdown().await;
    model.assert_done();
}

card_test!(queued_client, queued_behind_client, true);
card_test!(private_client, queued_behind_client, false);
card_test!(approval_then_client, partial_response, FirstReply::Approval);
card_test!(client_then_approval, partial_response, FirstReply::Client);
card_test!(two_approvals, partial_response, FirstReply::OneOfTwo);
card_test!(expiry_then_client, partial_response, FirstReply::Expired);

/// A fresh request echoing a closed client call should include the already
/// committed answer. Redelivering the first POST still stops at the original call.
async fn client_reconnected(
    store: std::sync::Arc<dyn stonetread::Store>,
    clock: stonetread::ClockOffset,
) {
    let model = ScriptedProvider::new()
        .then_call("screen", json!({}))
        .then_text("continued");
    let rt = Runtime::builder()
        .store(store)
        .clock(clock)
        .model_provider(model.clone())
        .agent(scripted_agent("assistant", vec![]))
        .build()
        .await
        .unwrap();
    let first = client_opening(&rt).await;
    let id = first.last().unwrap()["outcome"]["pendingToolCallIds"][0]
        .as_str()
        .unwrap();
    let pending = client_post(&rt, "before").await;
    assert_eq!(pending.last().unwrap()["outcome"], pending_call(id));
    let done = card_post(&rt, "result", client_result(id), json!([])).await;
    assert!(done.iter().any(|e| e["delta"] == "continued"));
    let replay = client_post(&rt, "reconnect").await;
    assert!(
        replay.iter().any(|e| e["delta"] == "continued"),
        "{replay:?}"
    );
    assert_eq!(replay.last().unwrap()["outcome"], json!({"type":"success"}));
    assert_eq!(client_opening(&rt).await, first);
    assert_eq!(client_post(&rt, "before").await, pending);
    assert_eq!(client_post(&rt, "reconnect").await, replay);
    rt.shutdown().await;
    model.assert_done();
}
card_test!(client_reconnect, client_reconnected);
