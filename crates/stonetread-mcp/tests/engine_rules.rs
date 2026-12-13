//! The rules of skills-and-toolsets.md "규칙" that the engine applies to an `McpToolset`,
//! through whole runs: the names the model sees and `TOOL_NAME_CONFLICT` ("이름"); the snapshot
//! that fixes the tools and the revision ("도구 목록은 run이 시작할 때 정해진다"); a run that
//! starts without a toolset it cannot list ("서버가 답이 없어도 run은 시작한다"); the
//! application's gate on top of the toolset's ("기본은 승인이다"); who may approve ("누가
//! 승인하는가"); the account on the call ("계정은 tool call에 적고"); and the re-checks before
//! an approved call runs that are not in `engine_approval_and_recheck.rs` ("실행 직전에 다시
//! 보는 것은 넷이다").

// Helpers outside `#[test]` functions unwrap as the tests do: a failure is a broken test.
#![allow(clippy::unwrap_used)]

mod support;

use std::sync::{Arc, Mutex};

use futures::FutureExt;
use serde_json::json;
use stonetread_core::{
    Answer, AppGateFn, Author, ErrorCode, ExecutionScope, Outcome, PermissionDecision, RunsOn,
    Tool, ToolCall, ToolCallStatus, ToolError,
};
use stonetread_model_provider::scripted::{Reply, ScriptedProvider};
use support::engine::{Pods, agent_with, interrupts, offered, result_in};
use support::{server, toolset};

fn jiyoung() -> Author {
    Author::user("jiyoung")
}

fn minsu() -> Author {
    Author::user("minsu")
}

fn open(
    _tool: &stonetread_core::ToolsetTool,
    _arguments: &serde_json::Value,
    _cx: &stonetread_core::ToolContext,
) -> PermissionDecision {
    PermissionDecision::Open
}

fn echo_then(text: &str) -> ScriptedProvider {
    ScriptedProvider::new()
        .then(Reply::call("ext__echo", json!({"text": "hi"})))
        .then_text(text)
}

#[tokio::test]
async fn the_model_sees_the_tools_by_full_name_and_the_snapshot_fixes_them_with_the_revision() {
    let server = server().await;
    let url = server.url.clone();
    let model = ScriptedProvider::new().then_text("nothing to do");
    let pods = Pods::start(1, &model, move || {
        agent_with(
            toolset(&url)
                .account("jiyoung@example.com")
                .build()
                .unwrap(),
        )
    })
    .await;
    let t = ExecutionScope::from("t");
    let run = pods.run(&t, "minsu").await;
    run.wait().await.unwrap();

    let names = offered(&pods.request(0), "ext");
    let expected: Vec<String> = support::TOOLS
        .iter()
        .map(|tool| format!("ext__{tool}"))
        .collect();
    assert_eq!(names, expected);
    let snapshot = pods
        .run_record(&run.run_ref())
        .await
        .agent_snapshot
        .unwrap();
    let fixed = &snapshot.toolsets[0];
    assert_eq!(fixed.name, "ext");
    assert_eq!(fixed.account.as_deref(), Some("jiyoung@example.com"));
    assert_eq!(fixed.revision.as_deref(), Some("2026-07-28"));
    assert!(!fixed.unavailable);
    assert_eq!(fixed.tools.len(), support::TOOLS.len());
    assert_eq!(
        fixed.tools[0].input_schema()["properties"]["text"]["type"],
        "string"
    );
    pods.assert_script_used();
}

#[tokio::test]
async fn a_toolset_tool_with_a_server_tools_name_fails_the_run_with_tool_name_conflict() {
    let server = server().await;
    let url = server.url.clone();
    let model = ScriptedProvider::new();
    let pods = Pods::start(1, &model, move || {
        let same_name = Tool::builder("ext__echo")
            .description("A server tool that takes the toolset tool's name.")
            .input_schema(json!({"type": "object"}))
            .function(|_cx, _arguments| async { Ok::<_, ToolError>("x") });
        stonetread_core::Agent::builder("a")
            .model("scripted")
            .tool(same_name)
            .toolset(toolset(&url).build().unwrap())
            .build()
            .unwrap()
    })
    .await;
    let result = pods.run_to_end(&ExecutionScope::from("t"), "minsu").await;

    match result.outcome {
        Outcome::Failed(error) => assert_eq!(error.code(), ErrorCode::ToolNameConflict),
        other => panic!("not failed: {other:?}"),
    }
    pods.assert_script_used();
}

