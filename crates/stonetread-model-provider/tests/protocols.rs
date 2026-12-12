//! Provider-level HTTP request shape, terminal conditions, and retry boundaries.
#![allow(clippy::unwrap_used, clippy::missing_panics_doc)]

use futures::TryStreamExt;
use serde_json::Value;
use stonetread_core::model::{
    ChatMessage, FinishReason, ModelEvent, ModelParams, ModelProvider, ModelRequest,
};
use stonetread_model_provider::OpenAiCompatible;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path},
};

fn endpoint(route: &str) -> wiremock::MockBuilder {
    Mock::given(method("POST"))
        .and(path(route))
        .and(header("authorization", "Bearer test"))
}

fn sse(body: impl Into<Vec<u8>>) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.into(), "text/event-stream")
}

#[tokio::test]
async fn chat_keeps_qwen_options_adjacent_lines_and_unterminated_last_marker() {
    let server = MockServer::start().await;
    endpoint("/chat/completions")
        .respond_with(sse(concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"thinking\"}}]}\r\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"서울\"}}]}\n",
            "data: [DONE]"
        )))
        .expect(1)
        .mount(&server)
        .await;
    let provider = OpenAiCompatible::new("qwen", server.uri(), "test")
        .unwrap()
        .thinking_field("enable_thinking");
    let request = ModelRequest::new("qwen-cloud", [ChatMessage::user("도시")])
        .params(ModelParams::new().thinking(true).max_tokens(32));
    let events = provider
        .stream(request)
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    assert_eq!(
        events,
        [
            ModelEvent::Reasoning("thinking".into()),
            ModelEvent::Text("서울".into()),
            ModelEvent::Finish(FinishReason::Stop)
        ]
    );
    let body: Value = server.received_requests().await.unwrap()[0]
        .body_json()
        .unwrap();
    assert_eq!(body["max_tokens"], 32);
    assert_eq!(body["enable_thinking"], true);
    assert_eq!(body["stream_options"]["include_usage"], true);
}

#[cfg(feature = "openai-responses")]
mod responses {
    use super::*;
    use futures::StreamExt;
    use serde_json::json;
    use stonetread_core::model::{ModelError, ModelSpec, ToolCallRequest, ToolSpec, Usage};

    fn provider(server: &MockServer) -> OpenAiCompatible {
        OpenAiCompatible::new("openai-responses", server.uri(), "test")
            .unwrap()
            .responses()
    }

    fn request() -> ModelRequest {
        ModelRequest::new("gpt", [ChatMessage::user("tool test")])
    }

    fn frame(event: &Value) -> String {
        format!(
            "event: {}\ndata: {event}\n\n",
            event["type"].as_str().unwrap()
        )
    }

    fn terminal(status: &str, output: &Value) -> Value {
        json!({"type":format!("response.{status}"),"sequence_number":10,
            "response":{"object":"response","id":"resp_1","model":"gpt","created_at":123,
                "status":status,"output":output,"usage":{
                    "input_tokens":8,"output_tokens":3,"total_tokens":11,
                    "input_tokens_details":{"cached_tokens":2},
                    "output_tokens_details":{"reasoning_tokens":1}
                }
            }
        })
    }

    fn text_delta() -> Value {
        json!({"type":"response.output_text.delta","sequence_number":1,
            "item_id":"msg_1","output_index":0,"content_index":0,"delta":"서울"})
    }

    #[tokio::test]
    async fn extensions_and_keepalives_do_not_end_a_response() {
        let server = MockServer::start().await;
        let frames = [
            ":ping\n\nevent: keepalive\ndata: {}\n\n".to_string(),
            frame(&json!({"type":"response.future.metadata","sequence_number":0})),
            frame(&text_delta()),
            "event: keepalive\ndata: ping\n\n".to_string(),
            frame(&terminal("completed", &json!([]))),
        ]
        .concat();
        endpoint("/responses")
            .respond_with(sse(frames))
            .expect(1)
            .mount(&server)
            .await;
        let events = provider(&server)
            .stream(request())
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert!(
            matches!(&events[..], [ModelEvent::Text(text), ModelEvent::Usage(_), ModelEvent::Finish(FinishReason::Stop)] if text == "서울")
        );
    }

