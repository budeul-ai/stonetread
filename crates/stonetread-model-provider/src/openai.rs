//! A provider for any service that speaks the `OpenAI` chat completions API with streaming.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use stonetread_core::model::{
    ChatMessage, FinishReason, ModelError, ModelEvent, ModelParams, ModelProvider, ModelRequest,
    ModelSpec, ModelStream, Thinking, Usage,
};

use crate::sse::DataLines;
use crate::{QWEN_API_KEY, QWEN_BASE_URL};

/// Where Qwen Cloud's OpenAI-compatible API lives when `QWEN_BASE_URL` is not set.
const QWEN_DEFAULT_BASE_URL: &str = "https://token-plan.maas.qwencloudapi.com/compatible-mode/v1";

/// How long to wait for a connection, and for the next bytes of a response. A response is
/// a stream with no total time limit: a long answer is not a failure.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const READ_TIMEOUT: Duration = Duration::from_secs(120);

/// A chat completions service.
///
/// A request that fails before any of its response has arrived is sent again, up to
/// [`max_retries`](Self::max_retries) times, when the failure is one that can pass: the
/// service was busy, or could not be reached. A response that breaks partway is not
/// retried, because part of it has already been passed on.
#[derive(Clone)]
pub struct OpenAiCompatible {
    name: String,
    base_url: String,
    api_key: String,
    http: reqwest::Client,
    max_retries: u32,
    thinking_field: Option<String>,
    models: HashMap<String, ModelSpec>,
}

impl OpenAiCompatible {
    /// A provider called `name` at `base_url`, the address that `/chat/completions` is
    /// appended to.
    pub fn new(
        name: impl Into<String>,
        base_url: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Result<Self, ModelError> {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .build()
            .map_err(|error| ModelError::Config(error.to_string()))?;
        Ok(Self {
            name: name.into(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            api_key: api_key.into(),
            http,
            max_retries: 2,
            thinking_field: None,
            models: HashMap::new(),
        })
    }

    /// How many times a request that failed before answering is sent again. Default 2.
    #[must_use]
    pub fn max_retries(mut self, max_retries: u32) -> Self {
        self.max_retries = max_retries;
        self
    }

    /// The request field that turns a model's thinking on or off, for services that have
    /// one. It is sent only when a request says which it wants.
    #[must_use]
    pub fn thinking_field(mut self, field: impl Into<String>) -> Self {
        self.thinking_field = Some(field.into());
        self
    }

    /// Describes a model this provider serves: its context window, its speed, its settings
    /// (api.md "모델": `qwen_cloud()?.model("qwen3.7-plus", ModelSpec::new()..)`).
    #[must_use]
    pub fn model(mut self, name: impl Into<String>, spec: ModelSpec) -> Self {
        self.models.insert(name.into(), spec);
        self
    }

    fn body(&self, request: &ModelRequest) -> Value {
        // The model's own spec comes first and the request's settings override it (ModelSpec's
        // doc); a model that always or never thinks is not told whether to.
        let spec = self.models.get(&request.model);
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
        // Extra settings go in first, so a setting this crate names always wins.
        let mut body: Map<String, Value> = params.extra;
        body.extend(request.params.extra.clone());
        body.insert("model".into(), json!(request.model));
        body.insert(
            "messages".into(),
            Value::Array(request.messages.iter().map(wire_message).collect()),
        );
        body.insert("stream".into(), json!(true));
        body.insert("stream_options".into(), json!({ "include_usage": true }));
        if !request.tools.is_empty() {
            let tools = request
                .tools
                .iter()
                .map(|tool| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": tool.name,
                            "description": tool.description,
                            "parameters": tool.parameters,
                        },
                    })
                })
                .collect();
            body.insert("tools".into(), Value::Array(tools));
        }
        if let Some(temperature) = params.temperature {
            body.insert("temperature".into(), json!(temperature));
        }
        if let Some(top_p) = params.top_p {
            body.insert("top_p".into(), json!(top_p));
        }
        if let Some(max_tokens) = params.max_tokens {
            body.insert("max_tokens".into(), json!(max_tokens));
        }
        if let (Some(field), Some(thinking)) = (&self.thinking_field, params.thinking) {
            body.insert(field.clone(), json!(thinking));
        }
        Value::Object(body)
    }

    async fn send(&self, body: &Value) -> Result<reqwest::Response, ModelError> {
        let url = format!("{}/chat/completions", self.base_url);
        let mut attempt = 0;
        loop {
            let (error, retry_after) = match self
                .http
                .post(&url)
                .bearer_auth(&self.api_key)
                .json(body)
                .send()
                .await
            {
                Ok(response) if response.status().is_success() => return Ok(response),
                Ok(response) => {
                    let retry_after = retry_after(&response);
                    (api_error(response).await, retry_after)
                }
                Err(error) => (ModelError::Transport(error.to_string()), None),
            };
            if attempt >= self.max_retries || !error.is_retryable() {
                return Err(error);
            }
            let wait = retry_after.unwrap_or_else(|| Duration::from_millis(250 << attempt.min(5)));
            tracing::warn!(provider = %self.name, attempt, ?wait, %error, "model request failed; trying again");
            tokio::time::sleep(wait.min(Duration::from_secs(10))).await;
            attempt += 1;
        }
    }
}

