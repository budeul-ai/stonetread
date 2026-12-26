//! End-to-end checks against local, synthetic Chat Completions endpoints.
#![allow(clippy::unwrap_used)]

use std::fmt::Write as _;
use std::time::Duration;

use futures::{StreamExt, TryStreamExt};
use serde_json::{Value, json};
use stonetread_core::model::{
    ChatMessage, FinishReason, FrameworkMessage, ModelError, ModelEvent, ModelParams,
    ModelProvider, ModelRequest, ModelToolContext, ToolCallRequest, ToolSpec,
};
use stonetread_model_provider::{ChatContent, ChatOptions, OpenAiCompatible};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path},
};

const MARK: &str = "orchard-transport-tag";
const END: &str =
    "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]";
const TEXT: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"허브\"}}]}\n\n";

fn options() -> ChatOptions {
    ChatOptions::new()
        .json_model("print")
        .header("x-collection", MARK)
        .unwrap()
}
fn client(url: &str, settings: ChatOptions) -> OpenAiCompatible {
    OpenAiCompatible::new("nursery", url, "test-only")
        .unwrap()
        .chat_options(settings)
        .unwrap()
}
fn request(model: &str) -> ModelRequest {
    ModelRequest::new(model, [ChatMessage::user("plant")])
}
fn post() -> wiremock::MockBuilder {
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(header("x-collection", MARK))
}
fn sse(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .set_body_raw(body.as_bytes().to_vec(), "text/event-stream; charset=UTF-8")
}
async fn events(p: &OpenAiCompatible, q: ModelRequest) -> Result<Vec<ModelEvent>, ModelError> {
    p.stream(q).await?.try_collect().await
}
fn complete() -> Value {
    json!({"model":"print","choices":[{"index":0,"message":{"role":"assistant","content":"허브"},"finish_reason":"stop"}]})
}
fn read_call() -> Value {
    json!({"id":"c1","type":"function","function":{"name":"read","arguments":"{\"id\":7}"}})
}

#[test]
fn only_fixed_metadata_can_be_added_and_sensitive_values_are_not_debuggable() {
    for name in [
        "",
        "bad name",
        "hOsT",
        "AUTHORIZATION",
        "Content-Type",
        "Content-Length",
        "Te",
        "Connection",
        "Upgrade",
        "Expect",
        "Accept-Encoding",
        "Proxy-Authorization",
        "Transfer-Encoding",
        "cookie",
        "x-forwarded-host",
        "x-collection",
    ] {
        assert!(options().header(name, MARK).is_err(), "{name}");
    }
    for value in ["", "a\nb", "bad\r\nother: injected"] {
        assert!(options().header("x-example", value).is_err());
    }
    for config in [
        options().max_request_bytes(0),
        options().max_stream_bytes(0),
        options().max_json_bytes(0),
        options().read_timeout(Duration::ZERO),
        options().json_timeout(Duration::ZERO),
        options().connect_timeout(Duration::ZERO),
    ] {
        assert!(
            OpenAiCompatible::new("test", "http://127.0.0.1", "unused")
                .unwrap()
                .chat_options(config)
                .is_err()
        );
    }
    let debug = format!("{:?}", client("http://127.0.0.1", options()));
    assert!(!debug.contains(MARK) && !debug.contains("test-only"));
}