    #[tokio::test]
    async fn bad_events_and_missing_terminal_are_still_errors() {
        for body in [
            "data: {".to_string(),
            "data: {}".to_string(),
            frame(&json!({"type":"response.output_text.delta"})),
            frame(&json!({"type":"response.completed","sequence_number":1})),
        ] {
            let server = MockServer::start().await;
            endpoint("/responses")
                .respond_with(sse(body))
                .expect(1)
                .mount(&server)
                .await;
            assert!(matches!(
                provider(&server).stream(request()).await,
                Err(ModelError::Protocol(_))
            ));
        }
        let server = MockServer::start().await;
        let partial = frame(&text_delta()) + &frame(&json!({"type":"response.new_event"}));
        endpoint("/responses")
            .respond_with(sse(partial))
            .expect(1)
            .mount(&server)
            .await;
        let events = provider(&server)
            .stream(request())
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await;
        assert!(matches!(
            &events[..],
            [Ok(ModelEvent::Text(_)), Err(ModelError::Transport(_))]
        ));
    }

    #[tokio::test]
    async fn reasoning_is_opt_in_and_explicit_settings_win() {
        let server = MockServer::start().await;
        endpoint("/responses")
            .respond_with(sse(frame(&terminal("completed", &json!([])))))
            .expect(3)
            .mount(&server)
            .await;
        let provider = provider(&server);
        let schema = json!({
            "$schema":"https://json-schema.org/draft/2020-12/schema",
            "type":"object", "properties":{"arg":{"$ref":"#/$defs/Nested"}},
            "$defs":{"Nested":{"type":"string"}}
        });
        for params in [
            ModelParams::new(),
            ModelParams::new().thinking(true),
            ModelParams::new()
                .thinking(false)
                .extra("reasoning", json!({"effort":"high"})),
        ] {
            let req = request().params(params).tools([ToolSpec::builder("nested")
                .parameters(schema.clone())
                .build()]);
            provider
                .stream(req)
                .await
                .unwrap()
                .try_collect::<Vec<_>>()
                .await
                .unwrap();
        }
        let requests = server.received_requests().await.unwrap();
        let bodies: Vec<Value> = requests.iter().map(|r| r.body_json().unwrap()).collect();
        assert_eq!(bodies[0]["tools"][0]["parameters"], schema);
        assert!(bodies[0].get("reasoning").is_none());
        assert_eq!(bodies[1]["reasoning"]["effort"], "medium");
        assert_eq!(bodies[2]["reasoning"]["effort"], "high");
    }

