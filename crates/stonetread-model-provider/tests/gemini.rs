//! Native Gemini protocol, replay and stream boundaries. No network credentials required.
#![allow(clippy::unwrap_used)]

use std::fmt::Write as _;

use futures::TryStreamExt;
use serde_json::{Value, json};
use stonetread_core::model::{
    ChatMessage, FinishReason, ModelError, ModelEvent, ModelParams, ModelProvider, ModelRequest,
    ModelSpec, ModelToolContext, ToolCallRequest, ToolSpec, Usage,
};
use stonetread_model_provider::Gemini;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path, query_param},
};

fn provider(server: &MockServer) -> Gemini {
    Gemini::with_base_url(&format!("{}/v1beta/", server.uri()), "fixture-key")
        .unwrap()
        .max_retries(0)
}

fn endpoint() -> wiremock::MockBuilder {
    Mock::given(method("POST"))
        .and(path("/v1beta/models/flash:streamGenerateContent"))
        .and(query_param("alt", "sse"))
        .and(header("x-goog-api-key", "fixture-key"))
}

fn response(frames: &[Value]) -> ResponseTemplate {
    let mut lines = String::new();
    for frame in frames {
        write!(&mut lines, "data: {frame}\r\n\r\n").unwrap();
    }
    ResponseTemplate::new(200).set_body_raw(lines, "text/event-stream; charset=utf-8")
}

fn request() -> ModelRequest {
    ModelRequest::new("flash", [ChatMessage::user("city")])
}

#[test]
fn credentials_and_endpoint_are_private() {
    let provider = Gemini::new("fixture-key").unwrap();
    assert!(!format!("{provider:?}").contains("fixture-key"));
    assert!(Gemini::new("  ").is_err());
    assert!(Gemini::new("a\rb").is_err());
    for base in [
        "http://api.example.org",
        "https://user@example.org",
        "https://example.org?key=bad",
        "https://example.org#bad",
        "http://localhost.example.org",
    ] {
        assert!(Gemini::with_base_url(base, "fixture-key").is_err());
    }
}

#[tokio::test]
async fn native_content_config_and_usage() {
    let server = MockServer::start().await;
    endpoint().respond_with(response(&[
        json!({"candidates":[{"content":{"parts":[{"text":"summary","thought":true}]}}]}),
        json!({"candidates":[{"content":{"parts":[{"text":"서"}]}},{"index":1,"content":{"parts":[{"text":"other"}]}}]}),
        json!({"candidates":[{"content":{"parts":[{"text":"울"},{"text":"","thoughtSignature":"opaque"}]},"finishReason":"STOP"}]}),
        json!({"usageMetadata":{"promptTokenCount":9,"cachedContentTokenCount":4,
            "toolUsePromptTokenCount":2,"candidatesTokenCount":3,"thoughtsTokenCount":5}}),
    ])).expect(1).mount(&server).await;
    let model = provider(&server).model(
        "flash",
        ModelSpec::new().context_window(16384).params(
            ModelParams::new()
                .max_tokens(2048)
                .temperature(0.5)
                .extra("topK", 42),
        ),
    );
    assert_eq!(model.name(), "gemini");
    assert_eq!(model.model_spec("flash").unwrap().context_window, 16384);
    let req = ModelRequest::new(
        "flash",
        [
            ChatMessage::system("first"),
            ChatMessage::system("second"),
            ChatMessage::user("a"),
            ChatMessage::assistant("b"),
            ChatMessage::user("city"),
        ],
    )
    .params(
        ModelParams::new()
            .max_tokens(64)
            .top_p(0.75)
            .extra("thinkingConfig", json!({"thinkingLevel":"LOW"})),
    );
    let events = model
        .stream(req)
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    assert_eq!(
        events,
        [
            ModelEvent::Reasoning("summary".to_owned()),
            ModelEvent::Text("서".to_owned()),
            ModelEvent::Text("울".to_owned()),
            ModelEvent::Usage(Usage::new(11, 8).cached_tokens(4).reasoning_tokens(5)),
            ModelEvent::Finish(FinishReason::Stop),
        ]
    );
    let wire = &server.received_requests().await.unwrap()[0];
    assert_eq!(wire.url.query(), Some("alt=sse"));
    assert!(wire.headers.get("authorization").is_none());
    assert_eq!(
        wire.body_json::<Value>().unwrap(),
        json!({
            "systemInstruction":{"parts":[{"text":"first\n\nsecond"}]},
            "contents":[{"role":"user","parts":[{"text":"a"}]},
                {"role":"model","parts":[{"text":"b"}]},{"role":"user","parts":[{"text":"city"}]}],
            "generationConfig":{"maxOutputTokens":64,"temperature":0.5,"topP":0.75,"topK":42,
                "thinkingConfig":{"thinkingLevel":"LOW"}}
        })
    );
}

