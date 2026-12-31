//! A single local ACP v1 connection. The demo lead delegates one level deep.
//! Capture ownership from the runtime, never from IDs supplied by the client.
use std::collections::HashMap;
use std::path::Path;
use stonetread::agui;

use anyhow::Result;
use serde_json::{Value, json};
use stonetread::{Author, MessageId, Runtime, TaskHandle, TaskStatus, ThreadId};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

async fn emit(out: &mut (impl AsyncWrite + Unpin), event: Value) -> Result<()> {
    let mut line = serde_json::to_vec(&event)?;
    line.push(b'\n');
    out.write_all(&line).await?;
    out.flush().await?;
    Ok(())
}

fn update(session: &ThreadId, patch: Value) -> Value {
    json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":session,"update":patch}})
}

fn reply(id: &Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn prompt(params: &Value) -> Option<String> {
    let mut text = String::new();
    for block in params["prompt"].as_array()? {
        if block["type"] != "text" {
            return None;
        }
        text.push_str(block["text"].as_str()?);
    }
    (!text.trim().is_empty()).then_some(text)
}

struct Turn {
    id: Value,
    root: TaskHandle,
    // A child session belongs to an instance. Its cancel binding targets the active task.
    children: HashMap<String, String>,
    // Queued, running and waiting all appear as running on this interface.
    published: HashMap<String, bool>,
}

impl Turn {
    async fn cancel(&self, runtime: &Runtime, session: &ThreadId, target: &str) -> Result<()> {
        if session.as_str() == target {
            self.root.cancel().await?;
        } else if let Some(id) = self.children.get(target) {
            runtime.task_handle(session, id).await?.cancel().await?;
        }
        Ok(())
    }

    async fn refresh(
        &mut self,
        runtime: &Runtime,
        session: &ThreadId,
        expose: bool,
        out: &mut (impl AsyncWrite + Unpin),
    ) -> Result<bool> {
        let tasks = runtime.tasks(session).await?;
        if expose {
            for child in tasks
                .iter()
                .filter(|v| v.parent_id.as_deref() == Some(self.root.id()))
            {
                let idle = child.status.is_terminal();
                if self.published.insert(child.id.clone(), idle) == Some(idle) {
                    continue;
                }
                if idle {
                    if self.children.get(&child.instance_id) == Some(&child.id) {
                        self.children.remove(&child.instance_id);
                    }
                } else {
                    self.children
                        .insert(child.instance_id.clone(), child.id.clone());
                }
                let state = match child.status {
                    TaskStatus::Cancelled => json!({"state":"idle","stopReason":"cancelled"}),
                    TaskStatus::Completed => json!({"state":"idle","stopReason":"end_turn"}),
                    TaskStatus::Expired | TaskStatus::Failed => {
                        json!({"state":"idle","stopReason":"error"})
                    }
                    _ => json!({"state":"running"}),
                };
                let capabilities = if idle {
                    json!({})
                } else {
                    json!({"cancel":{}})
                };
                emit(
                    out,
                    update(
                        session,
                        json!({
                            "sessionUpdate":"subagent_update","sessionId":child.instance_id,
                            "title":child.agent,"state":state,"capabilities":capabilities
                        }),
                    ),
                )
                .await?;
            }
        }
        let Some(root) = tasks.iter().find(|v| v.id == self.root.id()) else {
            emit(out, error(&self.id, -32603, "Task unavailable")).await?;
            return Ok(true);
        };
        let response = match root.status {
            TaskStatus::Cancelled => reply(&self.id, json!({"stopReason":"cancelled"})),
            TaskStatus::Failed | TaskStatus::Expired => {
                error(&self.id, -32603, "Task did not complete")
            }
            TaskStatus::Completed => {
                if let Some(text) = &root.result {
                    let message = json!({
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": text}
                    });
                    emit(out, update(session, message)).await?;
                }
                reply(&self.id, json!({"stopReason":"end_turn"}))
            }
            _ => return Ok(false),
        };
        emit(out, response).await?;
        Ok(true)
    }
}

/// Serve newline-delimited JSON-RPC. Keep reading cancellation notifications while a
/// prompt is active. The thread is private to this connection and the local principal.
pub async fn serve(
    runtime: &Runtime,
    by: &Author,
    input: impl AsyncBufRead + Unpin,
    mut out: impl AsyncWrite + Unpin,
) -> Result<()> {
    let session = ThreadId::generate();
    let mut watch = agui::watch(runtime, [session.clone()]).await?;
    let mut lines = input.lines();
    let mut initialized = false;
    let mut opened = false;
    let mut expose = false;
    let mut active: Option<Turn> = None;
    loop {
        let line = tokio::select! {
            line = lines.next_line() => line?,
            changed = watch.next(), if active.is_some() => {
                let Some(item) = changed else { break };
                item?;
                if let Some(turn) = &mut active && turn.refresh(runtime, &session, expose, &mut out).await? {
                    active = None;
                }
                continue;
            }
        };
        let Some(line) = line else { break };
        let Ok(req) = serde_json::from_str::<Value>(&line) else {
            emit(&mut out, error(&Value::Null, -32700, "Invalid JSON")).await?;
            continue;
        };
        let params = &req["params"];
        let method = req["method"].as_str();
        if req["jsonrpc"] != "2.0" || method.is_none() {
            emit(&mut out, error(&Value::Null, -32600, "Invalid request")).await?;
            continue;
        }
        let Some(id) = req.get("id") else {
            if method == Some("session/cancel")
                && let Some(turn) = &active
                && let Some(target) = params["sessionId"].as_str()
            {
                turn.cancel(runtime, &session, target).await?;
            }
            continue;
        };
        let result = match method {
            Some("initialize") if !initialized && params["protocolVersion"].is_u64() => {
                initialized = true;
                expose = params["clientCapabilities"]["subagents"].is_object();
                reply(
                    id,
                    json!({"protocolVersion":1,"agentCapabilities":{},"authMethods":[],
                    "agentInfo":{"name":"stonetread","version":env!("CARGO_PKG_VERSION")}}),
                )
            }
            Some("session/new")
                if initialized
                    && !opened
                    && params["cwd"]
                        .as_str()
                        .is_some_and(|s| Path::new(s).is_absolute())
                    && params["mcpServers"].as_array().is_some_and(Vec::is_empty) =>
            {
                opened = true;
                reply(id, json!({"sessionId":session}))
            }
            Some("session/prompt")
                if opened
                    && active.is_none()
                    && params["sessionId"] == session.as_str()
                    && let Some(text) = prompt(params) =>
            {
                match runtime
                    .start_task(stonetread::TaskRequest::new(
                        &session,
                        super::LEAD,
                        by,
                        MessageId::generate().as_str(),
                        &text,
                    ))
                    .await
                {
                    Ok(root) => {
                        active = Some(Turn {
                            id: id.clone(),
                            root,
                            children: HashMap::new(),
                            published: HashMap::new(),
                        });
                        continue;
                    }
                    Err(_) => error(id, -32603, "Task could not start"),
                }
            }
            Some("initialize" | "session/new" | "session/prompt" | "session/cancel") => {
                error(id, -32602, "Invalid parameters or session state")
            }
            _ => error(id, -32601, "Method not found"),
        };
        emit(&mut out, result).await?;
    }
    if let Some(turn) = active {
        turn.root.cancel().await?;
    }
    Ok(())
}
