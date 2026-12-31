//! Host-owned file storage and authorization. References carry no authority.
use crate::{
    AgentKey, Author, Error, ExecutionScope, FileRef, MAX_FILE_BYTES, MAX_FILE_COUNT, Result,
    RunId, TeamLink, ToolCallId, ToolContext, ToolError, ToolResult,
    model::{ModelError, ModelToolContext},
};
use futures::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Weak, atomic::Ordering};

/// The operation being authorized. The host must check the exact edition and scope.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum FilePurpose {
    /// Pin a user's selection.
    Admit,
    /// Give an explicitly selected agent access.
    Delegate,
    /// Send to the selected model.
    Model,
    /// Write a private result.
    Save,
    /// Include a file in a reply.
    Publish,
    /// Read an existing result, including downloads.
    Read,
}

/// Authenticated execution context. Never derived from model text or tool arguments.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct FileContext {
    pub scope: ExecutionScope,
    pub by: Author,
    pub agent: Option<AgentKey>,
    pub purpose: FilePurpose,
    pub run_id: Option<RunId>,
    pub team: Option<TeamLink>,
    pub tool_call_id: Option<ToolCallId>,
    pub model: Option<String>,
}

impl FileContext {
    #[doc(hidden)]
    #[must_use]
    pub fn new(
        scope: &ExecutionScope,
        by: &Author,
        agent: Option<&AgentKey>,
        purpose: FilePurpose,
    ) -> Self {
        Self {
            scope: scope.clone(),
            by: by.clone(),
            agent: agent.cloned(),
            purpose,
            run_id: None,
            team: None,
            tool_call_id: None,
            model: None,
        }
    }
    fn tool(tool: &ToolContext, purpose: FilePurpose) -> ToolResult<Self> {
        let by = tool.requested_by().ok_or_else(tool_error)?;
        let mut context = Self::new(tool.scope(), by, Some(tool.agent()), purpose);
        context.tool_call_id = Some(tool.tool_call_id().clone());
        context.run_id = Some(tool.run_id().clone());
        context.team = tool.team().cloned();
        context.model.clone_from(&tool.parts.model);
        Ok(context)
    }
    fn output_key(&self, call: u64, index: u32) -> Result<String> {
        if index as usize >= MAX_FILE_COUNT {
            return Err(denied());
        }
        // The run carrying a previously approved tool may change. Its original
        // call ID and execution scope do not. Model call numbers are per run.
        let run = self.tool_call_id.is_none().then_some(&self.run_id);
        let identity = serde_json::to_vec(&(
            "file-v1",
            &self.scope,
            self.by.id(),
            &self.agent,
            run,
            &self.tool_call_id,
            call,
            index,
        ))
        .map_err(|_| denied())?;
        Ok(hex::encode(Sha256::digest(identity)))
    }
}

/// A private write. Keep the key and immutable edition together, including
/// when the caller is cancelled after the storage operation takes effect.
#[derive(Clone, Copy)]
#[non_exhaustive]
pub struct FileWrite<'a> {
    pub key: &'a str,
    pub name: &'a str,
    pub mime_type: &'a str,
    pub bytes: &'a [u8],
}

/// A provider-scoped reference, valid only for import using a trusted host client.
/// No field of this value is a URL to fetch or a path to open.
#[derive(Clone, Copy)]
#[non_exhaustive]
pub struct ProviderFile<'a> {
    pub key: &'a str,
    pub provider: &'a str,
    pub id: &'a str,
    pub container_id: Option<&'a str>,
    pub name: &'a str,
}

/// The host authenticates the principal, checks the destination and opens
/// only the exact immutable edition. No callback grants future access.
/// Writes must deduplicate by key and reject different data under the same
/// key. An error after a write is reconciled by lookup, never an automatic
/// second write. Do not put credentials or raw bytes in file references.
pub trait FileStore: Send + Sync + 'static {
    fn authorize<'a>(&'a self, cx: &'a FileContext, file: &'a FileRef)
    -> BoxFuture<'a, Result<()>>;
    fn read<'a>(&'a self, cx: &'a FileContext, file: &'a FileRef)
    -> BoxFuture<'a, Result<Vec<u8>>>;
    /// Resolve an opaque application ID from the UI, never an arbitrary URL.
    fn resolve<'a>(&'a self, _cx: &'a FileContext, _id: &'a str) -> BoxFuture<'a, Result<FileRef>> {
        Box::pin(async { Err(denied()) })
    }
    fn save<'a>(
        &'a self,
        _cx: &'a FileContext,
        _write: FileWrite<'a>,
    ) -> BoxFuture<'a, Result<FileRef>> {
        Box::pin(async { Err(denied()) })
    }
    fn import<'a>(
        &'a self,
        _cx: &'a FileContext,
        _source: ProviderFile<'a>,
    ) -> BoxFuture<'a, Result<FileRef>> {
        Box::pin(async { Err(denied()) })
    }
    /// Return a confirmed write only when it matches this attempt's full
    /// metadata and bytes. An unavailable or ambiguous receipt is an error.
    fn lookup<'a>(
        &'a self,
        _cx: &'a FileContext,
        _key: &'a str,
    ) -> BoxFuture<'a, Result<Option<FileRef>>> {
        Box::pin(async { Ok(None) })
    }
}

