//! Group 4.4: gates and how they combine (the unit tests of `combine` are in `src/gates.rs`).

#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::sync::{Arc, Mutex};

use serde_json::json;
use stonetread_core::{
    AllowedBy, ExecutionScope, NewGrant, PermissionDecision, QuestionKind, RunsOn, Skill, ToolCall,
    ToolCallStatus, ToolSpec, tools::ask_user,
};
use stonetread_model_provider::scripted::{Reply, ScriptedProvider};
use support::tools::{counting, schema, send_mail, transfer};
use support::toolset::{TestToolset, toolset_tool};
use support::*;

const PERMISSION_NOT_CHECKED: &str = "the permission for this call could not be checked";

fn refused(reason: &str) -> String {
    format!(
        "Not allowed: {reason}. A rule refused this call; no person decided it. Do not try to do the same thing in another way."
    )
}

async fn run_for_minsu(h: &Harness, t: &ExecutionScope, agent: &str) -> stonetread_core::RunResult {
    h.a()
        .engine
        .run(
            ask(t, agent)
                .message(said("minsu", "부탁해"))
                .requested_by(person("minsu")),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap()
}

#[tokio::test]
async fn a_refused_call_runs_nothing_asks_nobody_and_the_run_goes_on() {
    let (tool, sent) = transfer();
    let model = ScriptedProvider::new()
        .then_call("transfer", json!({"to": "kim", "amount": 20_000_000}))
        .then_text("보낼 수 없습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let result = run_for_minsu(&h, &t, "a").await;
    assert_eq!(result.outcome, stonetread_core::Outcome::Succeeded);
    let call = calls_named(&h, &t, "transfer").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Denied);
    assert_eq!(
        call.error.as_deref(),
        Some("한 번에 1,000만 원을 넘게 보낼 수 없다")
    );
    assert_empty(&h.questions(&t).await);
    assert_eq!(sent.get(), 0);
    assert!(results(&model.requests()[1]).contains(&(
        call.tool_call_id.to_string(),
        refused("한 번에 1,000만 원을 넘게 보낼 수 없다")
    )));
    // A sentence the framework stored as the call's result is its result, not a stand-in
    // (D25).
    assert_eq!(
        result_mark(&model.requests()[1], call.tool_call_id.as_str()),
        None
    );
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn an_approval_tool_asks_and_the_run_ends_interrupted() {
    let (tool, sent) = send_mail();
    let arguments = json!({"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."});
    let model = ScriptedProvider::new().then_call("send_mail", arguments.clone());
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let result = run_for_minsu(&h, &t, "a").await;
    let asked = interrupts(&result).remove(0);
    assert_eq!(asked.kind, QuestionKind::Approval);
    assert_eq!(asked.tool.as_deref(), Some("send_mail"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(asked.arguments.as_deref().unwrap()).unwrap(),
        arguments
    );
    assert_eq!(asked.requested_by, Some(person("minsu")));
    assert_eq!(sent.get(), 0);
    assert_eq!(model.remaining(), 0);
}

fn notion() -> TestToolset {
    TestToolset::new("notion", vec![toolset_tool("create_page", &["title"])])
        .account("jiyoung@acme")
        .owner(person("jiyoung"))
}

#[tokio::test]
async fn the_app_gate_sees_the_whole_call() {
    let seen: Arc<Mutex<Vec<(ToolCall, stonetread_core::ToolContext)>>> = Arc::default();
    let log = seen.clone();
    let model = ScriptedProvider::new().then(Reply::call_raw(
        "notion__create_page",
        r#"{"title": "회의록"}"#,
    ));
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(agent("a").toolset(notion()).build().unwrap())
            .gate(move |call, cx| {
                log.lock().unwrap().push((call, cx));
                Ok(PermissionDecision::Open)
            }),
    )
    .await;
    let t = thread("t");
    run_for_minsu(&h, &t, "a").await;
    let (call, cx) = seen.lock().unwrap().remove(0);
    assert_eq!(call.name, "notion__create_page");
    assert_eq!(call.arguments, r#"{"title": "회의록"}"#);
    assert_eq!(call.runs_on, RunsOn::Toolset);
    assert_eq!(call.toolset.as_deref(), Some("notion"));
    assert_eq!(call.account.as_deref(), Some("jiyoung@acme"));
    assert_eq!(call.account_owner, Some(person("jiyoung")));
    assert_eq!(cx.scope(), &t);
    assert_eq!(cx.agent().as_str(), "a");
    assert_eq!(cx.requested_by(), Some(&person("minsu")));
    assert_eq!(cx.approved_by(), None);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn every_kind_of_call_passes_the_app_gate() {
    let (server, ran) = counting("lookup");
    let model = ScriptedProvider::new()
        .then(
            Reply::call("lookup", json!({}))
                .and_call("notion__create_page", json!({"title": "x"}))
                .and_call("open_page", json!({}))
                .and_call("ask_user", json!({"question": "?", "wait": false}))
                .and_call("read_skill", json!({"name": "notes"})),
        )
        .then_text("다 막혔습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(
                agent("a")
                    .tool(server)
                    .tool(ask_user())
                    .toolset(notion())
                    .skill(
                        Skill::builder("notes")
                            .description("회의록을 쓰는 법")
                            .body("본문")
                            .build(),
                    )
                    .build()
                    .unwrap(),
            )
            .gate(|_call, _cx| Ok(PermissionDecision::deny("앱이 막는다"))),
    )
    .await;
    let t = thread("t");
    h.a()
        .engine
        .run(
            ask(&t, "a")
                .requested_by(person("minsu"))
                .client_tools([ToolSpec::builder("open_page")
                    .description("Opens.")
                    .parameters(json!({"type": "object"}))
                    .build()]),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let calls = h.calls(&t).await;
    assert_eq!(calls.len(), 5);
    assert!(
        calls
            .iter()
            .all(|call| call.status == ToolCallStatus::Denied),
        "{calls:?}"
    );
    assert_eq!(ran.get(), 0);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_toolset_tool_asks_by_default() {
    let model = ScriptedProvider::new().then_call("notion__create_page", json!({"title": "x"}));
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").toolset(notion()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    let result = run_for_minsu(&h, &t, "a").await;
    let asked = interrupts(&result).remove(0);
    assert_eq!(asked.kind, QuestionKind::Approval);
    assert_eq!(asked.message, "Run notion__create_page?");
    assert_eq!(asked.account.as_deref(), Some("jiyoung@acme"));
    assert_eq!(asked.account_owner, Some(person("jiyoung")));
    assert_eq!(model.remaining(), 0);
}

async fn opened_search() -> (Harness, ExecutionScope, TestToolset) {
    let docs = TestToolset::new("docs", vec![toolset_tool("search", &["query"])])
        .account("team@acme")
        .gate(|tool, _args, _cx| {
            if tool.name() == "search" {
                PermissionDecision::Open
            } else {
                PermissionDecision::approval("ok?")
            }
        });
    let model = ScriptedProvider::new()
        .then_call("docs__search", json!({"query": "예산"}))
        .then_text("찾았습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").toolset(docs.clone()).build().unwrap()),
    )
    .await;
    let t = thread("t");
    run_for_minsu(&h, &t, "a").await;
    assert_eq!(model.remaining(), 0);
    (h, t, docs)
}

#[tokio::test]
async fn the_toolset_gate_opens_a_toolset_tool() {
    let (h, t, docs) = opened_search().await;
    let call = calls_named(&h, &t, "docs__search").await.remove(0);
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    assert_eq!(call.allowed_by, Some(AllowedBy::Gate));
    assert_eq!(docs.calls().len(), 1);
    assert_eq!(docs.calls()[0].arguments, json!({"query": "예산"}));
}

#[tokio::test]
async fn the_account_is_on_a_call_the_gate_opened() {
    let (h, t, _) = opened_search().await;
    let call = calls_named(&h, &t, "docs__search").await.remove(0);
    assert_eq!(call.account.as_deref(), Some("team@acme"));
}

#[tokio::test]
async fn an_app_gate_question_offering_remember_is_looked_up_in_grants() {
    let (tool, ran) = counting("deploy");
    let model = ScriptedProvider::new()
        .then_call("deploy", json!({}))
        .then_text("배포했습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(agent("a").tool(tool).build().unwrap())
            .gate(|_call, _cx| {
                Ok(PermissionDecision::approval("배포할까요?").remember("deploy:site"))
            }),
    )
    .await;
    let t = thread("t");
    h.a()
        .engine
        .grant(
            NewGrant::new("a", "deploy:site")
                .requested_by(person("minsu"))
                .every_thread()
                .granted_by(person("minsu")),
        )
        .await
        .unwrap();
    run_for_minsu(&h, &t, "a").await;
    let call = calls_named(&h, &t, "deploy").await.remove(0);
    assert_eq!(call.allowed_by, Some(AllowedBy::Grant));
    assert!(call.grant_id.is_some());
    assert_eq!(ran.get(), 1);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_gate_that_offers_an_invalid_key_refuses_the_call() {
    let spaced = stonetread_core::Tool::builder("spaced")
        .description("Asks with a bad key.")
        .input_schema(schema(&[]))
        .function(|_cx, _args| async move { Ok::<_, stonetread_core::ToolError>("ran") })
        .gate(|_args, _cx| PermissionDecision::approval("ok?").remember("has space"));
    let (long, _) = counting("long");
    let model = ScriptedProvider::new()
        .then(Reply::call("spaced", json!({})).and_call("long", json!({})))
        .then_text("둘 다 막혔습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model)
            .agent(agent("a").tool(spaced).tool(long).build().unwrap())
            .gate(|call, _cx| {
                if call.name == "long" {
                    Ok(PermissionDecision::approval("ok?").remember("k".repeat(129)))
                } else {
                    Ok(PermissionDecision::Open)
                }
            }),
    )
    .await;
    let t = thread("t");
    let result = run_for_minsu(&h, &t, "a").await;
    assert_eq!(result.outcome, stonetread_core::Outcome::Succeeded);
    for call in h.calls(&t).await {
        assert_eq!(call.status, ToolCallStatus::Denied);
        assert_eq!(call.error.as_deref(), Some(PERMISSION_NOT_CHECKED));
    }
    assert!(
        results(&model.requests()[1])
            .iter()
            .all(|(_, content)| content == &refused(PERMISSION_NOT_CHECKED))
    );
    assert_empty(&h.questions(&t).await);
    assert_eq!(h.a().store.count("find_grant"), 0);
    assert_eq!(model.remaining(), 0);
}

#[tokio::test]
async fn a_tools_approval_and_its_gate_give_the_stricter() {
    let tool = || {
        stonetread_core::Tool::builder("mixed")
            .description("Does a thing.")
            .input_schema(schema(&["mode"]))
            .function(|_cx, _args| async move { Ok::<_, stonetread_core::ToolError>("ran") })
            .approval()
            .gate(|args, _cx| match args["mode"].as_str() {
                Some("input") => PermissionDecision::input("어느 쪽?", json!({"type": "string"})),
                Some("deny") => PermissionDecision::deny("안 된다"),
                _ => PermissionDecision::Open,
            })
    };
    let model = ScriptedProvider::new()
        .then_call("mixed", json!({"mode": "open"}))
        .then_call("mixed", json!({"mode": "input"}))
        .then_call("mixed", json!({"mode": "deny"}))
        .then_text("거절됐습니다");
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool()).build().unwrap()),
    )
    .await;
    let kinds = [QuestionKind::Approval, QuestionKind::Input];
    for (i, kind) in kinds.into_iter().enumerate() {
        let t = thread(&format!("t{i}"));
        let result = run_for_minsu(&h, &t, "a").await;
        let asks = interrupts(&result);
        assert_eq!(asks.len(), 1);
        assert_eq!(asks[0].kind, kind);
    }
    let t = thread("t-deny");
    let result = run_for_minsu(&h, &t, "a").await;
    assert_eq!(result.outcome, stonetread_core::Outcome::Succeeded);
    assert_empty(&h.questions(&t).await);
    assert_eq!(
        calls_named(&h, &t, "mixed").await[0].status,
        ToolCallStatus::Denied
    );
    assert_eq!(model.remaining(), 0);
}

crate::both!(a_mixed_step_keeps_failures_local_and_groups_its_questions);
async fn a_mixed_step_keeps_failures_local_and_groups_its_questions(backend: Backend) {
    use ToolCallStatus::{AwaitingApproval, AwaitingClient, Denied, Failed, Succeeded};

    let (tool, sent) = transfer();
    let model = ScriptedProvider::new().then(
        Reply::call_raw("transfer", "{")
            .and_call("open_page", json!({}))
            .and_call("ask_user", json!({"question": "언제 보낼까요?"}))
            .and_call("transfer", json!({"to": "kim", "amount": 200_000}))
            .and_call("transfer", json!({"to": "kim", "amount": 20_000_000}))
            .and_call("transfer", json!({"to": "kim", "amount": 100})),
    );
    let Some(h) = Harness::agents_on(
        backend,
        1,
        Parts::new(&model).agent(agent("a").tool(tool).tool(ask_user()).build().unwrap()),
    )
    .await
    else {
        return;
    };
    let t = thread("t");
    let page = ToolSpec::builder("open_page")
        .description("Opens.")
        .parameters(json!({"type": "object"}))
        .build();
    let result = h
        .a()
        .engine
        .run(
            ask(&t, "a")
                .requested_by(person("minsu"))
                .client_tools([page]),
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let calls = h.calls(&t).await;
    assert_eq!(
        calls.iter().map(|call| call.status).collect::<Vec<_>>(),
        [
            Failed,
            AwaitingClient,
            AwaitingApproval,
            AwaitingApproval,
            Denied,
            Succeeded
        ]
    );
    assert_eq!(sent.get(), 1);
    let questions = h.questions(&t).await;
    assert_eq!(
        questions
            .iter()
            .map(|q| (q.kind, q.tool_call_id.as_ref()))
            .collect::<Vec<_>>(),
        [
            (QuestionKind::Approval, Some(&calls[3].tool_call_id)),
            (QuestionKind::Input, Some(&calls[2].tool_call_id)),
            (QuestionKind::ClientTool, Some(&calls[1].tool_call_id)),
        ]
    );
    assert_eq!(interrupts(&result).len(), 2);
}

#[tokio::test]
async fn declarative_approval_still_applies_after_an_open_custom_gate() {
    use stonetread_core::{Answer, Approval, Remember};
    let (tool, seen) = support::tools::reading_cx("share", schema(&["repo"]));
    let tool = tool
        .gate(|args, _| {
            if args["repo"] == "protected" {
                PermissionDecision::deny("blocked")
            } else {
                PermissionDecision::Open
            }
        })
        .approval_with(Approval::new().remember("share:{repo}"));
    let share = |repo| Reply::call("share", json!({"repo":repo}));
    let model = ScriptedProvider::new()
        .then(share("dev"))
        .then(share("dev"))
        .then(share("ops"))
        .then(share("protected"))
        .then(share("팀"));
    let h = Harness::agents(
        1,
        Parts::new(&model).agent(agent("a").tool(tool).build().unwrap()),
    )
    .await;
    let t = thread("team");
    let engine = &h.a().engine;
    let first = interrupts(&run_for_minsu(&h, &t, "a").await).remove(0);
    assert_eq!(first.remember.unwrap().key, "share:dev");
    let answer = Answer::approve(first.id).remember(Remember::Thread);
    let continued = engine
        .answer(&t, vec![answer], &person("minsu"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let next = interrupts(&continued).remove(0);
    assert_eq!(next.remember.unwrap().key, "share:ops");
    assert_eq!(seen.lock().unwrap().len(), 2);
    let continued = engine
        .answer(&t, vec![Answer::reject(next.id)], &person("minsu"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let once = interrupts(&continued).remove(0);
    assert!(once.remember.is_none());
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert_eq!(
        calls_named(&h, &t, "share").await[3].status,
        ToolCallStatus::Denied
    );
    model.assert_done();
}
