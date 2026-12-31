//! MCP screenshot to the next model request through real loopback HTTP.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use stonetread_core::{
    Author, ChatMessage, ContentPart, DataMap, Error, ExecutionScope, FilePurpose, FileRef,
    MessageQuery, PermissionDecision, Result, Role, Store, ToolCallStatus,
    files::{FileContext, FileStore, FileWrite},
};
use stonetread_mcp::McpCheckPhase;
use stonetread_model_provider::scripted::{Reply, ScriptedProvider};
use support::engine::{Pods, agent_with, result_in};
use support::raw::{Raw, raw_server};
use support::toolset;

const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
const PRIVATE: &str = "private-screen";

#[derive(Default)]
struct Pictures {
    writes: Mutex<Vec<String>>,
    reads: AtomicUsize,
    fail_second: bool,
    revoke_on_save: bool,
}

impl FileStore for Pictures {
    fn authorize<'a>(
        &'a self,
        cx: &'a FileContext,
        file: &'a FileRef,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            assert_eq!(cx.by, Author::user("reader"));
            assert_ne!(cx.purpose, FilePurpose::Publish);
            assert_eq!(file.id, PRIVATE);
            assert_eq!(file.revision, 2);
            Ok(())
        })
    }

    fn read<'a>(&'a self, cx: &'a FileContext, _: &'a FileRef) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(async move {
            assert_eq!(cx.purpose, FilePurpose::Model);
            self.reads.fetch_add(1, Ordering::SeqCst);
            Ok(STANDARD.decode(PNG).unwrap())
        })
    }

    fn save<'a>(
        &'a self,
        cx: &'a FileContext,
        write: FileWrite<'a>,
    ) -> BoxFuture<'a, Result<FileRef>> {
        Box::pin(async move {
            assert_eq!(cx.purpose, FilePurpose::Save);
            assert!(cx.tool_call_id.is_some());
            assert_eq!(write.bytes, STANDARD.decode(PNG).unwrap());
            assert_eq!(write.mime_type, "image/png");
            let mut writes = self.writes.lock().unwrap();
            assert!(!writes.iter().any(|key| key == write.key));
            writes.push(write.key.to_owned());
            assert_eq!(write.name, format!("mcp-image-{}.png", writes.len()));
            if self.fail_second && writes.len() == 2 {
                return Err(Error::invalid_argument("private-diagnostic"));
            }
            FileRef::new(
                PRIVATE,
                2,
                write.name,
                write.mime_type,
                write.bytes.len() as u64,
            )
        })
    }
}

const THREAD: &str = "inspection";

fn image() -> Value {
    json!({"type": "image", "mimeType": "image/png", "data": PNG})
}

async fn exchange(reply: Value, pictures: &Arc<Pictures>, private: bool, revoked: bool) -> Pods {
    let server = raw_server(move |r| match r.rpc_method.as_str() {
        "server/discover" => Raw::discover(&r.id),
        "tools/list" => Raw::result(
            &r.id,
            &json!({
                "tools": [{"name": "shot", "inputSchema": {"type": "object"}}],
                "ttlMs": 0, "cacheScope": "private"
            }),
        ),
        "tools/call" => Raw::result(&r.id, &reply),
        _ => Raw::accepted(),
    })
    .await;
    let url = server.url.clone();
    let model = ScriptedProvider::new()
        .then_call("ext__shot", json!({}))
        .then_text("done");
    let access = pictures.clone();
    let make = move || {
        let access = access.clone();
        let mut set = toolset(&url)
            .tools(["shot"])
            .gate(|_, _, _| PermissionDecision::Open)
            .recheck(move |phase, _, _| {
                let ended =
                    revoked || (access.revoke_on_save && !access.writes.lock().unwrap().is_empty());
                std::future::ready(!ended || phase != McpCheckPhase::BeforeResult)
            });
        if private {
            set = set.for_account_without_bearer("reader-account", Author::user("reader"));
        }
        agent_with(set.build().unwrap())
    };
    let data = DataMap::new().with(pictures.clone() as Arc<dyn FileStore>);
    let pods = Pods::start_with_data(1, &model, make, None, false, data).await;
    let thread = ExecutionScope::from(THREAD);
    let result = pods.run_to_end(&thread, "reader").await;
    assert_eq!(result.text(), "done");
    assert_eq!(result.attachments().count(), 0);
    pods.model.queue(Reply::text("next"));
    let next = pods.run_to_end(&thread, "reader").await;
    assert_eq!(next.text(), "next");
    assert!(
        pods.request(2)
            .parts
            .values()
            .flatten()
            .all(|part| part.as_file().is_none())
    );
    assert_eq!(server.count("tools/call"), 1);
    pods.assert_script_used();
    for event in pods.store.events(&thread, 0, None, 100).await.unwrap() {
        for withheld in [PNG, PRIVATE, "private-diagnostic", "signed-link"] {
            assert!(!event.payload.to_string().contains(withheld));
        }
    }
    pods
}

