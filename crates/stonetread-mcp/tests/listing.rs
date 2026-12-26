//! skills-and-toolsets.md "규칙": the tool list is read when a run starts, kept for the server's
//! `ttlMs` (per account when `cacheScope` is private), chosen tools and the last list when the server is down.
//! Also the toolset's gate and its account ("기본은 승인이다", "누가 승인하는가").

// Helpers outside `#[test]` functions unwrap as the tests do: a failure is a broken test.
#![allow(clippy::unwrap_used)]

mod support;

use std::time::Duration;

use rmcp::model::CacheScope;
use serde_json::json;
use stonetread_core::{
    Author, PermissionDecision, ToolAnnotations, ToolEffect, Toolset, ToolsetCallError, ToolsetTool,
};
use support::{always, cx, run_start, server, toolset};

fn names(listing: &stonetread_core::ToolsetListing) -> Vec<&str> {
    listing.tools.iter().map(ToolsetTool::name).collect()
}

#[tokio::test]
async fn declared_effects_are_local_to_the_host_even_on_cached_listings() {
    let server = server().await;
    let build = || toolset(&server.url).tools(["echo"]);
    let original = build().build().unwrap();
    let fresh = original.list_tools(&run_start("alice")).await.unwrap();
    assert_eq!(fresh.tools[0].hints().read_only, Some(true));
    assert_eq!(fresh.tools[0].declared_effect(), ToolEffect::Unknown);
    let other = build()
        .effect("echo", ToolEffect::WorkspaceChange)
        .build()
        .unwrap();
    let cached = other.list_tools(&run_start("alice")).await.unwrap();
    let tool = &cached.tools[0];
    assert_eq!(tool.declared_effect(), ToolEffect::WorkspaceChange);
    assert_eq!(tool.hints().read_only, Some(true));
    assert!(!tool.is_idempotent());
    assert!(matches!(
        other.gate(tool, &json!({}), &cx("alice")),
        PermissionDecision::Approval(_)
    ));
    assert_ne!(
        original.policy_fingerprint().unwrap(),
        other.policy_fingerprint().unwrap()
    );
    assert!(
        build()
            .effect("outside", ToolEffect::ReadOnly)
            .build()
            .is_err()
    );
}

#[tokio::test]
async fn a_direct_catalog_keeps_the_hosts_effect_on_a_bare_name() {
    let server = server().await;
    *server.state.tools.lock().unwrap() = vec!["report.read".to_owned()];
    let owner = Author::user("alice");
    let account = stonetread_mcp::CallAccount::new("catalog", owner.clone(), "synthetic");
    let catalog = toolset(&server.url)
        .tools(["report.read"])
        .effect("report.read", ToolEffect::ReadOnly)
        .discover_once(account, &owner)
        .await
        .unwrap();
    assert_eq!(catalog.tools[0].name(), "report.read");
    assert_eq!(catalog.tools[0].declared_effect(), ToolEffect::ReadOnly);
    assert!(!catalog.tools[0].is_idempotent());
}

#[tokio::test]
async fn only_the_chosen_tools_are_offered_in_the_servers_order() {
    let server = server().await;
    let set = toolset(&server.url)
        .tools(["whoami", "echo"])
        .idempotent(["echo"])
        .build()
        .unwrap();
    let listing = set.list_tools(&run_start("alice")).await.unwrap();

    assert_eq!(names(&listing), ["echo", "whoami"]);
    let echo = &listing.tools[0];
    assert!(echo.is_idempotent());
    assert!(!listing.tools[1].is_idempotent());
    assert_eq!(echo.description(), "the echo tool");
    assert_eq!(echo.input_schema()["type"], "object");
    assert_eq!(
        echo.hints(),
        &ToolAnnotations::new().read_only(true),
        "the server's hints are passed on, not trusted"
    );
}

