//! Text-only A2A 1.0 JSON-RPC example. Each bearer grant selects one authorized
//! conversation and principal. Only the lead's root tasks are exposed.
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use stonetread::{Author, ErrorCode, Runtime, TaskHandle, TaskSnapshot, TaskStatus, ThreadId};

pub mod acp;
mod client;
pub mod demo;
pub use client::Client;

const LEAD: &str = "team_lead";
const CARD: &str = "/.well-known/agent-card.json";

pub struct Grant {
    pub thread: ThreadId,
    pub by: Author,
}

impl Grant {
    fn allows(&self, view: &TaskSnapshot) -> bool {
        view.parent_id.is_none()
            && view.agent == LEAD
            && view.requested_by.as_deref() == Some(self.by.id())
    }
}

struct Server {
    runtime: Runtime,
    grants: HashMap<String, Grant>,
}

/// Only mount this example on the loopback listener advertised by the card.
pub fn router(runtime: Runtime, addr: SocketAddr, grants: HashMap<String, Grant>) -> Router {
    assert!(addr.ip().is_loopback());
    let card = json!({
        "name":"StoneTread team", "description":"Run a text task with a team lead.",
        "version":env!("CARGO_PKG_VERSION"), "capabilities":{},
        "supportedInterfaces":[{"url":format!("http://{addr}/rpc"),
            "protocolBinding":"JSONRPC","protocolVersion":"1.0"}],
        "securitySchemes":{"bearer":{"httpAuthSecurityScheme":{"scheme":"Bearer"}}},
        "securityRequirements":[{"schemes":{"bearer":{"list":[]}}}],
        "defaultInputModes":["text/plain"], "defaultOutputModes":["text/plain"],
        "skills":[{"id":"task","name":"Text task","description":"Process a text request.","tags":["team"]}]
    });
    Router::new()
        .route(CARD, get(async move || Json(card)))
        .route("/rpc", post(rpc))
        .with_state(Arc::new(Server { runtime, grants }))
}

type Fault = (i32, &'static str);
const INVALID: Fault = (-32602, "Invalid parameters");
const NOT_FOUND: Fault = (-32001, "Task not found");
const UNSUPPORTED: Fault = (-32005, "Only text/plain is supported");
const CLOSED: Fault = (-32002, "Task is no longer cancelable");

fn fault(error: stonetread::Error) -> Fault {
    match error.code() {
        ErrorCode::InvalidArgument | ErrorCode::InvalidId => INVALID,
        ErrorCode::ThreadNotFound | ErrorCode::ThreadDeleted | ErrorCode::RunNotFound => NOT_FOUND,
        _ => (-32603, "Internal error"),
    }
}

fn failure(id: &Value, (code, message): Fault) -> Response {
    Json(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})).into_response()
}