    #[tokio::test]
    async fn typed_request_maps_history_and_streams_text_exactly_once() {
        let server = MockServer::start().await;
        let output = json!({"type":"message","id":"msg_1","role":"assistant","status":"completed",
             "content":[{"type":"output_text","text":"서울입니다","annotations":[]}]});
        let frames = [
            frame(&text_delta()),
            frame(&json!({
                "type":"response.output_text.done","item_id":"msg_1",
                "output_index":0,"content_index":0,"text":"서울입니다","sequence_number":2,
            })),
            frame(&json!({
                "type":"response.output_item.done","item":output,"output_index":0,"sequence_number":3
            })),
            frame(&terminal("completed",&json!([output]))),
        ]
        .concat();
        endpoint("/responses")
            .respond_with(sse(frames))
            .expect(1)
            .mount(&server)
            .await;
        let model = provider(&server).model(
            "gpt",
            ModelSpec::new().params(ModelParams::new().max_tokens(11)),
        );
        let req = ModelRequest::new(
            "gpt",
            [
                ChatMessage::system("brief"),
                ChatMessage::user("city?"),
                ChatMessage::Assistant {
                    content: String::new(),
                    tool_calls: vec![ToolCallRequest::new("call_old", "city", "{}")],
                },
                ChatMessage::tool("call_old", "서울"),
            ],
        )
        .params(
            ModelParams::new()
                .max_tokens(42)
                .thinking(false)
                .extra("store", true)
                .extra("tools", json!(["ignored"])),
        )
        .tools([ToolSpec::builder("city").description("location").build()]);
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
                ModelEvent::Text("서울".into()),
                ModelEvent::Text("입니다".into()),
                ModelEvent::Usage(Usage::new(8, 3).cached_tokens(2).reasoning_tokens(1)),
                ModelEvent::Finish(FinishReason::Stop)
            ]
        );
        let body: Value = server.received_requests().await.unwrap()[0]
            .body_json()
            .unwrap();
        assert_eq!(
            body["input"],
            json!([
                {"type":"message","role":"system","content":"brief"},
                {"type":"message","role":"user","content":"city?"},
                {"type":"function_call","call_id":"call_old","name":"city","arguments":"{}"},
                {"type":"function_call_output","call_id":"call_old","output":"서울"},
            ])
        );
        assert_eq!(body["max_output_tokens"], 42);
        assert_eq!(body["stream"], true);
        assert_eq!(body["store"], true);
        assert_eq!(body["reasoning"]["effort"], "none");
        assert_eq!(body["tools"][0]["name"], "city");
        assert_eq!(body["tools"][0]["strict"], false);
        assert!(body.get("messages").is_none());
    }

    #[tokio::test]
    async fn function_deltas_are_matched_by_index_and_item_id_and_emitted_once() {
        let server = MockServer::start().await;
        let mut call = json!({"type":"function_call","name":"weather","call_id":"call_x","id":"fc_x","arguments":""});
        let mut body = frame(
            &json!({"type":"response.output_item.added","sequence_number":1,"output_index":0,"item":call}),
        );
        for (sequence, delta) in [(2, "{"), (3, "}")] {
            body += &frame(
                &json!({"type":"response.function_call_arguments.delta","sequence_number":sequence,
                "output_index":0,"item_id":"fc_x","delta":delta}),
            );
        }
        call["arguments"] = json!("{}");
        body += &frame(
            &json!({"type":"response.function_call_arguments.done","sequence_number":4,
            "output_index":0,"item_id":"fc_x","arguments":"{}"}),
        );
        body += &frame(&terminal("completed", &json!([call])));
        endpoint("/responses")
            .respond_with(sse(body))
            .expect(1)
            .mount(&server)
            .await;
        let events = provider(&server)
            .stream(request())
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert_eq!(
            events,
            [
                ModelEvent::ToolCallStart {
                    index: 0,
                    id: "call_x".into(),
                    name: "weather".into()
                },
                ModelEvent::ToolCallArgs {
                    index: 0,
                    delta: "{".into()
                },
                ModelEvent::ToolCallArgs {
                    index: 0,
                    delta: "}".into()
                },
                ModelEvent::Usage(Usage::new(8, 3).cached_tokens(2).reasoning_tokens(1)),
                ModelEvent::Finish(FinishReason::ToolCalls)
            ]
        );
        let body: Value = server.received_requests().await.unwrap()[0]
            .body_json()
            .unwrap();
        assert_eq!(body["store"], false);
        assert!(body.get("tools").is_none());
    }

    #[tokio::test]
    async fn an_incomplete_response_reports_usage_and_finish_reason() {
        let server = MockServer::start().await;
        let mut incomplete = terminal("incomplete", &json!([]));
        incomplete["response"]["incomplete_details"] = json!({"reason":"max_output_tokens"});
        endpoint("/responses")
            .respond_with(sse(frame(&incomplete)))
            .expect(1)
            .mount(&server)
            .await;
        let events = provider(&server)
            .stream(request())
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert!(matches!(
            &events[..],
            [
                ModelEvent::Usage(_),
                ModelEvent::Finish(FinishReason::Length)
            ]
        ));
    }

    #[tokio::test]
    async fn a_transient_first_error_can_retry_but_a_dropped_partial_answer_cannot() {
        let server = MockServer::start().await;
        let mut failed = terminal("failed", &json!([]));
        failed["response"]["error"] = json!({"code":"server_error","message":"busy"});
        endpoint("/responses")
            .respond_with(
                sse(frame(&failed)).insert_header("retry-after", "Wed, 21 Oct 2015 07:28:00 GMT"),
            )
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        endpoint("/responses")
            .respond_with(sse(frame(&text_delta())))
            .expect(1)
            .mount(&server)
            .await;
        let events = provider(&server)
            .stream(request())
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await;
        assert!(matches!(
            &events[..],
            [Ok(ModelEvent::Text(_)), Err(ModelError::Transport(_))]
        ));
    }

    #[tokio::test]
    async fn orphaned_argument_fragments_do_not_start_a_tool() {
        let server = MockServer::start().await;
        let data = frame(
            &json!({"type":"response.function_call_arguments.delta","sequence_number":1,
            "output_index":0,"item_id":"unknown","delta":"{}"}),
        );
        endpoint("/responses")
            .respond_with(sse(data))
            .expect(1)
            .mount(&server)
            .await;
        assert!(matches!(
            provider(&server).stream(request()).await,
            Err(ModelError::Protocol(_))
        ));
    }
}