fn denied() -> Error {
    Error::invalid_argument("file unavailable or access denied")
}
fn tool_error() -> ToolError {
    ToolError::new("file unavailable or access denied")
}
fn model_error() -> ModelError {
    ModelError::Other("file unavailable or access denied".into())
}

#[doc(hidden)]
pub async fn read_checked(
    store: &dyn FileStore,
    cx: &FileContext,
    file: &FileRef,
) -> Result<Vec<u8>> {
    file.validate()?;
    store.authorize(cx, file).await.map_err(|_| denied())?;
    let bytes = store.read(cx, file).await.map_err(|_| denied())?;
    if bytes.len() as u64 != file.size {
        return Err(denied());
    }
    store.authorize(cx, file).await.map_err(|_| denied())?;
    Ok(bytes)
}

async fn save(store: &dyn FileStore, cx: &FileContext, write: FileWrite<'_>) -> Result<FileRef> {
    FileRef::validate_metadata(write.name, write.mime_type)?;
    if write.bytes.len() > MAX_FILE_BYTES {
        return Err(denied());
    }
    let file = if let Ok(file) = store.save(cx, write).await {
        file
    } else {
        let file = store
            .lookup(cx, write.key)
            .await
            .map_err(|_| denied())?
            .ok_or_else(denied)?;
        // Receipt keys alone do not distinguish a lost acknowledgement
        // from a conflicting write of the same length.
        if read_checked(store, cx, &file).await? != write.bytes {
            return Err(denied());
        }
        file
    };
    file.validate()?;
    if file.name != write.name
        || file.mime_type != write.mime_type
        || file.size != write.bytes.len() as u64
    {
        return Err(denied());
    }
    store.authorize(cx, &file).await.map_err(|_| denied())?;
    Ok(file)
}

impl ToolContext {
    /// Whether this runtime has an application file store.
    #[must_use]
    pub fn files_enabled(&self) -> bool {
        self.try_data::<Arc<dyn FileStore>>().is_some()
    }
    /// Store a private tool result. Select its audience separately on the output.
    pub async fn save_artifact(
        &self,
        name: &str,
        mime_type: &str,
        bytes: Vec<u8>,
    ) -> ToolResult<FileRef> {
        let store = self
            .try_data::<Arc<dyn FileStore>>()
            .ok_or_else(tool_error)?;
        self.recheck_grant().await?;
        let cx = FileContext::tool(self, FilePurpose::Save)?;
        let index = self.file_index.fetch_add(1, Ordering::Relaxed);
        let key = cx.output_key(0, index).map_err(|_| tool_error())?;
        self.forbid_unknown_retry();
        self.inspect(|host| host.guard_file_write()).await?;
        let result = save(
            store.as_ref(),
            &cx,
            FileWrite {
                key: &key,
                name,
                mime_type,
                bytes: &bytes,
            },
        )
        .await;
        self.recheck_grant().await?;
        result.map_err(|_| tool_error())
    }
}

