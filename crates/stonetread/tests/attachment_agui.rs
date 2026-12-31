//! A file-only AG-UI POST and its response across a worker change.

mod support;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use serde_json::json;
use stonetread::{
    ContentPart, Error, FileRef, agui,
    files::{FileContext, FilePurpose, FileStore},
    output::MessageCursor,
    prelude::*,
    testing::ScriptedProvider,
};
use support::{builder, scripted_agent, within};

#[derive(Clone, Default)]
struct Files {
    revoked: Arc<AtomicBool>,
}

impl FileStore for Files {
    fn resolve<'a>(
        &'a self,
        cx: &'a FileContext,
        id: &'a str,
    ) -> BoxFuture<'a, stonetread::Result<FileRef>> {
        Box::pin(async move {
            assert_eq!(cx.purpose, FilePurpose::Admit);
            assert_eq!(cx.by, Author::user("sam"));
            assert_eq!(cx.agent, Some("guide".into()));
            assert_eq!(cx.scope, stonetread::ExecutionScope::from("gallery"));
            let revision = match id {
                "upload-1" => 1,
                "upload-2" => 2,
                _ => return Err(Error::invalid_argument("private upload error")),
            };
            FileRef::new("private-input", revision, "input.png", "image/png", 3)
        })
    }

    fn authorize<'a>(
        &'a self,
        cx: &'a FileContext,
        _: &'a FileRef,
    ) -> BoxFuture<'a, stonetread::Result<()>> {
        Box::pin(async move {
            if cx.by != Author::user("sam") || self.revoked.load(Ordering::SeqCst) {
                return Err(Error::invalid_argument("private policy error"));
            }
            Ok(())
        })
    }

    fn read<'a>(
        &'a self,
        _: &'a FileContext,
        _: &'a FileRef,
    ) -> BoxFuture<'a, stonetread::Result<Vec<u8>>> {
        Box::pin(async { Ok(b"raw".to_vec()) })
    }
}

fn request(handle: &str) -> stonetread::Result<agui::RunAgentInput> {
    agui::decode(
        json!({
            "threadId":"gallery", "runId":"paint", "protocolVersion":"1.0",
            "messages":[{"id":"u1", "role":"user", "content":[
                {"type":"image","source":{"type":"file","value":handle}}
            ]}]
        })
        .to_string()
        .as_bytes(),
    )
}

#[tokio::test]
async fn a_file_only_post_replays_by_message_id_and_rechecks_access() -> anyhow::Result<()> {
    let thread = ThreadId::from("gallery");
    let by = Author::user("sam");
    let files = Files::default();
    let image = FileRef::new("private-output", 3, "output.png", "image/png", 3)?;
    let model = ScriptedProvider::new().then_file(image.clone());
    let store = MemoryStore::new();
    let host = || {
        builder(&store, &model)
            .agent(scripted_agent("guide", vec![]))
            .file_store(files.clone())
    };
    let input = request("upload-1")?;
    for _ in 0..2 {
        let rt = host().build().await?;
        let mut stream = agui::respond(&rt, &thread, "guide", &input, &by, None).await?;
        let mut notices = Vec::new();
        while let Some(next) = within("AG-UI response", stream.next()).await {
            let frame = next?;
            for value in ["private", "upload-", "raw", ".png", "image/png"] {
                assert!(!agui::frame(&frame).contains(value));
            }
            if let Some(agui::Event::Custom(event)) = frame.event()?
                && event.name == "stonetread.attachments"
            {
                notices.push(event.value);
            }
        }
        let page = rt
            .read_message_page(&thread, &by, MessageCursor::after(0), 10)
            .await?;
        assert_eq!(page.messages.len(), 2);
        let selected = FileRef::new("private-input", 1, "input.png", "image/png", 3)?;
        assert!(page.messages[0].attachments().eq([&selected]));
        assert!(
            model.requests()[0]
                .parts
                .values()
                .flatten()
                .filter_map(ContentPart::as_file)
                .eq([&selected])
        );
        assert!(page.messages[1].attachments().eq([&image]));
        assert_eq!(notices, [json!({"messageId":page.messages[1].id})]);
        assert!(
            agui::respond_run(&rt, &thread, "guide", &request("upload-2")?, &by)
                .await
                .is_err()
        );
        rt.shutdown().await;
    }
    assert_eq!(model.requests().len(), 1);

    files.revoked.store(true, Ordering::SeqCst);
    let rt = host().build().await?;
    assert!(
        agui::accept(&rt, &thread, "guide", &input, &by)
            .await
            .is_err()
    );
    assert!(
        rt.read_message_page(&thread, &by, MessageCursor::after(0), 10)
            .await
            .is_err()
    );
    assert!(rt.read_file(&thread, &by, &image).await.is_err());
    let joined = serde_json::to_string(&agui::snapshot(&rt, &thread).await?)?;
    assert!(joined.contains("hasAttachments"));
    assert!(!joined.contains("private"));
    rt.shutdown().await;
    Ok(())
}
