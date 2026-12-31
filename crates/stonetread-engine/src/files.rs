//! Check host policy at admission, delegation and disclosure. No grant is
//! persisted in a file reference, including when a handle is reattached.
use crate::run_loop::{Exit, Live, Window, hooked, read};
use crate::{Engine, engine::Inner};
use futures::FutureExt;
use std::collections::{BTreeMap, HashSet};
use std::{panic::AssertUnwindSafe, sync::Arc};
use stonetread_core::{
    AgentKey, Author, Error, ExecutionScope, FilePurpose, FileRef, Message, Result, ThreadId,
    files::{FileContext, FileStore, read_checked},
};
use stonetread_core::{
    ChatMessage, ContentPart, ModelRequest, RunId, RunRef, ToolCallId, ToolCallStatus,
    model::ModelToolContext,
};

pub(crate) fn registered(
    data: &stonetread_core::DataMap,
) -> Option<std::sync::Weak<dyn FileStore>> {
    data.get::<Arc<dyn FileStore>>().map(Arc::downgrade)
}

fn denied() -> Error {
    Error::invalid_argument("file unavailable or access denied")
}

fn store(inner: &Inner) -> Result<Arc<dyn FileStore>> {
    inner.open()?;
    inner
        .files
        .as_ref()
        .and_then(std::sync::Weak::upgrade)
        .ok_or_else(denied)
}

async fn checked<T>(inner: &Inner, call: impl Future<Output = Result<T>>) -> Result<T> {
    let hook = AssertUnwindSafe(call).catch_unwind();
    let answer = if let Some(timeout) = inner.settings.limits.hook_timeout {
        tokio::time::timeout(timeout, hook)
            .await
            .map_err(|_| denied())?
    } else {
        hook.await
    };
    inner.open()?;
    answer.map_err(|_| denied())?.map_err(|_| denied())
}

pub(crate) async fn check(inner: &Inner, cx: &FileContext, files: &[FileRef]) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    stonetread_core::validate_files(files)?;
    let store = store(inner)?;
    checked(inner, async {
        for file in files {
            store.authorize(cx, file).await?;
        }
        Ok(())
    })
    .await
}

pub(crate) async fn admit(
    inner: &Inner,
    scope: &ExecutionScope,
    by: Option<&Author>,
    agent: Option<&AgentKey>,
    messages: &[Message],
) -> Result<()> {
    for message in messages {
        if message.attachments().next().is_none() {
            continue;
        }
        let author = by.or(message.author.as_ref()).ok_or_else(denied)?;
        author.validate()?;
        if message
            .author
            .as_ref()
            .is_some_and(|a| a.id() != author.id())
        {
            return Err(denied());
        }
        let cx = FileContext::new(scope, author, agent, FilePurpose::Admit);
        check(
            inner,
            &cx,
            &message.attachments().cloned().collect::<Vec<_>>(),
        )
        .await?;
    }
    Ok(())
}

impl Engine {
    #[must_use]
    pub fn has_file_store(&self) -> bool {
        self.inner.files.is_some()
    }

    /// Host-resolved, immutable AG-UI selection. Never implicitly fetch a URL.
    pub async fn resolve_file(
        &self,
        scope: &ExecutionScope,
        by: &Author,
        agent: Option<&AgentKey>,
        id: &str,
    ) -> Result<FileRef> {
        scope.validate_conversation()?;
        by.validate()?;
        FileRef::validate_id(id)?;
        if let Some(agent) = agent {
            agent.validate()?;
        }
        let store = store(&self.inner)?;
        let cx = FileContext::new(scope, by, agent, FilePurpose::Admit);
        checked(&self.inner, async {
            let file = store.resolve(&cx, id).await?;
            file.validate()?;
            store.authorize(&cx, &file).await?;
            Ok(file)
        })
        .await
    }

    /// The caller checks thread membership. The store must check this exact edition.
    pub async fn read_file(
        &self,
        thread: &ThreadId,
        by: &Author,
        file: &FileRef,
    ) -> Result<Vec<u8>> {
        thread.validate()?;
        by.validate()?;
        let store = store(&self.inner)?;
        let scope = ExecutionScope::from(thread);
        let cx = FileContext::new(&scope, by, None, FilePurpose::Read);
        crate::visibility::ensure_thread(self.inner.store.as_ref(), thread).await?;
        let bytes = checked(&self.inner, read_checked(store.as_ref(), &cx, file)).await?;
        crate::visibility::ensure_thread(self.inner.store.as_ref(), thread).await?;
        Ok(bytes)
    }

