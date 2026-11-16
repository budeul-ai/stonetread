//! What happens before a request reaches the tool server: the application's credential function,
//! the client's start, and a stop that comes meanwhile (review F4, F7, F8, F11). All of it ends
//! "not sent": no tool call left the process.

// Helpers outside `#[test]` functions unwrap as the tests do: a failure is a broken test.
#![allow(clippy::unwrap_used)]

mod support;

use std::time::{Duration, Instant};

use serde_json::json;
use stonetread_core::{ToolError, Toolset, ToolsetCallError};
use support::raw::{Raw, RawRequest, RawServer, raw_server};
use support::{always, call, cx, cx_with_cancel, run_start, toolset};
use tokio_util::sync::CancellationToken;

fn is_not_sent(error: &ToolsetCallError) -> bool {
    matches!(error, ToolsetCallError::NotSent(_))
}

/// A 2026-07-28 server whose start never gets an answer.
async fn hanging_start() -> RawServer {
    raw_server(|r: &RawRequest| match r.rpc_method.as_str() {
        "server/discover" => Raw::Hang,
        _ => Raw::accepted(),
    })
    .await
}

/// A server that answers everything, with no tools.
async fn answering() -> RawServer {
    raw_server(|r: &RawRequest| match r.rpc_method.as_str() {
        "server/discover" => Raw::discover(&r.id),
        "tools/list" => Raw::result(&r.id, &json!({"tools": []})),
        "tools/call" => Raw::tool_text(&r.id, "ok"),
        _ => Raw::accepted(),
    })
    .await
}

fn never_gives(
    _: stonetread_mcp::CredentialRequest,
) -> std::future::Pending<Result<Option<String>, ToolError>> {
    std::future::pending()
}

/// A stop `after` from now.
fn stop_after(after: Duration) -> CancellationToken {
    let stop = CancellationToken::new();
    tokio::spawn({
        let stop = stop.clone();
        async move {
            tokio::time::sleep(after).await;
            stop.cancel();
        }
    });
    stop
}

// ---- F4: the credential function is bounded by `.timeout(d)` ----

