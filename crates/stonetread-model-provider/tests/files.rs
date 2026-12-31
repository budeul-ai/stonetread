//! Public provider boundary: authorization, wire payloads, and terminal-only file saves.
#![allow(clippy::unwrap_used)]

use std::{
    fmt::Write as _,
    sync::{Arc, Mutex},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures::{TryStreamExt, future::BoxFuture};
use serde_json::{Value, json};
use stonetread_core::{
    Author, ContentPart, Error, FileRef, RunStart,
    files::{FileContext, FileStore, FileWrite, ProviderFile},
    model::{
        ChatMessage, FinishReason, FrameworkMessage, ModelError, ModelEvent, ModelParams,
        ModelProvider, ModelRequest, ModelToolContext, ToolCallRequest,
    },
};
use stonetread_model_provider::{
    Gemini, OpenAiCompatible,
    scripted::{Reply, ScriptedProvider},
};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nprivate-image";
const PDF: &[u8] = b"%PDF-1.7\nprivate-document";

fn png() -> FileRef {
    FileRef::new("object-1", 1, "snap.png", "image/png", PNG.len() as u64).unwrap()
}

fn pdf() -> FileRef {
    FileRef::new(
        "object-2",
        3,
        "관측.pdf",
        "application/pdf",
        PDF.len() as u64,
    )
    .unwrap()
}

#[derive(Default)]
struct Host {
    reads: Mutex<Vec<String>>,
    saves: Mutex<Vec<String>>,
    imports: Mutex<Vec<String>>,
    denied: bool,
}

impl FileStore for Host {
    fn authorize<'a>(
        &'a self,
        cx: &'a FileContext,
        _: &'a FileRef,
    ) -> BoxFuture<'a, stonetread_core::Result<()>> {
        Box::pin(async move {
            assert_eq!(cx.by, Author::user("reader"));
            if self.denied {
                return Err(Error::invalid_argument("private host error"));
            }
            Ok(())
        })
    }

    fn read<'a>(
        &'a self,
        _: &'a FileContext,
        file: &'a FileRef,
    ) -> BoxFuture<'a, stonetread_core::Result<Vec<u8>>> {
        Box::pin(async move {
            self.reads.lock().unwrap().push(file.id.clone());
            Ok(if *file == pdf() { PDF } else { PNG }.to_vec())
        })
    }

    fn save<'a>(
        &'a self,
        _: &'a FileContext,
        write: FileWrite<'a>,
    ) -> BoxFuture<'a, stonetread_core::Result<FileRef>> {
        Box::pin(async move {
            assert_eq!(write.bytes, PNG);
            assert_eq!(write.mime_type, "image/png");
            let mut saved = self.saves.lock().unwrap();
            assert!(!saved.iter().any(|key| key == write.key));
            saved.push(write.key.into());
            FileRef::new(
                format!("generated-{}", saved.len()),
                1,
                write.name,
                write.mime_type,
                PNG.len() as u64,
            )
        })
    }

    fn import<'a>(
        &'a self,
        _: &'a FileContext,
        source: ProviderFile<'a>,
    ) -> BoxFuture<'a, stonetread_core::Result<FileRef>> {
        Box::pin(async move {
            assert_eq!(source.provider, "mock");
            let mut imports = self.imports.lock().unwrap();
            imports.push(format!(
                "{}/{}",
                source.container_id.unwrap_or(""),
                source.id
            ));
            FileRef::new(
                format!("imported-{}", imports.len()),
                1,
                source.name,
                "text/csv",
                42,
            )
        })
    }
}

fn context(host: &Arc<Host>) -> ModelToolContext {
    let start = RunStart::new(
        "thread".into(),
        "run".into(),
        "viewer".into(),
        Some(Author::user("reader")),
        1,
    );
    ModelToolContext::for_step(Arc::new(start)).with_files(host.clone(), "mock:model", 1)
}

fn lost_worker(host: &Arc<Host>) -> ModelToolContext {
    let mut ctx = context(host);
    ctx.set_file_guard(Box::pin(async {
        Err(Error::invalid_argument("lease lost"))
    }));
    ctx
}

fn mixed() -> Vec<ContentPart> {
    vec![
        ContentPart::Text("A".into()),
        ContentPart::File(pdf()),
        ContentPart::Text("B".into()),
        ContentPart::File(png()),
    ]
}

