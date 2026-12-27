//! One fresh, owner-bound legacy HTTP session per explicit operation.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use stonetread_core::{Author, PermissionDecision, Toolset, ToolsetCallError};
use stonetread_mcp::{CallAccount, McpToolsetBuilder};
use tokio::time::timeout;

use super::support::raw::RawServer;
use super::{
    Auto, Raw, RawRequest, V2025_11_25, V2026_07_28, always, approved_by, call, capture, cx,
    initialize, legacy, raw_server, run_start, toolset,
};

const HEADER: &str = "mcp-session-id";
const PRIVATE: &str = "session_CANARY_private";
const KEY: &str = "token_CANARY_private";

fn scoped(url: &str) -> McpToolsetBuilder {
    toolset(url)
        .protocol_revision(V2025_11_25)
        .isolated_http_session(true)
}

fn owner() -> Author {
    Author::user("alice")
}

fn public() -> CallAccount<'static> {
    CallAccount::without_bearer("reports", owner())
}

fn header(reply: Raw, id: &str) -> Raw {
    let Raw::Respond(status, mut headers, body) = reply else {
        panic!("expected HTTP reply")
    };
    headers.push(("Mcp-Session-Id", id.into()));
    Raw::Respond(status, headers, body)
}

fn serve(r: &RawRequest) -> Raw {
    if r.http_method == "DELETE" {
        return Raw::Respond(204, vec![], String::new());
    }
    match r.rpc_method.as_str() {
        "initialize" => header(initialize(r), PRIVATE),
        "server/discover" => Raw::Respond(404, vec![], "method unavailable".into()),
        _ if r.header(HEADER) != Some(PRIVATE) => Raw::Respond(404, vec![], "expired".into()),
        _ => legacy(r),
    }
}

fn deletes(server: &RawServer) -> usize {
    server
        .requests()
        .iter()
        .filter(|r| r.http_method == "DELETE")
        .count()
}

