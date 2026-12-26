//! Inspect a connection independently of any run, approved operation or shared listing.

use stonetread_core::{AgentKey, Author, ToolAnnotations, Toolset, ToolsetCallError, ToolsetTool};
use stonetread_mcp::{CallAccount, CredentialPurpose, McpToolCatalog};

use super::{
    Asked, Auto, Raw, V2025_11_25, V2026_07_28, always, auto_legacy, json, modern, raw_server,
    run_start, server, toolset,
};

fn owner() -> Author {
    Author::user("alice")
}

fn account() -> CallAccount<'static> {
    CallAccount::new("account-1", owner(), "private-token")
}

fn names(catalog: &McpToolCatalog) -> Vec<&str> {
    catalog.tools.iter().map(ToolsetTool::name).collect()
}

#[tokio::test]
async fn discovery_negotiates_and_reads_only_the_catalog() {
    for (revision, legacy, expected) in [
        (Auto, true, "2025-11-25"),
        (V2025_11_25, true, "2025-11-25"),
        (Auto, false, "2026-07-28"),
        (V2026_07_28, false, "2026-07-28"),
    ] {
        let server = raw_server(move |r| if legacy { auto_legacy(r) } else { modern(r) }).await;
        let catalog = toolset(&server.url)
            .protocol_revision(revision)
            .discover_once(account(), &owner())
            .await
            .unwrap();
        assert_eq!(catalog.revision, expected);
        assert_eq!(catalog.server_tools, 1);
        assert!(!catalog.is_filtered());
        assert_eq!(names(&catalog), [if legacy { "track" } else { "inspect" }]);
        assert_eq!(server.count("tools/list"), 1);
        assert_eq!(server.count("tools/call"), 0);
        assert!(
            server
                .requests()
                .iter()
                .all(|r| r.header("authorization") == Some("Bearer private-token"))
        );
    }
}

#[tokio::test]
async fn catalogs_read_all_pages_and_preserve_the_run_limit_and_cache() {
    let server = server().await;
    *server.state.page_size.lock().unwrap() = Some(30);
    *server.state.list_ttl_ms.lock().unwrap() = Some(60_000);
    *server.state.tools.lock().unwrap() = (0..70).map(|i| format!("tool{i}")).collect();
    let set = toolset(&server.url)
        .for_account("account-1", owner(), always("private-token"))
        .build()
        .unwrap();
    let run = run_start("alice");
    assert_eq!(set.list_tools(&run).await.unwrap().tools.len(), 64);
    let catalog = set.discover(&"agent".into(), &owner()).await.unwrap();
    assert_eq!(catalog.server_tools, 70);
    assert_eq!(catalog.tools.len(), 70);
    assert_eq!(catalog.tools[69].name(), "tool69");
    let chosen = toolset(&server.url)
        .tools(["tool68", "tool4", "missing"])
        .discover_once(account(), &owner())
        .await
        .unwrap();
    assert_eq!(names(&chosen), ["tool4", "tool68"]);
    assert_eq!(chosen.server_tools, 70);
    assert!(chosen.is_filtered());
    *server.state.tools.lock().unwrap() = vec!["echo".into()];
    let catalog = set.discover(&"agent".into(), &owner()).await.unwrap();
    assert_eq!(names(&catalog), ["echo"]);
    let echo = &catalog.tools[0];
    assert_eq!(echo.description(), "the echo tool");
    assert_eq!(echo.input_schema()["type"], "object");
    assert_eq!(echo.hints(), &ToolAnnotations::new().read_only(true));
    assert!(!echo.is_idempotent());
    assert!(!format!("{catalog:?}").contains("echo"));
    assert_eq!(set.list_tools(&run).await.unwrap().tools.len(), 64);
    assert_eq!(server.state.list_calls(), 10);
    assert_eq!(server.state.tool_calls(), 0);
    server.stop().await;
    let error = set.discover(&"agent".into(), &owner()).await.unwrap_err();
    assert!(matches!(error, ToolsetCallError::NotSent(_)));
}

#[tokio::test]
async fn discovery_requires_an_authenticated_owner_before_asking_for_credentials() {
    let server = server().await;
    let asked = Asked::default();
    let agent = AgentKey::from("helper");
    let other = Author::user("bob");
    let set = toolset(&server.url)
        .for_account(
            "account-1",
            owner(),
            asked.function(|_| "private-token".into()),
        )
        .build()
        .unwrap();
    assert!(set.discover(&agent, &other).await.is_err());
    assert!(set.discover(&"".into(), &owner()).await.is_err());
    assert!(
        toolset(&server.url)
            .account("account-1")
            .credentials(asked.function(|_| "private-token".into()))
            .build()
            .unwrap()
            .discover(&agent, &owner())
            .await
            .is_err()
    );
    assert_eq!(asked.requests().len(), 0);
    assert!(server.state.seen().is_empty());
    set.discover(&agent, &owner()).await.unwrap();
    let req = asked.requests();
    assert_eq!(req.len(), 1);
    assert_eq!(req[0].agent(), &agent);
    assert_eq!(req[0].requested_by(), Some(&owner()));
    assert_eq!(req[0].purpose(), &CredentialPurpose::ListTools);
    assert!(!req[0].refused());
    assert_eq!(server.state.list_calls(), 1);
    assert_eq!(server.state.tool_calls(), 0);
}