#[tokio::test]
async fn a_toolset_that_cannot_be_listed_leaves_the_run_without_it_and_the_snapshot_says_so() {
    let server = server().await;
    server.stop().await;
    let url = server.url.clone();
    let model = ScriptedProvider::new().then_text("I have no tools");
    let pods = Pods::start(1, &model, move || {
        agent_with(toolset(&url).build().unwrap())
    })
    .await;
    let t = ExecutionScope::from("t");
    let run = pods.run(&t, "minsu").await;
    let result = run.wait().await.unwrap();

    assert_eq!(result.outcome, Outcome::Succeeded);
    assert_eq!(offered(&pods.request(0), "ext").len(), 0);
    let snapshot = pods
        .run_record(&run.run_ref())
        .await
        .agent_snapshot
        .unwrap();
    assert!(snapshot.toolsets[0].unavailable);
    assert_eq!(snapshot.toolsets[0].tools.len(), 0);
    pods.assert_script_used();
}

fn app_gate(
    seen: Arc<Mutex<Vec<ToolCall>>>,
    decide: fn(&ToolCall) -> PermissionDecision,
) -> Arc<AppGateFn> {
    Arc::new(move |call: ToolCall, _cx| {
        let gate = decide(&call);
        seen.lock().unwrap().push(call);
        futures::future::ready(Ok(gate)).boxed()
    })
}

/// The toolset's gate opens; the application's gate, which may only tighten, asks. The question
/// is the application's, and it sees the call's toolset and account.
#[tokio::test]
async fn the_applications_gate_can_ask_for_a_call_the_toolsets_gate_opens() {
    let server = server().await;
    let url = server.url.clone();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let model = echo_then("done");
    let pods = Pods::start_with_gate(
        1,
        &model,
        move || {
            agent_with(
                toolset(&url)
                    .account("jiyoung@example.com")
                    .gate(open)
                    .build()
                    .unwrap(),
            )
        },
        Some(app_gate(seen.clone(), |call| match call.runs_on {
            RunsOn::Toolset => PermissionDecision::approval("The application asks first."),
            _ => PermissionDecision::Open,
        })),
    )
    .await;
    let t = ExecutionScope::from("t");
    let asked = interrupts(&pods.run_to_end(&t, "minsu").await);

    assert_eq!(asked[0].message, "The application asks first.");
    let call = seen.lock().unwrap()[0].clone();
    assert_eq!(call.toolset.as_deref(), Some("ext"));
    assert_eq!(call.account.as_deref(), Some("jiyoung@example.com"));
    assert_eq!(server.state.tool_calls(), 0);
    pods.a()
        .answer(&t, vec![Answer::approve(asked[0].id.clone())], &minsu())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(server.state.tool_calls(), 1);
    pods.assert_script_used();
}

#[tokio::test]
async fn the_applications_gate_can_refuse_a_toolset_call_and_nothing_is_sent() {
    let server = server().await;
    let url = server.url.clone();
    let model = echo_then("refused");
    let pods = Pods::start_with_gate(
        1,
        &model,
        move || agent_with(toolset(&url).gate(open).build().unwrap()),
        Some(app_gate(Arc::default(), |_| {
            PermissionDecision::deny("toolsets are closed")
        })),
    )
    .await;
    let t = ExecutionScope::from("t");
    pods.run_to_end(&t, "minsu").await;

    let call = pods.call_of(&t, "ext__echo").await;
    assert_eq!(call.status, ToolCallStatus::Denied);
    assert_eq!(
        result_in(&pods.request(1), &call.tool_call_id),
        "Not allowed: toolsets are closed. A rule refused this call; no person decided it. Do not try to do the same thing in another way."
    );
    assert_eq!(server.state.tool_calls(), 0);
    pods.assert_script_used();
}

