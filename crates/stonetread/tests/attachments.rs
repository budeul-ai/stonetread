//! Versioned files across Run admission, model calls, publication and a change of worker.
#![allow(clippy::unwrap_used)]

mod support;

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use serde_json::json;
use stonetread::{
    ClockOffset, ContentPart, Error, FileRef, ModelProvider, RuntimeBuilder, ToolOutput,
    files::{FileContext, FilePurpose, FileStore, FileWrite},
    model::{ChatMessage, ModelError, ModelRequest, ModelStream, ModelToolContext},
    output::MessageCursor,
    prelude::*,
    testing::{Pause, Reply, ScriptedProvider},
};
use stonetread_store::testing::TestDatabase;

type Shared = Arc<dyn Store>;

fn owner() -> Author {
    Author::user("analyst")
}

#[derive(Default)]
struct Journal {
    objects: HashMap<FileRef, Vec<u8>>,
    checks: Vec<(FilePurpose, FileRef)>,
    reads: Vec<(FileContext, FileRef)>,
    save_calls: usize,
    writes: HashMap<String, FileRef>,
    lookups: Vec<String>,
    conflicting_receipt: bool,
}

#[derive(Clone, Default)]
struct Files(Arc<Mutex<Journal>>);

impl Files {
    fn upload(&self, id: &str, revision: u32) -> FileRef {
        let bytes = b"private-reading".to_vec();
        let file = FileRef::new(id, revision, "scan.png", "image/png", bytes.len() as u64).unwrap();
        self.0.lock().unwrap().objects.insert(file.clone(), bytes);
        file
    }
}

impl FileStore for Files {
    fn authorize<'a>(
        &'a self,
        cx: &'a FileContext,
        file: &'a FileRef,
    ) -> BoxFuture<'a, stonetread::Result<()>> {
        Box::pin(async move {
            let mut log = self.0.lock().unwrap();
            if cx.purpose == FilePurpose::Model {
                assert!(cx.model.as_deref().is_some_and(|key| key.contains(':')));
            }
            log.checks.push((cx.purpose, file.clone()));
            if !log.objects.contains_key(file)
                || (cx.purpose == FilePurpose::Read && cx.by != owner())
            {
                return Err(Error::invalid_argument("private host error"));
            }
            Ok(())
        })
    }

    fn read<'a>(
        &'a self,
        cx: &'a FileContext,
        file: &'a FileRef,
    ) -> BoxFuture<'a, stonetread::Result<Vec<u8>>> {
        Box::pin(async move {
            let mut log = self.0.lock().unwrap();
            log.reads.push((cx.clone(), file.clone()));
            log.objects
                .get(file)
                .cloned()
                .ok_or_else(|| Error::invalid_argument("missing edition"))
        })
    }

    fn save<'a>(
        &'a self,
        cx: &'a FileContext,
        write: FileWrite<'a>,
    ) -> BoxFuture<'a, stonetread::Result<FileRef>> {
        Box::pin(async move {
            assert_eq!(cx.purpose, FilePurpose::Save);
            assert_eq!(cx.by, owner());
            assert!(cx.tool_call_id.is_some() || cx.model.is_some());
            let mut log = self.0.lock().unwrap();
            log.save_calls += 1;
            if let Some(file) = log.writes.get(write.key) {
                if file.name == write.name
                    && file.mime_type == write.mime_type
                    && log.objects[file] == write.bytes
                {
                    return Ok(file.clone());
                }
                return Err(Error::store("conflicting write"));
            }
            let id = format!("result-{}", log.writes.len());
            let file = FileRef::new(id, 1, write.name, write.mime_type, write.bytes.len() as u64)?;
            log.writes.insert(write.key.to_owned(), file.clone());
            let mut bytes = write.bytes.to_vec();
            if log.conflicting_receipt {
                // A previous write under this key has identical metadata but different bytes.
                bytes[0] ^= 1;
            }
            log.objects.insert(file.clone(), bytes);
            // Lose the receipt of the first tool write after it committed.
            if cx.tool_call_id.is_some() && log.writes.len() == 1 {
                return Err(Error::store("lost reply"));
            }
            Ok(file)
        })
    }

    fn lookup<'a>(
        &'a self,
        _cx: &'a FileContext,
        key: &'a str,
    ) -> BoxFuture<'a, stonetread::Result<Option<FileRef>>> {
        Box::pin(async move {
            let mut log = self.0.lock().unwrap();
            log.lookups.push(key.to_owned());
            Ok(log.writes.get(key).cloned())
        })
    }
}

