//! Negotiation and the stateless MCP 2026-07-28 request sequence.

mod support;

use std::time::{Duration, Instant};

use serde_json::json;
use stonetread_core::{Toolset, ToolsetCallError};
use support::raw::{Raw, raw_server};
use support::{call, cx, run_start, server, toolset};

#[tokio::test]
async fn a_2026_server_is_reached_without_initialize_or_a_session() {
    let server = server().await;
    let set = toolset(&server.url).build().unwrap();
    let listing = set.list_tools(&run_start("alice")).await.unwrap();
    set.call(call("echo", json!({"text": "hi"})), &cx("alice"))
        .await
        .unwrap();

    assert_eq!(listing.revision.as_deref(), Some("2026-07-28"));
    assert_eq!(
        server.state.methods(),
        ["server/discover", "tools/list", "tools/call"]
    );
    for seen in server.state.seen() {
        assert_eq!(seen.http_method, "POST", "{seen:?}");
        assert_eq!(seen.header("mcp-session-id"), None, "{seen:?}");
    }
    let call_seen = &server.state.seen_rpc("tools/call")[0];
    assert_eq!(
        call_seen.header("mcp-protocol-version").as_deref(),
        Some("2026-07-28")
    );
}

#[tokio::test]
async fn a_server_with_no_current_revision_is_refused_before_listing_or_calling() {
    let server = raw_server(|request| {
        assert_eq!(request.rpc_method, "server/discover");
        Raw::result(
            &request.id,
            &json!({
                "resultType": "complete", "supportedVersions": ["2025-11-25"],
                "capabilities": {"tools": {}}, "ttlMs": 0, "cacheScope": "private",
            }),
        )
    })
    .await;
    let set = toolset(&server.url).build().unwrap();
    let error = set.list_tools(&run_start("alice")).await.unwrap_err();

    assert!(
        matches!(&error, ToolsetCallError::NotSent(message) if message.contains("2026-07-28")),
        "{error:?}"
    );
    assert_eq!(
        server
            .requests()
            .iter()
            .map(|request| request.rpc_method.as_str())
            .collect::<Vec<_>>(),
        ["server/discover"]
    );
}

#[tokio::test]
async fn a_server_that_refuses_discovery_is_not_retried_with_another_handshake() {
    let server =
        raw_server(|request| Raw::rpc_error(200, &request.id, -32601, "Method not found")).await;
    let set = toolset(&server.url).build().unwrap();
    let error = set.list_tools(&run_start("alice")).await.unwrap_err();

    assert!(matches!(error, ToolsetCallError::NotSent(_)), "{error:?}");
    assert_eq!(
        server
            .requests()
            .iter()
            .map(|request| request.rpc_method.as_str())
            .collect::<Vec<_>>(),
        ["server/discover"]
    );
}

#[tokio::test]
async fn a_server_that_never_answers_the_start_is_not_sent() {
    let server = raw_server(|_| Raw::Hang).await;
    let set = toolset(&server.url)
        .timeout(Duration::from_millis(300))
        .build()
        .unwrap();
    let started = Instant::now();
    let error = set
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap_err();

    assert!(matches!(error, ToolsetCallError::NotSent(_)), "{error:?}");
    assert!(started.elapsed() < Duration::from_secs(2));
}