#[tokio::test]
async fn without_a_choice_at_most_64_tools_are_offered() {
    let server = server().await;
    *server.state.tools.lock().unwrap() = (0..70).map(|i| format!("tool{i:02}")).collect();
    let listing = toolset(&server.url)
        .build()
        .unwrap()
        .list_tools(&run_start("alice"))
        .await
        .unwrap();

    assert_eq!(listing.tools.len(), 64);
    assert_eq!(listing.tools[0].name(), "tool00");
    assert_eq!(listing.tools[63].name(), "tool63");
}

#[tokio::test]
async fn every_page_of_the_list_is_read() {
    let server = server().await;
    *server.state.page_size.lock().unwrap() = Some(2);
    let listing = toolset(&server.url)
        .build()
        .unwrap()
        .list_tools(&run_start("alice"))
        .await
        .unwrap();

    assert_eq!(listing.tools.len(), 5);
    assert_eq!(server.state.list_calls(), 3);
}

#[tokio::test]
async fn concurrent_misses_read_each_page_once_for_the_same_credential_and_selection() {
    let server = server().await;
    *server.state.list_ttl_ms.lock().unwrap() = Some(60_000);
    *server.state.page_size.lock().unwrap() = Some(2);
    let requests = support::Asked::default();
    let set = toolset(&server.url)
        .account("alice")
        .credentials(requests.function(|_| "a".into()))
        .build()
        .unwrap();
    let start = run_start("alice");
    let listings = futures::future::join_all((0..32).map(|_| set.list_tools(&start))).await;
    for listing in listings {
        let result = listing.unwrap();
        assert!(!result.stale);
        assert_eq!(result.tools.len(), 5);
    }
    assert_eq!(requests.requests().len(), 32);
    assert_eq!(server.state.list_calls(), 3);
}

#[tokio::test]
async fn an_in_flight_read_is_private_to_the_credential_and_selection() {
    let server = server().await;
    *server.state.list_ttl_ms.lock().unwrap() = Some(60_000);
    *server.state.list_cache_scope.lock().unwrap() = Some(CacheScope::Private);
    let build = |token, name| {
        toolset(&server.url)
            .account("shared")
            .credentials(always(token))
            .tools([name])
            .build()
            .unwrap()
    };
    let sets = [
        build("a", "echo"),
        build("a", "whoami"),
        build("b", "echo"),
        build("a", "echo"),
    ];
    let start = run_start("alice");
    let results = futures::future::join_all(sets.iter().map(|set| set.list_tools(&start))).await;
    for (result, expected) in results.into_iter().zip(["echo", "whoami", "echo", "echo"]) {
        assert_eq!(names(&result.unwrap()), [expected]);
    }
    assert_eq!(server.state.list_calls(), 3);
}

#[tokio::test]
async fn simultaneous_zero_ttl_requests_are_each_answered_by_the_server() {
    let server = server().await;
    *server.state.list_ttl_ms.lock().unwrap() = Some(0);
    let set = toolset(&server.url).build().unwrap();
    let start = run_start("alice");
    let listings = futures::future::join_all((0..8).map(|_| set.list_tools(&start))).await;
    for listing in listings {
        assert!(!listing.unwrap().stale);
    }
    assert_eq!(server.state.list_calls(), 8);
}

#[tokio::test]
async fn a_private_list_is_read_again_only_after_its_lifetime() {
    let server = server().await;
    *server.state.list_ttl_ms.lock().unwrap() = Some(300);
    let set = toolset(&server.url).build().unwrap();
    set.list_tools(&run_start("alice")).await.unwrap();
    set.list_tools(&run_start("alice")).await.unwrap();
    assert_eq!(server.state.list_calls(), 1);

    tokio::time::sleep(Duration::from_millis(400)).await;
    set.list_tools(&run_start("alice")).await.unwrap();
    assert_eq!(server.state.list_calls(), 2);
}

