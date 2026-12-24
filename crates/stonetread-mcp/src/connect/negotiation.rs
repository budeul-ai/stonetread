//! Gate rmcp Auto's single transition to initialize. Its reqwest backend normally rewrites
//! unrelated 4xx responses as correlated discovery errors, losing status and original ID.
//! Preserve them for this one POST. All subsequent exchanges use rmcp's HTTP backend.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::StreamExt;
use http::{StatusCode, header};
use reqwest::{RequestBuilder, Response};
use rmcp::model::{
    DiscoverResult, ErrorCode, ErrorData, ProtocolVersion, RequestId, ServerJsonRpcMessage,
    ServerResult,
};
use rmcp::transport::streamable_http_client::{
    HttpStatusError, StreamableHttpError, StreamableHttpPostResponse,
};
use serde::Deserialize;
use sse_stream::SseStream;
use tokio::time::Instant;

type Error = StreamableHttpError<reqwest::Error>;
const LIMIT: usize = 1024 * 1024;
// Finish before rmcp 3.15's 10-second fallback. The transport separately refuses an
// initialize without a positive signal, even if scheduling delays the timer.
const PROBE_TIMEOUT: Duration = Duration::from_secs(9);

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Reply {
    Current {
        jsonrpc: String,
        id: RequestId,
        result: Box<DiscoverResult>,
    },
    Refused {
        jsonrpc: String,
        id: RequestId,
        error: Refusal,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Refusal {
    code: ErrorCode,
    message: String,
}

fn invalid() -> Error {
    Error::UnexpectedServerResponse("invalid MCP discovery response".into())
}

fn supports_initialize(message: &str) -> bool {
    const PREFIX: &str =
        "Bad Request: Unsupported protocol version: 2026-07-28. Supported versions: ";
    let Some(versions) = message.strip_prefix(PREFIX) else {
        return false;
    };
    let mut found = false;
    for version in versions.split(", ") {
        match version {
            "2025-11-25" => found = true,
            "2024-11-05" | "2025-03-26" | "2025-06-18" => {}
            _ => return false,
        }
    }
    found
}

pub(super) async fn discover(
    request: RequestBuilder,
    id: &RequestId,
    allow_initialize: &AtomicBool,
) -> Result<StreamableHttpPostResponse, Error> {
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let (status, reply) = tokio::time::timeout_at(deadline, receive(request))
        .await
        .map_err(|_| invalid())??;
    if Instant::now() >= deadline {
        return Err(invalid());
    }
    let message = match reply {
        Reply::Current {
            jsonrpc,
            id: actual,
            result,
        } if status == StatusCode::OK
            && jsonrpc == "2.0"
            && &actual == id
            && result.result_type.is_complete()
            && result.capabilities.tools.is_some()
            && result
                .supported_versions
                .contains(&ProtocolVersion::V_2026_07_28) =>
        {
            ServerJsonRpcMessage::response(ServerResult::DiscoverResult(*result), actual)
        }
        Reply::Refused {
            jsonrpc,
            id: actual,
            error,
        } if jsonrpc == "2.0" => {
            let method_missing = status == StatusCode::OK
                && &actual == id
                && error.code == ErrorCode::METHOD_NOT_FOUND
                && error.message.eq_ignore_ascii_case("Method not found");
            let unsupported = status == StatusCode::BAD_REQUEST
                && (&actual == id
                    || matches!(actual, RequestId::String(ref s) if s.as_ref() == "server-error"))
                && error.code == ErrorCode::INVALID_REQUEST
                && supports_initialize(&error.message);
            if !method_missing && !unsupported {
                return Err(invalid());
            }
            allow_initialize.store(true, Ordering::Release);
            // Only a validated middleware rejection may lack the original numeric id.
            ServerJsonRpcMessage::error(
                ErrorData::new(error.code, "discovery unsupported", None),
                Some(id.clone()),
            )
        }
        _ => return Err(invalid()),
    };
    Ok(StreamableHttpPostResponse::Json(message, None))
}

async fn receive(request: RequestBuilder) -> Result<(StatusCode, Reply), Error> {
    let mut response = request
        .send()
        .await
        .map_err(|e| Error::Client(e.without_url()))?;
    let status = response.status();
    if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
        return Err(HttpStatusError::new(status.as_u16(), None).into());
    }
    if !matches!(status, StatusCode::OK | StatusCode::BAD_REQUEST) {
        return Err(Error::UnexpectedServerResponse(
            format!("HTTP {}", status.as_u16()).into(),
        ));
    }
    if response.headers().contains_key("mcp-session-id")
        || response
            .content_length()
            .is_some_and(|len| len > LIMIT as u64)
    {
        return Err(invalid());
    }
    let mime = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .ok_or_else(invalid)?
        .trim();
    if mime.eq_ignore_ascii_case("text/event-stream") && status == StatusCode::OK {
        return Ok((status, sse(response).await?));
    }
    if !mime.eq_ignore_ascii_case("application/json") {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| invalid())? {
        if chunk.len() > LIMIT - bytes.len() {
            return Err(invalid());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok((
        status,
        serde_json::from_slice(&bytes).map_err(|_| invalid())?,
    ))
}

async fn sse(response: Response) -> Result<Reply, Error> {
    let mut remaining = LIMIT;
    let bytes = response.bytes_stream().map(move |part| {
        let part = part.map_err(|_| invalid())?;
        remaining = remaining.checked_sub(part.len()).ok_or_else(invalid)?;
        Ok::<_, Error>(part)
    });
    let events = SseStream::from_bytes_stream(bytes);
    futures::pin_mut!(events);
    while let Some(event) = events.next().await {
        let event = event.map_err(|_| invalid())?;
        let Some(data) = event.data.filter(|s| !s.is_empty()) else {
            continue;
        };
        if event.event.as_deref().is_some_and(|name| name != "message") {
            return Err(invalid());
        }
        return serde_json::from_str(&data).map_err(|_| invalid());
    }
    Err(invalid())
}