fn lookup() -> ToolSpec {
    ToolSpec::builder("lookup")
        .description("Read a slot")
        .parameters(json!({
            "type":"object","properties":{"slot":{"type":"string"}},"required":["slot"],
            "additionalProperties":false
        }))
        .build()
}

fn replay() -> ModelRequest {
    ModelRequest::new(
        "models/flash",
        [
            ChatMessage::user("city"),
            ChatMessage::Assistant {
                content: "조회".into(),
                tool_calls: vec![
                    ToolCallRequest::new("app1", "lookup", r#"{"slot":"A"}"#),
                    ToolCallRequest::new("app2", "lookup", r#"{"slot":"B"}"#),
                ],
            },
            ChatMessage::tool("app1", r#"{"found":true}"#),
            ChatMessage::tool("app2", "empty"),
        ],
    )
    .tools([lookup()])
}

#[tokio::test]
async fn response_schema_and_functions_travel_together_without_rewriting_the_reply() {
    let server = MockServer::start().await;
    let receipt = r#"{"receipt":"0a53c21eb748"}"#;
    endpoint()
        .respond_with(response(&[json!({"candidates":[{
            "content":{"parts":[{"text":receipt}]}, "finishReason":"STOP"
        }]})]))
        .expect(1)
        .mount(&server)
        .await;
    let schema = json!({"type":"object","properties":{"receipt":{"type":"string"}},
        "required":["receipt"],"additionalProperties":false});
    let params = ModelParams::new()
        .extra("responseMimeType", "application/json")
        .extra("responseJsonSchema", schema.clone());
    let events = provider(&server)
        .stream(request().tools([lookup()]).params(params))
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    assert_eq!(
        events,
        [
            ModelEvent::Text(receipt.into()),
            ModelEvent::Finish(FinishReason::Stop)
        ]
    );
    let body = server.received_requests().await.unwrap()[0]
        .body_json::<Value>()
        .unwrap();
    assert_eq!(
        body["tools"][0]["functionDeclarations"][0]["name"],
        "lookup"
    );
    assert_eq!(
        body["generationConfig"],
        json!({
            "responseMimeType":"application/json", "responseJsonSchema":schema,
        })
    );
}

#[tokio::test]
async fn parallel_parts_and_native_ids_round_trip_without_exposing_signatures() {
    let server = MockServer::start().await;
    let parts = [
        json!({"text":"조회","thoughtSignature":"opaque-a"}),
        json!({"functionCall":{"name":"lookup","id":"remote","args":{"slot":"A"}},"thoughtSignature":"opaque-b"}),
        json!({"functionCall":{"name":"lookup","args":{"slot":"B"}}}),
        json!({"text":"","thoughtSignature":"opaque-c"}),
    ];
    let frames = parts
        .iter()
        .map(|p| json!({"candidates":[{"content":{"role":"model","parts":[p]}}]}))
        .chain([json!({"candidates":[{"finishReason":"STOP"}]})])
        .collect::<Vec<_>>();
    endpoint()
        .respond_with(response(&frames))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    let model = provider(&server);
    let context = ModelToolContext::new();
    let req = request().tools([lookup()]).params(ModelParams::new().extra(
        "tool_choice",
        json!({"type":"function","function":{"name":"lookup"}}),
    ));
    let events = model
        .stream_with_tools(req, context.clone())
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    assert!(!format!("{events:?}").contains("opaque"));
    assert!(matches!(&events[..],[ModelEvent::Text(_),
        ModelEvent::ToolCallStart{index:0,id,..},ModelEvent::ToolCallArgs{index:0,..},
        ModelEvent::ToolCallStart{index:1,..},ModelEvent::ToolCallArgs{index:1,..},
        ModelEvent::Finish(FinishReason::ToolCalls)] if id=="remote"));
    let mut restored = ModelToolContext::new();
    restored
        .history
        .insert("app1".into(), context.recorded().unwrap().clone());
    endpoint()
        .respond_with(response(&[json!({"candidates":[{"finishReason":"STOP"}]})]))
        .expect(1)
        .mount(&server)
        .await;
    model
        .stream_with_tools(replay(), restored.clone())
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    let requests = server.received_requests().await.unwrap();
    let first = requests[0].body_json::<Value>().unwrap();
    assert_eq!(
        first["tools"][0]["functionDeclarations"][0]["parametersJsonSchema"],
        lookup().parameters
    );
    assert_eq!(
        first["toolConfig"],
        json!({"functionCallingConfig":{"mode":"ANY","allowedFunctionNames":["lookup"]}})
    );
    let next = requests[1].body_json::<Value>().unwrap();
    assert_eq!(next["contents"][1], json!({"role":"model","parts":parts}));
    assert_eq!(
        next["contents"][2],
        json!({"role":"user","parts":[
            {"functionResponse":{"name":"lookup","id":"remote","response":{"output":{"found":true}}}},
            {"functionResponse":{"name":"lookup","response":{"output":"empty"}}}
        ]})
    );
    assert!(!next.to_string().contains("app1"));
    let another = MockServer::start().await;
    assert!(matches!(
        provider(&another)
            .stream_with_tools(replay(), restored.clone())
            .await,
        Err(ModelError::Protocol(_))
    ));
    assert!(another.received_requests().await.unwrap().is_empty());
    let mut other_model = replay();
    other_model.model = "another-model".into();
    assert!(matches!(
        model.stream_with_tools(other_model, restored.clone()).await,
        Err(ModelError::Protocol(_))
    ));
    let mut mismatched = replay();
    mismatched.messages.swap(2, 3);
    assert!(matches!(
        model.stream_with_tools(mismatched, restored).await,
        Err(ModelError::Protocol(_))
    ));
    assert!(matches!(
        model.stream(replay()).await,
        Err(ModelError::Protocol(_))
    ));
}

#[tokio::test]
async fn foreign_calls_never_leak_results_or_swallow_a_new_question() {
    let server = MockServer::start().await;
    let model = provider(&server);
    let mut old = replay();
    old.messages.push(ChatMessage::user("Next question"));
    endpoint()
        .respond_with(response(&[json!({"candidates":[{"finishReason":"STOP"}]})]))
        .expect(1)
        .mount(&server)
        .await;
    model
        .stream(old.clone())
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    let body = server.received_requests().await.unwrap()[0]
        .body_json::<Value>()
        .unwrap();
    assert_eq!(
        body["contents"],
        json!([
            {"role":"user","parts":[{"text":"city"}]},
            {"role":"model","parts":[{"text":"조회"}]},
            {"role":"user","parts":[{"text":"Next question"}]}
        ])
    );
    old.messages[3] = ChatMessage::user("This is not a tool result");
    assert!(matches!(
        model.stream(old).await,
        Err(ModelError::Protocol(_))
    ));
}

#[tokio::test]
async fn invalid_config_cannot_expand_the_request() {
    let server = MockServer::start().await;
    let model = provider(&server);
    for params in [
        ModelParams::new().extra("tools", json!([])),
        ModelParams::new().extra("candidateCount", 2),
        ModelParams::new().extra("parallel_tool_calls", "no"),
        ModelParams::new().extra("tool_choice", "required"),
        ModelParams::new().extra(
            "tool_choice",
            json!({"type":"function","function":{"name":"hidden"}}),
        ),
        ModelParams::new()
            .thinking(true)
            .extra("thinkingConfig", json!({})),
        ModelParams::new().thinking(false),
    ] {
        assert!(matches!(
            model.stream(request().params(params)).await,
            Err(ModelError::Config(_))
        ));
    }
    for name in [
        "",
        "..",
        "models/../other",
        "flash?x=1",
        "demo/flash",
        "flash:generateContent",
    ] {
        assert!(matches!(
            model.stream(ModelRequest::new(name, [])).await,
            Err(ModelError::Config(_))
        ));
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn blocked_and_truncated_turns_cannot_complete_a_function() {
    for (frame, reason) in [
        (
            json!({"promptFeedback":{"blockReason":"SAFETY"}}),
            FinishReason::ContentFilter,
        ),
        (
            json!({"candidates":[{"finishReason":"RECITATION"}]}),
            FinishReason::ContentFilter,
        ),
        (
            json!({"candidates":[{"content":{"parts":[{"functionCall":{"name":"lookup"}}]},"finishReason":"MAX_TOKENS"}]}),
            FinishReason::Length,
        ),
    ] {
        let server = MockServer::start().await;
        endpoint()
            .respond_with(response(&[frame]))
            .expect(1)
            .mount(&server)
            .await;
        let context = ModelToolContext::new();
        let events = provider(&server)
            .stream_with_tools(request(), context.clone())
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert_eq!(events.last(), Some(&ModelEvent::Finish(reason)));
        assert!(context.recorded().is_none());
    }
}

#[tokio::test]
async fn malformed_or_forbidden_calls_fail_before_execution() {
    let call = json!({"functionCall":{"name":"lookup","args":{},"id":"dup"}});
    for (parallel, part) in [
        (true, json!([call, call])),
        (false, json!([call,{"functionCall":{"name":"two"}}])),
        (true, json!([{"functionCall":{"name":"lookup","args":[]}}])),
        (
            true,
            json!([{"functionCall":{"name":"lookup","willContinue":"true"}}]),
        ),
        (true, json!([{"text":"secret reasoning","thought":"true"}])),
        (
            true,
            json!([{"functionCall":{"name":"lookup","willContinue":true}}]),
        ),
        (
            true,
            json!([{"functionCall":{"name":"lookup","partialArgs":[]}}]),
        ),
        (
            true,
            json!([{"functionCall":{},"thoughtSignature":"secret"}]),
        ),
    ] {
        let server = MockServer::start().await;
        endpoint()
            .respond_with(response(&[
                json!({"candidates":[{"content":{"parts":part},"finishReason":"STOP"}]}),
            ]))
            .expect(1)
            .mount(&server)
            .await;
        let req = request().params(ModelParams::new().extra("parallel_tool_calls", parallel));
        assert!(
            matches!(provider(&server).stream(req).await,Err(ModelError::Protocol(msg)) if !msg.contains("secret"))
        );
    }
}

#[tokio::test]
async fn retries_before_output_only_and_rejects_unterminated_streams() {
    let server = MockServer::start().await;
    endpoint()
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("Retry-After", "0")
                .set_body_json(
                    json!({"error":{"code":429,"status":"RESOURCE_EXHAUSTED","message":"slow"}}),
                ),
        )
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    let text = json!({"candidates":[{"content":{"parts":[{"text":"ok"}]}}]});
    endpoint()
        .respond_with(response(&[
            text.clone(),
            json!({"error":{"code":503,"message":"stop"}}),
        ]))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    let mut events = provider(&server)
        .max_retries(2)
        .stream(request())
        .await
        .unwrap();
    assert_eq!(
        events.try_next().await.unwrap(),
        Some(ModelEvent::Text("ok".into()))
    );
    assert!(matches!(
        events.try_next().await,
        Err(ModelError::Api { status: 503, .. })
    ));
    endpoint()
        .respond_with(response(&[text]))
        .expect(1)
        .mount(&server)
        .await;
    assert!(matches!(
        provider(&server)
            .max_retries(2)
            .stream(request())
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await,
        Err(ModelError::Transport(_))
    ));
}

#[tokio::test]
async fn redirects_never_forward_credentials() {
    let server = MockServer::start().await;
    endpoint()
        .respond_with(ResponseTemplate::new(307).insert_header("Location", "/other"))
        .expect(1)
        .mount(&server)
        .await;
    assert!(matches!(
        provider(&server).stream(request()).await,
        Err(ModelError::Api { status: 307, .. })
    ));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn usage_only_frames_allow_transient_retries_and_never_double_charge_the_caller() {
    let server = MockServer::start().await;
    let usage = |n| json!({"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":n}});
    endpoint()
        .respond_with(response(&[
            usage(1),
            json!({"error":{"code":503,"status":"UNAVAILABLE","message":"busy"}}),
        ]))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    endpoint()
        .respond_with(response(&[
            usage(1),
            json!({"candidates":[{"content":{"parts":[{"text":"hi"}]},"finishReason":"STOP"}]}),
            usage(2),
        ]))
        .expect(1)
        .mount(&server)
        .await;
    let events = provider(&server)
        .max_retries(1)
        .stream(request())
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    assert_eq!(
        events,
        [
            ModelEvent::Text("hi".into()),
            ModelEvent::Usage(Usage::new(10, 2)),
            ModelEvent::Finish(FinishReason::Stop)
        ]
    );
}

#[tokio::test]
async fn daily_quota_is_reported_without_an_immediate_retry() {
    let server = MockServer::start().await;
    endpoint()
        .respond_with(ResponseTemplate::new(429).set_body_json(json!([{"error":{
            "code":429, "status":"RESOURCE_EXHAUSTED", "message":"daily quota",
            "details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"74790s"}]
        }}])))
        .expect(1)
        .mount(&server)
        .await;
    assert!(
        matches!(provider(&server).max_retries(2).stream(request()).await,
        Err(ModelError::Api{status:429,code:Some(reason),..}) if reason=="RESOURCE_EXHAUSTED")
    );
}

#[tokio::test]
async fn in_band_retry_info_is_honored_before_the_first_event() {
    let detail = json!({"error":{
        "code":429, "status":"RESOURCE_EXHAUSTED", "message":"wait",
        "details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"61.5s"}]
    }});
    for failure in [
        response(std::slice::from_ref(&detail)),
        ResponseTemplate::new(200).set_body_json(json!([detail])),
        ResponseTemplate::new(200).set_body_raw(
            format!("event: error\ndata: {}\n\n", detail["error"]),
            "text/event-stream",
        ),
    ] {
        let server = MockServer::start().await;
        endpoint()
            .respond_with(failure)
            .up_to_n_times(1)
            .mount(&server)
            .await;
        endpoint()
            .respond_with(response(&[json!({"candidates":[{"finishReason":"STOP"}]})]))
            .mount(&server)
            .await;
        let result = provider(&server).max_retries(1).stream(request()).await;
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            1,
            "a long in-band delay must suppress the retry"
        );
        assert!(matches!(result, Err(ModelError::Api { status: 429, .. })));
    }
}

async fn original_turn(server: &MockServer) -> ModelToolContext {
    let frames = [json!({"candidates":[{"content":{"parts":[
        {"text":"조회","thoughtSignature":"signed-text"},
        {"functionCall":{"name":"lookup","id":"first","args":{"slot":"A"}},"thoughtSignature":"signed-call"},
        {"functionCall":{"name":"lookup","id":"second","args":{"slot":"B"}}}
    ]},"finishReason":"STOP"}]})];
    endpoint()
        .respond_with(response(&frames))
        .up_to_n_times(1)
        .mount(server)
        .await;
    let capture = ModelToolContext::new();
    provider(server)
        .stream_with_tools(request().tools([lookup()]), capture.clone())
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    let mut history = ModelToolContext::new();
    history
        .history
        .insert("app1".into(), capture.recorded().unwrap().clone());
    history
}

#[tokio::test]
async fn replay_rejects_changed_signed_text_and_reordered_same_name_arguments() {
    let server = MockServer::start().await;
    let history = original_turn(&server).await;
    for change_text in [true, false] {
        let mut req = replay();
        let ChatMessage::Assistant {
            content,
            tool_calls,
        } = &mut req.messages[1]
        else {
            unreachable!()
        };
        if change_text {
            *content = "다른".into();
        } else {
            tool_calls[0].arguments = r#"{"slot":"B"}"#.into();
            tool_calls[1].arguments = r#"{"slot":"A"}"#.into();
        }
        let result = provider(&server)
            .stream_with_tools(req, history.clone())
            .await;
        assert!(matches!(result, Err(ModelError::Protocol(_))));
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_filtered_past_tool_group_cannot_poison_the_next_user_turn() {
    let server = MockServer::start().await;
    let history = original_turn(&server).await;
    let mut req = replay();
    let ChatMessage::Assistant { tool_calls, .. } = &mut req.messages[1] else {
        unreachable!()
    };
    tool_calls.pop();
    req.messages.pop();
    assert!(matches!(
        provider(&server)
            .stream_with_tools(req.clone(), history.clone())
            .await,
        Err(ModelError::Protocol(_))
    ));
    req.messages.push(ChatMessage::user("next"));
    endpoint()
        .respond_with(response(&[json!({"candidates":[{"finishReason":"STOP"}]})]))
        .mount(&server)
        .await;
    let stream = provider(&server)
        .stream_with_tools(req, history)
        .await
        .unwrap();
    stream.try_collect::<Vec<_>>().await.unwrap();
    let requests = server.received_requests().await.unwrap();
    let next = requests[1].body_json::<Value>().unwrap();
    assert_eq!(
        next["contents"],
        json!([
            {"role":"user","parts":[{"text":"city"}]},
            {"role":"model","parts":[{"text":"조회"}]},
            {"role":"user","parts":[{"text":"next"}]}
        ])
    );
}

#[tokio::test]
async fn error_events_use_the_rpc_status_and_do_not_echo_private_details() {
    let server = MockServer::start().await;
    let body = json!({"error":{
        "code":503, "status":"UNAVAILABLE", "details":[{"thoughtSignature":"private-signature"}]
    }});
    endpoint()
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            format!("event: error\ndata: {body}\n\n"),
            "text/event-stream",
        ))
        .expect(1)
        .mount(&server)
        .await;
    let Err(error) = provider(&server).stream(request()).await else {
        panic!("error event must fail")
    };
    assert!(error.is_retryable());
    assert!(
        matches!(&error, ModelError::Api {status:503,code:Some(code),..} if code=="UNAVAILABLE")
    );
    assert!(!error.to_string().contains("private-signature"));
}

#[tokio::test]
async fn a_failed_trailer_never_publishes_tool_replay_data() {
    let server = MockServer::start().await;
    let call = json!({"candidates":[{
        "content":{"parts":[{"functionCall":{"name":"lookup","args":{}},"thoughtSignature":"opaque"}]},
        "finishReason":"STOP"
    }]});
    endpoint()
        .respond_with(response(&[
            call,
            json!({"usageMetadata":{"promptTokenCount":-1}}),
        ]))
        .expect(1)
        .mount(&server)
        .await;
    let context = ModelToolContext::new();
    let result = provider(&server)
        .stream_with_tools(request(), context.clone())
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await;
    assert!(matches!(result, Err(ModelError::Protocol(_))));
    assert!(
        context.recorded().is_none(),
        "an invalid stream must leave the replay slot empty"
    );
}

#[tokio::test]
async fn oversized_error_details_are_never_used_as_a_diagnostic() {
    let server = MockServer::start().await;
    endpoint()
        .respond_with(ResponseTemplate::new(400).set_body_json(
            json!({"error":{"details":[{"thoughtSignature":"secret-signature".repeat(2048)}]}}),
        ))
        .mount(&server)
        .await;
    let Err(error) = provider(&server).stream(request()).await else {
        panic!("expected error")
    };
    assert!(!error.to_string().contains("secret-signature"));
}
