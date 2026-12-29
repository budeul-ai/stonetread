//! One explicitly authorized 2025-11-25 exchange. Keep its private HTTP
//! state out of the reusable rmcp worker, transport pool and list caches.

use super::{Answer, Conn, McpToolset, ProtocolRevision, before_dispatch, stopped_before_sending};
use crate::{connect, outcome::Failure};
use futures::StreamExt;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use reqwest::Response;
use rmcp::model::{
    ClientJsonRpcMessage, ClientNotification, ClientRequest, ErrorData, InitializeRequest,
    InitializedNotification, ProtocolVersion, RequestId, ServerJsonRpcMessage, ServerResult,
};
use serde_json::Value;
use sse_stream::SseStream;
use std::{
    sync::atomic::{AtomicBool, AtomicI64, Ordering},
    time::Duration,
};
use stonetread_core::ToolContext;

const SESSION: &str = "mcp-session-id";
const VERSION: &str = "mcp-protocol-version";
const MAX_REPLY: usize = 16 * 1024 * 1024;
const MAX_SESSION: usize = 4096;
const CLOSE_LIMIT: Duration = Duration::from_secs(2);

// General MCP validation already rejects fixed credentials and every MCP-* header.
pub(super) fn reserved(name: &http::HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "transfer-encoding"
            | "upgrade"
            | "origin"
            | "te"
            | "trailer"
            | "forwarded"
            | "proxy-connection"
    ) || name.as_str().starts_with("x-forwarded-")
}

/// Both transports pass through the same listing limits, schema checks and gate.
#[derive(Clone, Copy)]
pub(super) enum Channel<'a> {
    Stateless(&'a Conn),
    Isolated(&'a Session),
}

impl Channel<'_> {
    pub(super) fn revision(self) -> ProtocolRevision {
        match self {
            Self::Stateless(conn) => conn.revision,
            Self::Isolated(_) => ProtocolRevision::V2025_11_25,
        }
    }

    pub(super) async fn send(
        self,
        set: &McpToolset,
        request: ClientRequest,
        cx: Option<&ToolContext>,
    ) -> Result<Answer, Failure> {
        match self {
            Self::Stateless(conn) => Box::pin(set.send(conn, request, cx, None)).await,
            Self::Isolated(session) => Box::pin(session.send(request, cx)).await,
        }
    }
}

// Never derive Debug or Clone. No session ID is exposed to the model or caller.
pub(super) struct Session {
    http: reqwest::Client,
    url: String,
    headers: HeaderMap,
    timeout: Duration,
    next: AtomicI64,
    live: AtomicBool,
}

fn unreadable() -> Failure {
    Failure::Unknown("invalid MCP session response".into())
}

// Match opaque credentials embedded in text. Short values like "a" must
// not make every "name" field look like a leaked credential. For those,
// recognize whole values and explicitly labeled or quoted credentials.
fn reflects(text: &str, secret: &str) -> bool {
    if secret.len() >= 8 {
        return text.contains(secret);
    }
    if text.trim() == secret {
        return true;
    }
    text.match_indices(secret).any(|(start, _)| {
        let prefix = &text[..start];
        let labeled = prefix.trim_end().ends_with([':', '=', '"', '\'', '`'])
            || prefix
                .as_bytes()
                .last_chunk::<7>()
                .is_some_and(|part| part.eq_ignore_ascii_case(b"bearer "));
        let rest = &text[start + secret.len()..];
        labeled
            && rest
                .chars()
                .next()
                .is_none_or(|c| c.is_whitespace() || c.is_ascii_punctuation())
    })
}

pub(super) fn echoes(value: &Value, secret: &str) -> bool {
    match value {
        Value::String(text) => reflects(text, secret),
        Value::Array(items) => items.iter().any(|v| echoes(v, secret)),
        Value::Object(map) => map
            .iter()
            .any(|(k, v)| reflects(k, secret) || echoes(v, secret)),
        _ => false,
    }
}

fn session_header(headers: &HeaderMap) -> Result<Option<HeaderValue>, Failure> {
    let mut values = headers.get_all(SESSION).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some()
        || value.is_empty()
        || value.len() > MAX_SESSION
        || !value.as_bytes().iter().all(u8::is_ascii_graphic)
    {
        return Err(unreadable());
    }
    let mut value = value.clone();
    value.set_sensitive(true);
    Ok(Some(value))
}

