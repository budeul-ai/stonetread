//! The same provider applies the server, application and definition limits.
#![allow(clippy::unwrap_used)]
mod support;

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use serde_json::json;
use stonetread_core::{
    Author, PermissionDecision, ResolveError, ToolError, Toolset, ToolsetPolicy,
    definition::{AgentCatalog, AgentSpec, ToolsetRequest},
};
use stonetread_mcp::{McpBinding, McpServer, McpToolsetConfig};
use support::raw::{Raw, raw_server};
use support::{call, cx, run_start};

fn binding(owner: &str) -> McpBinding {
    let token = format!("sample-{owner}");
    McpBinding::new(format!("c-{owner}"), Author::user(owner), move |_| {
        std::future::ready(Ok(Some(token.clone())))
    })
    .tools(["read", "reserve", "secret", "other", "admin"])
    .policy(ToolsetPolicy::ask().open(["read", "reserve", "other"]))
}

fn request(selector: Option<&str>) -> ToolsetRequest {
    ToolsetRequest {
        start: run_start("alice"),
        name: "books".to_owned(),
        account: selector.map(str::to_owned),
    }
}

async fn library() -> support::raw::RawServer {
    raw_server(|r| match r.rpc_method.as_str() {
        "server/discover" => Raw::discover(&r.id),
        "tools/list" => {
            let names = ["read", "reserve", "secret", "other", "admin", "unlisted"];
            let tools = names.map(|name| json!({"name": name,"inputSchema":{"type":"object"}}));
            Raw::result(
                &r.id,
                &json!({"tools":tools,"ttlMs":5000,"cacheScope":"public"}),
            )
        }
        "tools/call" => Raw::tool_text(
            &r.id,
            match r.header("authorization") {
                Some("Bearer sample-alice") => "alice",
                Some("Bearer sample-bob") => "bob",
                _ => "unknown",
            },
        ),
        _ => Raw::accepted(),
    })
    .await
}

#[tokio::test]
async fn one_definition_is_resolved_per_request_and_cannot_broaden_permissions() {
    let server = library().await;
    let count = Arc::new(AtomicUsize::new(0));
    let specs = AgentSpec::from_yaml(
        r"
key: assistant
model: agent
instructions: Read one
toolsets:
  - use: books
    tools: [read, reserve, secret]
  - use: journals
    tools: [read]
    approval: true
",
    )
    .unwrap();
    let mut builder = AgentCatalog::builder().model("agent", "local", "one");
    for name in ["books", "journals"] {
        let service = McpServer::new(name, &server.url)
            .tools(["read", "reserve", "secret", "other"])
            .policy(
                ToolsetPolicy::ask()
                    .open(["read", "other"])
                    .deny(["secret"], "restricted"),
            );
        let count = count.clone();
        let provider = service.provider(move |r| {
            count.fetch_add(1, Ordering::Relaxed);
            async move {
                Ok(match r.requested_by() {
                    Some(owner) if owner == &Author::user("alice") => Some(binding("alice")),
                    Some(owner) if owner == &Author::user("bob") => Some(binding("bob")),
                    _ => None,
                })
            }
        });
        builder = builder.toolset_provider(service.name(), provider);
    }
    let catalog = builder.build().unwrap();
    catalog.check(&specs).unwrap();
    assert_eq!(count.load(Ordering::Relaxed), 0);
    assert_eq!(server.count("tools/list"), 0);
    for user in ["alice", "bob", "visitor"] {
        let run = run_start(user);
        let agent = catalog
            .assemble_for_resolver(&specs, &run)
            .await
            .unwrap()
            .build()
            .unwrap();
        if user == "visitor" {
            assert!(agent.toolsets().is_empty());
            continue;
        }
        assert_eq!(agent.toolsets().len(), 2);
        let books = &agent.toolsets()[0];
        assert_eq!(books.account_owner(), Some(&Author::user(user)));
        let listing = books.list_tools(&run).await.unwrap();
        assert_eq!(
            listing
                .tools
                .iter()
                .map(stonetread_core::ToolsetTool::name)
                .collect::<Vec<_>>(),
            ["read", "reserve", "secret"]
        );
        let ctx = cx(user);
        let args = json!({});
        assert_eq!(
            books.gate(&listing.tools[0], &args, &ctx),
            PermissionDecision::Open
        );
        assert!(matches!(
            books.gate(&listing.tools[1], &args, &cx(user)),
            PermissionDecision::Approval(_)
        ));
        assert!(matches!(
            books.gate(&listing.tools[2], &args, &cx(user)),
            PermissionDecision::Deny(_)
        ));
        assert!(agent.toolsets()[1].requires_approval());
        let result = books.call(call("read", args.clone()), &ctx).await.unwrap();
        assert_eq!(result.content, user);
        assert!(books.call(call("other", args), &ctx).await.is_err());
    }
    assert_eq!(server.count("tools/call"), 2);
    assert_eq!(count.load(Ordering::Relaxed), 6);
}