impl std::fmt::Debug for OpenAiCompatible {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The key is left out on purpose.
        f.debug_struct("OpenAiCompatible")
            .field("name", &self.name)
            .field("base_url", &self.base_url)
            .field("max_retries", &self.max_retries)
            .field("thinking_field", &self.thinking_field)
            .finish_non_exhaustive()
    }
}

/// Qwen Cloud, from `QWEN_API_KEY` and, when set, `QWEN_BASE_URL`. The provider is named
/// `qwen`.
pub fn qwen_cloud() -> Result<OpenAiCompatible, ModelError> {
    let api_key = std::env::var(QWEN_API_KEY)
        .ok()
        .filter(|key| !key.is_empty())
        .ok_or_else(|| ModelError::Config(format!("{QWEN_API_KEY} is not set")))?;
    let base_url = std::env::var(QWEN_BASE_URL)
        .ok()
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| QWEN_DEFAULT_BASE_URL.to_owned());
    Ok(OpenAiCompatible::new("qwen", base_url, api_key)?.thinking_field("enable_thinking"))
}

impl ModelProvider for OpenAiCompatible {
    fn name(&self) -> &str {
        &self.name
    }

    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        Box::pin(async move {
            let response = self.send(&self.body(&request)).await?;
            Ok(read_response(response))
        })
    }

    fn model_spec(&self, model: &str) -> Option<ModelSpec> {
        self.models.get(model).cloned()
    }
}

/// Reads a streaming response into [`ModelEvent`]s.
fn read_response(response: reqwest::Response) -> ModelStream {
    let mut bytes = response.bytes_stream();
    let stream = async_stream::stream! {
            let mut lines = DataLines::default();
            let mut reader = ChunkReader::default();
            'read: while let Some(chunk) = bytes.next().await {
                let chunk = match chunk {
                    Ok(chunk) => chunk,
                    Err(error) => {
                        yield Err(ModelError::Transport(error.to_string()));
                        return;
                    }
                };
                for payload in lines.push(&chunk) {
                    match reader.read(&payload) {
                        Ok(events) => {
                            for event in events {
                                yield Ok(event);
                            }
                        }
                        Err(error) => {
                            yield Err(error);
                            return;
                        }
                    }
                    if reader.done {
                        break 'read;
                    }
                }
            }
            if !reader.done && let Some(payload) = lines.finish() {
                match reader.read(&payload) {
                    Ok(events) => {
                        for event in events {
                            yield Ok(event);
                        }
                    }
                    Err(error) => {
                        yield Err(error);
                        return;
                    }
                }
            }
            match reader.finish {
                Some(reason) => yield Ok(ModelEvent::Finish(reason)),
                // No finish reason and no end marker: the connection closed mid-answer.
                None if !reader.done => {
                    yield Err(ModelError::Transport(
                        "the response ended before the model finished".into(),
                    ));
                }
                None => yield Ok(ModelEvent::Finish(FinishReason::Stop)),
            }
    };
    Box::pin(stream)
}

