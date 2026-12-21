//! skills-and-toolsets.md "`Toolset` trait" (the four calls without a result) and "규칙":
//! a call that could not be sent did not happen (`TOOLSET_UNAVAILABLE`); a call sent without an
//! answer in time, or whose connection broke, is `unknown`; a tool the server no longer has is
//! `TOOLSET_TOOL_CHANGED`. These tests check HTTP errors, JSON-RPC errors and
//! results over 16 MiB.

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use stonetread_core::{Toolset, ToolsetCallError};
use support::raw::{Raw, RawRequest, raw_server};
use support::{always, call, cx, cx_with_cancel, run_start, server, toolset};
use tokio_util::sync::CancellationToken;

// Allow the debug server to serialize and send 17 MiB on a busy runner.
// The size checks below must reach the payload limit before the request times out.
const LARGE_RESULT_TIMEOUT: Duration = Duration::from_secs(30);

fn is_not_sent(error: &ToolsetCallError) -> bool {
    matches!(error, ToolsetCallError::NotSent(_))
}

fn is_unknown(error: &ToolsetCallError) -> bool {
    matches!(error, ToolsetCallError::Unknown(_))
}

/// A 2026-07-28 server whose `tools/call` gets `answer`.
async fn calls_answered_with(
    answer: impl Fn(&RawRequest) -> Raw + Send + Sync + 'static,
) -> support::raw::RawServer {
    raw_server(move |r: &RawRequest| match r.rpc_method.as_str() {
        "server/discover" => Raw::discover(&r.id),
        "tools/call" => answer(r),
        _ => Raw::accepted(),
    })
    .await
}

#[tokio::test]
async fn cancellation_before_a_post_slot_frees_is_not_sent() {
    let server = calls_answered_with(|_| Raw::Hang).await;
    let set = std::sync::Arc::new(
        toolset(&server.url)
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap(),
    );
    let mut held = tokio::task::JoinSet::new();
    for _ in 0..16 {
        let set = set.clone();
        held.spawn(async move { set.call(call("echo", json!({})), &cx("alice")).await });
    }
    let count = || {
        server
            .requests()
            .iter()
            .filter(|r| r.rpc_method == "tools/call")
            .count()
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while count() != 16 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("sixteen calls reached the server");
    let stop = CancellationToken::new();
    let waiting = {
        let set = set.clone();
        let ctx = cx_with_cancel("alice", stop.clone());
        tokio::spawn(async move { set.call(call("echo", json!({})), &ctx).await })
    };
    tokio::task::yield_now().await;
    stop.cancel();
    assert!(is_not_sent(&waiting.await.unwrap().unwrap_err()));
    assert_eq!(count(), 16);
    held.abort_all();
}

#[tokio::test]
async fn a_refused_connection_is_not_sent() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    drop(listener);
    let error = toolset(&url)
        .build()
        .unwrap()
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap_err();

    assert!(is_not_sent(&error), "{error:?}");
    assert!(
        !error.message().contains("127.0.0.1"),
        "no address in the message"
    );
}

#[tokio::test]
async fn an_unknown_host_is_not_sent() {
    let error = toolset("http://no-such-host.invalid/mcp")
        .build()
        .unwrap()
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap_err();

    assert!(is_not_sent(&error), "{error:?}");
}

/// A server that went away after the client started: the next call cannot connect.
#[tokio::test]
async fn a_server_gone_after_the_start_is_not_sent() {
    let server = server().await;
    let set = toolset(&server.url).build().unwrap();
    set.call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap();
    server.stop().await;
    let error = set
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap_err();

    assert!(is_not_sent(&error), "{error:?}");
}

