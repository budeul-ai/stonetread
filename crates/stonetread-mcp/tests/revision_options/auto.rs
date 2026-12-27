//! Automatic negotiation on the wire, including rejected and interrupted probes.

use super::{
    Auto, LEGACY_SIGNAL, PermissionDecision, Raw, Toolset, ToolsetCallError, always, auto_legacy,
    call, cx, inspect, json, legacy, modern, raw_server, ready, run_start, server, sse_server,
    toolset,
};
use std::sync::atomic::{AtomicUsize, Ordering};

#[tokio::test]
async fn auto_invalid_preflight_retires_only_the_rejected_selection_after_reconnect() {
    let reads = AtomicUsize::new(0);
    let server = raw_server(move |r| {
        if r.rpc_method != "tools/list" {
            return modern(r);
        }
        let read = reads.fetch_add(1, Ordering::SeqCst);
        if read == 2 {
            let invalid = r#"{"tools":[],"tools":[],"ttlMs":60000,"cacheScope":"public"}"#;
            return Raw::Respond(
                200,
                vec![("content-type", "application/json".into())],
                format!(r#"{{"jsonrpc":"2.0","id":{},"result":{invalid}}}"#, r.id),
            );
        }
        let mut tools = vec![json!({"name":"notes","inputSchema":{"type":"object"}})];
        if read < 2 {
            tools.push(json!({"name":"inspect","inputSchema":{"type":"object"}}));
        }
        Raw::result(
            &r.id,
            &json!({"tools":tools,"ttlMs":60000,"cacheScope":"public"}),
        )
    })
    .await;
    let selection = |tool: &'static str| {
        toolset(&server.url)
            .protocol_revision(Auto)
            .account("library")
            .credentials(always("sample"))
            .tools([tool])
            .gate(|_, _, _| PermissionDecision::Open)
            .build()
            .unwrap()
    };
    let (first, second) = (selection("inspect"), selection("notes"));
    let start = run_start("alice");
    assert_eq!(first.list_tools(&start).await.unwrap().tools.len(), 1);
    assert_eq!(second.list_tools(&start).await.unwrap().tools.len(), 1);
    assert_eq!(server.count("server/discover"), 1);
    assert_eq!(server.count("tools/list"), 2);
    // The shared connection has only seen the second selection most recently.
    let result = first.call(call("inspect", json!({})), &cx("alice")).await;
    assert!(matches!(result, Err(ToolsetCallError::NotSent(_))));
    assert_eq!(server.count("tools/call"), 0);
    assert_eq!(server.count("tools/list"), 3);
    // Reconnect before inspecting either private list. The second is still fresh.
    assert_eq!(second.list_tools(&start).await.unwrap().tools.len(), 1);
    assert_eq!(server.count("server/discover"), 2);
    assert_eq!(server.count("tools/list"), 3);
    let updated = first.list_tools(&start).await.unwrap();
    assert_eq!(server.count("tools/list"), 4);
    assert!(!updated.stale && updated.tools.is_empty());
    assert_eq!(server.count("tools/call"), 0);
}