fn wire_message(message: &ChatMessage) -> Value {
    match message {
        ChatMessage::System { content } => json!({ "role": "system", "content": content }),
        ChatMessage::User { content, .. } => json!({ "role": "user", "content": content }),
        ChatMessage::Assistant {
            content,
            tool_calls,
        } if tool_calls.is_empty() => {
            json!({ "role": "assistant", "content": content })
        }
        ChatMessage::Assistant {
            content,
            tool_calls,
        } => json!({
            "role": "assistant",
            "content": content,
            "tool_calls": tool_calls
                .iter()
                .map(|call| json!({
                    "id": call.id,
                    "type": "function",
                    "function": { "name": call.name, "arguments": call.arguments },
                }))
                .collect::<Vec<_>>(),
        }),
        ChatMessage::Tool {
            tool_call_id,
            content,
            ..
        } => {
            json!({ "role": "tool", "tool_call_id": tool_call_id, "content": content })
        }
    }
}

fn retry_after(response: &reqwest::Response) -> Option<Duration> {
    let seconds: u64 = response
        .headers()
        .get("retry-after")?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(Duration::from_secs(seconds))
}

async fn api_error(response: reqwest::Response) -> ModelError {
    let status = response.status().as_u16();
    let request_id = response
        .headers()
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let body = response.text().await.unwrap_or_default();
    let (code, message) = read_error(&body);
    ModelError::Api {
        status,
        code,
        message,
        request_id,
    }
}

/// The code and message in an error body. Services wrap them differently:
/// `{"error": {"code", "message"}}` or `{"code", "message"}`, and a streaming request's
/// error can come with a `data:` prefix.
fn read_error(body: &str) -> (Option<String>, String) {
    let text = body.trim();
    let text = text.strip_prefix("data:").map_or(text, str::trim);
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return (None, clip(text));
    };
    let error = value
        .get("error")
        .filter(|error| error.is_object())
        .unwrap_or(&value);
    let code = match error.get("code") {
        Some(Value::String(code)) => Some(code.clone()),
        Some(Value::Number(code)) => Some(code.to_string()),
        _ => None,
    };
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .map_or_else(|| clip(text), str::to_owned);
    (code, message)
}

