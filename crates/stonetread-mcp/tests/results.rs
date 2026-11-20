//! Server tool results, structured content, and output size limits.

mod support;

use serde_json::json;
use stonetread_core::Toolset;
use support::{call, cx, server, toolset};

#[tokio::test]
async fn a_result_is_its_text_and_its_structured_content_as_json() {
    let server = server().await;
    let out = toolset(&server.url)
        .build()
        .unwrap()
        .call(call("echo", json!({"text": "hi"})), &cx("alice"))
        .await
        .unwrap();

    assert_eq!(out.content, "hi\n{\"echo\":{\"text\":\"hi\"}}");
    assert!(!out.is_error);
}

#[tokio::test]
async fn a_failed_tool_is_given_to_the_model_as_an_error() {
    let server = server().await;
    let out = toolset(&server.url)
        .build()
        .unwrap()
        .call(call("fail", json!({})), &cx("alice"))
        .await
        .unwrap();

    assert!(out.is_error);
    assert_eq!(out.content, "the upstream API said no");
}

/// 64 KiB, cut with a sentence that says so.
#[tokio::test]
async fn a_long_result_is_cut_to_64_kib_saying_so() {
    let server = server().await;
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
