//! skills-and-toolsets.md "규칙", "결과의 모양" (text as it is, structured content as JSON,
//! `isError` given to the model, a size limit), and "MCP에서 쓰는 것", "세션": a 2025 session
//! is reused inside the process, and when the server says it is gone a new one is opened and
//! the request sent once more.

mod support;

use std::collections::HashSet;

use serde_json::json;
use stonetread_core::Toolset;
use support::{Era, always, call, cx, server, toolset};

#[tokio::test]
async fn a_result_is_its_text_and_its_structured_content_as_json() {
    for era in [Era::Modern, Era::Legacy] {
        let server = server(era).await;
        let out = toolset(&server.url)
            .build()
            .unwrap()
            .call(call("echo", json!({"text": "hi"})), &cx("alice"))
            .await
            .unwrap();

        assert_eq!(out.content, "hi\n{\"echo\":{\"text\":\"hi\"}}", "{era:?}");
        assert!(!out.is_error);
    }
}

#[tokio::test]
async fn a_failed_tool_is_given_to_the_model_as_an_error() {
    let server = server(Era::Modern).await;
    let out = toolset(&server.url)
        .build()
        .unwrap()
        .call(call("fail", json!({})), &cx("alice"))
        .await
        .unwrap();

    assert!(out.is_error);
    assert_eq!(out.content, "the upstream API said no");
}

/// Ruling 6: 64 KiB, cut with a sentence that says so.
#[tokio::test]
async fn a_long_result_is_cut_to_64_kib_saying_so() {
    let server = server(Era::Modern).await;
    let out = toolset(&server.url)
        .build()
        .unwrap()
        .call(call("big", json!({"ms": 100_000})), &cx("alice"))
        .await
        .unwrap();

    assert!(out.content.starts_with(&"x".repeat(65_536)));
    assert!(out.content.ends_with(
        "[The result was cut: it has 100000 bytes and only the first 65536 are shown.]"
    ));
}

#[tokio::test]
async fn calls_with_one_credential_share_one_2025_session() {
    let server = server(Era::Legacy).await;
    let set = toolset(&server.url)
        .account("acct")
        .credentials(always("tok"))
        .build()
        .unwrap();
    for _ in 0..3 {
        set.call(call("echo", json!({})), &cx("alice"))
            .await
            .unwrap();
    }

    let sessions: HashSet<String> = server
        .state
        .seen_rpc("tools/call")
        .iter()
        .map(|s| s.header("mcp-session-id").unwrap())
        .collect();
    assert_eq!(sessions.len(), 1);
    assert_eq!(server.state.seen_rpc("initialize").len(), 1);
}

#[tokio::test]
async fn a_gone_session_is_reopened_and_the_call_sent_once_more() {
    let server = server(Era::Legacy).await;
    server.state.allow_tokens(&["tok"]);
    let set = toolset(&server.url)
        .account("acct")
        .credentials(always("tok"))
        .build()
        .unwrap();
    set.call(call("echo", json!({"text": "one"})), &cx("alice"))
        .await
        .unwrap();
    *server.state.forget_next_session.lock().unwrap() = true;
    let out = set
        .call(call("echo", json!({"text": "two"})), &cx("alice"))
        .await
        .unwrap();

    assert!(out.content.starts_with("two"));
    assert_eq!(server.state.tool_calls(), 2, "each call ran once");
    assert_eq!(
        server.state.seen_rpc("initialize").len(),
        2,
        "a new session"
    );
    let sessions: HashSet<String> = server
        .state
        .seen_rpc("tools/call")
        .iter()
        .map(|s| s.header("mcp-session-id").unwrap())
        .collect();
    assert_eq!(sessions.len(), 2);
}
