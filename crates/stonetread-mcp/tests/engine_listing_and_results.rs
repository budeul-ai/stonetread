//! What reaches the model from an `McpToolset` through whole runs of the engine: the tools it
//! is offered (the toolset's 64-tool cut, MCP omitting duplicates and the engine dropping a full name over
//! 64 characters, every page of the list, a list that changes between runs within or beyond its
//! `ttlMs`; skills-and-toolsets.md "규칙", "도구 목록은 run이 시작할 때 정해진다", "고른 도구만"),
//! and what it reads of a result (the toolset's 64 KiB cut before the engine's 1 MiB one, and a
//! result over 16 MiB; "결과의 모양").

// Helpers outside `#[test]` functions unwrap as the tests do: a failure is a broken test.
#![allow(clippy::unwrap_used)]

mod support;

use rmcp::model::CacheScope;
use serde_json::{Value, json};
use stonetread_core::{
    Author, ExecutionScope, PermissionDecision, RunRef, ToolCallStatus, Toolset,
};
use stonetread_mcp::CredentialPurpose;
use stonetread_model_provider::scripted::{Reply, ScriptedProvider, ScriptedRequest};
use support::engine::{Pods, agent_with, offered, result_in};
use support::raw::{Raw, RawRequest, raw_server};
use support::{server, toolset};

fn open(
    _tool: &stonetread_core::ToolsetTool,
    _arguments: &serde_json::Value,
    _cx: &stonetread_core::ToolContext,
) -> PermissionDecision {
    PermissionDecision::Open
}

/// A server whose `tools/list` is `tools`, and one run that only reads what it is offered.
async fn offered_by(tools: Value) -> (ScriptedRequest, Pods, RunRef) {
    let server = raw_server(move |r: &RawRequest| match r.rpc_method.as_str() {
        "server/discover" => Raw::discover(&r.id),
        "tools/list" => Raw::result(
            &r.id,
            &json!({ "tools": tools, "ttlMs": 0, "cacheScope": "private" }),
        ),
        _ => Raw::accepted(),
    })
    .await;
    let url = server.url.clone();
    let model = ScriptedProvider::new().then_text("nothing to do");
    let pods = Pods::start(1, &model, move || {
        agent_with(toolset(&url).build().unwrap())
    })
    .await;
    let t = ExecutionScope::from("t");
    let run = pods.run(&t, "minsu").await;
    run.wait().await.unwrap();
    pods.assert_script_used();
    (pods.request(0), pods, run.run_ref())
}

fn tool(name: &str, description: &str) -> Value {
    json!({"name": name, "description": description, "inputSchema": {"type": "object"}})
}

#[tokio::test]
async fn a_server_with_more_than_64_tools_offers_the_first_64() {
    let tools: Vec<Value> = (0..70).map(|i| tool(&format!("tool{i:02}"), "")).collect();
    let (request, _pods, _run) = offered_by(Value::Array(tools)).await;

    let names = offered(&request, "ext");
    assert_eq!(names.len(), 64);
    assert_eq!(names.first().map(String::as_str), Some("ext__tool00"));
    assert_eq!(names.last().map(String::as_str), Some("ext__tool63"));
}

#[tokio::test]
async fn repeated_mcp_names_are_excluded_without_hiding_other_tools() {
    let (request, pods, run) = offered_by(json!([
        tool("dup", "the first"),
        tool("other", ""),
        tool("dup", "the second"),
    ]))
    .await;
    assert_eq!(offered(&request, "ext"), ["ext__other"]);
    let tools = pods
        .run_record(&run)
        .await
        .agent_snapshot
        .unwrap()
        .toolsets
        .remove(0)
        .tools;
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name(), "other");
}

