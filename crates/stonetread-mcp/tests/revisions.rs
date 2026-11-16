//! skills-and-toolsets.md "MCP에서 쓰는 것", "판": 2026-07-28 first, a 2025 revision for a
//! server that does not speak it, Streamable HTTP only, and the agreed revision in the listing.

mod support;

use std::time::{Duration, Instant};

use serde_json::json;
use stonetread_core::{Toolset, ToolsetCallError};
use support::raw::{Raw, RawRequest, raw_server};
use support::{Era, call, cx, run_start, server, toolset};

#[tokio::test]
async fn a_2026_server_is_reached_without_initialize_or_a_session() {
    let server = server(Era::Modern).await;
    let set = toolset(&server.url).build().unwrap();
    let listing = set.list_tools(&run_start("alice")).await.unwrap();
    set.call(call("echo", json!({"text": "hi"})), &cx("alice"))
        .await
        .unwrap();

    assert_eq!(listing.revision.as_deref(), Some("2026-07-28"));
    assert!(!server.state.methods().contains(&"initialize".to_owned()));
    for seen in server.state.seen() {
        assert_eq!(seen.header("mcp-session-id"), None, "{seen:?}");
    }
    let call_seen = &server.state.seen_rpc("tools/call")[0];
    assert_eq!(
        call_seen.header("mcp-protocol-version").as_deref(),
        Some("2026-07-28")
    );
}

#[tokio::test]
async fn a_2025_server_is_reached_with_initialize_and_a_session() {
    let server = server(Era::Legacy).await;
    let set = toolset(&server.url).build().unwrap();
    let listing = set.list_tools(&run_start("alice")).await.unwrap();
    set.call(call("echo", json!({"text": "hi"})), &cx("alice"))
        .await
        .unwrap();

    assert_eq!(listing.revision.as_deref(), Some("2025-11-25"));
    assert_eq!(
        server.state.methods()[..2],
        ["server/discover", "initialize"]
    );
    let call_seen = &server.state.seen_rpc("tools/call")[0];
    assert!(call_seen.header("mcp-session-id").is_some());
    assert_eq!(
        call_seen.header("mcp-protocol-version").as_deref(),
        Some("2025-11-25")
    );
}

/// rmcp's `Auto` stops when discovery is answered with "unsupported protocol version" listing
/// only 2025 revisions; the toolset starts again with `initialize`.
#[tokio::test]
async fn a_server_that_lists_only_2025_revisions_is_reached_with_initialize() {
    let server = server(Era::LegacyTyped).await;
    let set = toolset(&server.url).build().unwrap();
    let listing = set.list_tools(&run_start("alice")).await.unwrap();

    assert_eq!(listing.revision.as_deref(), Some("2025-11-25"));
    assert!(server.state.methods().contains(&"initialize".to_owned()));
}

/// How 2025 servers of other SDKs refuse a request without a session: the answers the MCP
/// specification says to fall back on.
fn other_sdk(style: &'static str) -> impl Fn(&RawRequest) -> Raw + Send + Sync + 'static {
    move |r: &RawRequest| match (r.http_method.as_str(), r.rpc_method.as_str()) {
        (_, "initialize") => Raw::initialize(&r.id, "2025-06-18", Some("sess-1")),
        (_, "notifications/initialized") => Raw::accepted(),
        _ if r.header("mcp-session-id").is_none() => match style {
            "typescript" => Raw::json(
                400,
                &json!({"jsonrpc": "2.0", "error": {"code": -32000, "message": "Bad Request: No valid session ID provided"}, "id": null}),
            ),
            "python" => Raw::json(
                400,
                &json!({"jsonrpc": "2.0", "id": "server-error", "error": {"code": -32600, "message": "Bad Request: Missing session ID"}}),
            ),
            _ => Raw::Respond(
                400,
                vec![("content-type", "text/plain".into())],
                "Bad Request".into(),
            ),
        },
        (_, "tools/list") => Raw::result(
            &r.id,
            &json!({"tools": [{"name": "echo", "inputSchema": {"type": "object"}}]}),
        ),
        (_, "tools/call") => Raw::tool_text(&r.id, "from a 2025 server"),
        _ => Raw::accepted(),
    }
}

#[tokio::test]
async fn a_2025_server_that_answers_discovery_with_400_is_reached_with_initialize() {
    for style in ["typescript", "python", "plain text"] {
        let server = raw_server(other_sdk(style)).await;
        let set = toolset(&server.url).build().unwrap();
        let listing = set.list_tools(&run_start("alice")).await.unwrap();
        let out = set
            .call(call("echo", json!({})), &cx("alice"))
            .await
            .unwrap();

        assert_eq!(listing.revision.as_deref(), Some("2025-06-18"), "{style}");
        assert_eq!(out.content, "from a 2025 server");
        let calls: Vec<_> = server
            .requests()
            .into_iter()
            .filter(|r| r.rpc_method == "tools/call")
            .collect();
        assert_eq!(calls[0].header("mcp-session-id"), Some("sess-1"), "{style}");
    }
}

/// 2024-11-05 belongs to the HTTP+SSE transport, which the design does not take; rmcp itself
/// accepts any revision `initialize` names.
#[tokio::test]
async fn a_server_on_the_http_sse_revision_is_refused() {
    let server = raw_server(|r: &RawRequest| match r.rpc_method.as_str() {
        "server/discover" => Raw::rpc_error(200, &r.id, -32601, "Method not found"),
        "initialize" => Raw::initialize(&r.id, "2024-11-05", Some("s")),
        _ => Raw::accepted(),
    })
    .await;
    let set = toolset(&server.url).build().unwrap();
    let error = set.list_tools(&run_start("alice")).await.unwrap_err();

    assert!(
        matches!(&error, ToolsetCallError::NotSent(m) if m.contains("2024-11-05")),
        "{error:?}"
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