#[doc(hidden)]
pub async fn check_tool_files(
    tool: &ToolContext,
    attachments: &[FileRef],
    model_files: &[FileRef],
) -> ToolResult<()> {
    if attachments.is_empty() && model_files.is_empty() {
        return Ok(());
    }
    let store = tool
        .try_data::<Arc<dyn FileStore>>()
        .ok_or_else(tool_error)?;
    for (purpose, files) in [
        (FilePurpose::Publish, attachments),
        (FilePurpose::Model, model_files),
    ] {
        crate::validate_files(files).map_err(|_| tool_error())?;
        let cx = FileContext::tool(tool, purpose)?;
        for file in files {
            store.authorize(&cx, file).await.map_err(|_| tool_error())?;
        }
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct ModelFiles {
    selection: Option<Weak<[FileRef]>>,
    guard: Option<Shared<BoxFuture<'static, Result<()>>>>,
    store: Arc<dyn FileStore>,
    model: String,
    call: u64,
}

impl ModelToolContext {
    /// Attach capabilities that live only for one model call.
    #[doc(hidden)]
    #[must_use]
    pub fn with_files(mut self, store: Arc<dyn FileStore>, model: &str, call: u64) -> Self {
        self.files = Some(ModelFiles {
            selection: None,
            guard: None,
            store,
            model: model.to_owned(),
            call,
        });
        self
    }
    /// The engine persists the intent once, before the first irreversible output.
    #[doc(hidden)]
    pub fn set_file_guard(&mut self, guard: BoxFuture<'static, Result<()>>) {
        if let Some(files) = self.files.as_mut().filter(|f| f.selection.is_none()) {
            files.guard = Some(guard.shared());
        }
    }

    /// The engine holds the only strong reference until the stream closes.
    /// A provider may edit its copy of the parts but cannot extend this selection.
    #[doc(hidden)]
    #[must_use]
    pub fn bind_file_call(&mut self) -> Option<Arc<[FileRef]>> {
        let files = self.files.as_mut().filter(|f| f.selection.is_none())?;
        let selection: Arc<[FileRef]> = self
            .parts
            .values()
            .flatten()
            .filter_map(crate::ContentPart::as_file)
            .cloned()
            .collect();
        files.selection = Some(Arc::downgrade(&selection));
        Some(selection)
    }

    /// Call before requesting generation if the model can produce files.
    /// Saves and imports repeat this check without recording a second intent.
    pub async fn guard_file_output(&self) -> std::result::Result<(), ModelError> {
        let (files, _) = self.file_context(FilePurpose::Save)?;
        if let Some(guard) = &files.guard {
            guard.clone().await.map_err(|_| model_error())?;
        }
        Ok(())
    }

    #[must_use]
    pub fn has_file_store(&self) -> bool {
        self.files.as_ref().is_some_and(|files| {
            files
                .selection
                .as_ref()
                .is_none_or(|bound| bound.strong_count() > 0)
        })
    }
    fn file_context(
        &self,
        purpose: FilePurpose,
    ) -> std::result::Result<(&ModelFiles, FileContext), ModelError> {
        let files = self
            .files
            .as_ref()
            .filter(|_| self.has_file_store())
            .ok_or_else(model_error)?;
        let start = self
            .run_start()
            .filter(|_| !self.is_compaction())
            .ok_or_else(model_error)?;
        let by = start.requested_by().ok_or_else(model_error)?;
        let mut cx = FileContext::new(start.scope(), by, Some(start.agent()), purpose);
        cx.run_id = Some(start.run_id().clone());
        cx.team = start.team().cloned();
        cx.model = Some(files.model.clone());
        Ok((files, cx))
    }
    /// Open only a part selected for this specific request.
    pub async fn read_file(&self, file: &FileRef) -> std::result::Result<Vec<u8>, ModelError> {
        let (files, cx) = self.file_context(FilePurpose::Model)?;
        if files.selection.as_ref().is_some_and(|bound| {
            bound
                .upgrade()
                .is_none_or(|selected| !selected.contains(file))
        }) || !self
            .parts
            .values()
            .flatten()
            .any(|p| p.as_file() == Some(file))
        {
            return Err(model_error());
        }
        let bytes = read_checked(files.store.as_ref(), &cx, file)
            .await
            .map_err(|_| model_error())?;
        self.has_file_store()
            .then_some(bytes)
            .ok_or_else(model_error)
    }
    /// Store an ordered output from this call before emitting its file event.
    pub async fn save_file(
        &self,
        index: u32,
        name: &str,
        mime_type: &str,
        bytes: Vec<u8>,
    ) -> std::result::Result<FileRef, ModelError> {
        self.guard_file_output().await?;
        let (files, cx) = self.file_context(FilePurpose::Save)?;
        let key = cx
            .output_key(files.call, index)
            .map_err(|_| model_error())?;
        save(
            files.store.as_ref(),
            &cx,
            FileWrite {
                key: &key,
                name,
                mime_type,
                bytes: &bytes,
            },
        )
        .await
        .map_err(|_| model_error())
    }
    /// Import a file through the host's dedicated provider adapter.
    pub async fn import_file(
        &self,
        index: u32,
        provider: &str,
        id: &str,
        container_id: Option<&str>,
        name: &str,
    ) -> std::result::Result<FileRef, ModelError> {
        self.guard_file_output().await?;
        let (files, cx) = self.file_context(FilePurpose::Save)?;
        let key = cx
            .output_key(files.call, index)
            .map_err(|_| model_error())?;
        FileRef::validate_metadata(name, "application/octet-stream").map_err(|_| model_error())?;
        let file = files
            .store
            .import(
                &cx,
                ProviderFile {
                    key: &key,
                    provider,
                    id,
                    container_id,
                    name,
                },
            )
            .await
            .map_err(|_| model_error())?;
        file.validate().map_err(|_| model_error())?;
        files
            .store
            .authorize(&cx, &file)
            .await
            .map_err(|_| model_error())?;
        Ok(file)
    }
}