async fn rpc(State(server): State<Arc<Server>>, headers: HeaderMap, body: Bytes) -> Response {
    let Some(grant) = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .filter(|key| !key.is_empty())
        .and_then(|key| server.grants.get(key))
    else {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
        )
            .into_response();
    };
    let Ok(req) = serde_json::from_slice::<Value>(&body) else {
        return failure(&Value::Null, (-32700, "Invalid JSON"));
    };
    let id = &req["id"];
    if req["jsonrpc"] != "2.0" || !req["method"].is_string() || !(id.is_string() || id.is_number())
    {
        return failure(&Value::Null, (-32600, "Invalid request"));
    }
    if headers.get("A2A-Version").is_none_or(|v| v != "1.0") {
        return failure(id, (-32009, "A2A-Version 1.0 required"));
    }
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
    match server
        .call(grant, req["method"].as_str().unwrap_or_default(), params)
        .await
    {
        Ok(result) => Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response(),
        Err(error) => failure(id, error),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Send {
    message: Message,
    #[serde(default)]
    configuration: Config,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
struct Config {
    return_immediately: bool,
    accepted_output_modes: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Message {
    message_id: String,
    role: String,
    context_id: Option<String>,
    task_id: Option<String>,
    parts: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct List {
    context_id: Option<String>,
    status: Option<String>,
    page_size: Option<usize>,
    page_token: Option<String>,
    #[serde(default)]
    include_artifacts: bool,
}

impl Server {
    async fn authorized(
        &self,
        grant: &Grant,
        id: &str,
    ) -> Result<(TaskHandle, TaskSnapshot), Fault> {
        let handle = self
            .runtime
            .task_handle(&grant.thread, id)
            .await
            .map_err(|e| {
                if e.code() == ErrorCode::InvalidArgument {
                    NOT_FOUND
                } else {
                    fault(e)
                }
            })?;
        let view = handle.snapshot().await.map_err(fault)?;
        if !grant.allows(&view) {
            return Err(NOT_FOUND);
        }
        Ok((handle, view))
    }

    async fn call(&self, grant: &Grant, method: &str, params: Value) -> Result<Value, Fault> {
        match method {
            "SendMessage" => {
                let request = serde_json::from_value(params).map_err(|_| INVALID)?;
                let task = self.send(grant, request).await?;
                Ok(json!({"task": wire(&task, grant, true)}))
            }
            "GetTask" | "CancelTask" => {
                let id = params["id"].as_str().ok_or(INVALID)?;
                let (handle, mut task) = self.authorized(grant, id).await?;
                if method == "CancelTask" {
                    if task.status.is_terminal() {
                        return Err(CLOSED);
                    }
                    handle.cancel().await.map_err(fault)?;
                    task = handle.snapshot().await.map_err(fault)?;
                    if task.status != TaskStatus::Cancelled {
                        return Err(CLOSED);
                    }
                }
                Ok(wire(&task, grant, true))
            }
            "ListTasks" => {
                let query: List = serde_json::from_value(params).map_err(|_| INVALID)?;
                let limit = query.page_size.unwrap_or(50);
                if !(1..=100).contains(&limit) {
                    return Err(INVALID);
                }
                let mut tasks = self.runtime.tasks(&grant.thread).await.map_err(fault)?;
                tasks.retain(|t| {
                    grant.allows(t)
                        && query
                            .context_id
                            .as_deref()
                            .is_none_or(|c| c == grant.thread.as_str())
                        && query.status.as_deref().is_none_or(|s| s == state(t.status))
                });
                tasks.sort_by(|a, b| a.id.cmp(&b.id));
                let start = match query.page_token.as_deref() {
                    None | Some("") => 0,
                    Some(key) => tasks.iter().position(|t| t.id == key).ok_or(INVALID)? + 1,
                };
                let end = tasks.len().min(start + limit);
                let page: Vec<_> = tasks[start..end]
                    .iter()
                    .map(|t| wire(t, grant, query.include_artifacts))
                    .collect();
                let next = if end < tasks.len() {
                    tasks[end - 1].id.as_str()
                } else {
                    ""
                };
                Ok(
                    json!({"tasks":page,"nextPageToken":next,"pageSize":limit,"totalSize":tasks.len()}),
                )
            }
            _ => Err((-32601, "Method not found")),
        }
    }

    async fn send(&self, grant: &Grant, request: Send) -> Result<TaskSnapshot, Fault> {
        let Send {
            message: msg,
            configuration: config,
        } = request;
        if msg.role != "ROLE_USER"
            || msg.parts.is_empty()
            || msg
                .context_id
                .as_deref()
                .is_some_and(|c| c != grant.thread.as_str())
        {
            return Err(INVALID);
        }
        if !config.accepted_output_modes.is_empty()
            && !config
                .accepted_output_modes
                .iter()
                .any(|m| m == "text/plain")
        {
            return Err(UNSUPPORTED);
        }
        let mut text = String::new();
        for part in &msg.parts {
            if part.get("mediaType").is_some_and(|v| v != "text/plain")
                || ["raw", "url", "data"].iter().any(|k| part.get(k).is_some())
            {
                return Err(UNSUPPORTED);
            }
            text.push_str(part["text"].as_str().ok_or(INVALID)?);
        }
        let handle = if let Some(id) = msg.task_id {
            let (handle, _) = self.authorized(grant, &id).await?;
            handle
                .steer(&grant.by, &msg.message_id, &text)
                .await
                .map_err(fault)?;
            handle
        } else {
            self.runtime
                .start_task(stonetread::TaskRequest::new(
                    &grant.thread,
                    LEAD,
                    &grant.by,
                    &msg.message_id,
                    &text,
                ))
                .await
                .map_err(fault)?
        };
        if config.return_immediately {
            handle.snapshot().await
        } else {
            handle.wait().await
        }
        .map_err(fault)
    }
}

fn state(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Queued => "TASK_STATE_SUBMITTED",
        TaskStatus::Running | TaskStatus::Waiting => "TASK_STATE_WORKING",
        TaskStatus::WaitingInput => "TASK_STATE_INPUT_REQUIRED",
        TaskStatus::Completed => "TASK_STATE_COMPLETED",
        TaskStatus::Cancelled => "TASK_STATE_CANCELED",
        TaskStatus::Failed | TaskStatus::Expired => "TASK_STATE_FAILED",
        _ => "TASK_STATE_UNSPECIFIED",
    }
}

fn wire(task: &TaskSnapshot, grant: &Grant, include_artifacts: bool) -> Value {
    let mut view = json!({"id":task.id,"contextId":grant.thread.as_str(),"status":{"state":state(task.status)}});
    if include_artifacts
        && task.status == TaskStatus::Completed
        && let Some(text) = &task.result
    {
        view["artifacts"] = json!([{"artifactId":"answer","parts":[{"text":text}]}]);
    }
    view
}