#[tokio::test]
async fn a_call_without_an_answer_in_time_is_unknown_and_cancelled_on_the_wire() {
    let server = server().await;
    let set = toolset(&server.url)
        .timeout(Duration::from_millis(200))
        .build()
        .unwrap();
    let error = set
        .call(call("sleep", json!({"ms": 5_000})), &cx("alice"))
        .await
        .unwrap_err();

    assert!(is_unknown(&error), "{error:?}");
    assert_eq!(error.code(), None);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        server.state.tool_cancels(),
        1,
        "the server saw the cancellation"
    );
    // Closing the answer stream cancels the call.
    let notified = server
        .state
        .methods()
        .contains(&"notifications/cancelled".to_owned());
    assert!(!notified);
}

#[tokio::test]
async fn stopping_the_run_cancels_the_call_on_the_wire() {
    let server = server().await;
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

    assert!(is_unknown(&error), "{error:?}");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(server.state.tool_cancels(), 1);
}

/// The engine stops waiting and drops the call: the request is cancelled all the same.
#[tokio::test]
async fn a_call_dropped_by_its_caller_is_cancelled_on_the_wire() {
    let server = server().await;
    let set = toolset(&server.url)
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap();
    let context = cx("alice");
    let waited = tokio::time::timeout(
        Duration::from_millis(150),
        set.call(call("sleep", json!({"ms": 10_000})), &context),
    )
    .await;
    assert!(waited.is_err());
    tokio::time::sleep(Duration::from_millis(200)).await;

    assert_eq!(server.state.tool_cancels(), 1);
}

#[tokio::test]
async fn a_connection_closed_after_the_call_was_read_is_unknown() {
    let server = calls_answered_with(|_| Raw::Close).await;
    let error = toolset(&server.url)
        .build()
        .unwrap()
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap_err();

    assert!(is_unknown(&error), "{error:?}");
    assert_eq!(server.count("tools/call"), 1);
}

#[tokio::test]
async fn an_answer_cut_off_in_the_middle_is_unknown() {
    let server = calls_answered_with(|_| Raw::PartialThenClose).await;
    let error = toolset(&server.url)
        .build()
        .unwrap()
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap_err();

    assert!(is_unknown(&error), "{error:?}");
}