#[tokio::test]
async fn ephemeral_content_stays_on_the_selected_user_when_hidden_tools_are_removed() {
    let host = MockServer::start().await;
    post()
        .and(header("authorization", "Bearer test-only"))
        .respond_with(ResponseTemplate::new(200).set_body_json(complete()))
        .expect(2)
        .mount(&host)
        .await;
    let p = client(&host.uri(), options());
    let mut context = ModelToolContext::default();
    context.history.insert("t".into(), json!([]));
    let mut q = ModelRequest::new(
        "print",
        [
            ChatMessage::system("label"),
            ChatMessage::user("first"),
            ChatMessage::Assistant {
                content: String::new(),
                tool_calls: vec![ToolCallRequest::new("c", "previous", "{}")],
            },
            ChatMessage::tool("c", "unavailable"),
            ChatMessage::User {
                content: "summary".into(),
                framework: Some(FrameworkMessage::CompactionSummary),
            },
            ChatMessage::user("selected"),
            ChatMessage::user("other"),
        ],
    )
    .params(
        ModelParams::new()
            .temperature(0.4)
            .max_tokens(80)
            .extra("stream", true)
            .extra("stream_options", json!({"include_usage":true}))
            .extra("headers", json!({"x-collection":"untrusted"})),
    );
    q.tools
        .push(ToolSpec::builder("read").description("catalog").build());
    for index in [0, 2, 3, 4, 7] {
        assert!(
            p.stream_with_content(
                q.clone(),
                context.clone(),
                ChatContent::new(index).text("bad")
            )
            .await
            .is_err()
        );
    }
    let parts = ChatContent::new(5)
        .text("caption")
        .image_url("data:image/png;base64,AA==")
        .file_data("label.pdf", "data:application/pdf;base64,AA==");
    let result = p
        .stream_with_content(q.clone(), context.clone(), parts)
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    assert_eq!(
        result,
        [
            ModelEvent::Text("허브".into()),
            ModelEvent::Finish(FinishReason::Stop)
        ]
    );
    let _ = p
        .stream_with_tools(q.clone(), context.clone())
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    let requests = host.received_requests().await.unwrap();
    let body: Value = requests[0].body_json().unwrap();
    assert_eq!(
        body["messages"][3]["content"],
        json!([
            {"type":"text","text":"caption"},{"type":"image_url","image_url":{"url":"data:image/png;base64,AA=="}},
            {"type":"file","file":{"filename":"label.pdf","file_data":"data:application/pdf;base64,AA=="}}
        ])
    );
    assert_eq!(body["messages"][4]["content"], "other");
    assert_eq!(body["messages"][1]["content"], "first");
    assert_eq!(body["tools"][0]["function"]["name"], "read");
    assert_eq!(body["stream"], false);
    assert!(body.get("stream_options").is_none());
    assert_eq!(body["max_tokens"], 80);
    for recorded in [
        serde_json::to_string(&q).unwrap(),
        String::from_utf8(requests[1].body.clone()).unwrap(),
    ] {
        assert!(!recorded.contains("base64") && !recorded.contains(MARK));
    }
    assert!(context.recorded().is_none());
}

