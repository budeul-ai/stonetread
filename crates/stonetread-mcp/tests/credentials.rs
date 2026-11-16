//! skills-and-toolsets.md "규칙", "인증 정보는 앱이 호출마다 준다": the application gives the
//! token for every listing and every call; after a 401 it is asked once more; a credential
//! never shares a client or a 2025 session with another (api.md "toolset", "목록과 세션을
//! 가르는 것"). The lead's ruling 1: a 403 is final.

mod support;

use std::collections::HashSet;

use serde_json::json;
use stonetread_core::{Author, ToolError, Toolset, ToolsetCallError};
use stonetread_mcp::{CredentialPurpose, CredentialRequest};
use support::raw::{Raw, RawRequest, raw_server};
use support::{Asked, Era, call, cx, run_start, server, toolset};

fn by_requester(request: &CredentialRequest) -> String {
    let who = request.requested_by().map_or("nobody", Author::id);
    format!("tok-{who}")
}

#[tokio::test]
async fn the_application_is_asked_on_every_call_for_the_agent_and_the_requester() {
    let server = server(Era::Modern).await;
    let asked = Asked::default();
    let set = toolset(&server.url)
        .account("acct")
        .credentials(asked.function(by_requester))
        .build()
        .unwrap();
    for _ in 0..3 {
        let out = set
            .call(call("whoami", json!({})), &cx("alice"))
            .await
            .unwrap();
        assert_eq!(out.content, "Bearer tok-user:alice");
    }

    let requests = asked.requests();
    assert_eq!(requests.len(), 3);
    for request in requests {
        assert_eq!(request.agent().as_str(), "assistant");
        assert_eq!(request.requested_by(), Some(&Author::user("alice")));
        assert_eq!(
            request.purpose(),
            &CredentialPurpose::Call {
                tool: "whoami".into()
            }
        );
        assert!(!request.refused());
    }
}

#[tokio::test]
async fn the_list_is_read_with_the_credentials_of_the_run() {
    let server = server(Era::Modern).await;
    let asked = Asked::default();
    let set = toolset(&server.url)
        .account("acct")
        .credentials(asked.function(by_requester))
        .build()
        .unwrap();
    set.list_tools(&run_start("bob")).await.unwrap();

    let request = &asked.requests()[0];
    assert_eq!(request.purpose(), &CredentialPurpose::ListTools);
    assert_eq!(request.requested_by(), Some(&Author::user("bob")));
    let listed = &server.state.seen_rpc("tools/list")[0];
    assert_eq!(
        listed.header("authorization").as_deref(),
        Some("Bearer tok-user:bob")
    );
}

#[tokio::test]
async fn each_credential_gets_its_own_client() {
    for (era, start_method) in [
        (Era::Modern, "server/discover"),
        (Era::Legacy, "initialize"),
    ] {
        let server = server(era).await;
        let set = toolset(&server.url)
            .account("acct")
            .credentials(Asked::default().function(by_requester))
            .build()
            .unwrap();
        for who in ["alice", "bob", "alice", "bob"] {
            let out = set.call(call("whoami", json!({})), &cx(who)).await.unwrap();
            assert_eq!(out.content, format!("Bearer tok-user:{who}"));
        }
        // One start per credential, then reused.
        assert_eq!(server.state.seen_rpc(start_method).len(), 2, "{era:?}");
    }
}

#[tokio::test]
async fn a_2025_session_is_never_used_with_another_credential() {
    let server = server(Era::Legacy).await;
    let set = toolset(&server.url)
        .account("acct")
        .credentials(Asked::default().function(by_requester))
        .build()
        .unwrap();
    for who in ["alice", "bob", "alice"] {
        set.call(call("echo", json!({})), &cx(who)).await.unwrap();
    }

    let pairs: HashSet<(String, String)> = server
        .state
        .seen_rpc("tools/call")
        .iter()
        .map(|s| {
            (
                s.header("authorization").unwrap(),
                s.header("mcp-session-id").unwrap(),
            )
        })
        .collect();
    let sessions: HashSet<&String> = pairs.iter().map(|(_, session)| session).collect();
    assert_eq!(pairs.len(), 2);
    assert_eq!(sessions.len(), 2, "each credential has its own session");
}

/// The application refreshes the token when told the last one was refused.
fn refreshing(request: &CredentialRequest) -> String {
    let token = if request.refused() {
        "fresh"
    } else {
        "expired"
    };
    token.to_owned()
}

#[tokio::test]
async fn a_401_asks_the_application_once_more_and_sends_once_more() {
    for era in [Era::Modern, Era::Legacy] {
        let server = server(era).await;
        server.state.allow_tokens(&["fresh"]);
        let asked = Asked::default();
        let set = toolset(&server.url)
            .account("acct")
            .credentials(asked.function(refreshing))
            .build()
            .unwrap();
        let out = set
            .call(call("whoami", json!({})), &cx("alice"))
            .await
            .unwrap();

        assert_eq!(out.content, "Bearer fresh", "{era:?}");
        assert_eq!(asked.refused_flags(), [false, true]);
        assert_eq!(server.state.tool_calls(), 1);
    }
}

/// Some servers and proxies answer 401 without the challenge header; rmcp then reports only
/// the status text.
#[tokio::test]
async fn a_401_without_a_challenge_also_asks_once_more() {
    let server = server(Era::Modern).await;
    server.state.allow_tokens(&["fresh"]);
    *server.state.plain_401.lock().unwrap() = true;
    let asked = Asked::default();
    let set = toolset(&server.url)
        .account("acct")
        .credentials(asked.function(refreshing))
        .build()
        .unwrap();
    let out = set
        .call(call("whoami", json!({})), &cx("alice"))
        .await
        .unwrap();

    assert_eq!(out.content, "Bearer fresh");
    assert_eq!(asked.refused_flags(), [false, true]);
}