#[tokio::test]
async fn a_borrowed_token_cannot_override_a_binding_or_be_used_by_another_owner() {
    let server = server().await;
    let other = Author::user("bob");
    for builder in [
        toolset(&server.url).for_account("other", owner(), always("other")),
        toolset(&server.url).account("other"),
        toolset(&server.url).account_owner(other.clone()),
        toolset(&server.url).credentials(always("other")),
        toolset(&server.url).tls_ca_pem("not a CA"),
    ] {
        assert!(builder.discover_once(account(), &owner()).await.is_err());
    }
    assert!(
        toolset(&server.url)
            .discover_once(account(), &other)
            .await
            .is_err()
    );
    for (id, token) in [
        ("", "token"),
        ("connection", ""),
        ("connection", "bad token"),
    ] {
        let error = toolset(&server.url)
            .discover_once(CallAccount::new(id, owner(), token), &owner())
            .await
            .unwrap_err();
        assert!(matches!(error, ToolsetCallError::NotSent(_)));
    }
    assert!(server.state.seen().is_empty());
}

#[tokio::test]
async fn a_rejected_token_never_reuses_an_old_catalog_or_requests_a_second_token() {
    let server = server().await;
    *server.state.list_ttl_ms.lock().unwrap() = Some(60_000);
    let asked = Asked::default();
    let set = toolset(&server.url)
        .for_account(
            "account-1",
            owner(),
            asked.function(|_| "private-token".into()),
        )
        .build()
        .unwrap();
    set.list_tools(&run_start("alice")).await.unwrap();
    server.state.allow_tokens(&["revoked"]);
    let error = set.discover(&"agent".into(), &owner()).await.unwrap_err();
    assert!(matches!(error, ToolsetCallError::Unauthorized(_)));
    assert!(!error.message().contains("private-token"));
    assert_eq!(asked.refused_flags(), [false, false]);
    assert_eq!(server.state.list_calls(), 1);
}

#[tokio::test]
async fn public_cache_hints_do_not_mix_concurrent_owner_catalogs() {
    let server = raw_server(|r| match r.rpc_method.as_str() {
        "tools/list" => {
            let name = match r.header("authorization") {
                Some("Bearer private-token") => "first",
                Some("Bearer another-token") => "second",
                None => "public",
                _ => panic!("unexpected credential"),
            };
            Raw::result(
                &r.id,
                &json!({"ttlMs": 60_000, "cacheScope":"public",
                "tools":[{"name":name,"inputSchema":{"type":"object"}}]}),
            )
        }
        _ => modern(r),
    })
    .await;
    let first = owner();
    let second = Author::user("bob");
    let other = CallAccount::new("account-2", second.clone(), "another-token");
    let (a, b) = tokio::join!(
        toolset(&server.url).discover_once(account(), &first),
        toolset(&server.url).discover_once(other, &second),
    );
    assert_eq!(names(&a.unwrap()), ["first"]);
    assert_eq!(names(&b.unwrap()), ["second"]);
    assert_eq!(server.count("tools/list"), 2);
    let anonymous = toolset(&server.url).build().unwrap();
    let published = anonymous.list_tools(&run_start("alice")).await.unwrap();
    assert_eq!(published.tools[0].name(), "public");
    assert_eq!(server.count("tools/list"), 3);
}

#[tokio::test]
async fn later_page_failure_or_duplicate_name_cannot_produce_a_partial_catalog() {
    for fail in [true, false] {
        let server = raw_server(move |r| {
            if r.rpc_method != "tools/list" {
                return modern(r);
            }
            let mut page = json!({"tools":[{"name":"track","inputSchema":{"type":"object"}}],
                "ttlMs":10000,"cacheScope":"public"});
            if r.body["params"]["cursor"].is_null() {
                page["nextCursor"] = json!("next");
            } else if fail {
                return Raw::rpc_error(200, &r.id, -32603, "Bearer private-token");
            }
            Raw::result(&r.id, &page)
        })
        .await;
        let error = toolset(&server.url)
            .discover_once(account(), &owner())
            .await
            .unwrap_err();
        assert!(matches!(error, ToolsetCallError::NotSent(_)));
        assert!(!error.message().contains("private-token"));
        assert_eq!(server.count("tools/list"), 2);
        assert_eq!(server.count("tools/call"), 0);
    }
}

#[tokio::test]
async fn discovery_never_follows_redirects_or_exposes_credential_errors() {
    let destination = raw_server(modern).await;
    let location = destination.url.clone();
    let server =
        raw_server(move |_| Raw::Respond(307, vec![("location", location.clone())], String::new()))
            .await;
    let error = toolset(&server.url)
        .discover_once(account(), &owner())
        .await
        .unwrap_err();
    assert!(matches!(error, ToolsetCallError::NotSent(_)));
    assert_eq!(server.requests().len(), 1);
    assert!(destination.requests().is_empty());
    let set = toolset(&destination.url)
        .for_account("account", owner(), |_| async {
            Err(stonetread_core::ToolError::new("private-token rejected"))
        })
        .build()
        .unwrap();
    let error = set.discover(&"agent".into(), &owner()).await.unwrap_err();
    assert!(!error.message().contains("private-token"));
    assert!(destination.requests().is_empty());
}