#[tokio::test]
async fn json_and_fragmented_sse_choose_zero_and_preserve_usage_and_tool_calls() {
    let host = MockServer::start().await;
    let usage = json!({"prompt_tokens":20,"completion_tokens":5,"prompt_tokens_details":{"cached_tokens":4,"cache_write_tokens":3}});
    let json_answer = json!({
        "usage":usage,"choices":[
            {"index":1,"finish_reason":"stop","message":{"role":"assistant","content":"ignore"}},
            {"index":0,"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[read_call()]}}
        ]
    });
    post()
        .respond_with(ResponseTemplate::new(200).set_body_json(json_answer))
        .up_to_n_times(1)
        .mount(&host)
        .await;
    let mut frames = String::new();
    for frame in [
        json!({"choices":[{"index":1,"delta":{"content":"ignore"}},{"index":0,"delta":{"tool_calls":[{"id":"c1","index":0}]}}]}),
        json!({"choices":[{"delta":{"tool_calls":[{"id":"c1","function":{"name":"read","arguments":"{\"id\":"}}]}}]}),
        json!({"choices":[{"delta":{"tool_calls":[{"function":{"arguments":"7}"}}]},"finish_reason":"tool_calls"}]}),
        json!({"choices":[],"usage":usage}),
    ] {
        write!(frames, "data: {frame}\r\n\r\n").unwrap();
    }
    post()
        .respond_with(sse(&frames))
        .expect(1)
        .mount(&host)
        .await;
    let p = client(&host.uri(), options());
    for model in ["print", "live"] {
        let mut q = request(model);
        q.tools.push(ToolSpec::builder("read").build());
        let result = events(&p, q).await.unwrap();
        assert!(
            matches!(&result[0],ModelEvent::ToolCallStart{index:0,id,name} if id=="c1" && name=="read")
        );
        let args = result
            .iter()
            .filter_map(|v| {
                if let ModelEvent::ToolCallArgs { index: 0, delta } = v {
                    Some(delta.as_str())
                } else {
                    None
                }
            })
            .collect::<String>();
        assert_eq!(args, "{\"id\":7}");
        let usage = result
            .iter()
            .filter_map(|v| {
                if let ModelEvent::Usage(u) = v {
                    Some(*u)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        assert_eq!(usage.len(), 1);
        let tokens = usage[0];
        assert_eq!(
            (
                tokens.input_tokens,
                tokens.output_tokens,
                tokens.cache_read(),
                tokens.cache_write()
            ),
            (20, 5, Some(4), Some(3))
        );
        assert_eq!(
            result.last(),
            Some(&ModelEvent::Finish(FinishReason::ToolCalls))
        );
        assert!(!format!("{result:?}").contains("ignore"));
    }
    let recorded = host.received_requests().await.unwrap();
    let body: Value = recorded[1].body_json().unwrap();
    assert_eq!(body["stream"], true);
    assert_eq!(body["stream_options"]["include_usage"], true);
}

#[tokio::test]
async fn a_malformed_or_disallowed_json_call_cannot_escape_the_tool_policy() {
    let mut bad = complete();
    bad["choices"][0]["message"]["tool_calls"] = json!([read_call()]);
    let mut repeated = bad.clone();
    repeated["choices"][0]["finish_reason"] = json!("tool_calls");
    repeated["choices"][0]["message"]["tool_calls"] = json!([read_call(), read_call()]);
    let mut other = complete();
    other["choices"][0]["index"] = json!(1);
    let mut wrong = complete();
    wrong["choices"][0]["message"]["role"] = json!("user");
    let mut duplicate = complete();
    let extra = duplicate["choices"][0].clone();
    duplicate["choices"].as_array_mut().unwrap().push(extra);
    let mut denied = bad.clone();
    denied["choices"][0]["finish_reason"] = json!("tool_calls");
    for value in [bad, repeated, other, wrong, duplicate, denied] {
        let host = MockServer::start().await;
        post()
            .respond_with(ResponseTemplate::new(200).set_body_json(value))
            .expect(1)
            .mount(&host)
            .await;
        let q = request("print").params(ModelParams::new().extra("tool_choice", "none"));
        assert!(matches!(
            events(&client(&host.uri(), options()), q).await,
            Err(ModelError::Protocol(_))
        ));
    }
}

#[tokio::test]
async fn no_redirect_no_implicit_resend_and_no_echoed_header_in_errors() {
    for status in [307, 308, 429, 503] {
        let origin = MockServer::start().await;
        let next = MockServer::start().await;
        post()
            .respond_with(
                ResponseTemplate::new(status)
                    .insert_header("location", next.uri())
                    .insert_header("x-request-id", MARK)
                    .set_body_json(json!({"error":{"message":MARK,"code":MARK}})),
            )
            .expect(1)
            .mount(&origin)
            .await;
        let error = events(&client(&origin.uri(), options()), request("live"))
            .await
            .unwrap_err();
        assert!(
            matches!(&error,ModelError::Api{status:actual,code:None,request_id:None,..} if *actual==status)
        );
        assert!(!format!("{error:?}").contains(MARK));
        assert!(next.received_requests().await.unwrap().is_empty());
    }
}
#[tokio::test]
async fn final_http_rejection_does_not_wait_for_a_private_body() {
    for (model, status) in [("live", 401u16), ("print", 429u16)] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let provider = client(&url, options().read_timeout(Duration::from_secs(60))).max_retries(0);
        let server = async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            consume(&mut socket).await;
            let header = format!(
                "HTTP/1.1 {status} Rejected\r\nContent-Length: 512\r\nx-request-id: {MARK}\r\n\r\n"
            );
            socket.get_mut().write_all(header.as_bytes()).await.unwrap();
            // A server that never finishes its error body must still lose the connection.
            assert!(matches!(socket.read(&mut [0; 1]).await, Ok(0) | Err(_)));
        };
        let error = timeout(Duration::from_secs(5), async {
            let (result, ()) = tokio::join!(events(&provider, request(model)), server);
            result.unwrap_err()
        })
        .await
        .expect("the error body blocked a final status");
        assert!(
            matches!(error, ModelError::Api {status: actual, code: None, request_id: None, ..} if actual == status)
        );
    }
}

#[tokio::test]
async fn request_bytes_include_attachments_and_are_checked_before_network_io() {
    let host = MockServer::start().await;
    post()
        .respond_with(sse(&format!("{TEXT}{END}")))
        .expect(2)
        .mount(&host)
        .await;
    events(&client(&host.uri(), options()), request("live"))
        .await
        .unwrap();
    let exact = host.received_requests().await.unwrap()[0].body.len();
    let limited = client(&host.uri(), options().max_request_bytes(exact));
    events(&limited, request("live")).await.unwrap();
    let no_room = client(&host.uri(), options().max_request_bytes(exact - 1));
    assert!(matches!(
        events(&no_room, request("live")).await,
        Err(ModelError::Config(_))
    ));
    let image =
        ChatContent::new(0).image_url(format!("data:image/png;base64,{}", "A".repeat(4 * exact)));
    assert!(matches!(
        limited
            .stream_with_content(request("live"), ModelToolContext::default(), image)
            .await,
        Err(ModelError::Config(_))
    ));
}

#[tokio::test]
async fn a_stream_needs_a_finish_reason_and_never_retries_after_visible_output() {
    for tail in [
        "",
        "data: [DONE]",
        "data: not-json",
        r#"data: {"choices":[{"finish_reason":"orchard-transport-tag"}]}"#,
        "data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"after\"}}]}",
        "event: error\ndata: {\"message\":\"hidden\"}",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"cut\"}]},\"finish_reason\":\"tool_calls\"}]}",
        "data: {\"error\":{\"code\":503,\"message\":\"orchard-transport-tag\"}}",
        "data: {\"choices\":[{\"index\":0,\"finish_reason\":\"stop\"},{\"index\":0,\"finish_reason\":\"stop\"}]}",
    ] {
        let host = MockServer::start().await;
        post()
            .respond_with(sse(&format!("{TEXT}{tail}")))
            .expect(1)
            .mount(&host)
            .await;
        let p = client(&host.uri(), options()).max_retries(2);
        let mut stream = p.stream(request("live")).await.unwrap();
        assert_eq!(
            stream.next().await,
            Some(Ok(ModelEvent::Text("허브".into())))
        );
        let failure = stream.try_collect::<Vec<_>>().await.unwrap_err();
        assert!(!format!("{failure:?}").contains(MARK));
        if tail.contains("503") {
            assert!(matches!(failure, ModelError::Api { status: 503, .. }));
        }
    }
}

#[tokio::test]
async fn unreported_usage_is_distinct_from_explicit_zero_and_cannot_replace_prior_counts() {
    for (counts, reported) in [
        (json!({}), false),
        (json!({"total_tokens": 37}), false),
        (json!({"input_tokens": 7}), false),
        (json!({"completion_tokens": 0}), false),
        (json!({"input_tokens": 0, "output_tokens": 0}), true),
    ] {
        let host = MockServer::start().await;
        let mut answer = complete();
        answer["usage"] = counts;
        post()
            .respond_with(ResponseTemplate::new(200).set_body_json(answer))
            .expect(1)
            .mount(&host)
            .await;
        let p = client(&host.uri(), options());
        let response = events(&p, request("print")).await.unwrap();
        assert_eq!(
            response.iter().any(|v| matches!(v, ModelEvent::Usage(_))),
            reported
        );
    }
    let host = MockServer::start().await;
    let first = json!({"usage":{"prompt_tokens":7,"completion_tokens":3}});
    let empty = json!({"usage":{}});
    let frames = format!("{TEXT}data: {first}\n\ndata: {empty}\n\n{END}");
    post()
        .respond_with(sse(&frames))
        .expect(1)
        .mount(&host)
        .await;
    let response = events(&client(&host.uri(), options()), request("live"))
        .await
        .unwrap();
    let counts: Vec<_> = response
        .iter()
        .filter_map(|v| match v {
            ModelEvent::Usage(u) => Some((u.input_tokens, u.output_tokens)),
            _ => None,
        })
        .collect();
    assert_eq!(counts, [(7, 3)]);
}

#[tokio::test]
async fn configured_stream_cannot_pair_a_complete_tool_call_with_a_text_stop() {
    let host = MockServer::start().await;
    let mut call = read_call();
    call["index"] = json!(0);
    let delta = json!({"choices":[{"index":0,"delta":{"tool_calls":[call]}}]});
    post()
        .respond_with(sse(&format!("data: {delta}\n\n{END}")))
        .expect(1)
        .mount(&host)
        .await;
    let provider = client(&host.uri(), options());
    assert!(matches!(
        events(&provider, request("live")).await,
        Err(ModelError::Protocol(_))
    ));
}

#[tokio::test]
async fn only_an_explicit_retry_budget_replays_an_initial_error() {
    let host = MockServer::start().await;
    post()
        .respond_with(ResponseTemplate::new(503).insert_header("retry-after", "0"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&host)
        .await;
    post()
        .respond_with(ResponseTemplate::new(200).set_body_json(complete()))
        .expect(1)
        .mount(&host)
        .await;
    let p = OpenAiCompatible::new("flowers", host.uri(), "test-only")
        .unwrap()
        .max_retries(1)
        .chat_options(options())
        .unwrap();
    let answer = events(&p, request("print")).await.unwrap();
    assert_eq!(answer.last(), Some(&ModelEvent::Finish(FinishReason::Stop)));
}

// Serve each byte as a separate HTTP chunk without Content-Length.
// When deliberately stalled, wait for the client to drop its connection.
async fn fragmented(kind: &str, body: &str, stall: bool) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let mut raw =
        format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nTransfer-Encoding: chunked\r\n\r\n")
            .into_bytes();
    for byte in body.bytes() {
        raw.extend_from_slice(b"1\r\n");
        raw.push(byte);
        raw.extend_from_slice(b"\r\n");
    }
    if !stall {
        raw.extend_from_slice(b"0\r\n\r\n");
    }
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut req = BufReader::new(socket);
        consume(&mut req).await;
        let mut socket = req.into_inner();
        socket.write_all(&raw).await.unwrap();
        if stall {
            assert!(matches!(socket.read(&mut [0; 1]).await, Ok(0) | Err(_)));
        }
    });
    (url, server)
}

