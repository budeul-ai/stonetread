//! Operations authorized by the application outside an engine.
use std::collections::HashSet;
use std::future::ready;
use std::time::Duration;

use serde_json::json;
use stonetread_core::{Author, PermissionDecision, ToolsetCall, ToolsetCallError, ToolsetPolicy};
use stonetread_mcp::{CallAccount, McpCallCheck, McpToolsetBuilder};

use super::{
    Auto, KEY, Raw, always, call, deleted, owner, public, raw_server, scoped, serve, toolset,
};
use crate::modern;
use crate::support::engine::wait_until;

const REQUEST: &str = "private-request-081";
const ACCOUNT: &str = "private-account-203";

fn account() -> CallAccount<'static> {
    CallAccount::new(ACCOUNT, owner(), KEY)
}

fn client(url: &str) -> McpToolsetBuilder {
    toolset(url).tools(["inspect"])
}

fn inspect() -> ToolsetCall {
    call("inspect", json!({"owner": "maps", "repo": "index"}))
}

#[tokio::test]
async fn the_owner_check_sees_only_the_local_operation_after_discovery() {
    let server = raw_server(modern).await;
    let mut checked = false;
    let reply = client(&server.url)
        .protocol_revision(Auto)
        .call_once_for(
            account(),
            inspect(),
            &owner(),
            REQUEST,
            |check: McpCallCheck| {
                assert_eq!(server.count("tools/list"), 1);
                assert_eq!(server.count("tools/call"), 0);
                assert_eq!(check.request_id(), REQUEST);
                assert_eq!(check.requested_by(), &owner());
                assert_eq!(check.account_id(), ACCOUNT);
                assert_eq!(check.url(), server.url);
                assert_eq!(check.call(), &inspect());
                checked = true;
                ready(true)
            },
        )
        .await
        .unwrap();
    assert!(checked);
    assert_eq!(reply["structuredContent"]["label"], "index");
    assert_eq!(reply["_meta"]["example/label"], "ok");
    assert_eq!(server.count("tools/call"), 1);
    for request in server.requests() {
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {KEY}").as_str())
        );
        for private in [ACCOUNT, REQUEST, "user:alice"] {
            assert!(!request.body.to_string().contains(private));
            assert!(!request.headers.iter().any(|(_, v)| v.contains(private)));
        }
    }
}

#[tokio::test]
async fn invalid_request_or_ambiguous_authority_is_refused_before_io() {
    let server = raw_server(modern).await;
    let config = || client(&server.url);
    let forbidden = |_| -> std::future::Ready<bool> {
        panic!("authorization callback invoked before checking the operation")
    };
    for invalid in ["", "a b", "a\n", "非", &"a".repeat(129)] {
        assert!(matches!(
            config()
                .call_once_for(account(), inspect(), &owner(), invalid, forbidden)
                .await,
            Err(ToolsetCallError::NotSent(_))
        ));
    }
    for invalid in [
        toolset(&server.url),
        config().tools(["other"]),
        config().account("other"),
        config().account_owner(owner()),
        config().credentials(always("other")),
        config().for_account("a", owner(), always(KEY)),
        config().for_account_without_bearer("a", owner()),
        config().gate(|_, _, _| PermissionDecision::Open),
        config().policy(ToolsetPolicy::ask()),
    ] {
        assert!(
            invalid
                .call_once_for(account(), inspect(), &owner(), REQUEST, forbidden)
                .await
                .is_err()
        );
    }
    for (account, by) in [
        (account(), Author::user("bob")),
        (CallAccount::new("", owner(), KEY), owner()),
        (CallAccount::new(ACCOUNT, owner(), ""), owner()),
        (CallAccount::new(ACCOUNT, owner(), "a b"), owner()),
        (
            CallAccount::new(ACCOUNT, Author::new(""), KEY),
            Author::new(""),
        ),
        (
            CallAccount::without_bearer(ACCOUNT, owner()),
            Author::user("bob"),
        ),
    ] {
        assert!(
            config()
                .call_once_for(account, inspect(), &by, REQUEST, forbidden)
                .await
                .is_err()
        );
    }
    assert_eq!(server.requests().len(), 0);
}