fn host(
    store: Shared,
    clock: &ClockOffset,
    files: &Files,
    model: &(impl ModelProvider + Clone + 'static),
    tools: Vec<Tool>,
) -> RuntimeBuilder {
    Runtime::builder()
        .store(store)
        .clock(clock.clone())
        .worker(support::test_worker())
        .file_store(files.clone())
        .model_provider(model.clone())
        .agent(
            Agent::builder("desk")
                .model(model.name())
                .tools(tools)
                .build()
                .unwrap(),
        )
}

async fn file_only_replay(store: Shared, peer: Shared, clock: ClockOffset) -> anyhow::Result<()> {
    let files = Files::default();
    let first = files.upload("first", 3);
    let second = files.upload("second", 3);
    let image = files.upload("answer", 7);
    let model = ScriptedProvider::new()
        .then_file(image.clone())
        .then_text("new turn");
    let thread = ThreadId::generate();
    let input = Message::user("")
        .id("selection")
        .author(owner())
        .attachment(first.clone())
        .attachment(second.clone());
    let request = RunRequest::new(&thread, "desk")
        .requested_by(owner())
        .run_id("transform")
        .message(input.clone());
    let rt = host(store, &clock, &files, &model, vec![]).build().await?;
    let handle = rt.run(request.clone()).await?;
    let answer = handle.wait().await?;
    assert_eq!(answer.outcome, Outcome::Succeeded);
    assert_eq!(answer.text(), "");
    assert!(answer.attachments().eq([&image]));
    let run = handle.run_ref();
    let answer_id = answer.answer().unwrap().id.clone();
    rt.shutdown().await;
    drop(handle);
    drop(rt);

    let rt = host(peer, &clock, &files, &model, vec![]).build().await?;
    assert_eq!(rt.run_handle(&run).wait().await?, answer);
    let replay = rt.run(request.clone()).await?;
    assert_eq!(replay.run_ref(), run);
    assert!(replay.wait().await?.attachments().eq([&image]));
    let page = rt.read_output_page(&thread, None, 10).await?;
    assert_eq!(page.messages.len(), 1);
    assert_eq!(page.messages[0].id, answer_id);
    assert_eq!(page.messages[0].text, "");
    assert!(page.messages[0].attachments().eq([&image]));
    let turns = rt
        .read_message_page(&thread, &owner(), MessageCursor::after(0), 10)
        .await?;
    assert_eq!(turns.messages.len(), 2);
    assert_eq!(turns.messages[0].parts, input.parts);
    assert_eq!(turns.messages[1].id, answer_id);

    // All of these editions are readable. None can replace the original selection.
    for parts in [
        vec![second.clone(), first.clone()],
        vec![files.upload("first", 4), second.clone()],
        vec![files.upload("replacement", 3), second.clone()],
        vec![],
    ] {
        let mut changed = request.clone();
        changed.messages[0].parts = parts.into_iter().map(ContentPart::File).collect();
        assert_eq!(
            rt.run(changed).await.unwrap_err().code(),
            ErrorCode::InvalidArgument
        );
    }
    let mut renamed = request.clone();
    renamed.messages[0].id = "different-message".into();
    assert!(rt.run(renamed).await.is_err());
    let other = Author::user("other");
    let mut transferred = request.requested_by(&other);
    transferred.messages[0].author = Some(other);
    assert_eq!(
        rt.run(transferred).await.unwrap_err().code(),
        ErrorCode::InvalidArgument
    );

    let next = RunRequest::new(&thread, "desk")
        .requested_by(owner())
        .message("next");
    assert_eq!(rt.run(next).await?.wait().await?.text(), "new turn");
    assert!(model.requests()[1].parts.is_empty());
    model.assert_done();
    rt.shutdown().await;
    let log = files.0.lock().unwrap();
    assert!(log.reads.iter().map(|(_, file)| file).eq([&first, &second]));
    for (cx, _) in &log.reads {
        assert_eq!(cx.purpose, FilePurpose::Model);
        assert_eq!(cx.scope, run.scope);
        assert_eq!(cx.by, owner());
        assert_eq!(cx.run_id.as_ref(), Some(&run.run_id));
        assert_eq!(cx.agent.as_ref().unwrap().as_str(), "desk");
    }
    assert!(log.checks.contains(&(FilePurpose::Admit, first)));
    assert!(log.checks.contains(&(FilePurpose::Publish, image)));
    Ok(())
}

async fn mixed_parts_after_filtering(
    store: Shared,
    peer: Shared,
    clock: ClockOffset,
) -> anyhow::Result<()> {
    use ContentPart::{File, Text};
    let files = Files::default();
    let source = files.upload("source", 8);
    let chart = files.upload("chart", 1);
    let model = ScriptedProvider::new().then(
        Reply::text("before")
            .and_file(chart.clone())
            .and_text("after"),
    );
    let thread = ThreadId::generate();
    let rt = host(store, &clock, &files, &model, vec![]).build().await?;
    rt.append(&thread, [Message::user("hidden").for_agent("someone-else")])
        .await?;
    let plain = || Message::user("leftright").author(owner());
    let middle = plain().with_parts(vec![
        Text("left".into()),
        File(source.clone()),
        Text("right".into()),
    ]);
    let handle = rt
        .run(
            RunRequest::new(&thread, "desk")
                .requested_by(owner())
                .messages([plain(), middle, plain()]),
        )
        .await?;
    let answer = handle.wait().await?;
    assert_eq!(answer.text(), "beforeafter");
    let expected = vec![Text("before".into()), File(chart), Text("after".into())];
    assert_eq!(answer.answer().unwrap().parts, expected);
    let sent = &model.requests()[0];
    let matching: Vec<_> = sent
        .request
        .messages
        .iter()
        .enumerate()
        .filter(|(_, msg)| msg.text().ends_with("leftright"))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(matching.len(), 3);
    assert_eq!(sent.parts.len(), 1);
    let (&index, parts) = sent.parts.first_key_value().unwrap();
    assert_eq!(index, matching[1]);
    assert!(
        matches!(parts.as_slice(), [.., Text(before), File(file), Text(after)]
        if before.ends_with("left") && *file == source && after == "right")
    );
    model.assert_done();
    rt.shutdown().await;
    let rt = host(peer, &clock, &files, &model, vec![]).build().await?;
    let page = rt.read_output_page(&thread, None, 10).await?;
    assert_eq!(page.messages[0].parts, expected);
    let file = page.messages[0].attachments().next().unwrap();
    let other = Author::user("other");
    assert!(rt.read_file(&thread, &other, file).await.is_err());
    assert!(
        rt.read_message_page(&thread, &other, MessageCursor::after(0), 10)
            .await
            .is_err()
    );
    assert_eq!(
        rt.read_file(&thread, &owner(), file).await?,
        b"private-reading"
    );
    let rooms = [ThreadId::from("missing"), thread.clone()];
    assert_eq!(
        rt.latest_message_pages(&rooms, &owner()).await?[1].messages[0].parts,
        expected
    );
    assert!(rt.latest_message_pages(&rooms, &other).await.is_err());
    files.0.lock().unwrap().objects.remove(file);
    assert!(rt.latest_message_pages(&rooms, &owner()).await.is_err());
    assert!(rt.read_file(&thread, &owner(), file).await.is_err());
    assert!(
        rt.read_message_page(&thread, &owner(), MessageCursor::after(0), 10)
            .await
            .is_err()
    );
    assert_eq!(files.0.lock().unwrap().reads.len(), 2);
    rt.shutdown().await;
    Ok(())
}

async fn uncommitted_files_stay_private(
    store: Shared,
    peer: Shared,
    clock: ClockOffset,
) -> anyhow::Result<()> {
    let files = Files::default();
    let unfinished = files.upload("unfinished", 1);
    let revoked = files.upload("revoked", 1);
    let model = ScriptedProvider::new()
        .then(Reply::file(unfinished).ends_early(1))
        .then_file(revoked.clone())
        .then(Reply::file(files.upload("mixed", 1)).and_call("export", serde_json::json!({})));
    let rt = host(store, &clock, &files, &model, vec![export()])
        .build()
        .await?;
    files.0.lock().unwrap().objects.remove(&revoked);
    for id in ["unfinished", "revoked", "mixed"] {
        let thread = ThreadId::from(id);
        let handle = rt
            .run(
                RunRequest::new(&thread, "desk")
                    .requested_by(owner())
                    .message("draw"),
            )
            .await?;
        let result = handle.wait().await?;
        assert!(matches!(result.outcome, Outcome::Failed(_)), "{result:?}");
        assert!(result.attachments().next().is_none());
        assert_eq!(
            rt.read_output_page(&thread, None, 10).await?.messages.len(),
            0
        );
        let events = peer.events(&handle.scope, 0, None, 100).await?;
        assert!(!format!("{events:?}").contains("scan.png"));
    }
    assert!(
        files
            .0
            .lock()
            .unwrap()
            .checks
            .contains(&(FilePurpose::Publish, revoked))
    );
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}

async fn revoked_during_approval(
    store: Shared,
    peer: Shared,
    clock: ClockOffset,
) -> anyhow::Result<()> {
    let files = Files::default();
    let old = files.upload("old", 2);
    let model = ScriptedProvider::new().then_call("review", json!({}));
    let worker = |store| {
        host(
            store,
            &clock,
            &files,
            &model,
            vec![support::approval_tool("review")],
        )
    };
    let thread = ThreadId::generate();
    let rt = worker(store).build().await?;
    let run = rt
        .run(
            RunRequest::new(&thread, "desk")
                .requested_by(owner())
                .message(
                    Message::user("inspect")
                        .author(owner())
                        .attachment(old.clone()),
                ),
        )
        .await?;
    let question = run.wait().await?.pending_questions.remove(0);
    let original = run.run_ref();
    rt.shutdown().await;

    {
        let mut log = files.0.lock().unwrap();
        log.objects.remove(&old);
        log.checks.clear();
    }
    let replacement = files.upload("new", old.revision);
    assert_eq!(replacement.name, old.name);

    let rt = worker(peer).build().await?;
    let resumed = rt
        .run_handle(&original)
        .answer([Answer::approve(question.id)], &owner())
        .await?;
    let result = resumed.wait().await?;
    assert!(matches!(result.outcome, Outcome::Failed(_)), "{result:?}");
    assert!(!format!("{result:?}").contains("private host error"));
    assert_eq!(
        rt.read_output_page(&thread, None, 10).await?.messages.len(),
        0
    );
    model.assert_done();
    rt.shutdown().await;
    let log = files.0.lock().unwrap();
    assert!(log.checks.contains(&(FilePurpose::Model, old.clone())));
    assert!(log.reads.iter().map(|(_, file)| file).eq([&old]));
    Ok(())
}

fn export() -> Tool {
    Tool::builder("export")
        .description("Make a report and a private preview.")
        .input_schema(json!({"type":"object"}))
        .function(|cx, _| async move {
            let report = cx
                .save_artifact("report.csv", "text/csv", b"private-reading".to_vec())
                .await?;
            let preview = cx
                .save_artifact("preview.png", "image/png", b"private-chart".to_vec())
                .await?;
            Ok(ToolOutput::new("available")
                .attachment(report)
                .model_file(preview))
        })
}

async fn conflicting_save_receipt(
    store: Shared,
    peer: Shared,
    clock: ClockOffset,
) -> anyhow::Result<()> {
    let files = Files::default();
    files.0.lock().unwrap().conflicting_receipt = true;
    let model = ScriptedProvider::new()
        .then_call("export", json!({}))
        .then_text("unavailable");
    let thread = ThreadId::generate();
    let rt = host(store, &clock, &files, &model, vec![export()])
        .build()
        .await?;
    let request = RunRequest::new(&thread, "desk")
        .requested_by(owner())
        .message("export");
    let result = rt.run(request).await?.wait().await?;
    assert_eq!(result.text(), "unavailable");
    assert!(result.attachments().next().is_none());
    let calls = peer
        .tool_calls(&stonetread::store::ToolCallQuery::new(&thread))
        .await?;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].status, ToolCallStatus::Failed);
    assert_eq!(calls[0].retries, 0);
    assert!(model.requests()[1].parts.is_empty());
    model.assert_done();
    rt.shutdown().await;

    let log = files.0.lock().unwrap();
    assert_eq!(log.save_calls, 1);
    assert_eq!(log.writes.len(), 1);
    assert_eq!(log.lookups.len(), 1);
    let original = &log.writes[&log.lookups[0]];
    assert_eq!(original.name, "report.csv");
    assert_eq!(log.reads.len(), 1);
    assert_eq!(log.reads[0].0.purpose, FilePurpose::Save);
    assert_eq!(&log.reads[0].1, original);
    assert!(
        log.checks
            .iter()
            .all(|(purpose, _)| *purpose == FilePurpose::Save)
    );
    Ok(())
}