impl Session {
    pub(super) async fn open(set: &McpToolset, token: Option<&str>) -> Result<Self, Failure> {
        let key = &set.account_key;
        if set.account_owner.is_none()
            || key.account.is_none()
            || token.is_none() != set.without_bearer
        {
            return Err(Failure::NotSent("MCP account required".into()));
        }
        let mut headers: HeaderMap = set.headers.clone().into_iter().collect();
        headers.insert(VERSION, HeaderValue::from_static("2025-11-25"));
        headers.insert(
            header::ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        if let Some(token) = token {
            let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| Failure::NotSent("invalid MCP credential".into()))?;
            value.set_sensitive(true);
            headers.insert(header::AUTHORIZATION, value);
        }
        let http = connect::direct_http(&key.url, key.transport.ca_pem.as_deref())
            .map_err(|_| Failure::NotSent("invalid MCP session configuration".into()))?;
        let mut session = Self {
            http,
            url: key.url.clone(),
            headers,
            timeout: set.timeout,
            next: AtomicI64::new(1),
            live: AtomicBool::new(false),
        };
        let start = tokio::time::timeout(set.timeout, session.initialize(&key.client_info)).await;
        match start {
            Ok(Ok(())) => Ok(session),
            failure => {
                session.close().await;
                Err(match failure {
                    Ok(Err(reason)) => before_dispatch(reason),
                    _ => Failure::NotSent("MCP session startup timed out".into()),
                })
            }
        }
    }

    async fn initialize(&mut self, name: &(String, String)) -> Result<(), Failure> {
        let params =
            connect::client_config(name).with_protocol_version(ProtocolVersion::V_2025_11_25);
        let request = ClientRequest::InitializeRequest(InitializeRequest::new(params));
        let id = RequestId::Number(0);
        let response = self
            .post(ClientJsonRpcMessage::request(request, id.clone()))
            .await?;
        if response.status() != StatusCode::OK {
            return Err(unreadable());
        }
        let session = session_header(response.headers())?.ok_or_else(unreadable)?;
        // The server has already allocated the session. Arm cleanup before
        // awaiting the body, even if the handshake later fails or is cancelled.
        self.headers.insert(SESSION, session);
        self.live.store(true, Ordering::Relaxed);
        let answer = receive(response, &id, None).await?;
        if !matches!(&answer, Answer::Result(result)
            if matches!(result.as_ref(), ServerResult::InitializeResult(info)
                if info.protocol_version == ProtocolVersion::V_2025_11_25 && info.capabilities.tools.is_some()))
        {
            return Err(unreadable());
        }
        let notification =
            ClientNotification::InitializedNotification(InitializedNotification::default());
        let response = self
            .post(ClientJsonRpcMessage::notification(notification))
            .await?;
        if response.status() != StatusCode::ACCEPTED {
            return Err(unreadable());
        }
        Ok(())
    }

    async fn post(&self, message: ClientJsonRpcMessage) -> Result<Response, Failure> {
        let response = self
            .http
            .post(&self.url)
            .headers(self.headers.clone())
            .json(&message)
            .send()
            .await
            .map_err(|_| unreadable())?;
        match response.status() {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                return Err(Failure::Unauthorized {
                    message: "MCP credentials refused".into(),
                    ask_again: false,
                });
            }
            StatusCode::NOT_FOUND => {
                // The session is gone. Do not re-initialize, send another call or DELETE.
                self.live.store(false, Ordering::Relaxed);
                return Err(unreadable());
            }
            StatusCode::OK | StatusCode::ACCEPTED => {}
            _ => return Err(unreadable()),
        }
        // The initial response is the only one allowed to assign an ID.
        if let Some(bound) = self.headers.get(SESSION)
            && let Some(echo) = session_header(response.headers())?
            && echo != bound
        {
            return Err(unreadable());
        }
        Ok(response)
    }

    async fn send(
        &self,
        request: ClientRequest,
        cx: Option<&ToolContext>,
    ) -> Result<Answer, Failure> {
        if cx.is_some_and(ToolContext::is_cancelled) {
            return Err(stopped_before_sending());
        }
        let id = RequestId::Number(self.next.fetch_add(1, Ordering::Relaxed));
        let request = ClientJsonRpcMessage::request(request, id.clone());
        let work = tokio::time::timeout(self.timeout, async {
            let response = self.post(request).await?;
            receive(response, &id, cx).await
        });
        let result = if let Some(cx) = cx {
            tokio::select! {
                result = work => result,
                () = cx.cancelled() => return Err(unreadable()),
            }
        } else {
            work.await
        };
        let answer = result.map_err(|_| unreadable())??;
        if let Answer::Result(data) = &answer {
            // The caller cannot redact a credential it never saw. Inspect
            // decoded JSON to catch echoes even in escaped keys and values.
            let id = self.headers[SESSION].to_str().map_err(|_| unreadable())?;
            let token = self
                .headers
                .get(header::AUTHORIZATION)
                .map(|value| {
                    value
                        .to_str()
                        .ok()
                        .and_then(|s| s.strip_prefix("Bearer "))
                        .ok_or_else(unreadable)
                })
                .transpose()?;
            let body = serde_json::to_value(data).map_err(|_| unreadable())?;
            if echoes(&body, id) || token.is_some_and(|value| echoes(&body, value)) {
                return Err(unreadable());
            }
        }
        Ok(answer)
    }

    fn retire(&self) -> Option<tokio::task::JoinHandle<()>> {
        if !self.live.swap(false, Ordering::Relaxed) {
            return None;
        }
        let handle = tokio::runtime::Handle::try_current().ok()?;
        let delete = self.http.delete(&self.url).headers(self.headers.clone());
        let timeout = self.timeout.min(CLOSE_LIMIT);
        Some(handle.spawn(async move {
            // A failed cleanup never changes a known tool result. No body is read.
            let _ = tokio::time::timeout(timeout, delete.send()).await;
        }))
    }

    pub(super) async fn close(self) {
        if let Some(task) = self.retire() {
            let _ = task.await;
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Cancellation can drop the caller during initialization or a request.
        drop(self.retire());
    }
}