    /// Recheck metadata before disclosing a conversation page to its reader.
    pub async fn check_file_access(
        &self,
        thread: &ThreadId,
        by: &Author,
        files: &[FileRef],
    ) -> Result<()> {
        let cx = FileContext::new(&ExecutionScope::from(thread), by, None, FilePurpose::Read);
        check(&self.inner, &cx, files).await
    }
}

pub(crate) type Parts = BTreeMap<usize, Vec<ContentPart>>;

// A steering turn can start a new run in this private root. Restore only its
// own original selection, never files from a different task on a reused child
// journal. Re-authorize the immutable editions at each read as usual.
pub(crate) async fn restore_root(
    live: &mut Live,
    messages: &[stonetread_core::StoredMessage],
) -> std::result::Result<(), Exit> {
    let row = &live.owned.record;
    let Some(link) = &row.request.team else {
        return Ok(());
    };
    if link.task != link.root
        || row.run_id.as_str() == link.instance
        || !row.request.file_inputs.is_empty()
        || !messages
            .iter()
            .any(|m| m.role == stonetread_core::Role::User && m.attachments().next().is_some())
    {
        return Ok(());
    }
    let key = RunRef::new(&row.scope, &link.instance);
    let first = read(|| live.store().run(&key))
        .await?
        .filter(|first| {
            first.run_ref() == key
                && first.request.team.as_ref() == Some(link)
                && first.agent == row.agent
                && first.requested_by == row.requested_by
                && first.request.agent_instance == row.request.agent_instance
        })
        .ok_or_else(|| Exit::Failed(denied()))?;
    live.owned.record.request.file_inputs = first.request.file_inputs;
    Ok(())
}

// Follow only the active approval chain. A different task can use the same
// agent and journal, but never inherits this call's files.
pub(crate) async fn chain(live: &Live) -> std::result::Result<HashSet<RunId>, Exit> {
    let record = &live.owned.record;
    let mut ids = HashSet::from([record.run_id.clone()]);
    let mut parent = record.continues.clone();
    while let Some(id) = parent {
        if !ids.insert(id.clone()) {
            return Err(Exit::Failed(denied()));
        }
        let key = RunRef::new(&record.scope, id);
        let row = read(|| live.store().run(&key))
            .await?
            .ok_or_else(|| Exit::Failed(denied()))?;
        if row.run_ref() != key
            || row.agent != record.agent
            || row.request.team != record.request.team
            || row.requested_by.as_ref().map(Author::id)
                != record.requested_by.as_ref().map(Author::id)
        {
            return Err(Exit::Failed(denied()));
        }
        parent = row.continues;
    }
    Ok(ids)
}

// Only a tool result retained by the existing history/permission filters
// can feed the next call or propose files for the final answer.
async fn tools(
    live: &Live,
    window: &Window,
    request: &ModelRequest,
    parts: &mut Parts,
) -> std::result::Result<Vec<FileRef>, Exit> {
    let mut files = Vec::new();
    if !window
        .results
        .values()
        .any(|row| !row.parts.is_empty() || !row.deliverables.is_empty())
    {
        return Ok(files);
    }
    let ids = chain(live).await?;
    for (index, message) in request.messages.iter().enumerate() {
        let ChatMessage::Tool {
            tool_call_id,
            framework: None,
            ..
        } = message
        else {
            continue;
        };
        let call_id = ToolCallId::from(tool_call_id.as_str());
        let Some(call) = window.calls.get(&call_id) else {
            continue;
        };
        if !ids.contains(&call.run_id) || call.status != ToolCallStatus::Succeeded {
            continue;
        }
        let Some(row) = call.result_seq.and_then(|seq| window.results.get(&seq)) else {
            continue;
        };
        if row.incomplete
            || row.tool_call_id.as_ref() != Some(&call_id)
            || !row.run_id.as_ref().is_some_and(|run| ids.contains(run))
        {
            continue;
        }
        row.validate_parts().map_err(Exit::Failed)?;
        if row.attachments().next().is_some()
            && request.messages[index + 1..]
                .iter()
                .all(|m| matches!(m, ChatMessage::Tool { .. }))
        {
            parts.insert(index, row.parts.clone());
        }
        files.extend(row.deliverables.iter().cloned());
        stonetread_core::validate_files(&files).map_err(Exit::Failed)?;
    }
    Ok(files)
}

fn live_context(live: &Live, purpose: FilePurpose) -> std::result::Result<FileContext, Exit> {
    let start = live.model_start();
    let mut cx = FileContext::new(
        start.scope(),
        start.requested_by().ok_or_else(|| Exit::Failed(denied()))?,
        Some(start.agent()),
        purpose,
    );
    cx.team = start.team().cloned();
    cx.run_id = Some(start.run_id().clone());
    cx.model = Some(live.snapshot.model.clone());
    Ok(cx)
}