async fn handoff_after_save(store: Shared, peer: Shared, clock: ClockOffset) -> anyhow::Result<()> {
    let files = Files::default();
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then_call("export", json!({}))
        .then(Reply::text("abandoned").pause_after(0, pause.clone()))
        .then_text("ready");
    let worker = |store| host(store, &clock, &files, &model, vec![export()]).manual_ticks();
    let first = worker(store).build().await?;
    let second = worker(peer.clone()).build().await?;
    let thread = ThreadId::generate();
    let handle = first
        .run(
            RunRequest::new(&thread, "desk")
                .requested_by(owner())
                .message("export"),
        )
        .await?;
    pause.entered().await;
    first.test_control().tick_flush().await;
    assert_eq!(
        second
            .read_output_page(&thread, None, 10)
            .await?
            .messages
            .len(),
        0
    );
    first.test_control().kill().await;
    pause.release();
    clock.advance(Duration::from_secs(17));
    second.test_control().tick_sweep().await;
    let result = second.run_handle(&handle.run_ref()).wait().await?;
    assert_eq!(result.text(), "ready");
    let page = second.read_output_page(&thread, None, 10).await?;
    assert_eq!(page.messages.len(), 1);
    let events = peer.events(&handle.scope, 0, None, 100).await?;
    let history = second.stored_messages(&thread).await?;
    let stored = format!("{events:?}{history:?}");
    for secret in [
        "private-reading",
        "private-chart",
        "cHJpdmF0ZS1yZWFkaW5n",
        "cHJpdmF0ZS1jaGFydA==",
    ] {
        assert!(!stored.contains(secret));
    }
    model.assert_done();
    second.shutdown().await;

    let log = files.0.lock().unwrap();
    assert_eq!(log.save_calls, 2);
    assert_eq!(log.writes.len(), 2);
    assert_eq!(log.lookups.len(), 1);
    let report = &log.writes[&log.lookups[0]];
    assert_eq!(report.name, "report.csv");
    let preview = log
        .writes
        .values()
        .find(|file| file.name == "preview.png")
        .unwrap();
    assert!(result.attachments().eq([report]));
    assert!(page.messages[0].attachments().eq([report]));
    assert_eq!(
        log.reads
            .iter()
            .map(|(cx, file)| (cx.purpose, file))
            .collect::<Vec<_>>(),
        [
            (FilePurpose::Save, report),
            (FilePurpose::Model, preview),
            (FilePurpose::Model, preview)
        ]
    );
    for request in &model.requests()[1..] {
        assert_eq!(request.parts.len(), 1);
        let (&index, parts) = request.parts.first_key_value().unwrap();
        assert!(matches!(
            request.request.messages[index],
            ChatMessage::Tool { .. }
        ));
        assert!(parts.iter().filter_map(ContentPart::as_file).eq([preview]));
    }
    Ok(())
}

