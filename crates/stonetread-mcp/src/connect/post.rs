//! The rmcp worker still prepares each protocol message and its headers.
//! Read the POST body here, before conversion to a typed JSON-RPC response.
use super::{EventIssue, EventIssues};
use crate::wire::{self, Rejection};
use futures::{StreamExt, stream::BoxStream};
use http::{StatusCode, header};
use reqwest::{RequestBuilder, Response};
use rmcp::model::{RequestId, ServerJsonRpcMessage};
use rmcp::transport::streamable_http_client::{
    AuthRequiredError, HttpStatusError, InsufficientScopeError, SseError, StreamableHttpError,
    StreamableHttpPostResponse as Reply, StreamableHttpResponseLimits,
};
use sse_stream::{Sse, SseStream};

type Error = StreamableHttpError<reqwest::Error>;

fn failed(response: &Response) -> Error {
    let status = response.status();
    if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
        let retry = response
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| std::str::from_utf8(v.as_bytes()).ok())
            .map(str::to_owned);
        return HttpStatusError::new(status.as_u16(), retry).into();
    }
    Error::UnexpectedServerResponse(format!("HTTP {}", status.as_u16()).into())
}

fn invalid() -> Error {
    Error::UnexpectedServerResponse("unreadable MCP response".into())
}

async fn read_body(response: &mut Response, limit: usize) -> Result<Vec<u8>, Error> {
    let large = || Error::ResponseBodyTooLarge { max_size: limit };
    if response
        .content_length()
        .is_some_and(|len| len > limit as u64)
    {
        return Err(large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| Error::Client(e.without_url()))?
    {
        if chunk.len() > limit - body.len() {
            return Err(large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

pub(super) async fn send(
    request: RequestBuilder,
    id: Option<&RequestId>,
    issues: &EventIssues,
    limits: StreamableHttpResponseLimits,
) -> Result<Reply, Error> {
    let mut response = request
        .send()
        .await
        .map_err(|e| Error::Client(e.without_url()))?;
    let status = response.status();
    // No challenge, diagnostic body or session ID is needed to classify these.
    match status {
        StatusCode::ACCEPTED | StatusCode::NO_CONTENT => return Ok(Reply::Accepted),
        StatusCode::UNAUTHORIZED => {
            return Err(Error::AuthRequired(AuthRequiredError::new(String::new())));
        }
        StatusCode::FORBIDDEN => {
            return Err(Error::InsufficientScope(InsufficientScopeError::new(
                String::new(),
                None,
            )));
        }
        StatusCode::TOO_MANY_REQUESTS => return Err(failed(&response)),
        _ => {}
    }
    let mime = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .unwrap_or_default()
        .trim();
    let session = response
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    if status.is_success() && mime.eq_ignore_ascii_case("text/event-stream") {
        return Ok(Reply::Sse(
            events(response, limits.max_sse_event_size),
            session,
        ));
    }
    if !mime.eq_ignore_ascii_case("application/json") {
        return if !status.is_success() {
            Err(failed(&response))
        } else if id.is_none() {
            Ok(Reply::Accepted)
        } else {
            Err(invalid())
        };
    }
    let body = match read_body(&mut response, limits.max_json_response_size).await {
        Ok(body) => body,
        Err(_) if status.is_server_error() => return Err(failed(&response)),
        Err(error) => return Err(error),
    };
    match wire::decode::<ServerJsonRpcMessage>(&body) {
        Err(Rejection::Ambiguous) => {
            if let Some(id) = id {
                issues.mark(id.clone(), EventIssue::Ambiguous);
            }
            Err(invalid())
        }
        // Servers can return a JSON-RPC error together with HTTP 4xx or 5xx.
        Ok(message) if status.is_success() || matches!(message, ServerJsonRpcMessage::Error(_)) => {
            Ok(Reply::Json(message, session))
        }
        _ if !status.is_success() => Err(failed(&response)),
        _ if id.is_none() => Ok(Reply::Accepted),
        _ => {
            if let Some(id) = id {
                issues.mark(id.clone(), EventIssue::Invalid);
            }
            Err(invalid())
        }
    }
}

#[derive(Debug)]
pub(super) enum StreamFault {
    Limit,
    Interrupted,
}
impl std::fmt::Display for StreamFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("incomplete MCP stream")
    }
}
impl std::error::Error for StreamFault {}

// Bound a single event before the SSE parser buffers it. CRLF counts once
// even across chunks. A comment uses line space but is not part of the data.
#[derive(Default)]
struct Budget {
    used: usize,
    line: usize,
    comment: bool,
    cr: bool,
}

impl Budget {
    fn charge(&mut self, bytes: &[u8], limit: usize) -> Result<(), StreamFault> {
        for &byte in bytes {
            let joined = self.cr && byte == b'\n';
            self.cr = byte == b'\r';
            if joined {
                continue;
            }
            if self.cr || byte == b'\n' {
                if self.line == 0 {
                    self.used = 0;
                } else if !self.comment {
                    self.used += self.line + 1;
                }
                self.line = 0;
            } else {
                if self.line == 0 {
                    self.comment = byte == b':';
                }
                self.line += 1;
            }
            if self.used + self.line > limit {
                return Err(StreamFault::Limit);
            }
        }
        Ok(())
    }
}

fn events(response: Response, limit: usize) -> BoxStream<'static, Result<Sse, SseError>> {
    let mut budget = Budget::default();
    let bytes = response.bytes_stream().map(move |part| {
        let part = part.map_err(|_| StreamFault::Interrupted)?;
        budget.charge(&part, limit)?;
        Ok::<_, StreamFault>(part)
    });
    SseStream::from_bytes_stream(bytes).boxed()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_budget_counts_folded_lines_across_chunks_and_resets_only_between_events() {
        let mut limit = Budget::default();
        for bytes in [
            b": hi\r".as_slice(),
            b"\ndata:1\r",
            b"\ndata:2\n",
            b"\n",
            b"data:3\r\r",
            b"data:4\n",
        ] {
            limit.charge(bytes, 14).unwrap();
        }
        assert!(limit.charge(b"data:5\n", 14).is_ok());
        assert!(matches!(limit.charge(b"x", 14), Err(StreamFault::Limit)));
        let mut split = Budget::default();
        assert!(split.charge(b"data:1\r", 7).is_ok());
        assert!(split.charge(b"\n", 7).is_ok());
        assert!(split.charge(b"data:2", 7).is_err());
    }
}
