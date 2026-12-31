//! Tool results carry separate file choices across approval and result writes.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::json;
use stonetread_core::{
    AllowedBy, Answer, ContentPart, DataMap, Error, FilePurpose, FileRef, JsonObject, MessageId,
    PermissionDecision, QuestionKind, Result, Role, Tool, ToolCallStatus, ToolOutput,
    ToolsetOutput,
    files::{FileContext, FileStore, FileWrite},
};
use stonetread_model_provider::scripted::ScriptedProvider;
use support::toolset::{TestToolset, toolset_tool};
use support::*;

fn report() -> FileRef {
    FileRef::new("answer-only", 3, "report.csv", "text/csv", 20).unwrap()
}

fn preview() -> FileRef {
    FileRef::new("model-only", 2, "preview.png", "image/png", 3).unwrap()
}

struct Files;
impl FileStore for Files {
    fn authorize<'a>(
        &'a self,
        cx: &'a FileContext,
        file: &'a FileRef,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            assert_eq!(cx.by, person("minsu"));
            match cx.purpose {
                FilePurpose::Save | FilePurpose::Publish | FilePurpose::Read
                    if file == &report() =>
                {
                    Ok(())
                }
                FilePurpose::Model if file == &preview() => Ok(()),
                _ => Err(Error::invalid_argument("private-reason")),
            }
        })
    }

    fn read<'a>(
        &'a self,
        cx: &'a FileContext,
        file: &'a FileRef,
    ) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(async move {
            assert_eq!(cx.purpose, FilePurpose::Model);
            assert_eq!(file, &preview());
            Ok(vec![1, 2, 3])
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
            assert_eq!(write.bytes, [1; 20]);
            Ok(report())
        })
    }
}

fn data() -> DataMap {
    DataMap::new().with(Arc::new(Files) as Arc<dyn FileStore>)
}

both!(takeover_never_replays_a_tool_after_a_private_write);
async fn takeover_never_replays_a_tool_after_a_private_write(backend: Backend) {
    for approved in [false, true] {
        let started = Arc::new(AtomicUsize::new(0));
        let count = started.clone();
        let saved = Hold::new();
        let hold = saved.clone();
        let mut tool = Tool::builder("export")
            .description("Export the report.")
            .function(move |cx, _| {
                let hold = hold.clone();
                count.fetch_add(1, Ordering::SeqCst);
                async move {
                    let file = cx
                        .save_artifact("report.csv", "text/csv", vec![1; 20])
                        .await?;
                    hold.wait().await;
                    Ok(ToolOutput::new("incomplete report").attachment(file))
                }
            })
            .idempotent();
        if approved {
            tool = tool.approval();
        }
        let model = ScriptedProvider::new()
            .then_call("export", json!({}))
            .then_text("verify the outcome");
        let parts = Parts::new(&model)
            .agent(agent("a").tool(tool).build().unwrap())
            .data(data());
        let Some(h) = Harness::agents_on(backend, 2, parts).await else {
            return;
        };
        let t = thread("work");
        let owner = person("minsu");
        let mut run = h
            .a()
            .engine
            .run(
                ask(&t, "a")
                    .requested_by(&owner)
                    .message(said("minsu", "export")),
            )
            .await
            .unwrap();
        if approved {
            let question = interrupts(&run.wait().await.unwrap()).remove(0);
            run = h
                .a()
                .engine
                .answer(&t, vec![Answer::approve(question.id)], &owner)
                .await
                .unwrap();
        }
        saved.entered().await;
        h.a().kill();
        saved.release();
        h.advance(Duration::from_secs(17));
        h.b().tick_sweep().await;

        let result = run.wait().await.unwrap();
        assert_eq!(result.text(), "verify the outcome");
        assert!(result.attachments().next().is_none());
        let row = h.calls(&t).await.remove(0);
        assert_eq!((row.status, row.retries), (ToolCallStatus::Unknown, 0));
        assert_eq!(started.load(Ordering::SeqCst), 1);
        assert!(
            h.questions(&t)
                .await
                .iter()
                .all(|q| q.kind != QuestionKind::Retry)
        );
        assert!(
            h.messages(&t)
                .await
                .iter()
                .all(|m| m.deliverables.is_empty() && m.attachments().next().is_none())
        );
        let requests = model.requests();
        assert!(results(&requests[1])[0].1.contains("unknown"));
    }
}