async fn receive(
    mut response: Response,
    id: &RequestId,
    cx: Option<&ToolContext>,
) -> Result<Answer, Failure> {
    if response.status() != StatusCode::OK
        || response
            .content_length()
            .is_some_and(|len| len > MAX_REPLY as u64)
    {
        return Err(unreadable());
    }
    let mime = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .ok_or_else(unreadable)?
        .trim();
    if mime.eq_ignore_ascii_case("text/event-stream") {
        let mut left = MAX_REPLY;
        let bytes = response.bytes_stream().map(move |part| {
            let part = part.map_err(|_| std::io::Error::other("invalid response"))?;
            left = left
                .checked_sub(part.len())
                .ok_or_else(|| std::io::Error::other("response too large"))?;
            Ok::<_, std::io::Error>(part)
        });
        let events = SseStream::from_bytes_stream(bytes);
        futures::pin_mut!(events);
        while let Some(event) = events.next().await {
            let event = event.map_err(|_| unreadable())?;
            let Some(data) = event.data.filter(|s| !s.is_empty()) else {
                continue;
            };
            if event.event.as_deref().is_some_and(|v| v != "message") {
                return Err(unreadable());
            }
            if let Some(result) = decode(data.as_bytes(), id, cx)? {
                return Ok(result);
            }
        }
        return Err(unreadable());
    }
    if !mime.eq_ignore_ascii_case("application/json") {
        return Err(unreadable());
    }
    let mut bytes = Vec::new();
    while let Some(part) = response.chunk().await.map_err(|_| unreadable())? {
        if part.len() > MAX_REPLY - bytes.len() {
            return Err(unreadable());
        }
        bytes.extend_from_slice(&part);
    }
    decode(&bytes, id, cx)?.ok_or_else(unreadable)
}

fn decode(
    bytes: &[u8],
    id: &RequestId,
    cx: Option<&ToolContext>,
) -> Result<Option<Answer>, Failure> {
    let message: ServerJsonRpcMessage = crate::wire::decode(bytes).map_err(|problem| {
        // A wrapper tool may use this transport inside its own attempt.
        if problem == crate::wire::Rejection::Ambiguous
            && let Some(cx) = cx
        {
            cx.forbid_unknown_retry();
        }
        unreadable()
    })?;
    match message {
        ServerJsonRpcMessage::Response(reply) if &reply.id == id => {
            Ok(Some(Answer::Result(Box::new(reply.result))))
        }
        ServerJsonRpcMessage::Error(reply) if reply.id.as_ref() == Some(id) => {
            // A server diagnostic may echo session headers or credentials.
            Ok(Some(Answer::Rpc(ErrorData::new(
                reply.error.code,
                "MCP request refused",
                None,
            ))))
        }
        ServerJsonRpcMessage::Notification(_) => Ok(None),
        _ => Err(unreadable()),
    }
}