/// Enough of an unexpected body to recognize it, and no more.
fn clip(text: &str) -> String {
    const LIMIT: usize = 300;
    match text.char_indices().nth(LIMIT) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// Turns the chunks of one response into [`ModelEvent`]s.
#[derive(Debug, Default)]
struct ChunkReader {
    /// Tool calls whose first piece has been seen.
    started: HashSet<u32>,
    finish: Option<FinishReason>,
    /// The end marker arrived.
    done: bool,
}

impl ChunkReader {
    fn read(&mut self, payload: &str) -> Result<Vec<ModelEvent>, ModelError> {
        if payload == "[DONE]" {
            self.done = true;
            return Ok(Vec::new());
        }
        let chunk: Chunk = serde_json::from_str(payload)
            .map_err(|error| ModelError::Protocol(format!("{error}: {}", clip(payload))))?;
        if chunk.error.is_some() {
            let (code, message) = read_error(payload);
            // The service answered 200 and then failed inside the stream.
            return Err(ModelError::Api {
                status: 200,
                code,
                message,
                request_id: chunk.id,
            });
        }

        let mut events = Vec::new();
        for choice in chunk.choices {
            let delta = choice.delta.unwrap_or_default();
            if let Some(piece) = delta.reasoning_content.filter(|piece| !piece.is_empty()) {
                events.push(ModelEvent::Reasoning(piece));
            }
            if let Some(piece) = delta.content.filter(|piece| !piece.is_empty()) {
                events.push(ModelEvent::Text(piece));
            }
            for (position, call) in delta.tool_calls.unwrap_or_default().into_iter().enumerate() {
                let index = call
                    .index
                    .unwrap_or_else(|| u32::try_from(position).unwrap_or(u32::MAX));
                let function = call.function.unwrap_or_default();
                if self.started.insert(index) {
                    events.push(ModelEvent::ToolCallStart {
                        index,
                        id: call
                            .id
                            .filter(|id| !id.is_empty())
                            .unwrap_or_else(|| format!("call_{}", uuid::Uuid::now_v7().simple())),
                        name: function.name.unwrap_or_default(),
                    });
                }
                if let Some(delta) = function.arguments.filter(|piece| !piece.is_empty()) {
                    events.push(ModelEvent::ToolCallArgs { index, delta });
                }
            }
            if let Some(reason) = choice.finish_reason {
                self.finish = Some(match reason.as_str() {
                    "stop" => FinishReason::Stop,
                    "tool_calls" | "function_call" => FinishReason::ToolCalls,
                    "length" => FinishReason::Length,
                    "content_filter" => FinishReason::ContentFilter,
                    _ => FinishReason::Other(reason),
                });
            }
        }
        if let Some(usage) = chunk.usage {
            events.push(ModelEvent::Usage(
                Usage::new(usage.prompt_tokens, usage.completion_tokens)
                    .reasoning_tokens(
                        usage
                            .completion_tokens_details
                            .unwrap_or_default()
                            .reasoning_tokens,
                    )
                    .cached_tokens(
                        usage
                            .prompt_tokens_details
                            .unwrap_or_default()
                            .cached_tokens,
                    ),
            ));
        }
        Ok(events)
    }
}

#[derive(Debug, Deserialize)]
struct Chunk {
    id: Option<String>,
    #[serde(default)]
    choices: Vec<Choice>,
    usage: Option<WireUsage>,
    error: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct Choice {
    delta: Option<Delta>,
    finish_reason: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct Delta {
    content: Option<String>,
    reasoning_content: Option<String>,
    tool_calls: Option<Vec<ToolCallDelta>>,
}

#[derive(Debug, Deserialize)]
struct ToolCallDelta {
    index: Option<u32>,
    id: Option<String>,
    function: Option<FunctionDelta>,
}

#[derive(Debug, Default, Deserialize)]
struct FunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WireUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
    prompt_tokens_details: Option<PromptDetails>,
    completion_tokens_details: Option<CompletionDetails>,
}

#[derive(Debug, Default, Deserialize)]
struct PromptDetails {
    #[serde(default)]
    cached_tokens: u64,
}

#[derive(Debug, Default, Deserialize)]
struct CompletionDetails {
    #[serde(default)]
    reasoning_tokens: u64,
}

#[cfg(test)]
mod tests {
    use stonetread_core::model::{ModelParams, ToolCallRequest, ToolSpec};

    use super::*;

    fn read_all(payloads: &[&str]) -> (Vec<ModelEvent>, ChunkReader) {
        let mut reader = ChunkReader::default();
        let events = payloads
            .iter()
            .flat_map(|payload| reader.read(payload).unwrap())
            .collect();
        (events, reader)
    }

    #[test]
    fn reads_reasoning_then_text_and_skips_empty_pieces() {
        let (events, reader) = read_all(&[
            r#"{"choices":[{"delta":{"reasoning_content":"","content":"","role":"assistant"},"finish_reason":null}],"usage":null}"#,
            r#"{"choices":[{"delta":{"content":"","reasoning_content":"생각"},"finish_reason":null}]}"#,
            r#"{"choices":[{"delta":{"content":"서울","reasoning_content":null},"finish_reason":"stop"}]}"#,
            r#"{"choices":[],"usage":{"prompt_tokens":21,"completion_tokens":9,"prompt_tokens_details":{"cached_tokens":4},"completion_tokens_details":{"reasoning_tokens":7}}}"#,
            "[DONE]",
        ]);
        assert_eq!(
            events,
            [
                ModelEvent::Reasoning("생각".into()),
                ModelEvent::Text("서울".into()),
                ModelEvent::Usage(Usage::new(21, 9).reasoning_tokens(7).cached_tokens(4)),
            ]
        );
        assert_eq!(reader.finish, Some(FinishReason::Stop));
        assert!(reader.done);
    }

    #[test]
    fn reads_tool_calls_that_arrive_in_pieces() {
        let (events, reader) = read_all(&[
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"get_weather","arguments":""}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"city\":"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":" \"Seoul\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"id":"call_b","type":"function","function":{"name":"get_time","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}"#,
        ]);
        assert_eq!(
            events,
            [
                ModelEvent::ToolCallStart {
                    index: 0,
                    id: "call_a".into(),
                    name: "get_weather".into()
                },
                ModelEvent::ToolCallArgs {
                    index: 0,
                    delta: "{\"city\":".into()
                },
                ModelEvent::ToolCallArgs {
                    index: 0,
                    delta: " \"Seoul\"}".into()
                },
                ModelEvent::ToolCallStart {
                    index: 1,
                    id: "call_b".into(),
                    name: "get_time".into()
                },
                ModelEvent::ToolCallArgs {
                    index: 1,
                    delta: "{}".into()
                },
            ]
        );
        assert_eq!(reader.finish, Some(FinishReason::ToolCalls));
    }

    #[test]
    fn an_error_inside_the_stream_is_an_api_error() {
        let mut reader = ChunkReader::default();
        let error = reader
            .read(r#"{"error":{"code":"rate_limited","message":"slow down"},"id":"req-1"}"#)
            .unwrap_err();
        assert_eq!(
            error,
            ModelError::Api {
                status: 200,
                code: Some("rate_limited".into()),
                message: "slow down".into(),
                request_id: Some("req-1".into()),
            }
        );
    }

    #[test]
    fn reads_the_error_shapes_services_use() {
        assert_eq!(
            read_error(
                r#"{"error":{"code":"invalid_parameter_error","message":"Temperature should be in [0.0, 2.0)"}}"#
            ),
            (
                Some("invalid_parameter_error".into()),
                "Temperature should be in [0.0, 2.0)".into()
            )
        );
        assert_eq!(
            read_error(
                r#"{"request_id":"r","code":"InvalidApiKey","message":"Invalid API-key provided."}"#
            ),
            (
                Some("InvalidApiKey".into()),
                "Invalid API-key provided.".into()
            )
        );
        assert_eq!(
            read_error(
                r#"data: {"error":{"code":"invalid_parameter_error","message":"restricted to True"}}"#
            ),
            (
                Some("invalid_parameter_error".into()),
                "restricted to True".into()
            )
        );
        assert_eq!(
            read_error("<html>502</html>"),
            (None, "<html>502</html>".into())
        );
    }

    #[test]
    fn builds_a_request_body() {
        let provider = OpenAiCompatible::new("qwen", "https://example.test/v1/", "key")
            .unwrap()
            .thinking_field("enable_thinking");
        let body = provider.body(
            &ModelRequest::new(
                "qwen3.7-plus",
                [
                    ChatMessage::system("be brief"),
                    ChatMessage::user("서울 날씨"),
                    ChatMessage::Assistant {
                        content: String::new(),
                        tool_calls: vec![ToolCallRequest::new(
                            "call_a",
                            "get_weather",
                            "{\"city\":\"서울\"}",
                        )],
                    },
                    ChatMessage::tool("call_a", "맑음"),
                ],
            )
            .tools([ToolSpec::builder("get_weather")
                .description("weather")
                .parameters(json!({ "type": "object" }))
                .build()])
            .params(
                ModelParams::new()
                    .temperature(0.5)
                    .thinking(false)
                    .extra("seed", 7)
                    .extra("model", "ignored"),
            ),
        );
        assert_eq!(
            body,
            json!({
                "model": "qwen3.7-plus",
                "seed": 7,
                "stream": true,
                "stream_options": { "include_usage": true },
                "temperature": 0.5,
                "enable_thinking": false,
                "messages": [
                    { "role": "system", "content": "be brief" },
                    { "role": "user", "content": "서울 날씨" },
                    { "role": "assistant", "content": "", "tool_calls": [{
                        "id": "call_a", "type": "function",
                        "function": { "name": "get_weather", "arguments": "{\"city\":\"서울\"}" },
                    }] },
                    { "role": "tool", "tool_call_id": "call_a", "content": "맑음" },
                ],
                "tools": [{ "type": "function", "function": {
                    "name": "get_weather", "description": "weather", "parameters": { "type": "object" },
                } }],
            })
        );
        assert_eq!(provider.base_url, "https://example.test/v1");
    }

    #[test]
    fn debug_output_leaves_the_key_out() {
        let provider = OpenAiCompatible::new("qwen", "https://example.test", "sk-secret").unwrap();
        assert!(!format!("{provider:?}").contains("sk-secret"));
    }

    #[test]
    fn a_request_starts_from_the_model_s_spec() {
        let provider = OpenAiCompatible::new("qwen", "https://example.test", "key")
            .unwrap()
            .thinking_field("enable_thinking")
            .model(
                "qwen3.7-plus",
                ModelSpec::new().params(
                    ModelParams::new()
                        .temperature(0.25)
                        .max_tokens(512)
                        .thinking(true)
                        .extra("seed", 7),
                ),
            )
            .model("qwen3-thinker", ModelSpec::new().thinking(Thinking::Always));
        let request = |model: &str, params: ModelParams| {
            ModelRequest::new(model, [ChatMessage::user("안녕")]).params(params)
        };

        let body = provider.body(&request("qwen3.7-plus", ModelParams::default()));
        assert_eq!(body["temperature"], json!(0.25));
        assert_eq!(body["max_tokens"], json!(512));
        assert_eq!(body["enable_thinking"], json!(true));
        assert_eq!(body["seed"], json!(7));

        let body = provider.body(&request(
            "qwen3.7-plus",
            ModelParams::new().temperature(0.5).thinking(false),
        ));
        assert_eq!(body["temperature"], json!(0.5));
        assert_eq!(body["max_tokens"], json!(512));
        assert_eq!(body["enable_thinking"], json!(false));

        let body = provider.body(&request(
            "qwen3-thinker",
            ModelParams::new().thinking(false),
        ));
        assert!(body.get("enable_thinking").is_none());

        let body = provider.body(&request("unknown-model", ModelParams::default()));
        assert!(body.get("temperature").is_none());
    }

    #[test]
    fn a_model_described_with_model_comes_back_from_model_spec() {
        let spec = ModelSpec::new().context_window(131_072);
        let provider = OpenAiCompatible::new("qwen", "https://example.test", "sk-secret")
            .unwrap()
            .model("qwen3.7-plus", spec.clone());
        assert_eq!(provider.model_spec("qwen3.7-plus"), Some(spec));
        assert_eq!(provider.model_spec("qwen3.6-flash"), None);
    }

    /// A local server that answers every request with `status` and `Retry-After: 0`, on a
    /// connection of its own, and counts the requests.
    async fn always_failing(
        status: &'static str,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&requests);
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let counted = Arc::clone(&counted);
                tokio::spawn(async move {
                    // Read the head and the body before answering.
                    let mut seen = Vec::new();
                    let mut buffer = [0u8; 4096];
                    loop {
                        let Ok(read) = socket.read(&mut buffer).await else {
                            return;
                        };
                        if read == 0 {
                            return;
                        }
                        seen.extend_from_slice(&buffer[..read]);
                        let text = String::from_utf8_lossy(&seen);
                        if let Some(end) = text.find("\r\n\r\n") {
                            let length = text[..end]
                                .lines()
                                .find_map(|line| {
                                    let (name, value) = line.split_once(':')?;
                                    name.eq_ignore_ascii_case("content-length")
                                        .then(|| value.trim().parse::<usize>().ok())?
                                })
                                .unwrap_or(0);
                            if seen.len() >= end + 4 + length {
                                break;
                            }
                        }
                    }
                    counted.fetch_add(1, Ordering::SeqCst);
                    let body = r#"{"error":{"message":"busy"}}"#;
                    let reply = format!(
                        "HTTP/1.1 {status}\r\nRetry-After: 0\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(reply.as_bytes()).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        (format!("http://{address}"), requests)
    }

    #[tokio::test]
    async fn a_request_that_can_pass_is_tried_max_retries_more_times() {
        for (retries, requests) in [(0, 1), (1, 2), (3, 4)] {
            let (url, seen) = always_failing("503 Service Unavailable").await;
            let provider = OpenAiCompatible::new("test", url, "key")
                .unwrap()
                .max_retries(retries);
            let error = provider
                .stream(ModelRequest::new("m", [ChatMessage::user("hi")]))
                .await
                .err()
                .unwrap();
            assert!(
                matches!(error, ModelError::Api { status: 503, .. }),
                "{error:?}"
            );
            assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), requests);
        }
    }

    #[tokio::test]
    async fn a_request_that_cannot_pass_is_not_tried_again() {
        let (url, seen) = always_failing("400 Bad Request").await;
        let provider = OpenAiCompatible::new("test", url, "key")
            .unwrap()
            .max_retries(3);
        let error = provider
            .stream(ModelRequest::new("m", [ChatMessage::user("hi")]))
            .await
            .err()
            .unwrap();
        assert!(
            matches!(error, ModelError::Api { status: 400, .. }),
            "{error:?}"
        );
        assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn the_mark_does_not_change_the_request_body() {
        use stonetread_core::model::FrameworkMessage;

        let provider = OpenAiCompatible::new("qwen", "https://example.test/v1/", "key").unwrap();
        let marked = ModelRequest::new(
            "qwen3.7-plus",
            [
                ChatMessage::system("be brief"),
                ChatMessage::User {
                    content: "[Passed on by the framework] note".into(),
                    framework: Some(FrameworkMessage::HiddenMessage),
                },
                ChatMessage::Assistant {
                    content: String::new(),
                    tool_calls: vec![ToolCallRequest::new("call_a", "get_weather", "{}")],
                },
                ChatMessage::Tool {
                    tool_call_id: "call_a".into(),
                    content: "Not run.".into(),
                    framework: Some(FrameworkMessage::StandInResult),
                },
                ChatMessage::User {
                    content: "Continue.".into(),
                    framework: Some(FrameworkMessage::Continue),
                },
            ],
        );
        let plain = ModelRequest::new(
            "qwen3.7-plus",
            [
                ChatMessage::system("be brief"),
                ChatMessage::user("[Passed on by the framework] note"),
                ChatMessage::Assistant {
                    content: String::new(),
                    tool_calls: vec![ToolCallRequest::new("call_a", "get_weather", "{}")],
                },
                ChatMessage::tool("call_a", "Not run."),
                ChatMessage::user("Continue."),
            ],
        );
        let (marked_body, plain_body) = (provider.body(&marked), provider.body(&plain));
        assert_eq!(marked_body, plain_body);
        assert_eq!(
            serde_json::to_vec(&marked_body).unwrap(),
            serde_json::to_vec(&plain_body).unwrap()
        );
        for message in marked_body["messages"].as_array().unwrap() {
            assert!(message.get("framework").is_none(), "{message}");
        }
    }
}
