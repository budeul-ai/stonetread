//! Shared defaults, retry-before-output policy and bounded SSE transport.
use std::time::{Duration, SystemTime};

use futures::StreamExt;
use serde_json::Value;
use stonetread_core::model::{
    FinishReason, ModelError, ModelEvent, ModelParams, ModelRequest, ModelSpec, ModelStream,
    Thinking, Usage,
};

/// How long to wait for a connection, and for the next bytes of a response. A response is
/// a stream with no total time limit: a long answer is not a failure.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const READ_TIMEOUT: Duration = Duration::from_secs(120);

pub(crate) fn params(request: &ModelRequest, spec: Option<&ModelSpec>) -> ModelParams {
    let base = spec.map(|spec| &spec.params);
    let mut params = ModelParams::new();
    params.temperature = request
        .params
        .temperature
        .or(base.and_then(|p| p.temperature));
    params.top_p = request.params.top_p.or(base.and_then(|p| p.top_p));
    params.max_tokens = request
        .params
        .max_tokens
        .or(base.and_then(|p| p.max_tokens));
    params.thinking = match spec.map(|spec| spec.thinking) {
        Some(Thinking::Always | Thinking::Never) => None,
        _ => request.params.thinking.or(base.and_then(|p| p.thinking)),
    };
    params.extra = base.map_or_default(|p| p.extra.clone());
    params.extra.extend(request.params.extra.clone());
    params
}

pub(crate) async fn send(
    name: &str,
    request: reqwest::RequestBuilder,
    max_retries: u32,
    reader: impl EventReader + Clone + Sync,
) -> Result<ModelStream, ModelError> {
    let mut attempt = 0;
    let result = loop {
        let (error, retry_after) = match request
            .try_clone()
            .ok_or_else(|| ModelError::Config("model request cannot be retried".into()))?
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => {
                let wait = retry_after(&response);
                match start_response(response, reader.clone(), max_retries > 0).await {
                    Ok(stream) => break Ok(stream),
                    Err(failure) => (failure.error, wait.max(failure.retry_after)),
                }
            }
            // With private errors and no attempts left, an error body cannot
            // affect retry timing or the public diagnosis. A slow peer should
            // not keep the caller waiting after it already rejected the request.
            Ok(response) if reader.framing().configured() && attempt == max_retries => (
                ModelError::Api {
                    status: response.status().as_u16(),
                    code: None,
                    message: "model request rejected".into(),
                    request_id: None,
                },
                None,
            ),
            Ok(response) => api_error(response, reader.framing()).await,
            Err(error) => (ModelError::Transport(error.to_string()), None),
        };
        if attempt >= max_retries || !error.is_retryable() {
            break Err(error);
        }
        let wait = retry_after.unwrap_or_else(|| Duration::from_millis(250 << attempt.min(5)));
        // A long quota reset (for example a daily limit) exceeds the local
        // retry budget. Don't send another request ahead of the reset.
        if wait > Duration::from_secs(10) {
            break Err(error);
        }
        tracing::warn!(provider = %name, attempt, ?wait, "model request failed; trying again");
        tokio::time::sleep(wait).await;
        attempt += 1;
    };
    if attempt > 0
        && let Some(span) = inference_span()
    {
        span.record("stonetread.model.retries", i64::from(attempt));
    }
    result
}

// A provider may be called outside the engine or inside a wrapper. Don't
// annotate an application's unrelated span if tracing is filtered.
fn inference_span() -> Option<tracing::Span> {
    let span = tracing::Span::current();
    (span.metadata()?.name() == "stonetread.model").then_some(span)
}

// A provider may send its retry delay inside an SSE error frame. Keep it
// private to transport: after the first output no retries are allowed.
struct StreamFailure {
    error: ModelError,
    retry_after: Option<Duration>,
}

