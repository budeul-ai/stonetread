//! Exercise the actual transport. Construct ambiguous wire data before a JSON map can
//! collapse two fields into one.
use super::super::{inspect, modern};
use super::*;

fn response(r: &RawRequest, result: &str, stream: bool) -> Raw {
    let body = format!(r#"{{"jsonrpc":"2.0","id":{},"result":{result}}}"#, r.id);
    if stream {
        Raw::SseThenClose(vec![": keepalive\n\n".into(), format!("data: {body}\n\n")])
    } else {
        Raw::Respond(200, vec![("content-type", "application/json".into())], body)
    }
}

#[tokio::test]
async fn duplicate_keys_cannot_select_a_protocol_or_authorize_a_legacy_probe() {
    for (mode, stream) in [(Auto, false), (Auto, true), (V2026_07_28, true)] {
        let server = raw_server(move |r| match r.rpc_method.as_str() {
            "server/discover" => response(
                r,
                concat!(
                    r#"{"resultType":"complete","supportedVersions":["2026-07-28"],"#,
                    r#""capabilities":{"tools":{}},"ttlMs":0,"cacheScope":"private","#,
                    r#""_meta":{"labels":[{"stage":1,"st\u0061ge":2}]}}"#
                ),
                stream,
            ),
            _ => modern(r),
        })
        .await;
        let reply = toolset(&server.url)
            .protocol_revision(mode)
            .discover_once(public(), &owner())
            .await;
        assert!(
            matches!(reply, Err(ToolsetCallError::NotSent(_))),
            "{mode:?} {stream}"
        );
        assert_eq!(server.count("server/discover"), 1);
        assert_eq!(server.count("initialize"), 0);
        assert_eq!(server.count("tools/list"), 0);
    }
}

#[tokio::test]
async fn duplicate_keys_in_a_session_list_stop_dispatch_and_retire_the_session() {
    for stream in [false, true] {
        let server = raw_server(move |r| match r.rpc_method.as_str() {
            "tools/list" => response(
                r,
                concat!(
                    r#"{"tools":[{"name":"track","inputSchema":{"type":"object","#,
                    r#""properties":{"bin":{"type":"string","type":"number"}}}}]}"#
                ),
                stream,
            ),
            _ => serve(r),
        })
        .await;
        let result = invoke(&server).await;
        assert!(matches!(result, Err(ToolsetCallError::NotSent(_))));
        deleted(&server, 1).await;
        assert_eq!(server.count("tools/list"), 1);
        assert_eq!(server.count("tools/call"), 0);
    }
}

#[tokio::test]
async fn duplicate_keys_after_session_dispatch_are_unknown_and_never_replayed() {
    let (log, _guard) = capture();
    for stream in [false, true] {
        let server = raw_server(move |r| match r.rpc_method.as_str() {
            "tools/call" => response(
                r,
                concat!(
                    r#"{"content":[],"structuredContent":{"rows":[{"status":"private_canary","#,
                    r#""statu\u0073":"accepted"}]}}"#
                ),
                stream,
            ),
            _ => serve(r),
        })
        .await;
        let error = invoke(&server).await.unwrap_err();
        assert!(matches!(error, ToolsetCallError::Unknown(_)));
        assert!(!format!("{error:?}").contains("private_canary"));
        deleted(&server, 1).await;
        assert_eq!(server.count("tools/call"), 1);
        assert_eq!(server.count("initialize"), 1);
    }
    assert!(!String::from_utf8_lossy(&log.lock().unwrap()).contains("private_canary"));
}

#[tokio::test]
async fn duplicate_keys_in_initialization_still_release_the_allocated_session() {
    let server = raw_server(|r| match r.rpc_method.as_str() {
        "initialize" => header(
            response(
                r,
                concat!(
                    r#"{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"#,
                    r#""serverInfo":{"name":"local","version":"1"},"_meta":{"x":0,"x":1}}"#
                ),
                false,
            ),
            PRIVATE,
        ),
        _ => serve(r),
    })
    .await;
    assert!(matches!(
        invoke(&server).await,
        Err(ToolsetCallError::NotSent(_))
    ));
    deleted(&server, 1).await;
    assert_only_start_and_cleanup(&server);
}

#[tokio::test]
async fn duplicate_keys_end_the_stateless_stream_even_before_a_later_valid_result() {
    for duplicate in [false, true] {
        let server = raw_server(move |r| match r.rpc_method.as_str() {
            "tools/call" => {
                let first = concat!(
                    r#"{"jsonrpc":"2.0","method":"notifications/progress","#,
                    r#""params":{"progressToken":1,"progress":1}}"#
                );
                let progress = if duplicate {
                    first.replace(r#""progress":1"#, r#""progress":1,"progress":2"#)
                } else {
                    first.to_owned()
                };
                let result = json!({
                    "jsonrpc":"2.0", "id":r.id,
                    "result":{"content":[],"structuredContent":{
                        "rows":[{"status":"ok"},{"status":"ok"}]
                    }}
                });
                Raw::SseThenClose(vec![
                    ": ping\n\nevent: ping\ndata: ready\n\ndata: keepalive\n\n".into(),
                    format!("id: update\ndata: {progress}\n\n"),
                    Raw::sse_frame(None, &result),
                ])
            }
            _ => legacy(r),
        })
        .await;
        let reply = toolset(&server.url)
            .protocol_revision(V2025_11_25)
            .tools(["track"])
            .call_once_for(
                public(),
                call("track", json!({})),
                &owner(),
                "one",
                |_| async { true },
            )
            .await;
        if duplicate {
            assert!(matches!(reply, Err(ToolsetCallError::Unknown(_))));
        } else {
            assert_eq!(
                reply.unwrap()["structuredContent"]["rows"][1]["status"],
                "ok"
            );
        }
        assert_eq!(server.count("tools/call"), 1);
        assert!(server.requests().iter().all(|r| r.http_method == "POST"));
    }
}

#[tokio::test]
async fn rediscovery_rejects_the_previous_list_even_if_the_next_start_is_busy() {
    let starts = AtomicUsize::new(0);
    let server = raw_server(move |r| match r.rpc_method.as_str() {
        "server/discover" => match starts.fetch_add(1, Ordering::SeqCst) {
            0 => modern(r),
            1 => response(
                r,
                concat!(
                    r#"{"resultType":"complete","supportedVersions":["2026-07-28"],"#,
                    r#""capabilities":{"tools":{}},"ttlMs":0,"cacheScope":"private","#,
                    r#""_meta":{"name":"first","name":"second"}}"#
                ),
                false,
            ),
            _ => Raw::Respond(429, vec![], String::new()),
        },
        "tools/list" => Raw::result(
            &r.id,
            &json!({"ttlMs":0,"cacheScope":"private",
            "tools":[{"name":"inspect","inputSchema":{"type":"object"}}]}),
        ),
        // Retire the connection without invalidating the successful list.
        "tools/call" => response(
            r,
            r#"{"content":[],"structuredContent":{"a":1,"a":2}}"#,
            false,
        ),
        _ => modern(r),
    })
    .await;
    let set = toolset(&server.url).build().unwrap();
    let start = run_start("alice");
    assert_eq!(set.list_tools(&start).await.unwrap().tools.len(), 1);
    assert!(matches!(
        set.call(inspect("a", "b"), &cx("alice")).await,
        Err(ToolsetCallError::Unknown(_))
    ));
    assert!(matches!(
        set.list_tools(&start).await,
        Err(ToolsetCallError::NotSent(_))
    ));
    assert_eq!(server.count("server/discover"), 2);
    // Wait for the transport's two-second failed-start cache to expire.
    tokio::time::sleep(Duration::from_millis(2_100)).await;
    let third = set.list_tools(&start).await;
    assert_eq!(server.count("server/discover"), 3);
    assert_eq!(server.count("tools/list"), 1);
    assert!(
        matches!(third, Err(ToolsetCallError::NotSent(_))),
        "{third:?}"
    );
}

#[tokio::test]
async fn bracketed_heartbeat_does_not_end_an_answer_or_mask_duplicates() {
    for ambiguous in [false, true] {
        let server = raw_server(move |r| match r.rpc_method.as_str() {
            "tools/call" => {
                let data = if ambiguous {
                    r#"[{"a":1,"a":2}]"#
                } else {
                    "[keepalive]"
                };
                let reply = json!({
                    "jsonrpc":"2.0", "id":r.id,
                    "result":{"resultType":"complete","content":[{"type":"text","text":"received"}]}
                });
                Raw::SseThenClose(vec![
                    format!("data: {data}\n\n"),
                    Raw::sse_frame(None, &reply),
                ])
            }
            _ => modern(r),
        })
        .await;
        let result = toolset(&server.url)
            .build()
            .unwrap()
            .call(inspect("a", "b"), &cx("alice"))
            .await;
        if ambiguous {
            assert!(matches!(result, Err(ToolsetCallError::Unknown(_))));
        } else {
            assert_eq!(result.unwrap().content, "received");
        }
        assert_eq!(server.count("tools/call"), 1);
    }
}

#[tokio::test]
async fn duplicate_keys_do_not_restore_a_stale_list() {
    for stream in [true, false] {
        let reads = AtomicUsize::new(0);
        let server = raw_server(move |r| match r.rpc_method.as_str() {
            "tools/list" if reads.fetch_add(1, Ordering::SeqCst) == 0 => Raw::result(
                &r.id,
                &json!({"ttlMs":0,"cacheScope":"private",
                "tools":[{"name":"inspect","inputSchema":{"type":"object"}}]}),
            ),
            "tools/list" if reads.load(Ordering::SeqCst) > 2 => {
                Raw::Respond(429, vec![], String::new())
            }
            "tools/list" => response(
                r,
                concat!(
                    r#"{"ttlMs":0,"cacheScope":"private","tools":[{"name":"inspect","#,
                    r#""inputSchema":{"type":"number","type":"object"}}]}"#
                ),
                stream,
            ),
            _ => modern(r),
        })
        .await;
        let set = toolset(&server.url).build().unwrap();
        let start = run_start("alice");
        assert!(!set.list_tools(&start).await.unwrap().stale);
        let second = set.list_tools(&start).await;
        assert!(
            matches!(second, Err(ToolsetCallError::NotSent(_))),
            "{second:?}"
        );
        assert_eq!(server.count("tools/list"), 2);
        let third = set.list_tools(&start).await;
        assert!(
            matches!(third, Err(ToolsetCallError::NotSent(_))),
            "{third:?}"
        );
        assert_eq!(server.count("tools/list"), 3);
    }
}

#[tokio::test]
async fn duplicate_keys_reject_a_stateless_json_catalog_and_owner_call() {
    for stage in ["tools/list", "tools/call"] {
        let server = raw_server(move |r| match r.rpc_method.as_str() {
            "tools/list" if stage == "tools/list" => response(
                r,
                concat!(
                    r#"{"ttlMs":0,"cacheScope":"private","tools":[{"name":"inspect","#,
                    r#""inputSchema":{"type":"string","type":"object"}}]}"#
                ),
                false,
            ),
            "tools/call" => response(
                r,
                concat!(
                    r#"{"resultType":"complete","content":[],"structuredContent":{"ok":false,"#,
                    r#""ok":true}}"#
                ),
                false,
            ),
            _ => modern(r),
        })
        .await;
        let answer = toolset(&server.url)
            .tools(["inspect"])
            .call_once_for(public(), inspect("a", "b"), &owner(), "one", |_| async {
                true
            })
            .await;
        if stage == "tools/list" {
            assert!(matches!(answer, Err(ToolsetCallError::NotSent(_))));
            assert_eq!(server.count("tools/call"), 0);
        } else {
            assert!(matches!(answer, Err(ToolsetCallError::Unknown(_))));
            assert_eq!(server.count("tools/call"), 1);
        }
    }
}

#[tokio::test]
async fn duplicate_error_data_cannot_request_another_post() {
    for status in [200, 400] {
        let sent = AtomicUsize::new(0);
        let server = raw_server(move |r| {
            if r.rpc_method == "tools/call" && sent.fetch_add(1, Ordering::SeqCst) == 0 {
                let reason =
                    r#"{"code":-32020,"message":"mismatch","data":{"hint":"a","hint":"b"}}"#;
                return Raw::Respond(
                    status,
                    vec![("content-type", "application/json".into())],
                    format!(r#"{{"id":{},"jsonrpc":"2.0","error":{reason}}}"#, r.id),
                );
            }
            modern(r)
        })
        .await;
        let result = toolset(&server.url)
            .build()
            .unwrap()
            .call(inspect("a", "b"), &cx("alice"))
            .await;
        assert!(
            matches!(result, Err(ToolsetCallError::Unknown(_))),
            "{result:?}"
        );
        assert_eq!(server.count("tools/call"), 1);
        assert_eq!(server.count("tools/list"), 0);
    }
}

#[tokio::test]
async fn duplicate_keys_do_not_retry_a_regular_call() {
    let server = raw_server(|r| match r.rpc_method.as_str() {
        "tools/call" => response(
            r,
            concat!(
                r#"{"resultType":"complete","content":[],"structuredContent":{"ok":false,"#,
                r#""ok":true}}"#
            ),
            true,
        ),
        _ => modern(r),
    })
    .await;
    let error = toolset(&server.url)
        .build()
        .unwrap()
        .call(inspect("a", "b"), &cx("alice"))
        .await
        .unwrap_err();
    assert!(matches!(error, ToolsetCallError::Unknown(_)));
    assert_eq!(server.count("tools/call"), 1);
}
