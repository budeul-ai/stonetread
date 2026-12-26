//! Application-only Chat Completions settings and per-request user content.
use std::collections::HashSet;
use std::io::{self, Write};
use std::time::{Duration, Instant};

use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};
use stonetread_core::{
    limits::MAX_PAYLOAD_BYTES,
    model::{ChatMessage, ModelError},
};

use crate::transport::{self, Framing};

/// Opt-in transport settings for Chat Completions. Configure these on the
/// application side. They are never read from model parameters or saved with a run.
///
/// Configured clients don't follow redirects or retry by default. They require
/// a finish reason and return errors without provider text or identifiers.
/// Byte limits default to [`MAX_PAYLOAD_BYTES`]. Timeouts default to 10 seconds
/// for a connection and 120 seconds for the next read or a complete JSON reply.
#[derive(Clone)]
#[must_use]
pub struct ChatOptions {
    headers: HeaderMap,
    json_models: HashSet<String>,
    connect: Duration,
    read: Duration,
    json: Duration,
    request_bytes: usize,
    json_bytes: usize,
    stream_bytes: usize,
}

impl Default for ChatOptions {
    fn default() -> Self {
        Self {
            headers: HeaderMap::new(),
            json_models: HashSet::new(),
            connect: transport::CONNECT_TIMEOUT,
            read: transport::READ_TIMEOUT,
            json: transport::READ_TIMEOUT,
            request_bytes: MAX_PAYLOAD_BYTES,
            json_bytes: MAX_PAYLOAD_BYTES,
            stream_bytes: MAX_PAYLOAD_BYTES,
        }
    }
}

impl ChatOptions {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a fixed application header to every request to this provider.
    /// Use only trusted configuration. Authentication and HTTP framing
    /// belong to the transport. Duplicate names are rejected regardless of case.
    pub fn header(mut self, name: &str, value: &str) -> Result<Self, ModelError> {
        let invalid = || ModelError::Config("invalid or reserved model request header".into());
        let key = HeaderName::from_bytes(name.as_bytes()).map_err(|_| invalid())?;
        if self.headers.contains_key(&key)
            || value.trim().is_empty()
            || matches!(
                key.as_str(),
                "authorization"
                    | "host"
                    | "connection"
                    | "transfer-encoding"
                    | "te"
                    | "trailer"
                    | "accept"
                    | "accept-encoding"
                    | "cookie"
                    | "set-cookie"
                    | "expect"
                    | "upgrade"
                    | "forwarded"
                    | "origin"
                    | "referer"
                    | "user-agent"
                    | "via"
                    | "x-http-method-override"
            )
            || ["content-", "proxy-", "sec-", "x-forwarded-"]
                .iter()
                .any(|prefix| key.as_str().starts_with(prefix))
        {
            return Err(invalid());
        }
        let mut val = HeaderValue::from_str(value).map_err(|_| invalid())?;
        val.set_sensitive(true);
        self.headers.try_insert(key, val).map_err(|_| invalid())?;
        Ok(self)
    }

    /// Ask for one complete JSON response from this exact model.
    /// Other models at the same endpoint continue to use SSE.
    pub fn json_model(mut self, model: impl Into<String>) -> Self {
        self.json_models.insert(model.into());
        self
    }

