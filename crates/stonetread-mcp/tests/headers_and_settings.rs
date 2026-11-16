//! The builder's checks (api.md "toolset"; the phase 8 brief: `INVALID_ARGUMENT`), and what goes
//! out with every request: the fixed headers ("규칙", "고정 헤더"), no standalone stream for a
//! 2025 session, no client capabilities ("MCP에서 쓰는 것").

mod support;

use serde_json::json;
use stonetread_core::{ErrorCode, Toolset};
use stonetread_mcp::McpToolset;
use support::{Era, call, cx, run_start, server, toolset};

#[tokio::test]
async fn fixed_headers_go_with_every_request() {
    for era in [Era::Modern, Era::Legacy] {
        let server = server(era).await;
        let set = toolset(&server.url)
            .header("X-MCP-Toolsets", "issues,pull_requests")
            .header("X-MCP-Readonly", "true")
            .build()
            .unwrap();
        set.list_tools(&run_start("alice")).await.unwrap();
        set.call(call("echo", json!({})), &cx("alice"))
            .await
            .unwrap();

        let seen = server.state.seen();
        assert!(seen.len() >= 3, "{era:?}");
        for request in seen {
            assert_eq!(
                request.header("x-mcp-toolsets").as_deref(),
                Some("issues,pull_requests"),
                "{era:?} {request:?}"
            );
            assert_eq!(request.header("x-mcp-readonly").as_deref(), Some("true"));
        }
    }
}

#[test]
fn credentials_cannot_be_fixed_headers() {
    for name in [
        "Authorization",
        "authorization",
        "Proxy-Authorization",
        "Cookie",
    ] {
        let error = toolset("http://127.0.0.1:1/mcp")
            .header(name, "Bearer secret")
            .build()
            .err()
            .unwrap();
        assert_eq!(error.code(), ErrorCode::InvalidArgument, "{name}");
        assert!(!error.message().contains("secret"), "{name}");
    }
}

#[test]
fn the_transports_own_headers_cannot_be_fixed() {
    for name in [
        "Accept",
        "Content-Type",
        "Host",
        "Last-Event-Id",
        "Mcp-Session-Id",
        "MCP-Protocol-Version",
        "Mcp-Method",
        "Mcp-Param-Region",
    ] {
        let built = toolset("http://127.0.0.1:1/mcp").header(name, "x").build();
        assert_eq!(
            built.err().map(|e| e.code()),
            Some(ErrorCode::InvalidArgument),
            "{name}"
        );
    }
}

#[test]
fn a_malformed_header_is_refused() {
    let bad_name = toolset("http://127.0.0.1:1/mcp")
        .header("bad name", "x")
        .build();
    let bad_value = toolset("http://127.0.0.1:1/mcp")
        .header("x-ok", "line\nbreak")
        .build();
    assert_eq!(
        bad_name.err().map(|e| e.code()),
        Some(ErrorCode::InvalidArgument)
    );
    assert_eq!(
        bad_value.err().map(|e| e.code()),
        Some(ErrorCode::InvalidArgument)
    );
}

#[test]
fn a_toolset_name_must_not_be_empty_hold_two_underscores_or_end_in_one() {
    for name in ["", "my__notion", "notion_"] {
        let built = McpToolset::http(name, "http://127.0.0.1:1/mcp").build();
        assert_eq!(
            built.err().map(|e| e.code()),
            Some(ErrorCode::InvalidArgument),
            "{name:?}"
        );
    }
    assert!(
        McpToolset::http("my_notion", "http://127.0.0.1:1/mcp")
            .build()
            .is_ok()
    );
}

#[test]
fn the_address_must_be_http_or_https() {
    for url in ["ftp://example.com/mcp", "not an address", "stdio:server"] {
        let built = McpToolset::http("ext", url).build();
        assert_eq!(
            built.err().map(|e| e.code()),
            Some(ErrorCode::InvalidArgument),
            "{url}"
        );
    }
}

/// rmcp opens a long-lived GET for every 2025 session; tools need none, and a client per
/// credential would hold one connection per account.
#[tokio::test]
async fn a_2025_session_opens_no_standalone_stream() {
    let server = server(Era::Legacy).await;
    let set = toolset(&server.url).build().unwrap();
    set.list_tools(&run_start("alice")).await.unwrap();
    set.call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap();

    assert!(server.state.seen().iter().all(|s| s.http_method != "GET"));
}