/// Without `may_answer`, only the account's owner may approve its calls; the person who asked
/// for the run may not, and nothing is sent until the owner does.
#[tokio::test]
async fn only_the_accounts_owner_may_approve_its_calls() {
    let server = server().await;
    let url = server.url.clone();
    let model = echo_then("done");
    let pods = Pods::start(1, &model, move || {
        agent_with(
            toolset(&url)
                .account("jiyoung@example.com")
                .account_owner(jiyoung())
                .build()
                .unwrap(),
        )
    })
    .await;
    let t = ExecutionScope::from("t");
    let asked = interrupts(&pods.run_to_end(&t, "minsu").await);

    let Err(refused) = pods
        .a()
        .answer(&t, vec![Answer::approve(asked[0].id.clone())], &minsu())
        .await
    else {
        panic!("minsu may not approve");
    };
    assert_eq!(refused.code(), ErrorCode::AnswerNotAllowed);
    assert_eq!(server.state.tool_calls(), 0);

    pods.a()
        .answer(&t, vec![Answer::approve(asked[0].id.clone())], &jiyoung())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(server.state.tool_calls(), 1);
    pods.assert_script_used();
}

#[tokio::test]
async fn a_call_its_gate_opened_still_records_the_account() {
    let server = server().await;
    let url = server.url.clone();
    let model = echo_then("done");
    let pods = Pods::start(1, &model, move || {
        agent_with(
            toolset(&url)
                .account("jiyoung@example.com")
                .gate(open)
                .build()
                .unwrap(),
        )
    })
    .await;
    let t = ExecutionScope::from("t");
    pods.run_to_end(&t, "minsu").await;

    let call = pods.call_of(&t, "ext__echo").await;
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    assert_eq!(call.account.as_deref(), Some("jiyoung@example.com"));
    pods.assert_script_used();
}

/// An approved call, then something changes before it runs.
async fn approved_then(
    server: &support::Server,
    gate: Option<
        fn(
            &stonetread_core::ToolsetTool,
            &serde_json::Value,
            &stonetread_core::ToolContext,
        ) -> PermissionDecision,
    >,
    change: impl FnOnce(),
) -> (Pods, ExecutionScope) {
    let url = server.url.clone();
    let model = echo_then("not sent");
    let pods = Pods::start(1, &model, move || {
        let mut builder = toolset(&url);
        if let Some(gate) = gate {
            builder = builder.gate(gate);
        }
        agent_with(builder.build().unwrap())
    })
    .await;
    let t = ExecutionScope::from("t");
    let asked = interrupts(&pods.run_to_end(&t, "minsu").await);
    change();
    pods.a()
        .answer(&t, vec![Answer::approve(asked[0].id.clone())], &minsu())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    (pods, t)
}

#[tokio::test]
async fn an_approved_call_whose_tool_the_server_removed_is_not_sent() {
    let server = server().await;
    let state = server.state.clone();
    let (pods, t) = approved_then(&server, None, move || {
        state.tools.lock().unwrap().retain(|name| name != "echo");
    })
    .await;

    let call = pods.call_of(&t, "ext__echo").await;
    assert_eq!(call.status, ToolCallStatus::Denied);
    assert_eq!(
        result_in(&pods.request(1), &call.tool_call_id),
        "Error (TOOLSET_TOOL_CHANGED): this tool changed or is gone since the call was approved, so the call was not sent"
    );
    assert_eq!(server.state.tool_calls(), 0);
    pods.assert_script_used();
}

/// The toolset's gate asks at first and refuses once a person approved: the re-check calls the
/// gate again and its refusal stands.
#[tokio::test]
async fn an_approved_call_is_not_sent_when_its_gate_now_refuses() {
    fn gate(
        _tool: &stonetread_core::ToolsetTool,
        _args: &serde_json::Value,
        cx: &stonetread_core::ToolContext,
    ) -> PermissionDecision {
        if cx.approved_by().is_some() {
            PermissionDecision::deny("closed for the night")
        } else {
            PermissionDecision::approval("Run it?")
        }
    }
    let server = server().await;
    let (pods, t) = approved_then(&server, Some(gate), || {}).await;

    let call = pods.call_of(&t, "ext__echo").await;
    assert_eq!(call.status, ToolCallStatus::Denied);
    assert_eq!(
        result_in(&pods.request(1), &call.tool_call_id),
        "Not allowed: closed for the night. A rule refused this call; no person decided it. Do not try to do the same thing in another way."
    );
    assert_eq!(server.state.tool_calls(), 0);
    pods.assert_script_used();
}