#[tokio::test]
async fn auto_uses_a_verified_legacy_signal_once_and_switches_all_metadata() {
    for signal in 0..3 {
        let server = raw_server(move |r| match (r.rpc_method.as_str(), signal) {
            ("server/discover", 1) => Raw::rpc_error(400, &r.id, -32600, LEGACY_SIGNAL),
            ("server/discover", 2) => Raw::rpc_error(200, &r.id, -32601, "Method not found"),
            _ => auto_legacy(r),
        })
        .await;
        let set = toolset(&server.url)
            .protocol_revision(Auto)
            .account("current")
            .credentials(always("sample"))
            .tools(["track"])
            .gate(|_, _, _| PermissionDecision::Open)
            .build()
            .unwrap();
        let result = set
            .call_raw(call("track", json!({})), &cx("alice"), ready(true))
            .await
            .unwrap();
        assert_eq!(result["content"][0]["text"], "delivered");
        let seen = server.requests();
        assert_eq!(
            seen.iter()
                .map(|r| r.rpc_method.as_str())
                .collect::<Vec<_>>(),
            [
                "server/discover",
                "initialize",
                "notifications/initialized",
                "tools/list",
                "tools/call"
            ]
        );
        assert_eq!(seen[0].header("mcp-protocol-version"), Some("2026-07-28"));
        assert_eq!(seen[0].header("mcp-method"), Some("server/discover"));
        assert_eq!(
            seen[0].body["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],
            "2026-07-28"
        );
        assert_eq!(seen[1].body["params"]["protocolVersion"], "2025-11-25");
        assert!(
            seen.iter()
                .all(|r| r.header("authorization") == Some("Bearer sample"))
        );
        for r in &seen[1..] {
            assert_eq!(r.header("mcp-protocol-version"), Some("2025-11-25"));
            assert_eq!(r.header("mcp-method"), None);
            assert_eq!(r.header("mcp-name"), None);
            assert!(
                r.body["params"]["_meta"]
                    .get("io.modelcontextprotocol/protocolVersion")
                    .is_none()
            );
        }
    }
}

#[tokio::test]
async fn auto_negotiates_per_credential_before_consulting_even_public_lists() {
    let server = raw_server(|r| match r.header("authorization") {
        Some("Bearer new") => modern(r),
        Some("Bearer old") => auto_legacy(r),
        _ => panic!("missing credential"),
    })
    .await;
    let setup = |token| {
        toolset(&server.url)
            .protocol_revision(Auto)
            .account("same")
            .credentials(always(token))
            .build()
            .expect("configured")
    };
    let current = setup("new");
    let old = setup("old");
    let start = run_start("alice");
    let listing = current.list_tools(&start).await.unwrap();
    assert_eq!(listing.revision.as_deref(), Some("2026-07-28"));
    assert_eq!(listing.tools[0].name(), "inspect");
    let legacy = old.list_tools(&start).await.unwrap();
    assert_eq!(legacy.revision.as_deref(), Some("2025-11-25"));
    assert_eq!(legacy.tools[0].name(), "track");
    current.list_tools(&start).await.unwrap();
    old.list_tools(&start).await.unwrap();
    assert_eq!(server.count("tools/list"), 3);
    assert_eq!(server.count("server/discover"), 2);
    assert_eq!(server.count("initialize"), 1);
    current.call(inspect("a", "b"), &cx("alice")).await.unwrap();
    old.call(call("track", json!({})), &cx("alice"))
        .await
        .unwrap();
    let requests = server.requests();
    let calls = requests
        .iter()
        .filter(|r| r.rpc_method == "tools/call")
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].header("mcp-param-owner"), Some("a"));
    assert_eq!(calls[0].header("mcp-param-repo"), Some("b"));
    assert_eq!(calls[0].header("mcp-protocol-version"), Some("2026-07-28"));
    assert_eq!(
        calls[0].body["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],
        "2026-07-28"
    );
    assert_eq!(calls[1].header("mcp-param-owner"), None);
    assert_eq!(calls[1].header("mcp-protocol-version"), Some("2025-11-25"));
}

#[tokio::test]
async fn auto_does_not_initialize_on_ambiguous_refusals_or_transport_failures() {
    let fixed = json!("server-error");
    let cases = [
        Raw::rpc_error(401, &fixed, -32600, LEGACY_SIGNAL),
        Raw::rpc_error(403, &fixed, -32600, LEGACY_SIGNAL),
        Raw::rpc_error(404, &fixed, -32600, LEGACY_SIGNAL),
        Raw::rpc_error(429, &fixed, -32600, LEGACY_SIGNAL),
        Raw::rpc_error(502, &fixed, -32600, LEGACY_SIGNAL),
        Raw::rpc_error(200, &fixed, -32600, LEGACY_SIGNAL),
        Raw::rpc_error(400, &json!("another-id"), -32600, LEGACY_SIGNAL),
        Raw::rpc_error(400, &fixed, -32600, "Bad Request"),
        Raw::rpc_error(
            400,
            &fixed,
            -32600,
            "Bad Request: Unsupported protocol version: 2026-07-28. Supported versions: 2025-06-18",
        ),
        Raw::rpc_error(
            400,
            &fixed,
            -32600,
            "Bad Request: Unsupported protocol version: 2026-07-28. Supported versions: 2025-11-25, 2026-07-28",
        ),
        Raw::rpc_error(400, &fixed, -32603, LEGACY_SIGNAL),
        Raw::json(
            400,
            &json!({"jsonrpc":"2.0", "id":fixed, "error":{"code":-32600, "message":LEGACY_SIGNAL},"result":{}}),
        ),
        Raw::json(
            400,
            &json!({"jsonrpc":"1.0", "id":fixed, "error":{"code":-32600, "message":LEGACY_SIGNAL}}),
        ),
        Raw::json(
            400,
            &json!({"jsonrpc":"2.0", "error":{"code":-32600, "message":LEGACY_SIGNAL}}),
        ),
        Raw::rpc_error(200, &fixed, -32601, "Method not found"),
        Raw::Respond(
            400,
            vec![("content-type", "text/plain".into())],
            LEGACY_SIGNAL.into(),
        ),
        Raw::Respond(
            200,
            vec![("content-type", "application/json".into())],
            "{".into(),
        ),
        Raw::PartialThenClose,
        Raw::Close,
    ];
    for (i, reply) in cases.into_iter().enumerate() {
        let answer = std::sync::Mutex::new(Some(reply));
        let server = raw_server(move |r| {
            if r.rpc_method == "server/discover" {
                answer.lock().unwrap().take().unwrap()
            } else {
                legacy(r)
            }
        })
        .await;
        let set = toolset(&server.url)
            .protocol_revision(Auto)
            .build()
            .unwrap();
        let err = set.list_tools(&run_start("alice")).await.unwrap_err();
        assert!(!err.message().contains("Supported versions"));
        if i < 2 {
            assert!(matches!(err, ToolsetCallError::Unauthorized(_)));
        }
        assert_eq!(server.requests().len(), 1, "case {i}");
    }
}