// A repeated member on a later page must never enter a shared public cache.
// The second connection has not listed anything when it dispatches the call.
#[tokio::test]
async fn public_cache_omits_duplicates_across_pages_without_extending_the_cutoff() {
    let server = raw_server(|r| match r.rpc_method.as_str() {
        "server/discover" => Raw::discover(&r.id),
        "tools/list" if r.body["params"]["cursor"] == "next" => Raw::result(
            &r.id,
            &json!({
                "tools": [tool("dup", "second"), tool("outside", "")],
                "ttlMs": 60_000, "cacheScope": "public"
            }),
        ),
        "tools/list" => {
            let mut tools = vec![tool("dup", "first"), tool("status", "")];
            tools.extend((2..64).map(|n| tool(&format!("entry-{n}"), "")));
            Raw::result(
                &r.id,
                &json!({
                    "tools": tools, "nextCursor": "next",
                    "ttlMs": 60_000, "cacheScope": "public"
                }),
            )
        }
        "tools/call" => Raw::tool_text(&r.id, "done"),
        _ => Raw::accepted(),
    })
    .await;
    let initial = toolset(&server.url)
        .account("desk")
        .credentials(support::always("first"))
        .gate(open)
        .build()
        .unwrap()
        .list_tools(&support::run_start("reader"))
        .await
        .unwrap();
    assert_eq!(initial.tools.len(), 63);
    assert!(
        initial
            .tools
            .iter()
            .all(|t| !matches!(t.name(), "dup" | "outside"))
    );

    let url = server.url.clone();
    let model = ScriptedProvider::new()
        .then_call("ext__dup", json!({}))
        .then_call("ext__status", json!({}))
        .then_text("done");
    let pods = Pods::start(1, &model, move || {
        agent_with(
            toolset(&url)
                .account("desk")
                .credentials(|r| {
                    let token = match r.purpose() {
                        CredentialPurpose::Call { .. } => "caller",
                        CredentialPurpose::ListTools => "second",
                    };
                    std::future::ready(Ok(Some(token.into())))
                })
                .gate(open)
                .build()
                .unwrap(),
        )
    })
    .await;
    pods.run_to_end(&ExecutionScope::from("reading"), "reader")
        .await;
    let names = offered(&pods.request(0), "ext");
    assert_eq!(names.len(), 63);
    assert_eq!(names[0], "ext__status");
    assert!(
        !names
            .iter()
            .any(|name| matches!(name.as_str(), "ext__dup" | "ext__outside"))
    );
    assert_eq!(server.count("tools/list"), 2);
    assert_eq!(server.count("tools/call"), 1);
    let requests = server.requests();
    let sent = requests
        .iter()
        .find(|r| r.rpc_method == "tools/call")
        .unwrap();
    assert_eq!(sent.body["params"]["name"], "status");
    assert_eq!(sent.header("authorization"), Some("Bearer caller"));
    pods.assert_script_used();
}

#[tokio::test]
async fn explicit_and_private_selections_keep_only_unique_requested_names() {
    let server = raw_server(|r| match r.rpc_method.as_str() {
        "server/discover" => Raw::discover(&r.id),
        "tools/list" => Raw::result(
            &r.id,
            &json!({
                "tools": [
                    tool("dup", "first"), tool("other", ""),
                    tool("status", ""), tool("dup", "second")
                ],
                "ttlMs": 0, "cacheScope": "private"
            }),
        ),
        _ => Raw::accepted(),
    })
    .await;
    let owner = Author::user("reader");
    for private in [false, true] {
        let mut set = toolset(&server.url).tools(["dup", "status"]).gate(open);
        if private {
            set = set.for_account_without_bearer("desk", owner.clone());
        }
        let set = set.build().unwrap();
        let listing = set.list_tools(&support::run_start("reader")).await.unwrap();
        assert_eq!(listing.tools.len(), 1);
        assert_eq!(listing.tools[0].name(), "status");
        // Owner inspection still reports a broken catalog rather than pretending it is complete.
        assert!(set.discover(&"reader".into(), &owner).await.is_err());
    }
    assert_eq!(server.count("tools/call"), 0);
}

/// `ext__` and 59 characters is 64, the longest name a model takes (core's
/// `MAX_MODEL_TOOL_NAME_LEN`, review B); one more and the engine leaves the tool out of the offer
/// and the snapshot.
#[tokio::test]
async fn a_tool_whose_full_name_is_over_64_characters_is_left_out() {
    let fits = "f".repeat(59);
    let too_long = "l".repeat(60);
    let (request, pods, run) = offered_by(json!([tool(&fits, ""), tool(&too_long, "")])).await;

    assert_eq!(offered(&request, "ext"), [format!("ext__{fits}")]);
    let snapshot = pods.run_record(&run).await.agent_snapshot.unwrap();
    let listed: Vec<&str> = snapshot.toolsets[0]
        .tools
        .iter()
        .map(stonetread_core::ToolsetTool::name)
        .collect();
    assert_eq!(listed, [fits.as_str()]);
}

#[tokio::test]
async fn every_page_of_the_list_is_offered() {
    let server = server().await;
    *server.state.page_size.lock().unwrap() = Some(2);
    let url = server.url.clone();
    let model = ScriptedProvider::new().then_text("nothing to do");
    let pods = Pods::start(1, &model, move || {
        agent_with(toolset(&url).build().unwrap())
    })
    .await;
    pods.run_to_end(&ExecutionScope::from("t"), "minsu").await;

    let names = offered(&pods.request(0), "ext");
    assert_eq!(names.len(), support::TOOLS.len());
    assert_eq!(server.state.list_calls(), 3);
    pods.assert_script_used();
}