/// Save in the provider itself, before its first file event reaches the worker.
#[derive(Clone, Default)]
struct Generator {
    retained: Arc<Mutex<Option<ModelToolContext>>>,
    unselected: Option<FileRef>,
    calls: Arc<AtomicUsize>,
    interrupt: Option<Pause>,
}

impl ModelProvider for Generator {
    fn name(&self) -> &'static str {
        "generator"
    }

    fn supports_files(&self, _: &str) -> bool {
        true
    }

    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        self.stream_with_tools(request, ModelToolContext::new())
    }

    fn stream_with_tools(
        &self,
        request: ModelRequest,
        cx: ModelToolContext,
    ) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        Box::pin(async move {
            if self.calls.fetch_add(1, Ordering::SeqCst) != 0 {
                return Err(ModelError::Other("generation repeated".into()));
            }
            *self.retained.lock().unwrap() = Some(cx.clone());
            if let Some(other) = &self.unselected {
                let mut changed = cx.clone();
                changed
                    .parts
                    .insert(0, vec![ContentPart::File(other.clone())]);
                assert!(changed.read_file(other).await.is_err());
            }
            if self.interrupt.is_none() {
                cx.guard_file_output().await?;
            }
            let save = |data: &[u8]| cx.save_file(0, "chart.png", "image/png", data.to_vec());
            let file = save(b"private-chart").await?;
            let reply = if let Some(pause) = &self.interrupt {
                Reply::file(file).pause_after(0, pause.clone())
            } else {
                // One generation, one position. A repeated acknowledgement can
                // recover the same edition, but even a one-byte change must fail.
                assert_eq!(save(b"private-chart").await?, file);
                assert!(save(b"private-charT").await.is_err());
                Reply::file(file)
            };
            ScriptedProvider::new().then(reply).stream(request).await
        })
    }
}