#[tokio::test]
async fn one_private_or_zero_ttl_page_limits_the_entire_listing() {
    use support::raw::{Raw, raw_server};

    for (scope, ttl, expected_pages) in [
        ("public", 60_000, 2),
        ("private", 60_000, 4),
        ("public", 0, 6),
    ] {
        let server = raw_server(move |r| match r.rpc_method.as_str() {
            "server/discover" => Raw::discover(&r.id),
            "tools/list" if r.body["params"]["cursor"].is_string() => Raw::result(
                &r.id,
                &json!({"tools": [], "ttlMs": ttl, "cacheScope": scope}),
            ),
            "tools/list" => Raw::result(
                &r.id,
                &json!({"tools": [], "ttlMs": 60_000, "cacheScope": "public", "nextCursor": "p2"}),
            ),
            _ => Raw::accepted(),
        })
        .await;
        for credential in ["tok-A", "tok-A", "tok-B"] {
            shared_label(&server.url, credential)
                .list_tools(&run_start("alice"))
                .await
                .unwrap();
        }
        assert_eq!(
            server.count("tools/list"),
            expected_pages,
            "{scope} ttl={ttl}"
        );
    }
}

#[tokio::test]
async fn a_page_without_required_cache_hints_is_refused() {
    use support::raw::{Raw, raw_server};

    let server = raw_server(|request| match request.rpc_method.as_str() {
        "server/discover" => Raw::discover(&request.id),
        "tools/list" => Raw::result(&request.id, &json!({"tools": [], "ttlMs": 0})),
        _ => Raw::accepted(),
    })
    .await;
    let set = toolset(&server.url).build().unwrap();
    let error = set.list_tools(&run_start("alice")).await.unwrap_err();
    assert!(
        matches!(&error, ToolsetCallError::NotSent(message) if message.contains("cache hints")),
        "{error:?}"
    );
}

/// The resolver builds a new toolset for every run; the list is the process's.
#[tokio::test]
async fn the_toolset_built_for_the_next_run_uses_the_same_list() {
    let server = server().await;
    *server.state.list_ttl_ms.lock().unwrap() = Some(60_000);
    for _ in 0..3 {
        toolset(&server.url)
            .build()
            .unwrap()
            .list_tools(&run_start("alice"))
            .await
            .unwrap();
    }

    assert_eq!(server.state.list_calls(), 1);
}

#[tokio::test]
async fn a_private_list_is_kept_per_account_label() {
    let server = server().await;
    *server.state.list_ttl_ms.lock().unwrap() = Some(60_000);
    for account in ["jiyoung@example.com", "minsu@example.com"] {
        toolset(&server.url)
            .account(account)
            .build()
            .unwrap()
            .list_tools(&run_start("alice"))
            .await
            .unwrap();
    }

    assert_eq!(server.state.list_calls(), 2);
}

/// `ttlMs: 0` (what an rmcp server sends when it sets nothing) is followed.
#[tokio::test]
async fn a_list_with_a_lifetime_of_zero_is_read_every_time() {
    let server = server().await;
    let set = toolset(&server.url).build().unwrap();
    for _ in 0..3 {
        set.list_tools(&run_start("alice")).await.unwrap();
    }

    assert_eq!(server.state.list_calls(), 3);
}

#[tokio::test]
async fn a_public_list_is_shared_by_every_credential() {
    let server = server().await;
    *server.state.list_ttl_ms.lock().unwrap() = Some(60_000);
    *server.state.list_cache_scope.lock().unwrap() = Some(CacheScope::Public);
    for token in ["tok-A", "tok-B", "tok-C"] {
        toolset(&server.url)
            .account("acct")
            .credentials(always(token))
            .build()
            .unwrap()
            .list_tools(&run_start("alice"))
            .await
            .unwrap();
    }

    assert_eq!(server.state.list_calls(), 1);
}