impl From<ModelError> for StreamFailure {
    fn from(error: ModelError) -> Self {
        Self {
            error,
            retry_after: None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Framing {
    Events(Option<usize>),
    Json(usize),
}

impl Default for Framing {
    fn default() -> Self {
        Self::Events(None)
    }
}

impl Framing {
    pub(crate) fn configured(self) -> bool {
        self.limit().is_some()
    }
    fn limit(self) -> Option<usize> {
        match self {
            Self::Json(limit) => Some(limit),
            Self::Events(limit) => limit,
        }
    }
}

async fn json_payload(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<crate::sse::Payload, ModelError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| ModelError::Transport("incomplete model response".into()))?
    {
        if chunk.len() > limit - bytes.len() {
            return Err(ModelError::Protocol("JSON response too large".into()));
        }
        bytes.extend_from_slice(&chunk);
    }
    let data = String::from_utf8(bytes)
        .map_err(|_| ModelError::Protocol("invalid JSON response encoding".into()))?;
    Ok(crate::sse::Payload {
        data,
        error_event: false,
    })
}

// Some endpoints omit Content-Type for a complete answer. Only the
// explicit JSON path may do so, and it still validates the whole reply.
fn json_media(response: &reqwest::Response, media: &str) -> bool {
    let mut types = response
        .headers()
        .get_all(reqwest::header::CONTENT_TYPE)
        .iter();
    let Some(value) = types.next() else {
        return true;
    };
    types.next().is_none()
        && (value.as_bytes().iter().all(u8::is_ascii_whitespace)
            || media.eq_ignore_ascii_case("application/json")
            || media.to_ascii_lowercase().ends_with("+json"))
}

/// Inspect the first outcome before a possible retry. Once handed off to
/// the caller, even a stream error before the first byte cannot cause a resend.
async fn start_response(
    response: reqwest::Response,
    reader: impl EventReader,
    retry: bool,
) -> Result<ModelStream, StreamFailure> {
    let media = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|header| header.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    if let Framing::Json(_) = reader.framing() {
        if !json_media(&response, media) {
            return Err(ModelError::Protocol("expected a JSON model response".into()).into());
        }
    } else if !media.eq_ignore_ascii_case("text/event-stream") {
        if media.eq_ignore_ascii_case("application/json") {
            let (error, retry_after) = api_error(response, reader.framing()).await;
            return Err(StreamFailure { error, retry_after });
        }
        return Err(ModelError::Protocol(format!(
            "expected text/event-stream, received {}",
            clip(media)
        ))
        .into());
    }
    if let Some(limit) = reader.framing().limit()
        && response
            .content_length()
            .is_some_and(|len| len > limit as u64)
    {
        return Err(ModelError::Protocol("model response too large".into()).into());
    }
    let hand_off = !retry && matches!(reader.framing(), Framing::Events(Some(_)));
    let mut events = Box::pin(read_response(response, reader));
    let first = if hand_off {
        None
    } else {
        let event = events.next().await.ok_or_else(|| {
            ModelError::Transport("the provider returned an empty stream".into())
        })??;
        Some(Ok(event))
    };
    Ok(Box::pin(
        futures::stream::iter(first)
            .chain(events)
            .filter_map(|result| std::future::ready(result.map_err(|f| f.error).transpose())),
    ))
}

/// A provider may publish trailing usage after its finish reason. End only
/// on its terminal marker or on EOF with a finish reason already received.
pub(crate) trait EventReader: Send + 'static {
    fn framing(&self) -> Framing {
        Framing::default()
    }
    fn read(&mut self, payload: &str) -> Result<Vec<ModelEvent>, ModelError>;
    /// The actual model returned by this response, when reported.
    fn response_model(&self) -> Option<&str>;
    /// Hosted actions count as progress even when they produce no application event.
    fn observed(&self) -> bool {
        false
    }
    /// Commit provider history and return cumulative usage only after all
    /// trailing data has been read successfully.
    fn finalize(&self) -> Result<Option<Usage>, ModelError> {
        Ok(None)
    }
    fn done(&self) -> bool;
    fn finish(self) -> Option<FinishReason>;
}

fn read_response(
    response: reqwest::Response,
    mut reader: impl EventReader,
) -> impl futures::Stream<Item = Result<Option<ModelEvent>, StreamFailure>> + Send + 'static {
    async_stream::try_stream! {
        let mut lines = match reader.framing() {
            Framing::Events(limit)=>crate::sse::payloads(response,limit).boxed(),
            Framing::Json(limit)=>futures::stream::once(json_payload(response,limit)).boxed(),
        };
        while let Some(payload) = lines.next().await {
            let payload = payload?;
            let events = if payload.error_event {
                Err(stream_error(&payload.data))
            } else {
                reader.read(&payload.data)
            }.map_err(|error| StreamFailure {
                error,
                retry_after: rpc_retry_delay(&payload.data),
            })?;
            if events.is_empty() && reader.observed() {
                yield None;
            }
            for event in events {
                yield Some(event);
            }
            if reader.done() {
                break;
            }
        }
        if let Some(usage) = reader.finalize()? {
            yield Some(ModelEvent::Usage(usage));
        }
        // Only record metadata from the stream that survived retries.
        if let Some(name) = reader.response_model()
            && !name.is_empty() && name.len() <= 256
            && !name.contains("://")
            && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"_-.:/".contains(&c))
            && let Some(span) = inference_span()
        {
            span.record("gen_ai.response.model", name);
        }
        let reason = reader.finish().ok_or_else(|| ModelError::Transport(
            "the response ended before the model finished".into(),
        ))?;
        yield Some(ModelEvent::Finish(reason));
    }
}

