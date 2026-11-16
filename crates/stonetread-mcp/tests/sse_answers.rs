//! Answers that come as SSE, the default of rmcp's own server and of the TypeScript SDK
//! (review F3 and "Missing tests that matter"), on both revisions.

mod support;

use std::time::Duration;

use serde_json::json;
use stonetread_core::{Toolset, ToolsetCallError};
use support::{Era, call, cx, cx_with_cancel, sse_server, toolset};
use tokio_util::sync::CancellationToken;

const ERAS: [Era; 2] = [Era::Modern, Era::Legacy];

#[tokio::test]
async fn a_plain_result_as_sse_is_read() {
    for era in ERAS {
        let server = sse_server(era).await;
        let out = toolset(&server.url)
            .build()
            .unwrap()
            .call(call("echo", json!({"text": "hello"})), &cx("alice"))
            .await
            .unwrap();
        assert!(!out.is_error, "{era:?}");
        assert!(out.content.starts_with("hello"), "{era:?}: {}", out.content);
    }
}

#[tokio::test]
async fn a_result_over_16_mib_as_sse_is_an_error_saying_the_call_ran() {
    for era in ERAS {
        let server = sse_server(era).await;
        let out = toolset(&server.url)
            .build()
            .unwrap()
            .call(call("big", json!({"ms": 17 * 1024 * 1024})), &cx("alice"))
            .await
            .unwrap();
        assert!(out.is_error, "{era:?}");
        assert!(
            out.content
                .starts_with("The call ran, but its result was larger than 16 MiB"),
            "{era:?}: {}",
            out.content
        );
        assert_eq!(server.state.tool_calls(), 1, "{era:?}");
    }
}

/// After an oversized answer the client still works: the next call is read as usual.
#[tokio::test]
async fn the_client_works_after_an_oversized_sse_answer() {
    for era in ERAS {
        let server = sse_server(era).await;
        let set = toolset(&server.url).build().unwrap();
        set.call(call("big", json!({"ms": 17 * 1024 * 1024})), &cx("alice"))
            .await
            .unwrap();
        let out = set
            .call(call("echo", json!({"text": "after"})), &cx("alice"))
            .await
            .unwrap();
        assert!(out.content.starts_with("after"), "{era:?}: {}", out.content);
    }
}

#[tokio::test]
async fn stopping_the_run_cancels_an_open_sse_answer() {
    for era in ERAS {
        let server = sse_server(era).await;
        let set = toolset(&server.url)
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap();
        let stop = CancellationToken::new();
        tokio::spawn({
            let stop = stop.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(150)).await;
                stop.cancel();
            }
        });
        let error = set
            .call(
                call("sleep", json!({"ms": 10_000})),
                &cx_with_cancel("alice", stop),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(error, ToolsetCallError::Unknown(_)),
            "{era:?} {error:?}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(server.state.tool_cancels(), 1, "{era:?}");
        // 2026-07-28 cancels by closing the answer's stream; a 2025 server gets a notification.
        let notified = server
            .state
            .methods()
            .contains(&"notifications/cancelled".to_owned());
        assert_eq!(notified, era == Era::Legacy, "{era:?}");
    }
}

#[tokio::test]
async fn an_sse_answer_without_its_result_in_time_is_unknown_and_cancelled() {
    for era in ERAS {
        let server = sse_server(era).await;
        let error = toolset(&server.url)
            .timeout(Duration::from_millis(200))
            .build()
            .unwrap()
            .call(call("sleep", json!({"ms": 5_000})), &cx("alice"))
            .await
            .unwrap_err();
        assert!(
            matches!(error, ToolsetCallError::Unknown(_)),
            "{era:?} {error:?}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(server.state.tool_cancels(), 1, "{era:?}");
        // 2026-07-28 cancels by closing the answer's stream; a 2025 server gets a notification.
        let notified = server
            .state
            .methods()
            .contains(&"notifications/cancelled".to_owned());
        assert_eq!(notified, era == Era::Legacy, "{era:?}");
    }
}