async fn consume(reader: &mut BufReader<TcpStream>) {
    let mut bytes = 0;
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).await.unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        if let Some(length) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            bytes = length.trim().parse().unwrap();
        }
    }
    reader.read_exact(&mut vec![0; bytes]).await.unwrap();
}

#[tokio::test]
async fn entire_chunked_bodies_are_limited_including_comments_and_split_utf8() {
    let body = format!(":beat\n\n{TEXT}{END}");
    let whole = complete().to_string();
    for (mode, kind, bytes) in [
        ("live", "text/event-stream", body.as_str()),
        ("print", "application/json", whole.as_str()),
    ] {
        for size in [bytes.len(), bytes.len() - 1] {
            let (url, server) = fragmented(kind, bytes, false).await;
            let p = client(&url, options().max_json_bytes(size).max_stream_bytes(size));
            let result = events(&p, request(mode)).await;
            server.await.unwrap();
            if size == bytes.len() {
                assert_eq!(
                    result.unwrap(),
                    [
                        ModelEvent::Text("허브".into()),
                        ModelEvent::Finish(FinishReason::Stop)
                    ]
                );
            } else {
                assert!(matches!(result, Err(ModelError::Protocol(_))), "{result:?}");
            }
        }
    }
}

#[tokio::test]
async fn dropping_a_stream_and_both_kinds_of_timeouts_release_the_socket() {
    timeout(Duration::from_secs(12), async {
        for (body, drop_early) in [("", true), ("", false), (TEXT, true), (TEXT, false)] {
            let (url, closed) = fragmented("text/event-stream", body, true).await;
            let p = client(&url, options().read_timeout(Duration::from_millis(850)));
            let mut stream = p.stream(request("live")).await.unwrap();
            if !body.is_empty() {
                assert!(matches!(stream.next().await, Some(Ok(ModelEvent::Text(_)))));
            }
            if !drop_early {
                assert!(matches!(
                    stream.next().await,
                    Some(Err(ModelError::Transport(_)))
                ));
            }
            drop(stream);
            closed.await.unwrap();
        }
        let (url, closed) = fragmented("application/json", "{\"choices\":[", true).await;
        let p = client(&url, options().json_timeout(Duration::from_millis(850)));
        assert!(matches!(
            events(&p, request("print")).await,
            Err(ModelError::Transport(_))
        ));
        closed.await.unwrap();
    })
    .await
    .unwrap();
}