    /// Limit the serialized JSON request, including any inline media.
    pub fn max_request_bytes(mut self, bytes: usize) -> Self {
        self.request_bytes = bytes;
        self
    }
    /// Limit one complete JSON response.
    pub fn max_json_bytes(mut self, bytes: usize) -> Self {
        self.json_bytes = bytes;
        self
    }
    /// Limit the whole SSE body, including blank lines and comments.
    pub fn max_stream_bytes(mut self, bytes: usize) -> Self {
        self.stream_bytes = bytes;
        self
    }
    /// Limit connection establishment.
    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect = timeout;
        self
    }
    /// Limit each network read. A run may also impose an overall deadline.
    pub fn read_timeout(mut self, timeout: Duration) -> Self {
        self.read = timeout;
        self
    }
    /// Limit each complete JSON exchange, including response body reads.
    pub fn json_timeout(mut self, timeout: Duration) -> Self {
        self.json = timeout;
        self
    }

    pub(super) fn client(&self, base: &str) -> Result<reqwest::Client, ModelError> {
        let valid = reqwest::Url::parse(base).is_ok_and(|url| {
            matches!(url.scheme(), "https" | "http")
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        });
        if !valid
            || self.json_models.iter().any(|name| name.trim().is_empty())
            || [self.request_bytes, self.json_bytes, self.stream_bytes].contains(&0)
            || [self.connect, self.read, self.json]
                .iter()
                .any(|t| t.is_zero() || Instant::now().checked_add(*t).is_none())
        {
            return Err(ModelError::Config(
                "invalid Chat Completions endpoint, model or limits".into(),
            ));
        }
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(self.connect)
            .read_timeout(self.read)
            .build()
            .map_err(|_| ModelError::Config("cannot build model HTTP client".into()))
    }

    // Model names are observable metadata. An endpoint can mistakenly
    // echo a routing header there, including on a successful response.
    pub(super) fn protected_values(&self, key: &str) -> Vec<HeaderValue> {
        let mut values: Vec<_> = self.headers.values().cloned().collect();
        if let Ok(mut key) = HeaderValue::from_str(key) {
            key.set_sensitive(true);
            values.push(key);
        }
        values
    }

    pub(super) fn framing(&self, model: &str) -> Framing {
        if self.json_models.contains(model) {
            Framing::Json(self.json_bytes)
        } else {
            Framing::Events(Some(self.stream_bytes))
        }
    }

    pub(super) fn prepare(
        &self,
        request: reqwest::RequestBuilder,
        body: &Value,
        framing: Framing,
    ) -> Result<reqwest::RequestBuilder, ModelError> {
        let mut output = Limited {
            bytes: Vec::new(),
            limit: self.request_bytes,
        };
        serde_json::to_writer(&mut output, body)
            .map_err(|_| ModelError::Config("model request exceeds its byte limit".into()))?;
        let request = request
            .headers(self.headers.clone())
            .header(CONTENT_TYPE, "application/json")
            .body(output.bytes);
        Ok(match framing {
            Framing::Json(_) => request.timeout(self.json),
            Framing::Events(_) => request,
        })
    }
}

struct Limited {
    bytes: Vec<u8>,
    limit: usize,
}

impl Write for Limited {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.bytes.len() {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Parts for a single user message, supplied only on the call that needs them.
/// The host resolves references and checks access before adding a URL or file.
/// The original text is replaced. Include any text the model should receive.
#[must_use]
pub struct ChatContent {
    index: usize,
    parts: Vec<Value>,
}

impl ChatContent {
    /// Zero-based position in the original [`ModelRequest`](stonetread_core::model::ModelRequest).
    pub fn new(index: usize) -> Self {
        Self {
            index,
            parts: vec![],
        }
    }
    /// Append an ordinary text part.
    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.parts.push(json!({"type":"text","text":text.into()}));
        self
    }
    /// Append an image by URL, including inline data URLs.
    pub fn image_url(mut self, url: impl Into<String>) -> Self {
        self.parts
            .push(json!({"type":"image_url","image_url":{"url":url.into()}}));
        self
    }
    /// Append an inline file, such as a PDF data URL.
    pub fn file_data(mut self, name: impl Into<String>, data: impl Into<String>) -> Self {
        self.parts
            .push(json!({"type":"file","file":{"filename":name.into(),"file_data":data.into()}}));
        self
    }
    pub(super) fn bind(mut self, messages: &[ChatMessage]) -> Result<Self, ModelError> {
        if self.parts.is_empty() || !messages.get(self.index).is_some_and(user) {
            return Err(ModelError::Config(
                "chat content must address a user message".into(),
            ));
        }
        // Hidden tool calls may be removed before encoding. Pin the user's
        // ordinal before that projection so the parts cannot move to a peer.
        self.index = messages[..self.index].iter().filter(|m| user(m)).count();
        Ok(self)
    }
    pub(super) fn apply(
        self,
        messages: &[ChatMessage],
        body: &mut Value,
    ) -> Result<(), ModelError> {
        let (index, _) = messages
            .iter()
            .enumerate()
            .filter(|(_, m)| user(m))
            .nth(self.index)
            .ok_or_else(|| ModelError::Config("chat content lost its user message".into()))?;
        let content = body
            .get_mut("messages")
            .and_then(|rows| rows.get_mut(index))
            .and_then(|row| row.get_mut("content"))
            .ok_or_else(|| ModelError::Config("invalid chat message encoding".into()))?;
        *content = Value::Array(self.parts);
        Ok(())
    }
}
fn user(message: &ChatMessage) -> bool {
    matches!(
        message,
        ChatMessage::User {
            framework: None,
            ..
        }
    )
}

// An endpoint can echo credentials in the error body, request ID, or URL.
pub(super) fn private_error(error: ModelError) -> ModelError {
    match error {
        ModelError::Api { status, .. } => ModelError::Api {
            status,
            code: None,
            message: "model request rejected".into(),
            request_id: None,
        },
        ModelError::Transport(_) => {
            ModelError::Transport("model connection failed or timed out".into())
        }
        ModelError::Protocol(_) => {
            ModelError::Protocol("invalid or oversized model response".into())
        }
        other => other,
    }
}