async fn collect(
    provider: &dyn ModelProvider,
    request: ModelRequest,
    context: ModelToolContext,
) -> Result<Vec<ModelEvent>, ModelError> {
    provider
        .stream_with_tools(request, context)
        .await?
        .try_collect()
        .await
}

async fn mount(server: &MockServer, frames: &[Value]) {
    let mut body = String::new();
    for frame in frames {
        write!(&mut body, "data: {frame}\n\n").unwrap();
    }
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .up_to_n_times(1)
        .expect(1)
        .mount(server)
        .await;
}

fn openai(server: &MockServer) -> OpenAiCompatible {
    OpenAiCompatible::new("mock", server.uri(), "private-key").unwrap()
}

fn gemini(server: &MockServer) -> Gemini {
    Gemini::with_base_url(&server.uri(), "private-key").unwrap()
}

fn request() -> ModelRequest {
    ModelRequest::new(
        "gemini-3-flash",
        [ChatMessage::system("act"), ChatMessage::user("AB")],
    )
}

fn agent_call() -> ChatMessage {
    ChatMessage::Assistant {
        content: String::new(),
        tool_calls: vec![ToolCallRequest::new("call", "shot", "{}")],
    }
}

async fn body(server: &MockServer) -> Value {
    let wire: Value = server.received_requests().await.unwrap()[0]
        .body_json()
        .unwrap();
    assert!(!wire.to_string().contains("object-"));
    wire
}

#[tokio::test]
async fn scripted_keeps_references_in_order_and_exercises_host_access() {
    let host = Arc::new(Host::default());
    let mut context = context(&host);
    context.parts.insert(1, mixed());
    let provider = ScriptedProvider::new().then(
        Reply::file(png())
            .and_text("caption")
            .and_file(pdf())
            .without_usage(),
    );
    let events = collect(&provider, request(), context).await.unwrap();
    assert_eq!(
        events,
        [
            ModelEvent::File(png()),
            ModelEvent::Text("caption".into()),
            ModelEvent::File(pdf()),
            ModelEvent::Finish(FinishReason::Stop)
        ]
    );
    assert_eq!(provider.requests()[0].parts[&1], mixed());
    assert_eq!(*host.reads.lock().unwrap(), ["object-2", "object-1"]);
    provider.assert_done();
}