async fn interrupted_generation(
    store: Shared,
    peer: Shared,
    clock: ClockOffset,
) -> anyhow::Result<()> {
    let files = Files::default();
    let pause = Pause::new();
    let generator = Generator {
        interrupt: Some(pause.clone()),
        ..Generator::default()
    };
    let worker = |store| host(store, &clock, &files, &generator, vec![]).manual_ticks();
    let first = worker(store).build().await?;
    let second = worker(peer.clone()).build().await?;
    let thread = ThreadId::generate();
    let request = RunRequest::new(&thread, "desk")
        .run_id("chart")
        .requested_by(owner())
        .message("draw");
    let handle = first.run(request.clone()).await?;
    tokio::select! {
        () = pause.entered() => {},
        result = handle.wait() => anyhow::bail!("worker finished before saving: {result:?}"),
    }
    assert_eq!(files.0.lock().unwrap().save_calls, 1);
    first.test_control().kill().await;
    pause.release();
    clock.advance(Duration::from_secs(17));
    second.test_control().tick_sweep().await;

    let result = second.run_handle(&handle.run_ref()).wait().await?;
    let held = generator.retained.lock().unwrap().take().unwrap();
    assert!(
        held.save_file(1, "late.png", "image/png", vec![1])
            .await
            .is_err()
    );
    let Outcome::Failed(error) = &result.outcome else {
        anyhow::bail!(
            "expected an interrupted generation, got {:?}",
            result.outcome
        );
    };
    assert_eq!(error.code(), ErrorCode::ModelFailed);
    assert!(error.message().contains("interrupted"), "{error}");
    assert!(result.attachments().next().is_none());
    assert_eq!(
        second.run(request).await?.current_status().await?,
        RunStatus::Failed
    );
    assert_eq!(
        second
            .read_output_page(&thread, None, 10)
            .await?
            .messages
            .len(),
        0
    );
    let public = second
        .read_message_page(&thread, &owner(), MessageCursor::after(0), 10)
        .await?;
    assert_eq!(public.messages.len(), 1);
    assert_eq!(public.messages[0].content, "draw");
    let events = peer.events(&handle.scope, 0, None, 100).await?;
    assert!(!format!("{events:?}").contains("chart.png"));
    second.shutdown().await;
    assert_eq!(generator.calls.load(Ordering::SeqCst), 1);
    assert_eq!(files.0.lock().unwrap().save_calls, 1);
    Ok(())
}