#[tokio::test]
async fn a_credential_function_that_never_answers_ends_the_listing_as_not_sent() {
    let server = answering().await;
    let set = toolset(&server.url)
        .timeout(Duration::from_millis(300))
        .account("acct")
        .credentials(never_gives)
        .build()
        .unwrap();
    let listed = tokio::time::timeout(Duration::from_secs(5), set.list_tools(&run_start("alice")))
        .await
        .expect("the listing ended");
    let error = listed.unwrap_err();
    assert!(is_not_sent(&error), "{error:?}");
    assert_eq!(
        error.message(),
        "the application did not give credentials in time"
    );
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn a_credential_function_that_never_answers_ends_the_call_as_not_sent() {
    let server = answering().await;
    let set = toolset(&server.url)
        .timeout(Duration::from_millis(300))
        .account("acct")
        .credentials(never_gives)
        .build()
        .unwrap();
    let called = tokio::time::timeout(
        Duration::from_secs(5),
        set.call(call("echo", json!({})), &cx("alice")),
    )
    .await
    .expect("the call ended");
    let error = called.unwrap_err();
    assert!(is_not_sent(&error), "{error:?}");
    assert_eq!(
        error.message(),
        "the application did not give credentials in time"
    );
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn a_slow_credential_function_within_the_time_limit_is_waited_for() {
    let server = answering().await;
    let out = toolset(&server.url)
        .timeout(Duration::from_secs(5))
        .account("acct")
        .credentials(|_| async {
            tokio::time::sleep(Duration::from_millis(200)).await;
            Ok(Some("tok".to_owned()))
        })
        .build()
        .unwrap()
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap();
    assert_eq!(out.content, "ok");
}

// ---- F8: a stop is seen while credentials are fetched and while the client starts ----

#[tokio::test]
async fn a_stop_while_the_credential_function_runs_ends_the_call_as_not_sent() {
    let server = answering().await;
    let set = toolset(&server.url)
        .timeout(Duration::from_secs(30))
        .account("acct")
        .credentials(never_gives)
        .build()
        .unwrap();
    let called = tokio::time::timeout(
        Duration::from_secs(5),
        set.call(
            call("echo", json!({})),
            &cx_with_cancel("alice", stop_after(Duration::from_millis(100))),
        ),
    )
    .await
    .expect("the stop was seen");
    let error = called.unwrap_err();
    assert!(is_not_sent(&error), "{error:?}");
    assert_eq!(
        error.message(),
        "the run was stopped before the call was sent"
    );
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn a_stop_while_the_client_starts_ends_the_call_as_not_sent() {
    let server = hanging_start().await;
    let set = toolset(&server.url)
        .timeout(Duration::from_secs(30))
        .account("acct")
        .credentials(always("tok"))
        .build()
        .unwrap();
    let called = tokio::time::timeout(
        Duration::from_secs(5),
        set.call(
            call("echo", json!({})),
            &cx_with_cancel("alice", stop_after(Duration::from_millis(100))),
        ),
    )
    .await
    .expect("the stop was seen");
    let error = called.unwrap_err();
    assert!(is_not_sent(&error), "{error:?}");
    assert_eq!(server.count("tools/call"), 0);
}

// ---- F7: a failed start answers for those queued behind it; one limit bounds the start ----

/// Four calls on one credential against a start that never gets an answer: one start is made,
/// and the three queued behind it get its failure instead of starting again one after another.
#[tokio::test]
async fn callers_queued_behind_a_failed_start_get_its_failure() {
    let server = hanging_start().await;
    let mut calls = Vec::new();
    for i in 0..4 {
        let url = server.url.clone();
        calls.push(tokio::spawn(async move {
            toolset(&url)
                .timeout(Duration::from_millis(500))
                .account("acct")
                .credentials(always("tok"))
                .build()
                .unwrap()
                .call(call("echo", json!({})), &cx(&format!("u{i}")))
                .await
        }));
    }
    let all = tokio::time::timeout(Duration::from_secs(10), futures::future::join_all(calls))
        .await
        .expect("every caller got an answer");
    for result in all {
        let error = result.unwrap().unwrap_err();
        assert!(is_not_sent(&error), "{error:?}");
    }
    assert_eq!(
        server.count("server/discover"),
        1,
        "one start for four callers"
    );
}

/// The failure is remembered for a moment only: a call after it starts again.
#[tokio::test]
async fn a_failed_start_is_tried_again_after_a_moment() {
    let server = hanging_start().await;
    let set = toolset(&server.url)
        .timeout(Duration::from_millis(200))
        .account("acct")
        .credentials(always("tok"))
        .build()
        .unwrap();
    set.call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap_err();
    tokio::time::sleep(Duration::from_millis(2_200)).await;
    set.call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap_err();
    assert_eq!(server.count("server/discover"), 2);
}

/// A server that knows 2026-07-28's discovery but speaks only 2025-11-25 is started twice
/// (discovery, then `initialize`); one `.timeout(d)` bounds both.
#[tokio::test]
async fn one_time_limit_bounds_both_attempts_of_a_start() {
    let server = raw_server(|r: &RawRequest| match r.rpc_method.as_str() {
        "server/discover" => Raw::Later(
            Duration::from_millis(900),
            Box::new(Raw::result(
                &r.id,
                &json!({
                    "resultType": "complete",
                    "supportedVersions": ["2025-11-25"],
                    "capabilities": {"tools": {}},
                    "ttlMs": 0,
                    "cacheScope": "private",
                    "_meta": {"io.modelcontextprotocol/serverInfo": {"name": "raw", "version": "1"}}
                }),
            )),
        ),
        "initialize" => Raw::Hang,
        _ => Raw::accepted(),
    })
    .await;
    let set = toolset(&server.url)
        .timeout(Duration::from_secs(1))
        .build()
        .unwrap();
    let started = Instant::now();
    let error = set
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap_err();
    let took = started.elapsed();
    assert!(is_not_sent(&error), "{error:?}");
    assert_eq!(server.count("initialize"), 1, "the second attempt was made");
    // Each attempt with its own limit would take 1.9 s.
    assert!(
        took < Duration::from_millis(1_500),
        "the start took {took:?}"
    );
}

// ---- F11: a token a header cannot carry; a redirect that is not followed ----

#[tokio::test]
async fn a_token_a_header_cannot_carry_is_named_as_such_and_nothing_is_sent() {
    let server = answering().await;
    let set = toolset(&server.url)
        .account("acct")
        .credentials(always("tok-secret\nX-Other: 1"))
        .build()
        .unwrap();
    let called = set
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap_err();
    let listed = set.list_tools(&run_start("alice")).await.unwrap_err();
    for error in [called, listed] {
        assert!(is_not_sent(&error), "{error:?}");
        assert_eq!(
            error.message(),
            "the credentials the application gave cannot be sent as a header"
        );
        assert!(!error.message().contains("tok-secret"));
    }
    assert!(server.requests().is_empty());
}

#[tokio::test]
async fn a_redirect_at_the_start_is_not_sent_and_says_so() {
    for status in [301u16, 302, 303, 307] {
        // 307 to another origin is not followed either.
        let server = raw_server(move |_: &RawRequest| {
            Raw::Respond(
                status,
                vec![("location", "https://elsewhere.example/mcp".into())],
                String::new(),
            )
        })
        .await;
        let set = toolset(&server.url).build().unwrap();
        let listed = set.list_tools(&run_start("alice")).await.unwrap_err();
        let called = set
            .call(call("echo", json!({})), &cx("alice"))
            .await
            .unwrap_err();
        for error in [listed, called] {
            assert!(is_not_sent(&error), "{status}: {error:?}");
            assert!(
                error.message().contains("redirect"),
                "{status}: {}",
                error.message()
            );
            assert!(!error.message().contains("elsewhere"), "no address");
        }
    }
}

/// A wrong path behind a proxy: a 404 with a large HTML page at the start.
#[tokio::test]
async fn a_refusal_with_a_large_error_page_at_the_start_is_not_sent() {
    let server = raw_server(|_: &RawRequest| {
        Raw::Respond(
            404,
            vec![("content-type", "text/html".into())],
            "x".repeat(70 * 1024),
        )
    })
    .await;
    let error = toolset(&server.url)
        .build()
        .unwrap()
        .list_tools(&run_start("alice"))
        .await
        .unwrap_err();
    assert!(is_not_sent(&error), "{error:?}");
}