#[tokio::test]
async fn a_private_list_is_kept_per_credential() {
    let server = server().await;
    *server.state.list_ttl_ms.lock().unwrap() = Some(60_000);
    *server.state.list_cache_scope.lock().unwrap() = Some(CacheScope::Private);
    for token in ["tok-A", "tok-B", "tok-A"] {
        toolset(&server.url)
            .account("acct")
            .credentials(always(token))
            .build()
            .unwrap()
            .list_tools(&run_start("alice"))
            .await
            .unwrap();
    }

    assert_eq!(server.state.list_calls(), 2);
}

#[tokio::test]
async fn the_last_list_is_used_when_the_server_is_down() {
    let server = server().await;
    let set = toolset(&server.url).build().unwrap();
    let first = set.list_tools(&run_start("alice")).await.unwrap();
    server.stop().await;
    let later = set.list_tools(&run_start("alice")).await.unwrap();

    assert!(later.stale);
    assert_eq!(later.tools, first.tools);
    assert_eq!(later.revision.as_deref(), Some("2026-07-28"));
}

#[tokio::test]
async fn without_any_list_read_before_the_listing_fails_as_not_sent() {
    let server = server().await;
    server.stop().await;
    let error = toolset(&server.url)
        .build()
        .unwrap()
        .list_tools(&run_start("alice"))
        .await
        .unwrap_err();

    assert!(matches!(error, ToolsetCallError::NotSent(_)), "{error:?}");
}

#[test]
fn without_a_gate_every_call_asks_for_approval() {
    let set = toolset("http://127.0.0.1:1/mcp").build().unwrap();
    let tool = ToolsetTool::builder("create_page")
        .input_schema(json!({}))
        .build();

    assert_eq!(
        set.gate(&tool, &serde_json::json!({}), &cx("alice")),
        PermissionDecision::approval("Run ext__create_page?")
    );
}

#[test]
fn the_applications_gate_decides() {
    let set = toolset("http://127.0.0.1:1/mcp")
        .gate(|tool, _args, _cx| match tool.name() {
            "search" => PermissionDecision::Open,
            _ => PermissionDecision::approval(format!("Write with {}?", tool.name()))
                .remember("ext.write"),
        })
        .build()
        .unwrap();

    let search = ToolsetTool::builder("search")
        .input_schema(json!({}))
        .build();
    let write = ToolsetTool::builder("create_page")
        .input_schema(json!({}))
        .build();
    assert_eq!(
        set.gate(&search, &serde_json::json!({}), &cx("alice")),
        PermissionDecision::Open
    );
    assert_eq!(
        set.gate(&write, &serde_json::json!({}), &cx("alice")),
        PermissionDecision::approval("Write with create_page?").remember("ext.write")
    );
}

#[test]
fn the_account_and_its_owner_are_reported() {
    let set = toolset("http://127.0.0.1:1/mcp")
        .account("jiyoung@example.com")
        .account_owner(Author::user("jiyoung"))
        .build()
        .unwrap();

    assert_eq!(set.name(), "ext");
    assert_eq!(set.account(), Some("jiyoung@example.com"));
    assert_eq!(set.account_owner(), Some(&Author::user("jiyoung")));
}

// ---- the last list: per credential, and only when the server did not answer ----

/// A 2026-07-28 server that lists a private tool for `tok-A` (with `extra` cache hints), and
/// answers every other credential's listing with `other`.
fn per_token_lists(
    extra: serde_json::Value,
    other: fn(&support::raw::RawRequest) -> support::raw::Raw,
) -> impl Fn(&support::raw::RawRequest) -> support::raw::Raw + Send + Sync {
    use support::raw::Raw;
    move |r| match r.rpc_method.as_str() {
        "server/discover" => Raw::discover(&r.id),
        "tools/list" if r.header("authorization") == Some("Bearer tok-A") => {
            let mut result = json!({"tools": [{
                "name": "alices_private_drafts",
                "description": "Search Alice's private drafts folder",
                "inputSchema": {"type": "object"}
            }], "ttlMs": 0, "cacheScope": "private"});
            if let (Some(result), Some(extra)) = (result.as_object_mut(), extra.as_object()) {
                result.extend(extra.clone());
            }
            Raw::result(&r.id, &result)
        }
        "tools/list" => other(r),
        _ => Raw::accepted(),
    }
}