async fn generation_receipt(store: Shared, peer: Shared, clock: ClockOffset) -> anyhow::Result<()> {
    let files = Files::default();
    let input = files.upload("selected", 1);
    let generator = Generator {
        unselected: Some(files.upload("other", 1)),
        ..Generator::default()
    };
    let rt = host(store, &clock, &files, &generator, vec![])
        .build()
        .await?;
    let thread = ThreadId::generate();
    let request = RunRequest::new(&thread, "desk")
        .run_id("chart")
        .requested_by(owner())
        .message(
            Message::user("draw")
                .author(owner())
                .attachment(input.clone()),
        );
    let result = rt.run(request.clone()).await?.wait().await?;
    assert_eq!(result.outcome, Outcome::Succeeded);
    let mut held = generator.retained.lock().unwrap().take().unwrap();
    assert!(held.bind_file_call().is_none());
    assert!(held.read_file(&input).await.is_err());
    assert!(held.guard_file_output().await.is_err());
    rt.shutdown().await;
    let restored = host(peer, &clock, &files, &generator, vec![])
        .build()
        .await?;
    let replay = restored.run(request).await?.wait().await?;
    let page = restored.read_output_page(&thread, None, 10).await?;
    assert_eq!(page.messages.len(), 1);
    assert_eq!(generator.calls.load(Ordering::SeqCst), 1);
    restored.shutdown().await;
    let log = files.0.lock().unwrap();
    assert_eq!(log.writes.len(), 1);
    let file = log.writes.values().next().unwrap();
    assert_eq!(log.objects[file], b"private-chart");
    assert!(result.attachments().eq([file]));
    assert!(replay.attachments().eq([file]));
    assert!(page.messages[0].attachments().eq([file]));
    Ok(())
}

macro_rules! both {
    ($($case:ident),* $(,)?) => {$(
        mod $case {
            use super::*;

            #[tokio::test]
            async fn memory() -> anyhow::Result<()> {
                let clock = ClockOffset::new();
                let store = Arc::new(MemoryStore::with_clock(clock.clone()));
                tokio::time::timeout(Duration::from_secs(20), Box::pin(super::$case(store.clone(), store, clock))).await?
            }

            #[tokio::test]
            #[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
            async fn mysql() -> anyhow::Result<()> {
                let Some(db) = TestDatabase::create("st_attachments").await else { return Ok(()); };
                let case = super::$case(Arc::new(db.store()), Arc::new(db.second_store().await), db.clock().clone());
                tokio::time::timeout(Duration::from_secs(60), Box::pin(case)).await?
            }
        }
    )*};
}

both!(
    file_only_replay,
    mixed_parts_after_filtering,
    uncommitted_files_stay_private,
    revoked_during_approval,
    conflicting_save_receipt,
    handoff_after_save,
    interrupted_generation,
    generation_receipt
);