async fn check_live(
    live: &Live,
    purpose: FilePurpose,
    files: &[FileRef],
) -> std::result::Result<(), Exit> {
    if files.is_empty() {
        return Ok(());
    }
    let cx = live_context(live, purpose)?;
    let inner = live.owned.engine.upgrade().ok_or(Exit::Lost)?;
    hooked(&live.owned.signals, check(&inner, &cx, files))
        .await?
        .map_err(Exit::Failed)
}

pub(crate) async fn prepare(
    live: &Live,
    window: &Window,
    request: &ModelRequest,
    mut context: ModelToolContext,
    parts: &mut Parts,
    call: u64,
) -> std::result::Result<(ModelToolContext, Vec<FileRef>), Exit> {
    if parts.len() != live.owned.record.request.file_inputs.len() {
        return Err(Exit::Failed(denied()));
    }
    let deliverables = tools(live, window, request, parts).await?;
    if !parts.is_empty() {
        if !live.model().provider.supports_files(&request.model) {
            return Err(Exit::Failed(Error::invalid_argument(
                "the provider does not accept file inputs",
            )));
        }
        let inputs: Vec<_> = parts
            .values()
            .flatten()
            .filter_map(ContentPart::as_file)
            .cloned()
            .collect();
        check_live(live, FilePurpose::Model, &inputs).await?;
        context.parts = std::mem::take(parts);
    }
    if let Some(store) = live.parts.data.get::<Arc<dyn FileStore>>() {
        context = context.with_files(store.clone(), &live.snapshot.model, call);
        let port = live.owned.port.clone();
        context.set_file_guard(Box::pin(async move { mark_output(&port, None).await }));
    }
    Ok((context, deliverables))
}

pub(crate) async fn complete(
    live: &Live,
    answer: &mut Message,
    deliverables: Vec<FileRef>,
) -> std::result::Result<(), Exit> {
    if answer.tool_calls.is_empty() {
        for file in deliverables {
            answer.push_attachment(file);
        }
    }
    if answer.parts.is_empty() {
        return Ok(());
    }
    answer.validate_parts().map_err(Exit::Failed)?;
    let files: Vec<_> = answer.attachments().cloned().collect();
    check_live(live, FilePurpose::Publish, &files).await
}

// A private, non-context marker precedes any output write outside the run
// transaction. Its fence is checked by the same writer as a regular step.
// A taker may recover a committed result but must never regenerate a file
// when there is only an intent. No file IDs or bytes go into this marker.
const OUTPUT_INTENT: &str = "stonetread.fileIntent";
pub(crate) async fn mark_output(
    port: &crate::writer::RunPort,
    tool: Option<&ToolCallId>,
) -> Result<()> {
    let marker = Message::system("")
        .id(stonetread_core::MessageId::for_server())
        .visible(false)
        .in_context(false)
        .metadata(
            OUTPUT_INTENT,
            serde_json::json!(tool.map(ToolCallId::as_str)),
        );
    port.commit_step(stonetread_core::StepWrite {
        messages: vec![marker],
        tool_calls: vec![],
        events: vec![],
        model_call: None,
    })
    .await
    .map_err(|_| denied())
}

fn intent(row: &stonetread_core::StoredMessage) -> Option<&serde_json::Value> {
    (row.run_id.is_some()
        && !row.visible
        && !row.in_context
        && row.role == stonetread_core::Role::System
        && row.id.is_server_reserved())
    .then(|| row.metadata.get(OUTPUT_INTENT))
    .flatten()
}

pub(crate) async fn tool_write_started(
    live: &Live,
    id: &ToolCallId,
) -> std::result::Result<bool, Exit> {
    let query = stonetread_core::MessageQuery::new(&live.owned.record.scope)
        .roles([stonetread_core::Role::System]);
    Ok(read(|| live.store().messages(&query))
        .await?
        .iter()
        .any(|row| intent(row).and_then(serde_json::Value::as_str) == Some(id.as_str())))
}

pub(crate) fn check_generation(
    messages: &[stonetread_core::StoredMessage],
) -> std::result::Result<(), Exit> {
    for row in messages.iter().rev() {
        if row.incomplete {
            continue;
        }
        if row.role == stonetread_core::Role::Assistant {
            break;
        }
        if intent(row).is_some_and(serde_json::Value::is_null) {
            return Err(Exit::Failed(Error::new(
                stonetread_core::ErrorCode::ModelFailed,
                "file generation was interrupted before its result was confirmed",
            )));
        }
    }
    Ok(())
}