/// The server is down when the approved call is carried on. The toolset hands the engine the
/// last list it read (`stale`), so the re-check passes, and the call itself cannot be sent.
#[tokio::test]
async fn an_approved_call_for_a_server_that_went_down_is_not_sent() {
    let server = server().await;
    let stopping = server.state.clone();
    let url = server.url.clone();
    let model = echo_then("the server is down");
    let pods = Pods::start(1, &model, move || {
        agent_with(toolset(&url).build().unwrap())
    })
    .await;
    let t = ExecutionScope::from("t");
    let asked = interrupts(&pods.run_to_end(&t, "minsu").await);
    server.stop().await;
    pods.a()
        .answer(&t, vec![Answer::approve(asked[0].id.clone())], &minsu())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();

    let call = pods.call_of(&t, "ext__echo").await;
    assert_eq!(call.status, ToolCallStatus::Failed);
    assert_eq!(
        result_in(&pods.request(1), &call.tool_call_id),
        "Error (TOOLSET_UNAVAILABLE): could not connect to the tool server"
    );
    assert_eq!(stopping.tool_calls(), 0);
    pods.assert_script_used();
}

/// "규칙", "pod가 바뀌어도 같다": the pod that takes a run over keeps the tool list of the run's
/// snapshot (not what the server lists now), builds the toolset again and asks the application
/// for credentials again. The server here lists `echo` and `extra`, and drops `extra` while the
/// first pod is dead.
#[tokio::test]
async fn a_taker_keeps_the_snapshots_tool_list_and_asks_for_credentials_again() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use stonetread_mcp::CredentialPurpose;
    use support::Asked;
    use support::engine::wait_until;
    use support::raw::{Raw, RawRequest, raw_server};

    let listed = Arc::new(Mutex::new(vec!["echo", "extra"]));
    let calls = Arc::new(AtomicUsize::new(0));
    let server = raw_server({
        let listed = listed.clone();
        move |r: &RawRequest| match r.rpc_method.as_str() {
            "server/discover" => Raw::discover(&r.id),
            "tools/list" => {
                let tools: Vec<_> = listed
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|name| json!({"name": name, "inputSchema": {"type": "object"}}))
                    .collect();
                Raw::result(
                    &r.id,
                    &json!({"tools": tools, "ttlMs": 0, "cacheScope": "private"}),
                )
            }
            "tools/call" => match calls.fetch_add(1, Ordering::SeqCst) {
                0 => Raw::Hang,
                _ => Raw::tool_text(&r.id, "sent by the taker"),
            },
            _ => Raw::accepted(),
        }
    })
    .await;
    let url = server.url.clone();
    let asked = Asked::default();
    let model = echo_then("done");
    let pods = Pods::start(2, &model, {
        let asked = asked.clone();
        move || {
            agent_with(
                toolset(&url)
                    .account("acct")
                    .credentials(asked.function(|_| "tok".to_owned()))
                    .gate(open)
                    .idempotent(["echo"])
                    .build()
                    .unwrap(),
            )
        }
    })
    .await;
    let t = ExecutionScope::from("t");
    let run = pods.run(&t, "minsu").await;
    wait_until("the call to reach the server", || {
        let sent = server.count("tools/call");
        async move { sent == 1 }
    })
    .await;
    let lists_before = server.count("tools/list");

    listed.lock().unwrap().retain(|name| *name != "extra");
    pods.take_over().await;
    run.wait().await.unwrap();

    assert_eq!(
        offered(&pods.request(0), "ext"),
        ["ext__echo", "ext__extra"]
    );
    assert_eq!(
        offered(&pods.request(1), "ext"),
        ["ext__echo", "ext__extra"],
        "the taker offers the snapshot's tools"
    );
    assert_eq!(
        server.count("tools/list"),
        lists_before,
        "the taker does not list again"
    );
    let for_calls = asked
        .requests()
        .iter()
        .filter(|request| matches!(request.purpose(), CredentialPurpose::Call { .. }))
        .count();
    assert_eq!(for_calls, 2, "the dead pod's call and the taker's");
    let call = pods.call_of(&t, "ext__echo").await;
    assert_eq!(
        result_in(&pods.request(1), &call.tool_call_id),
        "sent by the taker"
    );
    pods.assert_script_used();
}