fn retry_after(response: &reqwest::Response) -> Option<Duration> {
    let value = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?;
    retry_delay(value.trim(), SystemTime::now())
}

pub(crate) fn retry_delay(value: &str, now: SystemTime) -> Option<Duration> {
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let deadline = httpdate::parse_http_date(value).ok()?;
    Some(deadline.duration_since(now).unwrap_or_default())
}

async fn api_error(
    response: reqwest::Response,
    framing: Framing,
) -> (ModelError, Option<Duration>) {
    const ERROR_BODY_LIMIT: usize = 16 * 1024;
    let limit = framing
        .limit()
        .unwrap_or(ERROR_BODY_LIMIT)
        .min(ERROR_BODY_LIMIT);
    let wait = retry_after(&response);
    let status = response.status().as_u16();
    let request_id = response
        .headers()
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let mut bytes = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(Ok(chunk)) = chunks.next().await {
        let retain = chunk.len().min(limit - bytes.len());
        bytes.extend_from_slice(&chunk[..retain]);
        if bytes.len() == limit {
            break;
        }
    }
    let body = String::from_utf8_lossy(&bytes);
    let (rpc_status, code, message) = parse_error(&body);
    let status = if status == 200 {
        rpc_status.unwrap_or(status)
    } else {
        status
    };
    let delay = wait.max(rpc_retry_delay(&body));
    (
        ModelError::Api {
            status,
            code,
            message,
            request_id,
        },
        delay,
    )
}

/// Google APIs can signal a wait using a protobuf duration in the JSON body.
fn rpc_retry_delay(body: &str) -> Option<Duration> {
    let root = serde_json::from_str::<Value>(body).ok()?;
    let root = root.get(0).unwrap_or(&root);
    root.get("error")
        .unwrap_or(root)
        .get("details")?
        .as_array()?
        .iter()
        .find_map(|item| {
            if item["@type"] != "type.googleapis.com/google.rpc.RetryInfo" {
                return None;
            }
            let seconds = item["retryDelay"]
                .as_str()?
                .strip_suffix('s')?
                .parse()
                .ok()?;
            Duration::try_from_secs_f64(seconds).ok()
        })
}

/// An RPC error in a successful SSE response can carry its own numeric HTTP
/// status alongside a symbolic code (e.g. 503 and UNAVAILABLE).
pub(crate) fn stream_error(payload: &str) -> ModelError {
    let (status, code, message) = parse_error(payload);
    ModelError::Api {
        status: status.unwrap_or(200),
        code,
        message,
        request_id: None,
    }
}

pub(crate) fn read_error(body: &str) -> (Option<String>, String) {
    let (_, code, message) = parse_error(body);
    (code, message)
}

/// The code and message in an error body. Services wrap them differently:
/// `{"error": {"code", "message"}}` or `{"code", "message"}`, and a streaming request's
/// error can come with a `data:` prefix.
fn parse_error(body: &str) -> (Option<u16>, Option<String>, String) {
    let text = body.trim();
    let text = text.strip_prefix("data:").map_or(text, str::trim);
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        // The size limit can cut a JSON body in the middle of a private field.
        let message = if text.starts_with(['{', '[']) {
            "provider returned malformed or oversized JSON".to_owned()
        } else {
            clip(text)
        };
        return (None, None, message);
    };
    let value = value.get(0).unwrap_or(&value);
    let error = value
        .get("error")
        .filter(|error| error.is_object())
        .unwrap_or(value);
    let status = error["code"]
        .as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .filter(|n| (400..=599).contains(n));
    let code = match error.get("code") {
        Some(Value::String(code)) => Some(clip(code)),
        Some(Value::Number(code)) => Some(
            error
                .get("status")
                .and_then(Value::as_str)
                .map_or_else(|| code.to_string(), clip),
        ),
        _ => None,
    };
    // Error details can include request fragments and private replay data.
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| error.get("detail").and_then(Value::as_str))
        .or_else(|| value.get("error").and_then(Value::as_str))
        .or_else(|| value.as_str())
        .map_or_else(
            || "provider returned an error without a message".to_owned(),
            clip,
        );
    (status, code, message)
}

/// Enough of an unexpected body to recognize it, and no more.
pub(crate) fn clip(text: &str) -> String {
    const LIMIT: usize = 300;
    match text.char_indices().nth(LIMIT) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}