fn progress(request: &RawRequest) -> Value {
    let token = request.body["params"]["_meta"]["progressToken"].clone();
    json!({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progressToken": token, "progress": 1}})
}

#[tokio::test]
async fn an_sse_answer_that_ends_before_its_result_is_unknown() {
    let server =
        calls_answered_with(|r| Raw::SseThenClose(vec![Raw::sse_frame(None, &progress(r))])).await;
    let error = toolset(&server.url)
        .build()
        .unwrap()
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap_err();

    assert!(is_unknown(&error), "{error:?}");
}

/// "규칙": 끊긴 응답은 이어 받지 않는다. rmcp resumes a stream that carried an event id by
/// default (a GET with `Last-Event-ID`); the toolset turns that off.
#[tokio::test]
async fn a_broken_answer_stream_is_not_resumed() {
    let server =
        raw_server(
            |r: &RawRequest| match (r.http_method.as_str(), r.rpc_method.as_str()) {
                ("GET", _) => Raw::Respond(405, vec![], String::new()),
                (_, "server/discover") => Raw::discover(&r.id),
                (_, "tools/call") => {
                    Raw::SseThenClose(vec![Raw::sse_frame(Some("ev-1"), &progress(r))])
                }
                _ => Raw::accepted(),
            },
        )
        .await;
    let error = toolset(&server.url)
        .build()
        .unwrap()
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap_err();

    assert!(is_unknown(&error), "{error:?}");
    assert!(
        server
            .requests()
            .iter()
            .all(|r| r.header("last-event-id").is_none())
    );
}

#[tokio::test]
async fn a_busy_or_unavailable_server_means_the_call_was_not_sent() {
    for status in [429u16, 503] {
        let server = calls_answered_with(move |_| {
            Raw::Respond(status, vec![("retry-after", "7".into())], String::new())
        })
        .await;
        let error = toolset(&server.url)
            .build()
            .unwrap()
            .call(call("echo", json!({})), &cx("alice"))
            .await
            .unwrap_err();
        assert!(is_not_sent(&error), "{status}: {error:?}");
    }
}

#[tokio::test]
async fn a_server_failure_without_an_answer_is_unknown() {
    for status in [500u16, 502, 504] {
        let server =
            calls_answered_with(move |_| Raw::Respond(status, vec![], String::new())).await;
        let error = toolset(&server.url)
            .build()
            .unwrap()
            .call(call("echo", json!({})), &cx("alice"))
            .await
            .unwrap_err();
        assert!(is_unknown(&error), "{status}: {error:?}");
    }
}

#[tokio::test]
async fn another_client_error_status_means_the_call_was_not_sent() {
    let server = calls_answered_with(|_| {
        Raw::Respond(
            400,
            vec![("content-type", "text/plain".into())],
            "bad".into(),
        )
    })
    .await;
    let error = toolset(&server.url)
        .build()
        .unwrap()
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap_err();

    assert!(is_not_sent(&error), "{error:?}");
}

#[tokio::test]
async fn a_tool_the_server_no_longer_has_is_tool_changed() {
    let server = server().await;
    let set = toolset(&server.url).build().unwrap();
    set.list_tools(&run_start("alice")).await.unwrap();
    server.state.tools.lock().unwrap().retain(|t| t != "echo");
    let error = set
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap_err();

    assert!(
        matches!(error, ToolsetCallError::ToolChanged(_)),
        "{error:?}"
    );
}

/// "Unknown tool" and "invalid arguments" share -32602; with the tool still listed, it is an
/// error the model reads and can correct.
#[tokio::test]
async fn invalid_arguments_are_an_error_the_model_reads() {
    let server = raw_server(|r: &RawRequest| match r.rpc_method.as_str() {
        "server/discover" => Raw::discover(&r.id),
        "tools/list" => Raw::result(
            &r.id,
            &json!({"tools": [{"name": "echo", "inputSchema": {"type": "object"}}], "ttlMs": 0, "cacheScope": "private"}),
        ),
        "tools/call" => Raw::rpc_error(400, &r.id, -32602, "text: required"),
        _ => Raw::accepted(),
    })
    .await;
    let out = toolset(&server.url)
        .build()
        .unwrap()
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap();

    assert!(out.is_error);
    assert_eq!(
        out.content,
        "The tool server answered with an error (-32602): text: required"
    );
}

#[tokio::test]
async fn stopping_the_list_after_an_rpc_refusal_preserves_the_original_error() {
    for code in [-32602, -32601] {
        let stop = CancellationToken::new();
        let context = cx_with_cancel("alice", stop.clone());
        let server = raw_server(move |r| match r.rpc_method.as_str() {
            "server/discover" => Raw::discover(&r.id),
            "tools/call" => Raw::rpc_error(400, &r.id, code, "refused"),
            "tools/list" => {
                stop.cancel();
                Raw::Hang
            }
            _ => Raw::accepted(),
        })
        .await;
        let set = toolset(&server.url)
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap();
        let out = tokio::time::timeout(
            Duration::from_secs(5),
            set.call(call("echo", json!({})), &context),
        )
        .await
        .expect("cancellation must not wait for the refresh timeout")
        .unwrap();

        assert!(out.is_error);
        assert_eq!(
            out.content,
            format!("The tool server answered with an error ({code}): refused")
        );
        assert_eq!(server.count("tools/call"), 1);
        assert_eq!(server.count("tools/list"), 1);
    }
}

#[tokio::test]
async fn another_json_rpc_error_is_an_error_the_model_reads() {
    let server = calls_answered_with(|r| Raw::rpc_error(500, &r.id, -32603, "boom")).await;
    let out = toolset(&server.url)
        .build()
        .unwrap()
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap();

    assert!(out.is_error);
    assert_eq!(
        out.content,
        "The tool server answered with an error (-32603): boom"
    );
}

#[tokio::test]
async fn a_long_json_rpc_error_is_cut_like_other_tool_results() {
    let server =
        calls_answered_with(|r| Raw::rpc_error(200, &r.id, -32603, &"é".repeat(70_000))).await;
    let out = toolset(&server.url)
        .build()
        .unwrap()
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap();
    let (shown, notice) = out.content.split_once("\n[The result was cut:").unwrap();
    assert!(out.is_error);
    assert!(shown.starts_with("The tool server answered with an error (-32603): é"));
    assert!((65_535..=65_536).contains(&shown.len()));
    assert!(notice.ends_with(&format!("only the first {} are shown.]", shown.len())));
}

#[tokio::test]
async fn a_result_over_16_mib_is_an_error_saying_the_call_ran() {
    let server = server().await;
    let out = toolset(&server.url)
        .timeout(LARGE_RESULT_TIMEOUT)
        .build()
        .unwrap()
        .call(call("big", json!({"ms": 17 * 1024 * 1024})), &cx("alice"))
        .await
        .unwrap();

    assert!(out.is_error);
    assert!(
        out.content
            .starts_with("The call ran, but its result was larger than 16 MiB"),
        "{}",
        out.content
    );
    assert_eq!(server.state.tool_calls(), 1);
}

#[tokio::test]
async fn an_answer_asking_for_input_is_an_error_the_model_reads() {
    let server = calls_answered_with(|r| {
        Raw::result(
            &r.id,
            &json!({
                "resultType": "input_required",
                "inputRequests": {"login": {"method": "elicitation/create", "params": {
                    "mode": "form", "message": "Your name?",
                    "requestedSchema": {"type": "object", "properties": {"name": {"type": "string"}}}
                }}},
                "requestState": "abc"
            }),
        )
    })
    .await;
    let out = toolset(&server.url)
        .build()
        .unwrap()
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap();

    assert!(out.is_error);
    assert!(
        out.content.contains("asked for more input"),
        "{}",
        out.content
    );
}

#[tokio::test]
async fn arguments_that_are_not_an_object_are_not_sent() {
    let server = server().await;
    let error = toolset(&server.url)
        .build()
        .unwrap()
        .call(call("echo", json!([1, 2])), &cx("alice"))
        .await
        .unwrap_err();

    assert!(is_not_sent(&error), "{error:?}");
    assert_eq!(server.state.tool_calls(), 0);
}

/// A server that wants `Mcp-Param-*` headers (2026-07-28, `x-mcp-header`) refuses a call from a
/// client that never listed, as one made for a new credential has not.
fn strict_parameter_headers(r: &RawRequest) -> Raw {
    match r.rpc_method.as_str() {
        "server/discover" => Raw::discover(&r.id),
        "tools/list" => Raw::result(
            &r.id,
            &json!({
                "tools": [{"name": "regional", "inputSchema": {
                    "type": "object",
                    "properties": {"region": {"type": "string", "x-mcp-header": "Region"}}
                }}],
                "ttlMs": 300_000, "cacheScope": "public"
            }),
        ),
        "tools/call" => match r.header("mcp-param-region") {
            None => Raw::rpc_error(400, &r.id, -32020, "missing Mcp-Param-Region header"),
            Some(region) => Raw::tool_text(&r.id, region),
        },
        _ => Raw::accepted(),
    }
}

#[tokio::test]
async fn a_header_mismatch_is_listed_and_sent_once_more() {
    let server = raw_server(strict_parameter_headers).await;
    toolset(&server.url)
        .account("acct")
        .credentials(always("tok-A"))
        .build()
        .unwrap()
        .list_tools(&run_start("alice"))
        .await
        .unwrap();
    let out = toolset(&server.url)
        .account("acct")
        .credentials(always("tok-B"))
        .build()
        .unwrap()
        .call(call("regional", json!({"region": "us-west1"})), &cx("bob"))
        .await
        .unwrap();

    assert_eq!(out.content, "us-west1");
    assert_eq!(
        server.count("tools/call"),
        2,
        "refused once, sent once more"
    );
}

#[tokio::test]
async fn a_lost_list_after_a_header_mismatch_is_not_sent() {
    let server = raw_server(|r| match r.rpc_method.as_str() {
        "tools/list" => Raw::Close,
        _ => strict_parameter_headers(r),
    })
    .await;
    let error = toolset(&server.url)
        .build()
        .unwrap()
        .call(call("regional", json!({"region": "us-west1"})), &cx("bob"))
        .await
        .unwrap_err();

    assert!(is_not_sent(&error), "{error:?}");
    assert_eq!(server.count("tools/list"), 1);
    assert_eq!(server.count("tools/call"), 1);
}

#[tokio::test]
async fn a_failed_header_refresh_does_not_suggest_the_tool_ran() {
    let server = raw_server(|r| match r.rpc_method.as_str() {
        "tools/list" => Raw::Respond(500, vec![], String::new()),
        _ => strict_parameter_headers(r),
    })
    .await;
    let error = toolset(&server.url)
        .build()
        .unwrap()
        .call(call("regional", json!({"region": "us-west1"})), &cx("bob"))
        .await
        .unwrap_err();

    assert!(is_not_sent(&error), "{error:?}");
    assert!(error.message().contains("HTTP 500"), "{error:?}");
    assert!(!error.message().contains("may have run"), "{error:?}");
    assert_eq!(server.count("tools/call"), 1);
    assert_eq!(server.count("tools/list"), 1);
}

#[tokio::test]
async fn stopping_the_list_after_a_header_mismatch_is_not_sent() {
    let stop = CancellationToken::new();
    let context = cx_with_cancel("bob", stop.clone());
    let server = raw_server(move |r| match r.rpc_method.as_str() {
        "tools/list" => {
            stop.cancel();
            Raw::Hang
        }
        _ => strict_parameter_headers(r),
    })
    .await;
    let set = toolset(&server.url)
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap();
    let error = tokio::time::timeout(
        Duration::from_secs(5),
        set.call(call("regional", json!({"region": "us-west1"})), &context),
    )
    .await
    .expect("cancellation must not wait for the refresh timeout")
    .unwrap_err();

    assert!(is_not_sent(&error), "{error:?}");
    assert_eq!(server.count("tools/list"), 1);
    assert_eq!(server.count("tools/call"), 1);
}

// ---- after the independent review: F2, F3, Q1, Q3 ----

fn html_page(status: u16) -> Raw {
    Raw::Respond(
        status,
        vec![("content-type", "text/html".into())],
        format!("<html>{}</html>", "x".repeat(70 * 1024)),
    )
}

/// A refusal ran nothing, whatever the size of its error page. rmcp reads the first 64 KiB and
/// keeps the status, so a 401 or 403 without a challenge is still a refusal of the credentials.
#[tokio::test]
async fn a_refusal_with_a_large_error_page_is_sorted_by_its_status() {
    for status in [404u16, 400, 302, 401, 403] {
        let server = calls_answered_with(move |_| html_page(status)).await;
        let error = toolset(&server.url)
            .build()
            .unwrap()
            .call(call("create_page", json!({})), &cx("alice"))
            .await
            .unwrap_err();
        if matches!(status, 401 | 403) {
            assert!(
                matches!(error, ToolsetCallError::Unauthorized(_)),
                "{status}: {error:?}"
            );
        } else {
            assert!(is_not_sent(&error), "{status}: {error:?}");
        }
        assert!(
            !error.message().contains("ran"),
            "{status}: {}",
            error.message()
        );
    }
}

/// With a challenge rmcp keeps the 401 before it reads the body: the application is asked
/// again, whatever the page's size.
#[tokio::test]
async fn a_401_with_a_challenge_and_a_large_error_page_asks_the_application_again() {
    let server = calls_answered_with(|r| match r.header("authorization") {
        Some("Bearer fresh") => Raw::tool_text(&r.id, "sent with the fresh token"),
        _ => Raw::Respond(
            401,
            vec![
                ("www-authenticate", r#"Bearer error="invalid_token""#.into()),
                ("content-type", "text/html".into()),
            ],
            "x".repeat(70 * 1024),
        ),
    })
    .await;
    let asked = support::Asked::default();
    let out = toolset(&server.url)
        .account("acct")
        .credentials(asked.function(|request| {
            if request.refused() {
                "fresh"
            } else {
                "expired"
            }
            .to_owned()
        }))
        .build()
        .unwrap()
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap();
    assert_eq!(out.content, "sent with the fresh token");
    assert_eq!(asked.refused_flags(), [false, true]);
}

#[tokio::test]
async fn a_redirect_at_call_time_is_not_sent_and_says_so() {
    for status in [301u16, 302, 303] {
        let server = calls_answered_with(move |_| {
            Raw::Respond(
                status,
                vec![("location", "https://elsewhere.example/mcp".into())],
                String::new(),
            )
        })
        .await;
        let error = toolset(&server.url)
            .build()
            .unwrap()
            .call(call("echo", json!({})), &cx("alice"))
            .await
            .unwrap_err();
        assert!(is_not_sent(&error), "{status}: {error:?}");
        assert!(
            error.message().contains("redirect"),
            "{status}: {}",
            error.message()
        );
        assert!(
            !error.message().contains("elsewhere"),
            "no address in the message"
        );
    }
}

/// As SSE, the answer of rmcp's own server and of the TypeScript SDK by default, a
/// result over 16 MiB ran as surely as the JSON one.
#[tokio::test]
async fn an_sse_result_over_16_mib_is_said_to_have_run() {
    let server = calls_answered_with(|r| {
        let text = "x".repeat(17 * 1024 * 1024);
        let message = json!({"jsonrpc": "2.0", "id": r.id, "result": {"content": [{"type": "text", "text": text}]}});
        Raw::SseThenClose(vec![Raw::sse_frame(None, &message)])
    })
    .await;
    let out = toolset(&server.url)
        .timeout(LARGE_RESULT_TIMEOUT)
        .build()
        .unwrap()
        .call(call("export", json!({})), &cx("alice"))
        .await
        .unwrap();
    assert!(out.is_error);
    assert!(
        out.content
            .starts_with("The call ran, but its result was larger than 16 MiB"),
        "{}",
        out.content
    );
}

/// A proxy in front of the server answers 503 also after it passed the call on.
#[tokio::test]
async fn a_503_to_a_call_without_retry_after_is_unknown() {
    let server = calls_answered_with(|_| Raw::Respond(503, vec![], String::new())).await;
    let error = toolset(&server.url)
        .build()
        .unwrap()
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap_err();
    assert!(is_unknown(&error), "{error:?}");
}

/// A 503 whose body is a JSON-RPC error is the server's own error answer: the model reads it.
#[tokio::test]
async fn a_503_with_a_json_rpc_body_is_an_error_the_model_reads() {
    let server =
        calls_answered_with(|r| Raw::rpc_error(503, &r.id, -32000, "the backend is restarting"))
            .await;
    let out = toolset(&server.url)
        .build()
        .unwrap()
        .call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap();
    assert!(out.is_error);
    assert_eq!(
        out.content,
        "The tool server answered with an error (-32000): the backend is restarting"
    );
}

/// The server says the work started as a task; this client cannot read its result.
#[tokio::test]
async fn a_task_answer_is_unknown() {
    let server = calls_answered_with(|r| {
        Raw::result(
            &r.id,
            &json!({
                "resultType": "task",
                "taskId": "task-1",
                "status": "working",
                "createdAt": "2026-11-16T00:00:00Z",
                "lastUpdatedAt": "2026-11-16T00:00:00Z",
                "ttlMs": 60000,
                "pollIntervalMs": 1000
            }),
        )
    })
    .await;
    let error = toolset(&server.url)
        .build()
        .unwrap()
        .call(call("export", json!({})), &cx("alice"))
        .await
        .unwrap_err();
    assert!(is_unknown(&error), "{error:?}");
    assert!(error.message().contains("task"), "{}", error.message());
}