#[tokio::test]
async fn only_a_live_schema_and_a_timely_owner_decision_can_dispatch() {
    let server = raw_server(modern).await;
    let mut evaluated = 0;
    let denied = |_: McpCallCheck| {
        evaluated += 1;
        ready(false)
    };
    let result = client(&server.url)
        .call_once_for(
            account(),
            call("inspect", json!({})),
            &owner(),
            REQUEST,
            denied,
        )
        .await;
    assert!(matches!(result, Err(ToolsetCallError::NotSent(_))));
    assert_eq!(
        evaluated, 0,
        "a bad schema must not consume the journal key"
    );
    let result = client(&server.url)
        .call_once_for(account(), inspect(), &owner(), REQUEST, |_| {
            evaluated += 1;
            ready(false)
        })
        .await;
    assert!(matches!(result, Err(ToolsetCallError::NotSent(_))));
    let result = client(&server.url)
        .timeout(Duration::from_millis(500))
        .call_once_for(account(), inspect(), &owner(), REQUEST, |_| {
            evaluated += 1;
            std::future::pending()
        })
        .await;
    assert!(matches!(result, Err(ToolsetCallError::NotSent(_))));
    assert_eq!(evaluated, 2);
    assert_eq!(server.count("tools/list"), 3);
    assert_eq!(server.count("tools/call"), 0);
}

#[tokio::test]
async fn a_missing_reply_or_a_refusal_never_replays_a_claimed_operation() {
    for status in [401, 404, 500, 503, 0, 200] {
        let server = raw_server(move |r| {
            if r.rpc_method != "tools/call" {
                return modern(r);
            }
            match status {
                0 => Raw::Close,
                200 => Raw::tool_text(&r.id, KEY),
                _ => Raw::Respond(status, vec![], KEY.into()),
            }
        })
        .await;
        let mut journal = HashSet::new();
        for attempt in 0..2 {
            let result = client(&server.url)
                .idempotent(["inspect"])
                .retry_calls(true)
                .call_once_for(account(), inspect(), &owner(), REQUEST, |check| {
                    ready(journal.insert(check.request_id().to_owned()))
                })
                .await;
            let error = result.unwrap_err();
            assert!(!format!("{error:?}").contains(KEY));
            // A stateless endpoint can refuse a missing route with HTTP
            // 404. Session expiry after a call is a different outcome.
            if attempt == 1 || status == 404 {
                assert!(matches!(error, ToolsetCallError::NotSent(_)));
            } else if status == 401 {
                assert!(matches!(error, ToolsetCallError::Unauthorized(_)));
            } else {
                assert!(
                    matches!(error, ToolsetCallError::Unknown(_)),
                    "status {status} gave {error:?}"
                );
            }
            assert_eq!(server.count("tools/call"), 1);
        }
        assert_eq!(journal.len(), 1);
        assert_eq!(server.count("tools/list"), 2);
    }
}

#[tokio::test]
async fn isolated_owner_operations_retire_sessions_on_denial_success_and_drop() {
    let server = raw_server(|r| {
        assert!(r.header("authorization").is_none());
        if r.rpc_method == "tools/call" && r.body["params"]["arguments"]["hold"] == true {
            Raw::Hang
        } else {
            serve(r)
        }
    })
    .await;
    for approved in [false, true] {
        let result = scoped(&server.url)
            .tools(["track"])
            .call_once_for(
                public(),
                call("track", json!({})),
                &owner(),
                REQUEST,
                |_| ready(approved),
            )
            .await;
        assert_eq!(result.is_ok(), approved);
    }
    let url = server.url.clone();
    let operation = tokio::spawn(async move {
        scoped(&url)
            .tools(["track"])
            .call_once_for(
                public(),
                call("track", json!({"hold": true})),
                &owner(),
                "other",
                |_| ready(true),
            )
            .await
    });
    wait_until("dispatch before drop", || async {
        server.count("tools/call") == 2
    })
    .await;
    operation.abort();
    assert!(operation.await.unwrap_err().is_cancelled());
    deleted(&server, 3).await;
    assert_eq!(server.count("initialize"), 3);
    assert_eq!(server.count("tools/call"), 2);
}

#[tokio::test]
async fn owner_call_expiry_after_dispatch_does_not_open_a_replacement_session() {
    let server = raw_server(|r| {
        if r.rpc_method == "tools/call" {
            Raw::Respond(404, vec![], "expired".into())
        } else {
            serve(r)
        }
    })
    .await;
    let result = scoped(&server.url)
        .tools(["track"])
        .call_once_for(
            public(),
            call("track", json!({})),
            &owner(),
            REQUEST,
            |_| ready(true),
        )
        .await;
    assert!(matches!(result, Err(ToolsetCallError::Unknown(_))));
    assert_eq!(server.count("initialize"), 1);
    assert_eq!(server.count("tools/call"), 1);
    assert_eq!(super::deletes(&server), 0);
}