#[tokio::test]
async fn invalid_config_missing_access_and_conflicting_rules_are_refused_before_io() {
    let server = McpServer::new("books", "https://books.example/mcp").tools(["read"]);
    let mut bad = McpToolsetConfig::new("books", "https://books.example/mcp");
    bad.account_owner = Some(Author::user("alice"));
    assert!(McpServer::from_config(bad).is_err());
    assert!(
        server.provider(|_| async { Ok(None) })(request(None))
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        server.provider(|_| async { Ok(None) })(request(Some("c-bob")))
            .await
            .is_err()
    );
    assert!(
        server.provider(|_| async { Ok(Some(binding("alice"))) })(request(Some("c-bob")))
            .await
            .is_err()
    );
    assert!(
        server.provider(|_| async {
            Ok(Some(
                binding("alice").gate(|_, _, _| PermissionDecision::Open),
            ))
        })(request(None))
        .await
        .is_err()
    );
    assert!(
        server.provider(|_| async {
            Ok(Some(
                McpBinding::without_bearer("a", Author::user("alice")).tools(["admin"]),
            ))
        })(request(None))
        .await
        .is_err()
    );
    let hidden = "internal error";
    let err =
        server.provider(move |_| async move { Err(ResolveError::new(hidden)) })(request(None))
            .await
            .err()
            .unwrap();
    assert!(!err.to_string().contains(hidden));
}

#[tokio::test]
async fn absent_credentials_are_never_anonymous_and_diagnostics_are_private() {
    let endpoint = raw_server(|_| Raw::accepted()).await;
    let server = McpServer::new("books", &endpoint.url);
    for response in [None, Some(""), Some("error")] {
        let provider = server.provider(move |_| async move {
            Ok(Some(
                McpBinding::new("c-alice", Author::user("alice"), move |_| async move {
                    match response {
                        Some("error") => Err(ToolError::new("keep private")),
                        v => Ok(v.map(str::to_owned)),
                    }
                })
                .tools(["read"]),
            ))
        });
        let set = provider(request(None)).await.unwrap().unwrap();
        let failure = set.list_tools(&run_start("alice")).await.unwrap_err();
        assert!(!failure.message().contains("keep private"));
    }
    assert_eq!(endpoint.count("server/discover"), 0);
}

#[test]
fn the_verified_endpoint_can_be_selected_during_resolution() {
    let mut config = McpToolsetConfig::new("books", "https://library.example/mcp");
    let north = stonetread_core::ToolTarget::new("library", "north").unwrap();
    let south = stonetread_core::ToolTarget::new("library", "south").unwrap();
    config.target = Some(north.clone());
    config.headers.insert("x-library".into(), "north".into());
    config.tools = Some(vec!["read".to_owned()]);
    let server = McpServer::from_config(config).unwrap();
    let toolset = server.bind(binding("alice")).unwrap();
    assert_eq!(toolset.account(), Some("c-alice"));
    assert_eq!(toolset.account_owner(), Some(&Author::user("alice")));
    assert_eq!(toolset.target(), Some(&north));
    assert!(server.bind(binding("alice").target(north)).is_ok());
    assert!(server.bind(binding("alice").target(south)).is_err());
    // Conflicting approval sources do not widen a binding.
    assert!(
        server
            .bind(binding("bob").gate(|_, _, _| PermissionDecision::Open))
            .is_err()
    );
}