/// `ttlMs: 0`: the next run reads the list again and is offered what the server has now.
#[tokio::test]
async fn a_list_the_server_changed_is_offered_at_the_next_run() {
    let server = server().await;
    let url = server.url.clone();
    let model = ScriptedProvider::new()
        .then_text("first run")
        .then_text("second run");
    let pods = Pods::start(1, &model, move || {
        agent_with(toolset(&url).build().unwrap())
    })
    .await;
    let t = ExecutionScope::from("t");
    pods.run_to_end(&t, "minsu").await;
    {
        let mut tools = server.state.tools.lock().unwrap();
        tools.retain(|name| name != "fail");
        tools.push("added".into());
    }
    pods.run_to_end(&t, "minsu").await;

    assert!(offered(&pods.request(0), "ext").contains(&"ext__fail".to_owned()));
    let second = offered(&pods.request(1), "ext");
    assert!(second.contains(&"ext__added".to_owned()), "{second:?}");
    assert!(!second.contains(&"ext__fail".to_owned()), "{second:?}");
    pods.assert_script_used();
}

/// A public list fresh for a minute: the next run is offered the list as it was read. The model
/// calls a tool the server has since removed; the server says it does not exist, and the call is
/// `TOOLSET_TOOL_CHANGED`.
#[tokio::test]
async fn within_its_ttl_the_old_list_is_offered_and_a_removed_tool_is_tool_changed() {
    let server = server().await;
    *server.state.list_ttl_ms.lock().unwrap() = Some(60_000);
    *server.state.list_cache_scope.lock().unwrap() = Some(CacheScope::Public);
    let url = server.url.clone();
    let model = ScriptedProvider::new()
        .then_text("first run")
        .then(Reply::call("ext__fail", json!({})))
        .then_text("it is gone");
    let pods = Pods::start(1, &model, move || {
        agent_with(toolset(&url).gate(open).build().unwrap())
    })
    .await;
    let t = ExecutionScope::from("t");
    pods.run_to_end(&t, "minsu").await;
    server
        .state
        .tools
        .lock()
        .unwrap()
        .retain(|name| name != "fail");
    pods.run_to_end(&t, "minsu").await;

    assert!(offered(&pods.request(1), "ext").contains(&"ext__fail".to_owned()));
    let call = pods.call_of(&t, "ext__fail").await;
    assert_eq!(call.status, ToolCallStatus::Failed);
    assert_eq!(
        result_in(&pods.request(2), &call.tool_call_id),
        "Error (TOOLSET_TOOL_CHANGED): the tool server no longer has the tool fail"
    );
    pods.assert_script_used();
}

/// The toolset cuts a result to 64 KiB before it reaches the engine, whose own cut is
/// at 1 MiB: above both, the model reads the toolset's cut, not the engine's.
#[tokio::test]
async fn a_long_result_is_cut_by_the_toolset_to_64_kib_before_the_engines_1_mib() {
    for size in [100_000usize, 2 * 1024 * 1024] {
        let server = server().await;
        let url = server.url.clone();
        let model = ScriptedProvider::new()
            .then(Reply::call("ext__big", json!({"ms": size})))
            .then_text("read it");
        let pods = Pods::start(1, &model, move || {
            agent_with(toolset(&url).gate(open).build().unwrap())
        })
        .await;
        let t = ExecutionScope::from("t");
        pods.run_to_end(&t, "minsu").await;

        let call = pods.call_of(&t, "ext__big").await;
        assert_eq!(call.status, ToolCallStatus::Succeeded);
        let read = result_in(&pods.request(1), &call.tool_call_id);
        assert!(read.starts_with(&"x".repeat(65_536)), "{size}");
        assert!(
            read.ends_with(&format!(
                "[The result was cut: it has {size} bytes and only the first 65536 are shown.]"
            )),
            "{size}"
        );
        assert!(
            !read.contains("[Cut: the result was"),
            "{size}: not the engine's cut"
        );
        pods.assert_script_used();
    }
}

/// The tool ran, its result could not be read; the model reads that, and the call is
/// `failed` (the toolset says `is_error`).
#[tokio::test]
async fn a_result_over_16_mib_is_read_as_a_failed_call_that_ran() {
    let server = server().await;
    let url = server.url.clone();
    let model = ScriptedProvider::new()
        .then(Reply::call("ext__big", json!({"ms": 17 * 1024 * 1024})))
        .then_text("too large");
    let pods = Pods::start(1, &model, move || {
        agent_with(toolset(&url).gate(open).build().unwrap())
    })
    .await;
    let t = ExecutionScope::from("t");
    pods.run_to_end(&t, "minsu").await;

    let call = pods.call_of(&t, "ext__big").await;
    assert_eq!(call.status, ToolCallStatus::Failed);
    assert_eq!(
        result_in(&pods.request(1), &call.tool_call_id),
        "The call ran, but its result was larger than 16 MiB and could not be read."
    );
    assert_eq!(server.state.tool_calls(), 1);
    pods.assert_script_used();
}