fn unavailable(_r: &support::raw::RawRequest) -> support::raw::Raw {
    support::raw::Raw::Respond(503, vec![], String::new())
}

fn refused(_r: &support::raw::RawRequest) -> support::raw::Raw {
    support::raw::Raw::Respond(401, vec![], String::new())
}

/// Alice's toolset and Bob's, one label shared by every user's toolset (as an application that
/// labels the connector rather than the person would do).
fn shared_label(url: &str, token: &'static str) -> stonetread_mcp::McpToolset {
    toolset(url)
        .account("notion")
        .credentials(always(token))
        .build()
        .unwrap()
}

#[tokio::test]
async fn a_failed_listing_never_returns_another_credentials_list() {
    let server = support::raw::raw_server(per_token_lists(
        json!({"cacheScope": "private"}),
        unavailable,
    ))
    .await;
    let alice = shared_label(&server.url, "tok-A")
        .list_tools(&run_start("alice"))
        .await
        .unwrap();
    assert_eq!(names(&alice), ["alices_private_drafts"]);

    let bob = shared_label(&server.url, "tok-B")
        .list_tools(&run_start("bob"))
        .await;
    assert!(
        matches!(bob, Err(ToolsetCallError::NotSent(_))),
        "bob got {:?}",
        bob.map(|listing| names(&listing).join(","))
    );
}

/// A list the server called public and fresh for no time at all is not shared as the last list
/// either.
#[tokio::test]
async fn a_failed_listing_never_returns_another_credentials_public_list() {
    let server = support::raw::raw_server(per_token_lists(
        json!({"cacheScope": "public", "ttlMs": 0}),
        unavailable,
    ))
    .await;
    shared_label(&server.url, "tok-A")
        .list_tools(&run_start("alice"))
        .await
        .unwrap();

    let bob = shared_label(&server.url, "tok-B")
        .list_tools(&run_start("bob"))
        .await;
    assert!(matches!(bob, Err(ToolsetCallError::NotSent(_))), "{bob:?}");
}

/// A public list a credential was given from the shared fresh
/// cache counts as that credential's last list.
#[tokio::test]
async fn a_public_list_given_from_the_shared_cache_becomes_that_credentials_last_list() {
    let server = support::raw::raw_server(per_token_lists(
        json!({"cacheScope": "public", "ttlMs": 200}),
        unavailable,
    ))
    .await;
    shared_label(&server.url, "tok-A")
        .list_tools(&run_start("alice"))
        .await
        .unwrap();
    let fresh = shared_label(&server.url, "tok-B")
        .list_tools(&run_start("bob"))
        .await
        .unwrap();
    assert_eq!(
        (names(&fresh), fresh.stale),
        (vec!["alices_private_drafts"], false)
    );

    tokio::time::sleep(Duration::from_millis(300)).await;
    let later = shared_label(&server.url, "tok-B")
        .list_tools(&run_start("bob"))
        .await
        .unwrap();
    assert_eq!(
        (names(&later), later.stale),
        (vec!["alices_private_drafts"], true)
    );
}

#[tokio::test]
async fn a_user_without_credentials_does_not_get_another_users_list() {
    let server = support::raw::raw_server(per_token_lists(json!({}), refused)).await;
    shared_label(&server.url, "tok-A")
        .list_tools(&run_start("alice"))
        .await
        .unwrap();

    let not_connected = toolset(&server.url)
        .account("notion")
        .credentials(|_| async {
            Err(stonetread_core::ToolError::new(
                "bob has not connected Notion",
            ))
        })
        .build()
        .unwrap()
        .list_tools(&run_start("bob"))
        .await;
    assert!(
        matches!(not_connected, Err(ToolsetCallError::NotSent(_))),
        "{not_connected:?}"
    );
}