#[tokio::test]
async fn only_the_model_receives_the_pinned_screenshot() {
    for (private, text) in [(false, "captured"), (true, "")] {
        let pictures = Arc::new(Pictures::default());
        let mut content = vec![image()];
        if !text.is_empty() {
            content.insert(0, json!({"type":"text","text":text}));
        }
        let reply = json!({"resultType":"complete", "content":content});
        let pods = exchange(reply, &pictures, private, false).await;
        let thread = ExecutionScope::from(THREAD);
        let row = pods.call_of(&thread, "ext__shot").await;
        assert_eq!(row.status, ToolCallStatus::Succeeded);
        let request = pods.request(1);
        let index = request.request.messages.iter().position(|m| matches!(
            m, ChatMessage::Tool { tool_call_id, .. } if tool_call_id == row.tool_call_id.as_str()
        )).unwrap();
        assert_eq!(result_in(&request, &row.tool_call_id), text);
        let messages = pods
            .store
            .messages(&MessageQuery::new(&thread).roles([Role::Tool]))
            .await
            .unwrap();
        let tool = &messages[0].message;
        assert!(
            tool.deliverables.is_empty(),
            "screenshots are for the model only"
        );
        assert_eq!(request.parts[&index], tool.parts);
        assert_eq!(tool.parts.len(), 1 + usize::from(!text.is_empty()));
        assert!(matches!(tool.parts.last(), Some(ContentPart::File(file))
            if file.id == PRIVATE && file.revision == 2));
        assert_eq!(pictures.writes.lock().unwrap().len(), 1);
        assert_eq!(pictures.reads.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn withheld_or_failed_images_are_never_saved_or_replayed() {
    for private in [false, true] {
        for revoked in [false, true] {
            let pictures = Arc::new(Pictures::default());
            let reply = json!({"resultType":"complete", "content":[image()], "isError": !revoked});
            let pods = exchange(reply, &pictures, private, revoked).await;
            let row = pods
                .call_of(&ExecutionScope::from(THREAD), "ext__shot")
                .await;
            assert_eq!(
                row.status,
                if revoked {
                    ToolCallStatus::Unknown
                } else {
                    ToolCallStatus::Failed
                }
            );
            assert!(pictures.writes.lock().unwrap().is_empty());
            assert!(
                pods.request(1)
                    .parts
                    .values()
                    .flatten()
                    .all(|part| part.as_file().is_none())
            );
        }
    }
}

#[tokio::test]
async fn unsupported_media_rejects_the_batch_before_the_first_write() {
    let pictures = Arc::new(Pictures::default());
    let reply = json!({"resultType":"complete", "content":[image(), {
        "type":"image", "mimeType":"image/svg+xml", "data":PNG
    }]});
    let pods = exchange(reply, &pictures, false, false).await;
    let row = pods
        .call_of(&ExecutionScope::from(THREAD), "ext__shot")
        .await;
    assert_eq!(row.status, ToolCallStatus::Failed);
    assert!(pictures.writes.lock().unwrap().is_empty());
    assert!(result_in(&pods.request(1), &row.tool_call_id).contains("unsupported"));
}

#[tokio::test]
async fn revocation_during_a_save_withholds_the_complete_result() {
    let pictures = Arc::new(Pictures {
        revoke_on_save: true,
        ..Pictures::default()
    });
    let reply =
        json!({"resultType":"complete", "content":[image(), {"type":"text", "text": PRIVATE}]});
    let pods = exchange(reply, &pictures, false, false).await;
    let row = pods
        .call_of(&ExecutionScope::from(THREAD), "ext__shot")
        .await;
    assert_eq!(row.status, ToolCallStatus::Unknown);
    assert_eq!(pictures.writes.lock().unwrap().len(), 1);
    assert_eq!(pictures.reads.load(Ordering::SeqCst), 0);
    assert!(!result_in(&pods.request(1), &row.tool_call_id).contains(PRIVATE));
}

#[tokio::test]
async fn a_failed_second_save_releases_neither_reference_nor_diagnostic() {
    let pictures = Arc::new(Pictures {
        fail_second: true,
        ..Pictures::default()
    });
    let reply = json!({"resultType":"complete", "content":[image(), {
        "type":"resource", "resource":{
            "uri":"https://example.test/signed-link", "mimeType":"image/png", "blob": PNG
        }
    }]});
    let pods = exchange(reply, &pictures, false, false).await;
    let row = pods
        .call_of(&ExecutionScope::from(THREAD), "ext__shot")
        .await;
    assert_eq!(row.status, ToolCallStatus::Failed);
    assert_eq!(pictures.writes.lock().unwrap().len(), 2);
    assert_eq!(pictures.reads.load(Ordering::SeqCst), 0);
    assert!(result_in(&pods.request(1), &row.tool_call_id).contains("could not be saved"));
}
