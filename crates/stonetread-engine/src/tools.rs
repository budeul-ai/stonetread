//! Tools StoneTread provides: a scope's memory, and asking a person.
//!
//! None is added to an agent on its own. An application picks the ones it wants:
//!
//! ```
//! use stonetread_core::Agent;
//! use stonetread_engine::tools;
//!
//! let agent = Agent::builder("instance:aa", "qwen3.7-plus")
//!     .tools(tools::memory())
//!     .tool(tools::ask_user())
//!     .build()
//!     .unwrap();
//! ```

use std::sync::Arc;

use serde_json::{Value, json};
use stonetread_core::error::{Error, StoreError};
use stonetread_core::store::{MemoryWrite, NewNote};
use stonetread_core::tool::{Ask, FnTool, Gate, Tool, ToolContext, ToolError, ToolOutput};

fn text_arg<'a>(arguments: &'a Value, name: &str) -> Result<&'a str, ToolError> {
    arguments
        .get(name)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| ToolError(format!("`{name}` is required and must be text")))
}

fn store_error(error: &Error) -> ToolError {
    ToolError(format!("the memory could not be reached: {error}"))
}

/// The memory tools: `memory_read`, `memory_write` and `remember`. They work on the scope
/// of the run that calls them, and on no other.
#[must_use]
pub fn memory() -> Vec<Arc<dyn Tool>> {
    vec![Arc::new(memory_read()), Arc::new(memory_write()), Arc::new(remember())]
}

/// Reads a memory document, or lists the documents when no path is given.
#[must_use]
pub fn memory_read() -> FnTool {
    FnTool::new(
        "memory_read",
        "Read a document from this project's memory. Leave `path` out to list the documents. \
         MEMORY.md is the index.",
        json!({
            "type": "object",
            "properties": { "path": { "type": "string", "description": "For example MEMORY.md" } },
        }),
        |arguments, ctx: ToolContext| async move {
            let path = arguments.get("path").and_then(Value::as_str).map(str::trim).filter(|p| !p.is_empty());
            let Some(path) = path else {
                let docs = ctx.store.memory_list(&ctx.scope).await.map_err(|error| store_error(&error))?;
                let listing: Vec<Value> =
                    docs.iter().map(|doc| json!({ "path": doc.path, "version": doc.version })).collect();
                return ToolOutput::json(&json!({ "documents": listing }));
            };
            match ctx.store.memory_read(&ctx.scope, path).await.map_err(|error| store_error(&error))? {
                Some(doc) => ToolOutput::json(&json!({ "path": doc.path, "version": doc.version, "content": doc.content })),
                None => Err(ToolError(format!("there is no document at `{path}`"))),
            }
        },
    )
    .title("메모리 읽기")
}

/// Writes a memory document. The writer names the version it read, so two runs that edit
/// the same document do not silently overwrite each other.
#[must_use]
pub fn memory_write() -> FnTool {
    FnTool::new(
        "memory_write",
        "Write a document in this project's memory, replacing its content. To change an existing \
         document, read it first and pass the `version` you read; the write is refused if someone \
         else changed it in between. Keep MEMORY.md as a short index of what is remembered.",
        json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "content": { "type": "string", "description": "The whole document, as Markdown" },
                "version": { "type": "integer", "description": "The version you read. 0 for a new document." },
            },
            "required": ["path", "content"],
        }),
        |arguments, ctx: ToolContext| async move {
            let path = text_arg(&arguments, "path")?.trim().to_owned();
            let content = arguments.get("content").and_then(Value::as_str).unwrap_or_default().to_owned();
            let expected_version =
                arguments.get("version").and_then(Value::as_u64).and_then(|version| u32::try_from(version).ok());
            let write = MemoryWrite {
                path: path.clone(),
                content,
                expected_version,
                by: Some(ctx.agent.as_str().into()),
                run: Some(ctx.run.clone()),
            };
            match ctx.store.memory_write(&ctx.scope, write).await {
                Ok(version) => ToolOutput::json(&json!({ "path": path, "version": version })),
                Err(Error::Store(StoreError::VersionConflict { actual, .. })) => Err(ToolError(format!(
                    "`{path}` was changed by someone else and is now at version {actual}. Read it again, \
                     merge your change, and write with that version."
                ))),
                Err(error) => Err(store_error(&error)),
            }
        },
    )
    .title("메모리 쓰기")
}

/// Records a note in the scope's journal. Runs in the scope's other threads are given it
/// when they next start.
#[must_use]
pub fn remember() -> FnTool {
    FnTool::new(
        "remember",
        "Record a short note that your later work in this project's other conversations should \
         know. Use it for a fact or decision that matters beyond this conversation.",
        json!({
            "type": "object",
            "properties": { "note": { "type": "string" } },
            "required": ["note"],
        }),
        |arguments, ctx: ToolContext| async move {
            let note = NewNote {
                agent: Some(ctx.agent.clone()),
                thread: Some(ctx.thread.clone()),
                run: Some(ctx.run.clone()),
                content: text_arg(&arguments, "note")?.to_owned(),
            };
            ctx.store.add_note(&ctx.scope, note).await.map_err(|error| store_error(&error))?;
            Ok(ToolOutput::text("noted"))
        },
    )
    .title("기억해 두기")
}

/// Asks a person a question and waits for the answer. The run ends on the question; the
/// answer comes back as this call's result when the person has given it.
#[must_use]
pub fn ask_user() -> FnTool {
    FnTool::new(
        "ask_user",
        "Ask the person a question when you cannot go on without their answer. Offer `options` \
         when the answer is a choice.",
        json!({
            "type": "object",
            "properties": {
                "question": { "type": "string" },
                "options": { "type": "array", "items": { "type": "string" } },
            },
            "required": ["question"],
        }),
        // Never reached: the gate below always asks, and the answer is the result.
        |_, _| async { Err(ToolError::new("the question was not answered")) },
    )
    .title("질문")
    .gate(|arguments, _| {
        let question = arguments.get("question").and_then(Value::as_str).unwrap_or("?").to_owned();
        let mut ask = Ask::new(question);
        let schema = json!({
            "type": "object",
            "properties": { "answer": { "type": "string" } },
            "required": ["answer"],
        });
        ask.response_schema = schema.as_object().cloned();
        if let Some(options) = arguments.get("options").filter(|options| options.is_array()) {
            ask.metadata.insert("options".into(), options.clone());
        }
        Gate::Input(ask)
    })
}