both!(approved_tools_and_toolsets_keep_each_audience_separate);
async fn approved_tools_and_toolsets_keep_each_audience_separate(backend: Backend) {
    for local in [true, false] {
        let model = ScriptedProvider::new()
            .then_call(if local { "export" } else { "files__export" }, json!({}))
            .then_text("complete");
        let agent = if local {
            let tool = Tool::builder("export")
                .description("Export a report.")
                .function(|_, _| async {
                    Ok(ToolOutput::new("ready")
                        .attachment(report())
                        .model_file(preview())
                        .with_activity(MessageId::for_server(), "progress", JsonObject::new()))
                })
                .ordered()
                .approval();
            agent("a").tool(tool)
        } else {
            let set = TestToolset::new("files", vec![toolset_tool("export", &[])]);
            set.result(
                "export",
                Ok(ToolsetOutput::new("ready")
                    .attachment(report())
                    .model_file(preview())),
            );
            agent("a").toolset(set)
        };
        let parts = Parts::new(&model)
            .agent(agent.build().unwrap())
            .data(data());
        let Some(h) = Setup::new(1).agents(parts).on(backend).await else {
            return;
        };
        let t = thread("work");
        let owner = person("minsu");
        let first = ran(
            &h,
            ask(&t, "a")
                .requested_by(&owner)
                .message(said("minsu", "make it")),
        )
        .await;
        assert!(first.attachments().next().is_none());
        let question = interrupts(&first).remove(0);
        let result = h
            .a()
            .engine
            .answer(&t, vec![Answer::approve(question.id)], &owner)
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        assert_eq!(result.text(), "complete");
        assert_eq!(
            result.attachments().cloned().collect::<Vec<_>>(),
            [report()]
        );
        let messages = h.messages(&t).await;
        let tool = &messages
            .iter()
            .find(|m| m.message.role == Role::Tool)
            .unwrap()
            .message;
        assert_eq!(tool.allowed_by, Some(AllowedBy::Approval));
        assert_eq!(tool.approved_by, Some(owner));
        assert_eq!(tool.deliverables, [report()]);
        assert_eq!(
            tool.parts,
            [
                ContentPart::Text("ready".into()),
                ContentPart::File(preview())
            ]
        );
        let requests = model.requests();
        let files: Vec<_> = requests[1]
            .parts
            .values()
            .flatten()
            .filter_map(ContentPart::as_file)
            .collect();
        assert_eq!(files, [&preview()]);
        for event in h.events(&t).await {
            assert!(!event.payload.to_string().contains("model-only"));
            if event.event_type == "TOOL_RESULT" {
                assert!(!event.payload.to_string().contains("answer-only"));
            }
        }
    }
}

both!(failed_or_unverified_outputs_commit_no_files);
async fn failed_or_unverified_outputs_commit_no_files(backend: Backend) {
    let set = TestToolset::new("files", vec![toolset_tool("broken", &[])])
        .gate(|_, _, _| PermissionDecision::Open);
    set.result(
        "broken",
        Ok(ToolsetOutput::new("server refused")
            .attachment(report())
            .model_file(preview())
            .is_error(true)),
    );
    let invalid = Tool::builder("invalid")
        .description("Try exporting.")
        .function(|_, _| async {
            Ok(ToolOutput::new("private-body")
                .attachment(report())
                .model_file(report()))
        })
        .idempotent();
    let model = ScriptedProvider::new()
        .then_call("files__broken", json!({}))
        .then_call("invalid", json!({}))
        .then_text("unavailable");
    let parts = Parts::new(&model)
        .data(data())
        .agent(agent("a").toolset(set).tool(invalid).build().unwrap());
    let Some(h) = Setup::new(1).agents(parts).on(backend).await else {
        return;
    };
    let t = thread("work");
    let result = ran(
        &h,
        ask(&t, "a")
            .requested_by(person("minsu"))
            .message(said("minsu", "make it")),
    )
    .await;
    assert_eq!(result.text(), "unavailable");
    assert!(result.attachments().next().is_none());
    let calls = h.calls(&t).await;
    assert_eq!(calls.len(), 2);
    assert!(
        calls
            .iter()
            .all(|c| c.status == ToolCallStatus::Failed && c.retries == 0)
    );
    for row in h.messages(&t).await {
        assert!(row.message.attachments().next().is_none() && row.message.deliverables.is_empty());
        assert!(!row.message.content.contains("private-"));
    }
    let requests = model.requests();
    assert_eq!(results(&requests[1])[0].1, "server refused");
    assert!(
        results(&requests[2])
            .iter()
            .any(|(_, result)| result.contains("could not be verified"))
    );
}