#[tokio::test]
async fn auto_does_not_fall_back_after_rmcps_timeout_or_a_late_legacy_answer() {
    use std::time::Duration;
    for delayed in [false, true] {
        let server = raw_server(move |r| {
            if delayed {
                Raw::Later(Duration::from_secs(11), Box::new(auto_legacy(r)))
            } else {
                Raw::Hang
            }
        })
        .await;
        let set = toolset(&server.url)
            .protocol_revision(Auto)
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap();
        let task = tokio::spawn(async move { set.list_tools(&run_start("alice")).await });
        tokio::time::timeout(Duration::from_secs(3), async {
            while server.count("server/discover") == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(12)).await;
        assert!(task.await.unwrap().is_err());
        tokio::time::resume();
        assert_eq!(server.requests().len(), 1);
    }
}

#[tokio::test]
async fn auto_never_replays_a_tool_or_reprobes_after_an_unknown_outcome() {
    for old in [false, true] {
        let server = raw_server(move |r| match r.rpc_method.as_str() {
            "tools/call" => Raw::Close,
            _ if old => auto_legacy(r),
            _ => modern(r),
        })
        .await;
        let set = toolset(&server.url)
            .protocol_revision(Auto)
            .gate(|_, _, _| PermissionDecision::Open)
            .build()
            .unwrap();
        let request = if old {
            call("track", json!({}))
        } else {
            inspect("a", "b")
        };
        let error = set
            .call_raw(request, &cx("alice"), ready(true))
            .await
            .unwrap_err();
        assert!(matches!(error, ToolsetCallError::Unknown(_)));
        assert_eq!(server.count("server/discover"), 1);
        assert_eq!(server.count("initialize"), usize::from(old));
        assert_eq!(server.count("tools/call"), 1);
    }
}

#[tokio::test]
async fn auto_handles_modern_json_and_sse_and_preserves_credentials_on_a_fixed_route() {
    for server in [server().await, sse_server().await] {
        server.state.allow_tokens(&["sample"]);
        let set = toolset(&server.url)
            .protocol_revision(Auto)
            .account("account")
            .credentials(always("sample"))
            .tools(["echo"])
            .gate(|_, _, _| PermissionDecision::Open)
            .build()
            .unwrap();
        let response = set
            .call_raw(
                call("echo", json!({"text":"output"})),
                &cx("a"),
                ready(true),
            )
            .await
            .unwrap();
        assert_eq!(response["content"][0]["text"], "output");
        assert_eq!(
            server.state.methods(),
            ["server/discover", "tools/list", "tools/call"]
        );
    }
}

#[tokio::test]
async fn auto_cannot_change_revision_after_an_accepted_discovery() {
    for method in ["tools/list", "tools/call"] {
        let server = raw_server(move |r| {
            if r.rpc_method == method {
                Raw::rpc_error(400, &r.id, -32600, LEGACY_SIGNAL)
            } else {
                modern(r)
            }
        })
        .await;
        let set = toolset(&server.url)
            .protocol_revision(Auto)
            .gate(|_, _, _| PermissionDecision::Open)
            .build()
            .unwrap();
        assert!(
            set.call_raw(inspect("a", "b"), &cx("alice"), ready(true))
                .await
                .is_err()
        );
        assert_eq!(server.count("server/discover"), 1);
        assert_eq!(server.count("initialize"), 0);
        assert_eq!(server.count("tools/list"), 1);
        assert_eq!(
            server.count("tools/call"),
            usize::from(method == "tools/call")
        );
    }
}
