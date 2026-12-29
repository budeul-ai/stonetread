//! Toolset configuration and HTTP request metadata for MCP 2026-07-28.

mod support;

use serde_json::json;
use stonetread_core::{ErrorCode, Toolset};
use stonetread_mcp::McpToolset;
use support::{call, cx, run_start, server, toolset};

#[tokio::test]
async fn a_fixed_target_does_not_replace_the_account_or_owner() {
    let target = stonetread_core::ToolTarget::new("archive", "east").unwrap();
    let owner = stonetread_core::Author::user("lee");
    let mut cfg = stonetread_mcp::McpToolsetConfig::new("archive", "https://archive.example/mcp");
    cfg.target = Some(target.clone());
    cfg.account = Some("card".to_owned());
    cfg.account_owner = Some(owner.clone());
    let mut data = serde_json::to_value(cfg).unwrap();
    assert_eq!(data["target"], target.as_str());
    let from_json = McpToolset::from_config(serde_json::from_value(data.clone()).unwrap())
        .build()
        .unwrap();
    let a = McpToolset::http("archive", "https://archive.example/mcp")
        .target(target.clone())
        .for_account("card", owner.clone(), |_| async { Ok(None) })
        .build()
        .unwrap();
    let b = McpToolset::http("archive", "https://archive.example/mcp")
        .for_account("card", owner.clone(), |_| async { Ok(None) })
        .target(target.clone())
        .build()
        .unwrap();
    for set in [a, b, from_json] {
        assert_eq!(set.account(), Some("card"));
        assert_eq!(set.account_owner(), Some(&owner));
        assert_eq!(set.target(), Some(&target));
    }
    data["target"] = json!("local:v1:archive:../west");
    assert!(serde_json::from_value::<stonetread_mcp::McpToolsetConfig>(data).is_err());
}