/// The server refused Bob's token (401, asked again, the same token): it answered, so there is
/// no "the server did not answer" to fall back on.
#[tokio::test]
async fn a_refused_credential_does_not_get_another_users_list() {
    let server = support::raw::raw_server(per_token_lists(json!({}), refused)).await;
    shared_label(&server.url, "tok-A")
        .list_tools(&run_start("alice"))
        .await
        .unwrap();

    let bob = shared_label(&server.url, "tok-B")
        .list_tools(&run_start("bob"))
        .await;
    assert!(
        matches!(bob, Err(ToolsetCallError::Unauthorized(_))),
        "{bob:?}"
    );
}

/// One credential's own listings: what the server answers to the second one decides whether
/// its last list stands in.
async fn second_listing_after(
    second: support::raw::Raw,
    credentials_fail_the_second_time: bool,
) -> Result<stonetread_core::ToolsetListing, ToolsetCallError> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use support::raw::Raw;
    let listed = Arc::new(AtomicBool::new(false));
    let second = Arc::new(std::sync::Mutex::new(Some(second)));
    let server = support::raw::raw_server({
        let listed = listed.clone();
        move |r| match r.rpc_method.as_str() {
            "server/discover" => Raw::discover(&r.id),
            "tools/list" if listed.swap(true, Ordering::SeqCst) => {
                second.lock().unwrap().take().unwrap_or_else(|| Raw::Respond(503, vec![], String::new()))
            }
            "tools/list" => Raw::result(
                &r.id,
                &json!({"tools": [{"name": "mine", "inputSchema": {"type": "object"}}], "ttlMs": 0, "cacheScope": "private"}),
            ),
            _ => Raw::accepted(),
        }
    })
    .await;
    let failing = Arc::new(AtomicBool::new(false));
    let set = toolset(&server.url)
        .account("jiyoung@example.com")
        .credentials({
            let failing = failing.clone();
            move |_| {
                let fails = failing.load(Ordering::SeqCst);
                async move {
                    if fails {
                        Err(stonetread_core::ToolError::new("the token store is down"))
                    } else {
                        Ok(Some("tok".to_owned()))
                    }
                }
            }
        })
        .build()
        .unwrap();
    set.list_tools(&run_start("jiyoung")).await.unwrap();
    failing.store(credentials_fail_the_second_time, Ordering::SeqCst);
    set.list_tools(&run_start("jiyoung")).await
}

#[tokio::test]
async fn when_the_server_does_not_answer_the_credentials_last_list_stands_in() {
    for (label, second) in [
        (
            "429",
            support::raw::Raw::Respond(429, vec![], String::new()),
        ),
        (
            "503",
            support::raw::Raw::Respond(503, vec![], String::new()),
        ),
        (
            "500",
            support::raw::Raw::Respond(500, vec![], String::new()),
        ),
        ("dropped", support::raw::Raw::Close),
    ] {
        let listing = second_listing_after(second, false).await.unwrap();
        assert_eq!(
            (names(&listing), listing.stale),
            (vec!["mine"], true),
            "{label}"
        );
    }
}

#[tokio::test]
async fn after_the_server_refused_the_credential_its_last_list_is_not_used() {
    for (label, second) in [
        (
            "401",
            support::raw::Raw::Respond(401, vec![], String::new()),
        ),
        (
            "403",
            support::raw::Raw::Respond(403, vec![], String::new()),
        ),
    ] {
        let listing = second_listing_after(second, false).await;
        assert!(
            matches!(listing, Err(ToolsetCallError::Unauthorized(_))),
            "{label}: {listing:?}"
        );
    }
}

#[tokio::test]
async fn when_the_credential_function_fails_the_last_list_is_not_used() {
    let listing =
        second_listing_after(support::raw::Raw::Respond(503, vec![], String::new()), true).await;
    assert!(
        matches!(&listing, Err(ToolsetCallError::NotSent(m)) if m.contains("the token store is down")),
        "{listing:?}"
    );
}