/// Without capabilities the server may not ask a person anything, make a task or ask for
/// input (skills-and-toolsets.md "MCP에서 쓰는 것": 받지 않는다, 나중).
#[tokio::test]
async fn the_client_declares_no_capabilities_and_names_itself() {
    let server = server(Era::Modern).await;
    let set = toolset(&server.url).build().unwrap();
    set.call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap();

    let meta = &server.state.seen_rpc("tools/call")[0].body["params"]["_meta"];
    assert_eq!(
        meta["io.modelcontextprotocol/clientCapabilities"],
        json!({})
    );
    // Dogfooding ruling N7: the default names no framework.
    assert_eq!(
        meta["io.modelcontextprotocol/clientInfo"],
        json!({"name": "mcp-client", "version": "0"})
    );
}

/// What a server is told at the start, on 2026-07-28 (in every request's `_meta`) and on 2025
/// (`initialize`).
fn client_info_seen(server: &support::Server, era: Era) -> serde_json::Value {
    match era {
        Era::Modern => server.state.seen_rpc("server/discover")[0].body["params"]["_meta"]
            ["io.modelcontextprotocol/clientInfo"]
            .clone(),
        _ => server.state.seen_rpc("initialize")[0].body["params"]["clientInfo"].clone(),
    }
}

#[tokio::test]
async fn the_start_names_the_client_the_application_set_or_the_neutral_default() {
    for era in [Era::Modern, Era::Legacy] {
        let server = server(era).await;
        toolset(&server.url)
            .build()
            .unwrap()
            .call(call("echo", json!({})), &cx("alice"))
            .await
            .unwrap();
        let named = support::server(era).await;
        toolset(&named.url)
            .client_info("deskhand", "1.4.2")
            .build()
            .unwrap()
            .call(call("echo", json!({})), &cx("alice"))
            .await
            .unwrap();

        let default = client_info_seen(&server, era);
        assert_eq!(default["name"], "mcp-client", "{era:?}");
        assert_eq!(default["version"], "0", "{era:?}");
        let set = client_info_seen(&named, era);
        assert_eq!(set["name"], "deskhand", "{era:?}");
        assert_eq!(set["version"], "1.4.2", "{era:?}");
    }
}

/// Two toolsets to one server that name themselves differently start a client each.
#[tokio::test]
async fn toolsets_that_name_the_client_differently_do_not_share_a_client() {
    let server = server(Era::Legacy).await;
    for name in ["first-app", "second-app", "first-app"] {
        toolset(&server.url)
            .client_info(name, "1")
            .build()
            .unwrap()
            .call(call("echo", json!({})), &cx("alice"))
            .await
            .unwrap();
    }
    let names: Vec<serde_json::Value> = server
        .state
        .seen_rpc("initialize")
        .iter()
        .map(|seen| seen.body["params"]["clientInfo"]["name"].clone())
        .collect();
    assert_eq!(names, [json!("first-app"), json!("second-app")]);
}

#[test]
fn a_client_name_that_is_empty_is_refused() {
    let error = McpToolset::http("ext", "http://127.0.0.1:1/mcp")
        .client_info(" ", "1")
        .build()
        .err()
        .unwrap();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
}

/// Review Q2: with a credential per call, the label says whose account the calls run on and is
/// what is compared before an approved or unknown call runs again.
#[test]
fn a_credential_function_without_an_account_label_is_refused() {
    let error = McpToolset::http("ext", "http://127.0.0.1:1/mcp")
        .credentials(support::always("tok"))
        .build()
        .err()
        .unwrap();
    assert_eq!(error.code(), ErrorCode::InvalidArgument);
    assert!(
        error.message().contains(".account(label)"),
        "{}",
        error.message()
    );
}

#[test]
fn a_toolset_with_fixed_headers_only_needs_no_label() {
    let built = McpToolset::http("ext", "http://127.0.0.1:1/mcp")
        .header("X-MCP-Toolsets", "repos")
        .build();
    assert!(built.is_ok());
}