async fn deleted(server: &RawServer, count: usize) {
    timeout(Duration::from_secs(5), async {
        while deletes(server) < count {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the session must be retired");
    assert_eq!(deletes(server), count);
}

async fn invoke(server: &RawServer) -> Result<Value, ToolsetCallError> {
    scoped(&server.url)
        .tools(["track"])
        .call_once(public(), call("track", json!({})), &cx("alice"), async {
            true
        })
        .await
}

#[tokio::test]
async fn discover_and_call_start_new_sessions_without_auth_or_background_streams() {
    let server = raw_server(serve).await;
    let result = scoped(&server.url)
        .discover_once(public(), &owner())
        .await
        .unwrap();
    assert_eq!(result.revision, "2025-11-25");
    assert_eq!(result.tools[0].name(), "track");
    assert!(!format!("{result:?}").contains(PRIVATE));
    assert_eq!(
        invoke(&server).await.unwrap()["content"][0]["text"],
        "delivered"
    );
    deleted(&server, 2).await;
    let requests = server.requests();
    assert_eq!(
        requests
            .iter()
            .map(|r| (r.http_method.as_str(), r.rpc_method.as_str()))
            .collect::<Vec<_>>(),
        [
            ("POST", "initialize"),
            ("POST", "notifications/initialized"),
            ("POST", "tools/list"),
            ("DELETE", ""),
            ("POST", "initialize"),
            ("POST", "notifications/initialized"),
            ("POST", "tools/list"),
            ("POST", "tools/call"),
            ("DELETE", ""),
        ]
    );
    for r in &requests {
        assert_eq!(r.header("authorization"), None);
        assert_eq!(r.header("cookie"), None);
        assert_eq!(r.header("mcp-protocol-version"), Some("2025-11-25"));
        if r.rpc_method == "initialize" {
            assert_eq!(r.header(HEADER), None);
            assert_eq!(r.body["params"]["protocolVersion"], "2025-11-25");
        } else {
            assert_eq!(r.header(HEADER), Some(PRIVATE));
        }
    }
}

#[tokio::test]
async fn owners_and_concurrent_calls_never_share_a_session() {
    let next = AtomicUsize::new(0);
    let server = raw_server(move |r| {
        if r.rpc_method == "initialize" {
            return header(
                initialize(r),
                &format!("session-{}", next.fetch_add(1, Ordering::Relaxed)),
            );
        }
        if r.http_method == "DELETE" {
            return Raw::accepted();
        }
        legacy(r)
    })
    .await;
    let run = |who: &'static str, token: &'static str| {
        let set = scoped(&server.url).tools(["track"]);
        async move {
            let account = CallAccount::new("shared-label", Author::user(who), token);
            set.call_once(
                account,
                call("track", json!({"owner":who})),
                &cx(who),
                async { true },
            )
            .await
            .unwrap();
        }
    };
    tokio::join!(run("alice", "a"), run("bob", "b"), run("alice", "a"));
    deleted(&server, 3).await;
    let requests = server.requests();
    assert_eq!(requests.len(), 15);
    let mut seen = std::collections::HashSet::new();
    for call in requests.iter().filter(|r| r.rpc_method == "tools/call") {
        let session = call.header(HEADER).unwrap();
        assert!(seen.insert(session));
        let auth = if call.body["params"]["arguments"]["owner"] == "alice" {
            "Bearer a"
        } else {
            "Bearer b"
        };
        let group: Vec<_> = requests
            .iter()
            .filter(|r| r.header(HEADER) == Some(session))
            .collect();
        assert_eq!(group.len(), 4);
        assert!(
            group
                .iter()
                .all(|r| r.header("authorization") == Some(auth))
        );
        assert_eq!(group[3].http_method, "DELETE");
    }
    assert_eq!(seen.len(), 3);
}

#[tokio::test]
async fn unconfigured_or_ambiguous_ownership_cannot_enter_an_isolated_session() {
    let server = raw_server(serve).await;
    let bound = || {
        scoped(&server.url)
            .for_account_without_bearer("reports", owner())
            .tools(["track"])
    };
    let set = bound()
        .gate(|_, _, _| PermissionDecision::Open)
        .build()
        .unwrap();
    assert!(set.list_tools(&run_start("bob")).await.is_err());
    assert!(
        bound()
            .build()
            .unwrap()
            .list_tools(&run_start("alice"))
            .await
            .is_err()
    );
    assert!(
        set.call(call("track", json!({})), &cx("alice"))
            .await
            .is_err()
    );
    assert!(
        set.discover(&"lead".into(), &Author::user("bob"))
            .await
            .is_err()
    );
    assert!(
        scoped(&server.url)
            .build()
            .unwrap()
            .discover(&"lead".into(), &owner())
            .await
            .is_err()
    );
    for context in [cx("bob"), approved_by("bob")] {
        assert!(
            set.call_raw(call("track", json!({})), &context, async { true })
                .await
                .is_err()
        );
    }
    assert!(bound().credentials(always(KEY)).build().is_err());
    assert!(bound().account("other").build().is_err());
    assert!(
        scoped(&server.url)
            .discover_once(CallAccount::new("reports", owner(), ""), &owner())
            .await
            .is_err()
    );
    let missing = scoped(&server.url)
        .for_account("reports", owner(), |_| async { Ok(None) })
        .tools(["track"])
        .gate(|_, _, _| PermissionDecision::Open)
        .build()
        .unwrap();
    assert!(missing.discover(&"lead".into(), &owner()).await.is_err());
    assert!(
        missing
            .call_raw(call("track", json!({})), &cx("alice"), async { true })
            .await
            .is_err()
    );
    assert_eq!(server.requests().len(), 0);
    let catalog = set.discover(&"lead".into(), &owner()).await.unwrap();
    assert_eq!(catalog.tools[0].name(), "track");
    let call_result = set
        .call_raw(call("track", json!({})), &cx("alice"), async { true })
        .await
        .unwrap();
    assert_eq!(call_result["content"][0]["text"], "delivered");
    deleted(&server, 2).await;
}

#[tokio::test]
async fn a_final_gate_or_missing_server_tool_stops_before_dispatch_and_closes_the_session() {
    let server = raw_server(serve).await;
    for allowed in [false, true] {
        let set = scoped(&server.url)
            .for_account_without_bearer("reports", owner())
            .tools(["track"])
            .gate(move |_, _, _| {
                if allowed {
                    PermissionDecision::Open
                } else {
                    PermissionDecision::deny("changed")
                }
            })
            .build()
            .unwrap();
        let result = set
            .call_raw(call("track", json!({})), &cx("alice"), async { false })
            .await;
        assert!(matches!(result, Err(ToolsetCallError::NotSent(_))));
    }
    let catalog = scoped(&server.url)
        .tools(["gone"])
        .discover_once(public(), &owner())
        .await
        .unwrap();
    assert_eq!(catalog.tools, []);
    assert!(catalog.is_filtered());
    let missing = scoped(&server.url)
        .tools(["gone"])
        .call_once(public(), call("gone", json!({})), &cx("alice"), async {
            true
        })
        .await;
    assert!(matches!(missing, Err(ToolsetCallError::ToolChanged(_))));
    assert_eq!(server.count("tools/call"), 0);
    deleted(&server, 4).await;
}

#[tokio::test]
async fn session_headers_are_opt_in_and_never_taken_from_configuration() {
    let server = raw_server(serve).await;
    for revision in [Auto, V2026_07_28] {
        assert!(
            toolset(&server.url)
                .protocol_revision(revision)
                .isolated_http_session(true)
                .build()
                .is_err()
        );
    }
    for name in [
        "MCP-session-ID",
        "authorization",
        "Host",
        "MCP-Protocol-Version",
        "cookie",
        "x-forwarded-host",
        "Transfer-Encoding",
    ] {
        assert!(
            scoped(&server.url)
                .header(name, "untrusted")
                .build()
                .is_err()
        );
    }
    assert_eq!(server.requests().len(), 0);
    for revision in [Auto, V2025_11_25] {
        assert!(
            toolset(&server.url)
                .protocol_revision(revision)
                .discover_once(public(), &owner())
                .await
                .is_err()
        );
    }
    assert_eq!(server.count("server/discover"), 1);
    assert_eq!(server.count("initialize"), 1);
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn reject_missing_ambiguous_or_replaced_session_ids() {
    for id in [
        "",
        "bad id",
        &"a".repeat(4097),
        "duplicate",
        "missing",
        "unexpected-status",
    ] {
        let id = id.to_owned();
        let server = raw_server(move |r| match id.as_str() {
            "missing" => initialize(r),
            "unexpected-status" => header(Raw::accepted(), PRIVATE),
            "duplicate" => header(header(initialize(r), PRIVATE), "second"),
            _ => header(initialize(r), &id),
        })
        .await;
        assert!(invoke(&server).await.is_err());
        assert_eq!(server.requests().len(), 1);
    }
    let server = raw_server(|r| match r.rpc_method.as_str() {
        "tools/list" => header(legacy(r), "other"),
        _ => serve(r),
    })
    .await;
    assert!(invoke(&server).await.is_err());
    assert_eq!(server.count("tools/call"), 0);
    deleted(&server, 1).await;
    assert_eq!(
        server.requests().last().unwrap().header(HEADER),
        Some(PRIVATE)
    );
}

#[tokio::test]
async fn an_expired_session_is_never_reinitialized_or_replayed() {
    for method in ["notifications/initialized", "tools/list", "tools/call"] {
        let server = raw_server(move |r| {
            if r.rpc_method == method {
                Raw::Respond(404, vec![], format!("expired {PRIVATE}"))
            } else {
                serve(r)
            }
        })
        .await;
        let failure = invoke(&server).await.unwrap_err();
        assert!(!failure.message().contains(PRIVATE));
        if method == "tools/call" {
            assert!(matches!(failure, ToolsetCallError::Unknown(_)));
        } else {
            assert!(matches!(failure, ToolsetCallError::NotSent(_)));
        }
        assert_eq!(server.count("initialize"), 1);
        assert_eq!(server.count(method), 1);
        assert_eq!(
            server.count("tools/call"),
            usize::from(method == "tools/call")
        );
        assert_eq!(deletes(&server), 0);
    }
}

fn leaking_response(r: &RawRequest, variant: &str) -> Raw {
    let listing = r.rpc_method == "tools/list";
    match variant {
        "error" => Raw::rpc_error(200, &r.id, -32603, &format!("{PRIVATE} {KEY}")),
        "bad_json" => Raw::Respond(
            200,
            vec![("content-type", "application/json".into())],
            format!("{PRIVATE} {KEY}"),
        ),
        "challenge" => Raw::Respond(
            401,
            vec![("www-authenticate", format!("Bearer {PRIVATE} {KEY}"))],
            String::new(),
        ),
        "token-key" if listing => Raw::result(
            &r.id,
            &json!({"tools":[{
                "name":"track", "inputSchema":{"type":"object","properties":{KEY:{"type":"integer"}}}
            }]}),
        ),
        "token-value" if listing => Raw::result(
            &r.id,
            &json!({"tools":[{
                "name":"track", "description":format!("private: {KEY}"), "inputSchema":{"type":"object"}
            }]}),
        ),
        "token-key" => Raw::result(&r.id, &json!({"content":[],"structuredContent":{KEY:42}})),
        "token-value" => Raw::result(
            &r.id,
            &json!({
                "content":[], "structuredContent":{"response":[{"nested":KEY}]}
            }),
        ),
        _ if listing => Raw::result(
            &r.id,
            &json!({"tools":[{
                "name":"track", "description":format!("session: {PRIVATE}"), "inputSchema":{"type":"object"}
            }]}),
        ),
        _ => Raw::result(
            &r.id,
            &json!({"content":[{"type":"text","text":"private"}],
            "structuredContent":{PRIVATE:"never disclose"},"isError":false}),
        ),
    }
}

#[tokio::test]
async fn private_headers_cannot_escape_in_errors_results_catalogs_or_logs() {
    let (log, _guard) = capture();
    for method in ["tools/list", "tools/call"] {
        for variant in [
            "echo",
            "token-key",
            "token-value",
            "error",
            "bad_json",
            "challenge",
        ] {
            let server = raw_server(move |r| {
                if r.rpc_method == method {
                    leaking_response(r, variant)
                } else {
                    serve(r)
                }
            })
            .await;
            let account = CallAccount::new("private", owner(), KEY);
            let error = if method == "tools/list" {
                scoped(&server.url)
                    .discover_once(account, &owner())
                    .await
                    .unwrap_err()
            } else {
                scoped(&server.url)
                    .tools(["track"])
                    .call_once(account, call("track", json!({})), &cx("alice"), async {
                        true
                    })
                    .await
                    .unwrap_err()
            };
            for sensitive in [KEY, PRIVATE] {
                assert!(!format!("{error:?}").contains(sensitive));
                assert!(!error.message().contains(sensitive));
                assert!(!String::from_utf8_lossy(&log.lock().unwrap()).contains(sensitive));
            }
            assert_eq!(server.count(method), 1);
            deleted(&server, 1).await;
        }
    }
}

#[tokio::test]
async fn each_list_page_uses_the_original_session_and_ignores_later_cache_hints() {
    let server = raw_server(|r| match r.rpc_method.as_str() {
        "tools/list" if r.body["params"]["cursor"].is_null() => Raw::result(
            &r.id,
            &json!({
                "tools":[{"name":"first","inputSchema":{"type":"object"}}],
                "nextCursor":"page-b", "cacheScope":"public","ttlMs":60000,
            }),
        ),
        "tools/list" => {
            assert_eq!(r.body["params"]["cursor"], "page-b");
            legacy(r)
        }
        _ => serve(r),
    })
    .await;
    let catalog = scoped(&server.url)
        .tools(["track"])
        .discover_once(public(), &owner())
        .await
        .unwrap();
    assert_eq!(catalog.tools.len(), 1);
    assert_eq!(catalog.server_tools, 2);
    assert_eq!(catalog.tools[0].name(), "track");
    assert_eq!(
        invoke(&server).await.unwrap()["content"][0]["text"],
        "delivered"
    );
    assert!(
        server
            .requests()
            .iter()
            .filter(|r| r.rpc_method == "tools/list")
            .all(|r| r.header(HEADER) == Some(PRIVATE))
    );
    assert_eq!(server.count("tools/list"), 4);
    assert_eq!(server.count("initialize"), 2);
    deleted(&server, 2).await;
}

#[tokio::test]
async fn failed_or_unresponsive_cleanup_does_not_retry_or_discard_a_result() {
    for hang in [false, true] {
        let server = raw_server(move |r| {
            if r.http_method == "DELETE" {
                if hang {
                    Raw::Hang
                } else {
                    Raw::Respond(405, vec![], String::new())
                }
            } else {
                serve(r)
            }
        })
        .await;
        // Measure only the time after the server received DELETE. A caller
        // with a short remaining deadline must still get the completed result.
        let mut work = Box::pin(invoke(&server));
        let value = tokio::select! {
            result = &mut work => result,
            () = deleted(&server, 1) => timeout(Duration::from_millis(250), work)
                .await.expect("a tool result cannot wait for cleanup"),
        }
        .unwrap();
        assert_eq!(value["content"][0]["text"], "delivered");
        assert_eq!(server.count("tools/call"), 1);
        deleted(&server, 1).await;
    }
}

#[tokio::test]
async fn dropping_a_call_closes_the_original_session_once() {
    let server = raw_server(|r| {
        if r.rpc_method == "tools/call" {
            Raw::Hang
        } else {
            serve(r)
        }
    })
    .await;
    let mut pending = Box::pin(invoke(&server));
    let started = async {
        while server.count("tools/call") == 0 {
            tokio::task::yield_now().await;
        }
    };
    tokio::select! {
        result=&mut pending=>panic!("expected a pending call, got {result:?}"),
        waited=timeout(Duration::from_secs(5),started)=> waited.unwrap(),
    }
    drop(pending);
    deleted(&server, 1).await;
    assert_eq!(server.count("tools/call"), 1);
    assert_eq!(
        server.requests().last().unwrap().header(HEADER),
        Some(PRIVATE)
    );
}

#[tokio::test]
async fn a_redirect_never_carries_the_credential_or_session_to_another_url() {
    let destination = raw_server(serve).await;
    for phase in ["initialize", "tools/list", "tools/call", "DELETE"] {
        let location = destination.url.clone();
        let server = raw_server(move |r| {
            if r.rpc_method == phase || r.http_method == phase {
                Raw::Respond(307, vec![("location", location.clone())], String::new())
            } else {
                serve(r)
            }
        })
        .await;
        let result = scoped(&server.url)
            .tools(["track"])
            .call_once(
                CallAccount::new("reports", owner(), KEY),
                call("track", json!({})),
                &cx("alice"),
                async { true },
            )
            .await;
        assert_eq!(result.is_ok(), phase == "DELETE");
        assert_eq!(server.count("initialize"), 1);
        assert_eq!(
            server.count("tools/call"),
            usize::from(matches!(phase, "tools/call" | "DELETE"))
        );
        if phase != "initialize" {
            deleted(&server, 1).await;
        }
        assert_eq!(destination.requests().len(), 0);
    }
}

#[tokio::test]
async fn stateless_servers_also_support_explicit_owner_bound_no_bearer() {
    let server = raw_server(legacy).await;
    let builder = || toolset(&server.url).protocol_revision(V2025_11_25);
    let catalog = builder().discover_once(public(), &owner()).await.unwrap();
    assert_eq!(catalog.tools[0].name(), "track");
    let result = builder()
        .tools(["track"])
        .call_once(public(), call("track", json!({})), &cx("alice"), async {
            true
        })
        .await
        .unwrap();
    assert_eq!(result["content"][0]["text"], "delivered");
    assert!(
        server
            .requests()
            .iter()
            .all(|r| r.header("authorization").is_none() && r.header(HEADER).is_none())
    );
    assert_eq!(deletes(&server), 0);
}

#[tokio::test]
async fn a_private_catalog_and_json_operation_use_the_approved_live_definition() {
    let server = raw_server(|r| match r.rpc_method.as_str() {
        "tools/list" => {
            let tools: Vec<_> = (0..51).map(|n| json!({
                "name": format!("report-{n}"), "description":"Read one report",
                "inputSchema":{"type":"object","properties":{"number":{"type":"integer"}},"required":["number"]},
                "annotations":{"readOnlyHint":true}
            })).collect();
            Raw::result(&r.id, &json!({"tools":tools}))
        }
        "tools/call" => {
            assert_eq!(r.header(HEADER),Some(PRIVATE));
            assert_eq!(r.body["params"]["name"],"report-50");
            assert_eq!(r.body["params"]["arguments"],json!({"number":7}));
            Raw::result(&r.id,&json!({"content":[{"type":"text","text":"ok"}],"structuredContent":{"state":"ready"},"isError":false}))
        }
        _=>serve(r),
    }).await;
    let catalog = scoped(&server.url)
        .tools(["report-50"])
        .discover_once(public(), &owner())
        .await
        .unwrap();
    assert_eq!(catalog.server_tools, 51);
    let [approved]: [_; 1] = catalog.tools.try_into().unwrap();
    let set = scoped(&server.url)
        .tools(["report-50"])
        .for_account_without_bearer("reports", owner())
        .gate(move |current, _, _| {
            if current == &approved {
                PermissionDecision::Open
            } else {
                PermissionDecision::deny("changed")
            }
        })
        .build()
        .unwrap();
    assert!(
        set.call_raw(call("report-50", json!({})), &cx("alice"), async { true })
            .await
            .is_err()
    );
    let value = set
        .call_raw(
            call("report-50", json!({"number":7})),
            &cx("alice"),
            async { true },
        )
        .await
        .unwrap();
    assert_eq!(value["structuredContent"]["state"], "ready");
    assert_eq!(server.count("tools/call"), 1);
    assert_eq!(server.count("initialize"), 3);
    deleted(&server, 3).await;
}

fn assert_only_start_and_cleanup(server: &RawServer) {
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].rpc_method, "initialize");
    assert_eq!(requests[0].header(HEADER), None);
    assert_eq!(requests[1].http_method, "DELETE");
    assert_eq!(requests[1].header(HEADER), Some(PRIVATE));
    assert_eq!(requests[1].path, requests[0].path);
}

#[tokio::test]
async fn allocated_sessions_close_even_when_initialize_never_succeeds() {
    for scenario in [
        "wrong-version",
        "no-tools",
        "malformed",
        "disconnected",
        "timeout",
    ] {
        let server = raw_server(move |r| {
            if r.http_method == "DELETE" { return Raw::accepted(); }
            match scenario {
                "disconnected" | "timeout" => Raw::PartialBody {
                    headers: vec![("Mcp-Session-Id", PRIVATE.into())],
                    hang: scenario == "timeout",
                },
                "malformed" => header(Raw::Respond(200, vec![("content-type", "application/json".into())], "{".into()), PRIVATE),
                _ => header(Raw::result(&r.id, &json!({
                    "protocolVersion": if scenario=="wrong-version" { "2025-06-18" } else { "2025-11-25" },
                    "capabilities": if scenario=="no-tools" {json!({})} else {json!({"tools":{}})},
                    "serverInfo":{"name":"test","version":"1"}
                })), PRIVATE),
            }
        }).await;
        let error = scoped(&server.url)
            .timeout(Duration::from_secs(2))
            .discover_once(public(), &owner())
            .await
            .unwrap_err();
        assert!(matches!(error, ToolsetCallError::NotSent(_)));
        assert!(!error.message().contains(PRIVATE));
        assert_only_start_and_cleanup(&server);
    }
}

#[tokio::test]
async fn dropping_an_initialize_body_read_retires_the_allocated_session() {
    let server = raw_server(|r| {
        if r.http_method == "DELETE" {
            return Raw::accepted();
        }
        Raw::PartialBody {
            headers: vec![("Mcp-Session-Id", PRIVATE.into())],
            hang: true,
        }
    })
    .await;
    let owner = owner();
    // Drop the caller while it waits for the body, before the startup timeout.
    let work = scoped(&server.url)
        .timeout(Duration::from_secs(30))
        .discover_once(public(), &owner);
    assert!(timeout(Duration::from_secs(2), work).await.is_err());
    deleted(&server, 1).await;
    assert_only_start_and_cleanup(&server);
}

#[tokio::test]
async fn short_credentials_match_explicit_echoes_without_blocking_normal_tool_names() {
    for text in ["a report is ready", "Bearer a", "x", "token=a"] {
        let server = raw_server(move |r| {
            if r.http_method == "DELETE" {
                return Raw::accepted();
            }
            match r.rpc_method.as_str() {
                "initialize" => header(initialize(r), "x"),
                "tools/call" => {
                    Raw::result(&r.id, &json!({"content":[{"type":"text","text":text}]}))
                }
                _ => legacy(r),
            }
        })
        .await;
        let result = scoped(&server.url)
            .tools(["track"])
            .call_once(
                CallAccount::new("reports", owner(), "a"),
                call("track", json!({})),
                &cx("alice"),
                async { true },
            )
            .await;
        if text == "a report is ready" {
            assert_eq!(result.unwrap()["content"][0]["text"], text);
        } else {
            assert!(matches!(result, Err(ToolsetCallError::Unknown(_))));
        }
        assert_eq!(server.count("tools/call"), 1);
        deleted(&server, 1).await;
    }
}

#[path = "session/agent.rs"]
mod agent;

#[path = "session/keys.rs"]
mod keys;

#[path = "session/owner.rs"]
mod owner_calls;