#[cfg(feature = "openai-responses")]
#[tokio::test]
async fn no_header_can_be_forwarded_by_switching_the_api() {
    let host = MockServer::start().await;
    let p = client(&host.uri(), options()).responses();
    assert!(matches!(
        events(&p, request("live")).await,
        Err(ModelError::Config(_))
    ));
    assert!(host.received_requests().await.unwrap().is_empty());
}
#[tokio::test]
async fn only_a_complete_json_reply_can_omit_the_media_type() {
    let valid = complete().to_string();
    for (model, kind, body, allowed) in [
        ("print", "", valid.as_str(), true),
        ("print", "Content-Type:  \r\n", valid.as_str(), true),
        (
            "print",
            "Content-Type: text/plain\r\n",
            valid.as_str(),
            false,
        ),
        (
            "print",
            "Content-Type: text/event-stream\r\n",
            valid.as_str(),
            false,
        ),
        (
            "print",
            "Content-Type: \r\nContent-Type: text/plain\r\n",
            valid.as_str(),
            false,
        ),
        ("print", "", r#"{"choices":["#, false),
        ("print", "", END, false),
        ("live", "", END, false),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = async {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            consume(&mut socket).await;
            let reply = format!(
                "HTTP/1.1 200 OK\r\n{kind}Content-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket
                .into_inner()
                .write_all(reply.as_bytes())
                .await
                .unwrap();
        };
        let p = client(&url, options());
        let (result, ()) = tokio::join!(events(&p, request(model)), server);
        if allowed {
            assert_eq!(
                result.unwrap(),
                [
                    ModelEvent::Text("허브".into()),
                    ModelEvent::Finish(FinishReason::Stop)
                ]
            );
        } else {
            assert!(matches!(result, Err(ModelError::Protocol(_))), "{result:?}");
        }
    }
}

#[tokio::test]
async fn a_nonretrying_sse_stream_is_available_before_its_first_byte() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (send, first_poll) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = BufReader::new(socket);
        consume(&mut socket).await;
        let mut socket = socket.into_inner();
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        first_poll.await.unwrap();
        let usage = json!({"usage":{"prompt_tokens":5,"completion_tokens":2}});
        let body = format!("{TEXT}data: {usage}\n\n{END}");
        socket.write_all(body.as_bytes()).await.unwrap();
    });
    let p = client(&url, options());
    let mut stream = timeout(Duration::from_secs(5), p.stream(request("live")))
        .await
        .unwrap()
        .unwrap();
    assert!(
        timeout(Duration::from_millis(10), stream.next())
            .await
            .is_err()
    );
    send.send(()).unwrap();
    let result = stream.try_collect::<Vec<_>>().await.unwrap();
    server.await.unwrap();
    assert!(
        matches!(result.as_slice(),[ModelEvent::Text(_), ModelEvent::Usage(u),ModelEvent::Finish(FinishReason::Stop)] if u.input_tokens==5 && u.output_tokens==2)
    );
}