/// The token was good when the client started and is revoked later: the 401 comes to the call
/// itself, on a client that already exists.
#[tokio::test]
async fn a_token_revoked_after_the_start_is_asked_for_again() {
    let server = server(Era::Modern).await;
    server.state.allow_tokens(&["expired"]);
    let asked = Asked::default();
    let set = toolset(&server.url)
        .account("acct")
        .credentials(asked.function(refreshing))
        .build()
        .unwrap();
    set.call(call("whoami", json!({})), &cx("alice"))
        .await
        .unwrap();
    server.state.allow_tokens(&["fresh"]);
    let out = set
        .call(call("whoami", json!({})), &cx("alice"))
        .await
        .unwrap();

    assert_eq!(out.content, "Bearer fresh");
    assert_eq!(asked.refused_flags(), [false, false, true]);
}

#[tokio::test]
async fn the_same_credentials_after_a_401_are_unauthorized_without_a_resend() {
    let server = server(Era::Modern).await;
    server.state.allow_tokens(&["other"]);
    let asked = Asked::default();
    let set = toolset(&server.url)
        .account("acct")
        .credentials(asked.function(|_| "revoked".to_owned()))
        .build()
        .unwrap();
    let error = set
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap_err();

    assert!(
        matches!(error, ToolsetCallError::Unauthorized(_)),
        "{error:?}"
    );
    assert_eq!(asked.refused_flags(), [false, true]);
    assert_eq!(server.state.seen_rpc("server/discover").len(), 1);
    assert_eq!(server.state.tool_calls(), 0);
}

#[tokio::test]
async fn a_second_401_is_unauthorized() {
    let server = server(Era::Modern).await;
    server.state.allow_tokens(&[]);
    let asked = Asked::default();
    let set = toolset(&server.url)
        .account("acct")
        .credentials(asked.function(refreshing))
        .build()
        .unwrap();
    let error = set
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap_err();

    assert!(
        matches!(error, ToolsetCallError::Unauthorized(_)),
        "{error:?}"
    );
    assert_eq!(asked.refused_flags(), [false, true], "asked once more only");
}

#[tokio::test]
async fn a_403_is_unauthorized_without_asking_again() {
    let server = server(Era::Modern).await;
    server
        .state
        .forbidden_tokens
        .lock()
        .unwrap()
        .insert("tok".into());
    let asked = Asked::default();
    let set = toolset(&server.url)
        .account("acct")
        .credentials(asked.function(|_| "tok".to_owned()))
        .build()
        .unwrap();
    let error = set
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap_err();

    assert!(
        matches!(error, ToolsetCallError::Unauthorized(_)),
        "{error:?}"
    );
    assert_eq!(asked.refused_flags(), [false]);
    assert_eq!(server.state.tool_calls(), 0);
}

/// A 403 with an `insufficient_scope` challenge is final as well.
#[tokio::test]
async fn a_403_with_a_scope_challenge_is_unauthorized_without_asking_again() {
    let server = raw_server(|r: &RawRequest| match r.rpc_method.as_str() {
        "server/discover" => Raw::discover(&r.id),
        "tools/call" => Raw::Respond(
            403,
            vec![(
                "www-authenticate",
                r#"Bearer error="insufficient_scope", scope="pages:write""#.into(),
            )],
            String::new(),
        ),
        _ => Raw::accepted(),
    })
    .await;
    let asked = Asked::default();
    let error = toolset(&server.url)
        .account("acct")
        .credentials(asked.function(|_| "tok".to_owned()))
        .build()
        .unwrap()
        .call(call("create_page", json!({})), &cx("alice"))
        .await
        .unwrap_err();

    assert!(
        matches!(error, ToolsetCallError::Unauthorized(_)),
        "{error:?}"
    );
    assert_eq!(asked.refused_flags(), [false]);
}

#[tokio::test]
async fn a_401_while_listing_asks_the_application_once_more() {
    let server = server(Era::Legacy).await;
    server.state.allow_tokens(&["fresh"]);
    let asked = Asked::default();
    let set = toolset(&server.url)
        .account("acct")
        .credentials(asked.function(refreshing))
        .build()
        .unwrap();
    let listing = set.list_tools(&run_start("alice")).await.unwrap();

    assert_eq!(listing.tools.len(), support::TOOLS.len());
    assert!(!listing.stale);
    assert_eq!(asked.refused_flags(), [false, true]);
}

#[tokio::test]
async fn credentials_the_application_cannot_give_mean_the_call_is_not_sent() {
    let server = server(Era::Modern).await;
    let set = toolset(&server.url)
        .account("acct")
        .credentials(|_| async { Err(ToolError::new("the Notion account is not connected")) })
        .build()
        .unwrap();
    let error = set
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap_err();

    assert!(
        matches!(&error, ToolsetCallError::NotSent(m) if m.contains("the Notion account is not connected")),
        "{error:?}"
    );
    assert!(server.state.seen().is_empty());
}

#[tokio::test]
async fn no_credential_function_sends_no_token() {
    let server = server(Era::Modern).await;
    let set = toolset(&server.url).build().unwrap();
    let out = set
        .call(call("whoami", json!({})), &cx("alice"))
        .await
        .unwrap();

    assert_eq!(out.content, "<none>");
}