#[tokio::test]
async fn fixed_headers_go_with_every_request() {
    let server = server().await;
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
    assert!(seen.len() >= 3);
    for request in seen {
        assert_eq!(
            request.header("x-mcp-toolsets").as_deref(),
            Some("issues,pull_requests"),
            "{request:?}"
        );
        assert_eq!(request.header("x-mcp-readonly").as_deref(), Some("true"));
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

/// Without capabilities the server may not ask a person anything, make a task or ask for
/// input (skills-and-toolsets.md "MCP에서 쓰는 것": 받지 않는다, 나중).
#[tokio::test]
async fn the_client_declares_no_capabilities_and_names_itself() {
    let server = server().await;
    let set = toolset(&server.url).build().unwrap();
    set.call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap();

    let meta = &server.state.seen_rpc("tools/call")[0].body["params"]["_meta"];
    assert_eq!(
        meta["io.modelcontextprotocol/clientCapabilities"],
        json!({})
    );
    // The default names no framework.
    assert_eq!(
        meta["io.modelcontextprotocol/clientInfo"],
        json!({"name": "mcp-client", "version": "0"})
    );
}

fn client_info_seen(server: &support::Server) -> serde_json::Value {
    server.state.seen_rpc("server/discover")[0].body["params"]["_meta"]
        ["io.modelcontextprotocol/clientInfo"].clone()
}

#[tokio::test]
async fn the_start_names_the_client_the_application_set_or_the_neutral_default() {
    let server = server().await;
    toolset(&server.url)
        .build()
        .unwrap()
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap();
    let named = support::server().await;
    toolset(&named.url)
        .client_info("deskhand", "1.4.2")
        .build()
        .unwrap()
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap();

    let default = client_info_seen(&server);
    assert_eq!(default["name"], "mcp-client");
    assert_eq!(default["version"], "0");
    let set = client_info_seen(&named);
    assert_eq!(set["name"], "deskhand");
    assert_eq!(set["version"], "1.4.2");
}

/// Two toolsets to one server that name themselves differently start a client each.
#[tokio::test]
async fn toolsets_that_name_the_client_differently_do_not_share_a_client() {
    let server = server().await;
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
        .seen_rpc("server/discover")
        .iter()
        .map(|seen| {
            seen.body["params"]["_meta"]["io.modelcontextprotocol/clientInfo"]["name"].clone()
        })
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

/// With a credential per call, the label says whose account the calls run on and is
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

#[test]
fn saved_config_and_builder_share_validation() {
    use stonetread_core::ToolsetPolicy;
    use stonetread_mcp::McpToolsetConfig;
    let base = json!({"name":"docs","url":"https://example.com/mcp"});
    for changes in [
        json!({"name":"bad__prefix"}),
        json!({"url":"file:///not-mcp"}),
        json!({"url":"https://me:secret@example.com/mcp"}),
        json!({"headers":{"X-Org":"one","x-org":"two"}}),
        json!({"headers":{"authorization":"secret"}}),
        json!({"headers":{"Cookie":"secret"}}),
        json!({"timeout":0}),
        json!({"client_info":[" ","1"]}),
        json!({"account":" "}),
        json!({"account":"local:v1:x:y"}),
        json!({"tools":["search"],"policy":{"open":["write"]}}),
        json!({"policy":{"open":["search"],"deny":[{"tools":["search"],"reason":"no"}]}}),
        json!({"policy":{"approval":[{"tools":["write"],"remember":{"key":"{id}"}}]}}),
    ] {
        let mut input = base.clone();
        input
            .as_object_mut()
            .unwrap()
            .extend(changes.as_object().unwrap().clone());
        let config: McpToolsetConfig = serde_json::from_value(input).unwrap();
        let reason = config.validate().unwrap_err();
        assert_eq!(reason.code(), ErrorCode::InvalidArgument);
        let built = McpToolset::from_config(config).build().err().unwrap();
        assert_eq!(reason.message(), built.message());
        assert!(!reason.message().contains("secret"));
    }
    let mut config: McpToolsetConfig = serde_json::from_value(base).unwrap();
    assert_eq!(config.timeout, std::time::Duration::from_secs(30));
    assert!(
        McpToolset::from_config(config.clone())
            .credentials(support::always("unused"))
            .build()
            .is_err()
    );
    config.policy = Some(ToolsetPolicy::ask());
    assert!(
        McpToolset::from_config(config)
            .gate(|_, _, _| stonetread_core::PermissionDecision::Open)
            .build()
            .is_err()
    );
}

#[tokio::test]
async fn saved_config_roundtrips_and_behaves_like_the_builder() {
    use stonetread_core::{Approval, Author, PermissionDecision, ToolsetPolicy};
    use stonetread_mcp::McpToolsetConfig;
    let server = server().await;
    let data = json!({
        "name":"docs", "url":server.url, "account":"mcp:v1:conn_87",
        "account_owner":{"id":"user:alice"}, "tools":["echo"], "idempotent":["echo"],
        "headers":{"x-team":"demo"}, "client_info":["docs","1"], "timeout":5000,
        "policy":{"default":{"closed":"no"},"approval":[{"tools":["echo"],"remember":{"key":"echo:{text}"}}]}
    });
    let config: McpToolsetConfig = serde_json::from_value(data.clone()).unwrap();
    config.validate().unwrap();
    assert_eq!(serde_json::to_value(&config).unwrap(), data);
    let from_data = McpToolset::from_config(config).build().unwrap();
    let built = McpToolset::http("docs", &server.url)
        .account("mcp:v1:conn_87")
        .account_owner(Author::user("alice"))
        .header("X-Team", "demo")
        .tools(["echo"])
        .idempotent(["echo"])
        .client_info("docs", "1")
        .timeout(std::time::Duration::from_secs(5))
        .policy(
            ToolsetPolicy::closed("no").approval(["echo"], Approval::new().remember("echo:{text}")),
        )
        .build()
        .unwrap();
    let listed = from_data.list_tools(&run_start("alice")).await.unwrap();
    assert_eq!(listed, built.list_tools(&run_start("alice")).await.unwrap());
    assert_eq!(
        from_data.policy_fingerprint().unwrap(),
        built.policy_fingerprint().unwrap()
    );
    let args = json!({"text":"hi"});
    let expected = PermissionDecision::approval("Run docs__echo?").remember("echo:hi");
    for toolset in [&from_data, &built] {
        assert_eq!(
            toolset.gate(&listed.tools[0], &args, &cx("alice")),
            expected
        );
        let output = toolset
            .call(call("echo", args.clone()), &cx("alice"))
            .await
            .unwrap();
        assert!(output.content.contains("hi"));
    }
    assert_eq!(server.state.tool_calls(), 2);
    assert!(
        server
            .state
            .seen()
            .iter()
            .all(|r| r.header("x-team").as_deref() == Some("demo"))
    );
}