#[tokio::test]
async fn chat_projects_original_positions_and_skips_revoked_tool_files_before_reading() {
    let server = MockServer::start().await;
    mount(
        &server,
        &[json!({"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]})],
    )
    .await;
    let host = Arc::new(Host::default());
    let mut context = context(&host);
    context.history.insert("call".into(), json!({}));
    context.parts.insert(3, vec![ContentPart::File(png())]);
    context.parts.insert(4, mixed());
    context.parts.insert(5, vec![ContentPart::File(png())]);
    let mut req = request();
    req.messages.extend([
        agent_call(),
        ChatMessage::tool("call", ""),
        ChatMessage::user("AB"),
        ChatMessage::user(""),
    ]);
    collect(&openai(&server), req, context).await.unwrap();
    let rows = &body(&server).await["messages"];
    assert_eq!(rows[1]["content"], "AB");
    assert_eq!(
        rows[2]["content"],
        json!([
            {"type":"text","text":"A"},
            {"type":"file","file":{"filename":"관측.pdf","file_data":format!("data:application/pdf;base64,{}",STANDARD.encode(PDF))}},
            {"type":"text","text":"B"},
            {"type":"image_url","image_url":{"url":format!("data:image/png;base64,{}",STANDARD.encode(PNG))}}
        ])
    );
    assert_eq!(rows[3]["content"], json!([rows[2]["content"][3]]));
    assert_eq!(
        *host.reads.lock().unwrap(),
        ["object-2", "object-1", "object-1"]
    );
}

#[tokio::test]
async fn stale_hidden_unsupported_or_revoked_files_never_reach_the_endpoint() {
    let server = MockServer::start().await;
    for (message, parts) in [
        (ChatMessage::assistant("AB"), mixed()),
        (ChatMessage::user("different"), mixed()),
        (
            ChatMessage::User {
                content: "AB".into(),
                framework: Some(FrameworkMessage::HiddenMessage),
            },
            mixed(),
        ),
        (
            ChatMessage::tool("call", ""),
            vec![ContentPart::File(png())],
        ),
        (
            ChatMessage::user(""),
            vec![ContentPart::File(
                FileRef::new("bad", 1, "bad.mp3", "audio/mpeg", 1).unwrap(),
            )],
        ),
        (
            ChatMessage::user(""),
            vec![ContentPart::File(png()); stonetread_core::MAX_FILE_COUNT + 1],
        ),
    ] {
        let host = Arc::new(Host::default());
        let mut context = context(&host);
        context.parts.insert(0, parts);
        let req = ModelRequest::new("mock", [message]);
        assert!(matches!(
            collect(&openai(&server), req, context).await,
            Err(ModelError::Config(_))
        ));
        assert!(host.reads.lock().unwrap().is_empty());
    }
    let host = Arc::new(Host {
        denied: true,
        ..Host::default()
    });
    let mut context = context(&host);
    context.parts.insert(1, mixed());
    let error = collect(&gemini(&server), request(), context)
        .await
        .unwrap_err();
    assert!(!error.to_string().contains("private host error"));
    assert!(host.reads.lock().unwrap().is_empty());
    assert!(server.received_requests().await.unwrap().is_empty());
}

fn image() -> Value {
    json!({"inlineData":{"mimeType":"image/png", "data":STANDARD.encode(PNG)}})
}

#[tokio::test]
async fn gemini_preserves_order_and_skips_private_thought_images() {
    let server = MockServer::start().await;
    let mut thought = image();
    thought["thought"] = json!(true);
    mount(&server, &[
        json!({"candidates":[{"content":{"parts":[thought, {"text":"first"}, image()]}}]}),
        json!({"candidates":[{"content":{"parts":[{"text":"second"}, image()]},"finishReason":"STOP"}]}),
        json!({"usageMetadata":{"candidatesTokenCount":7}}),
    ]).await;
    let host = Arc::new(Host::default());
    let mut context = context(&host);
    context.parts.insert(1, mixed());
    let req =
        request().params(ModelParams::new().extra("responseModalities", json!(["TEXT", "IMAGE"])));
    let events = collect(&gemini(&server), req, context.clone())
        .await
        .unwrap();
    assert!(matches!(&events[..], [
        ModelEvent::Text(a), ModelEvent::File(one), ModelEvent::Text(b), ModelEvent::File(two),
        ModelEvent::Usage(_), ModelEvent::Finish(FinishReason::Stop),
    ] if a=="first" && b=="second" && one.id=="generated-1" && two.id=="generated-2"));
    assert!(context.recorded().is_none());
    assert_eq!(
        body(&server).await["contents"][0]["parts"],
        json!([
            {"text":"A"}, {"inlineData":{"mimeType":"application/pdf","data":STANDARD.encode(PDF)}},
            {"text":"B"}, image()
        ])
    );
    assert_eq!(host.saves.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn gemini_image_only_and_invalid_or_incomplete_streams() {
    for (frames, success) in [
        (
            vec![json!({"candidates":[{"content":{"parts":[image()]},"finishReason":"STOP"}]})],
            true,
        ),
        (
            vec![json!({"candidates":[{"content":{"parts":[image()]}}]})],
            false,
        ),
        (
            vec![
                json!({"candidates":[{"content":{"parts":[image()]},"finishReason":"STOP"}]}),
                json!({"usageMetadata":{"candidatesTokenCount":"invalid"}}),
            ],
            false,
        ),
        (
            vec![
                json!({"candidates":[{"content":{"parts":[image()]}}]}),
                json!({"error":{"code":503,"message":"busy"}}),
            ],
            false,
        ),
        (
            vec![
                json!({"candidates":[{"content":{"parts":[{"inlineData":{"mimeType":"image/png","data":"private:invalid"}}]},"finishReason":"STOP"}]}),
            ],
            false,
        ),
        (
            vec![
                json!({"candidates":[{"content":{"parts":[{"inlineData":{"mimeType":"audio/wav","data":"YQ=="}}]},"finishReason":"STOP"}]}),
            ],
            false,
        ),
    ] {
        let server = MockServer::start().await;
        mount(&server, &frames).await;
        let host = Arc::new(Host::default());
        let result = collect(&gemini(&server), request(), context(&host)).await;
        if success {
            assert!(matches!(
                &result.unwrap()[..],
                [ModelEvent::File(_), ModelEvent::Finish(FinishReason::Stop)]
            ));
        } else {
            assert!(!result.unwrap_err().to_string().contains("private:invalid"));
        }
        assert_eq!(host.saves.lock().unwrap().len(), usize::from(success));
    }
}

#[tokio::test]
async fn gemini_tool_image_is_bound_to_the_signed_function_result() {
    let server = MockServer::start().await;
    mount(
        &server,
        &[json!({"candidates":[{"content":{"parts":[
        {"functionCall":{"name":"shot","id":"wire-id","args":{}},"thoughtSignature":"signed"}
    ]},"finishReason":"STOP"}]})],
    )
    .await;
    let host = Arc::new(Host::default());
    let model = gemini(&server);
    let first = context(&host);
    collect(&model, request(), first.clone()).await.unwrap();
    let mut second = context(&host);
    second
        .history
        .insert("call".into(), first.recorded().unwrap().clone());
    second.parts.insert(
        3,
        vec![ContentPart::Text("screen".into()), ContentPart::File(png())],
    );
    let mut next = request();
    next.messages
        .extend([agent_call(), ChatMessage::tool("call", "screen")]);
    mount(&server, &[json!({"candidates":[{"finishReason":"STOP"}]})]).await;
    collect(&model, next, second).await.unwrap();
    let wire = server.received_requests().await.unwrap()[1]
        .body_json::<Value>()
        .unwrap();
    assert_eq!(
        wire["contents"][1]["parts"][0]["thoughtSignature"],
        "signed"
    );
    let result = &wire["contents"][2]["parts"][0]["functionResponse"];
    assert_eq!(result["id"], "wire-id");
    let data = &result["parts"][0]["inlineData"];
    assert_eq!(data["data"], STANDARD.encode(PNG));
    assert_eq!(
        result["response"]["output"],
        json!(["screen", {"$ref":data["displayName"]}])
    );
    assert!(
        !first
            .recorded()
            .unwrap()
            .to_string()
            .contains(&STANDARD.encode(PNG))
    );
}

#[tokio::test]
async fn private_inputs_are_not_resent_or_echoed_in_remote_errors() {
    for gemini_api in [true, false] {
        let server = MockServer::start().await;
        let secret = STANDARD.encode(PDF);
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(503).set_body_json(json!({"error":{
                "message":secret, "code":secret
            }})))
            .expect(1)
            .mount(&server)
            .await;
        let host = Arc::new(Host::default());
        let mut context = context(&host);
        context.parts.insert(1, mixed());
        let error = if gemini_api {
            collect(&gemini(&server), request(), context).await
        } else {
            collect(&openai(&server), request(), context).await
        }
        .unwrap_err();
        assert!(!format!("{error:?}").contains(&secret));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn filtered_images_are_not_saved_even_when_the_frame_is_complete() {
    let server = MockServer::start().await;
    mount(
        &server,
        &[json!({"candidates":[{"content":{"parts":[image()]},"finishReason":"IMAGE_SAFETY"}]})],
    )
    .await;
    let host = Arc::new(Host::default());
    let events = collect(&gemini(&server), request(), context(&host))
        .await
        .unwrap();
    assert_eq!(events, [ModelEvent::Finish(FinishReason::ContentFilter)]);
    assert!(host.saves.lock().unwrap().is_empty());
}

#[tokio::test]
async fn gemini_fences_image_generation_before_http_dispatch() {
    let server = MockServer::start().await;
    let host = Arc::new(Host::default());
    let model = gemini(&server);
    let req = request().params(ModelParams::new().extra("responseModalities", json!(["IMAGE"])));
    assert!(collect(&model, req, lost_worker(&host)).await.is_err());
    assert!(server.received_requests().await.unwrap().is_empty());
    mount(&server, &[json!({"candidates":[{"finishReason":"STOP"}]})]).await;
    collect(&model, request(), lost_worker(&host))
        .await
        .unwrap();
}

#[cfg(feature = "openai-responses")]
mod responses {
    use super::*;

    fn completed(output: &Value) -> Value {
        json!({
            "type":"response.completed","sequence_number":9,
            "response":{"object":"response","id":"resp_1","model":"gpt",
                "created_at":123,"status":"completed","output":output}
        })
    }

    fn generated() -> Value {
        json!({"type":"image_generation_call","id":"ig_1","status":"completed",
            "output_format":"png","result":STANDARD.encode(PNG)})
    }

    fn message(annotations: &Value) -> Value {
        json!({"type":"message","role":"assistant","id":"msg_1","status":"completed",
            "content":[{"type":"output_text","text":"caption","annotations":annotations}]})
    }

    fn provider(server: &MockServer) -> OpenAiCompatible {
        openai(server).responses().image_generation("gpt")
    }

    fn question() -> ModelRequest {
        ModelRequest::new("gpt", [ChatMessage::user("AB")])
    }

    #[tokio::test]
    async fn tool_image_stays_on_the_matching_call_and_user_parts_keep_their_order() {
        let server = MockServer::start().await;
        mount(&server, &[completed(&json!([]))]).await;
        let host = Arc::new(Host::default());
        let mut context = context(&host);
        context.parts.insert(0, mixed());
        context.parts.insert(2, vec![ContentPart::File(png())]);
        let mut req = question();
        req.messages
            .extend([agent_call(), ChatMessage::tool("call", "")]);
        collect(&openai(&server).responses(), req, context)
            .await
            .unwrap();
        let wire = body(&server).await;
        let user = &wire["input"][0];
        assert_eq!(user["role"], "user");
        assert_eq!(user["content"][0], json!({"type":"input_text","text":"A"}));
        assert_eq!(
            user["content"][1],
            json!({"type":"input_file","filename":"관측.pdf",
            "file_data":format!("data:application/pdf;base64,{}",STANDARD.encode(PDF))})
        );
        assert_eq!(user["content"][2]["text"], "B");
        assert_eq!(
            user["content"][3]["image_url"],
            format!("data:image/png;base64,{}", STANDARD.encode(PNG))
        );
        let tool = &wire["input"][2];
        assert_eq!(tool["type"], "function_call_output");
        assert_eq!(tool["call_id"], "call");
        assert_eq!(tool["output"], json!([user["content"][3]]));
        assert_eq!(wire["store"], false);
    }

    #[tokio::test]
    async fn one_terminal_image_then_caption_and_imported_files_without_provider_ids() {
        let server = MockServer::start().await;
        let doc = json!({"type":"file_citation","file_id":"file-a","filename":"doc.csv","index":0});
        let sheet = json!({"type":"container_file_citation","file_id":"file-b","container_id":"container_1",
            "filename":"graph.csv","start_index":0,"end_index":2});
        let output = message(&json!([doc, doc, sheet]));
        mount(&server, &[
            json!({"type":"response.output_item.added","output_index":0,"sequence_number":1,
                "item":{"type":"image_generation_call","id":"ig_1","status":"in_progress"}}),
            json!({"type":"response.image_generation_call.partial_image","sequence_number":2,
                "partial_image_b64":"private-preview"}),
            json!({"type":"response.output_item.done","output_index":0,"sequence_number":3,"item":generated()}),
            json!({"type":"response.output_text.delta","output_index":1,"content_index":0,
                "item_id":"msg_1", "delta":"cap","sequence_number":4}),
            json!({"type":"response.output_item.done","output_index":1,"sequence_number":5,"item":output}),
            completed(&json!([generated(),output])),
        ]).await;
        let host = Arc::new(Host::default());
        let context = context(&host);
        let events = collect(&provider(&server), question(), context.clone())
            .await
            .unwrap();
        assert!(matches!(&events[..],[
            ModelEvent::File(image), ModelEvent::Text(text), ModelEvent::File(doc),
            ModelEvent::File(sheet), ModelEvent::Finish(FinishReason::Stop),
        ] if image.id=="generated-1" && text=="caption" && doc.id=="imported-1" && sheet.id=="imported-2"));
        assert_eq!(host.saves.lock().unwrap().len(), 1);
        assert_eq!(
            *host.imports.lock().unwrap(),
            ["/file-a", "container_1/file-b"]
        );
        assert!(context.recorded().is_none());
        assert_eq!(
            body(&server).await["tools"],
            json!([{"type":"image_generation"}])
        );
    }

    #[tokio::test]
    async fn hosted_tool_is_per_model_and_respects_the_call_gate() {
        for req in [
            question().params(ModelParams::new().extra("tool_choice", "none")),
            ModelRequest::new("other", [ChatMessage::user("AB")]),
        ] {
            let server = MockServer::start().await;
            mount(&server, &[completed(&json!([generated()]))]).await;
            let host = Arc::new(Host::default());
            assert!(
                collect(&provider(&server), req, context(&host))
                    .await
                    .is_err()
            );
            assert!(body(&server).await.get("tools").is_none());
            assert!(host.saves.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn changed_or_missing_terminal_images_and_invalid_citations_never_save() {
        let mut changed = generated();
        changed["result"] = json!(STANDARD.encode([PNG, b"changed"].concat()));
        let invalid = message(
            &json!([{"type":"file_citation","file_id":"https://private.invalid",
            "filename":"unsafe.csv","index":1}]),
        );
        for output in [json!([]), json!([changed]), json!([generated(), invalid])] {
            let server = MockServer::start().await;
            mount(&server,&[
                json!({"type":"response.output_item.done","output_index":0,"sequence_number":1,"item":generated()}),
                completed(&output)
            ]).await;
            let host = Arc::new(Host::default());
            let error = collect(&provider(&server), question(), context(&host))
                .await
                .unwrap_err();
            assert!(!error.to_string().contains("private.invalid"));
            assert!(host.saves.lock().unwrap().is_empty());
            assert!(host.imports.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn missing_import_support_does_not_turn_a_provider_id_into_an_attachment() {
        let server = MockServer::start().await;
        let citation = message(&json!([{"type":"file_path", "file_id":"file-private", "index":1}]));
        mount(&server, &[completed(&json!([citation]))]).await;
        let error = collect(
            &openai(&server).responses(),
            question(),
            ModelToolContext::new(),
        )
        .await
        .unwrap_err();
        assert!(!error.is_retryable());
        assert!(!error.to_string().contains("file-private"));
    }

    #[tokio::test]
    async fn generation_guard_runs_before_dispatch_only_for_an_offered_image_tool() {
        let server = MockServer::start().await;
        let host = Arc::new(Host::default());
        let model = provider(&server);
        assert!(
            collect(&model, question(), lost_worker(&host))
                .await
                .is_err()
        );
        assert!(server.received_requests().await.unwrap().is_empty());
        mount(&server, &[completed(&json!([]))]).await;
        let text = question().params(ModelParams::new().extra("tool_choice", "none"));
        collect(&model, text, lost_worker(&host)).await.unwrap();
    }

    #[tokio::test]
    async fn terminal_citations_keep_their_position_before_later_streamed_text() {
        for same_message in [true, false] {
            let mut first = message(&json!([{
                "type":"file_citation","file_id":"file-a","filename":"doc.csv","index":0
            }]));
            first["content"][0]["text"] = json!("A");
            let mut second = message(&json!([]));
            second["id"] = json!("msg_2");
            second["content"][0]["text"] = json!("B");
            let output = if same_message {
                first["content"]
                    .as_array_mut()
                    .unwrap()
                    .push(second["content"][0].take());
                json!([first])
            } else {
                json!([first, second])
            };
            for streamed in [false, true] {
                let server = MockServer::start().await;
                let host = Arc::new(Host::default());
                let mut frames = Vec::new();
                if streamed {
                    frames.push(
                        json!({"type":"response.output_text.delta","sequence_number":1,
                        "output_index":0,"content_index":0,"item_id":"msg_1","delta":"A"}),
                    );
                    frames.push(json!({"type":"response.output_text.delta","sequence_number":2,
                        "output_index":u32::from(!same_message),"content_index":u32::from(same_message),
                        "item_id":if same_message {"msg_1"} else {"msg_2"},"delta":"B"}));
                }
                frames.push(completed(&output));
                mount(&server, &frames).await;
                let events = collect(&openai(&server).responses(), question(), context(&host))
                    .await
                    .unwrap();
                assert!(matches!(&events[..], [
                    ModelEvent::Text(a), ModelEvent::File(file), ModelEvent::Text(b),
                    ModelEvent::Finish(FinishReason::Stop)
                ] if a=="A" && file.name=="doc.csv" && b=="B"));
            }
        }
    }
}
