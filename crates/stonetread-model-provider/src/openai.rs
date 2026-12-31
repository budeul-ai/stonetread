//! Streaming OpenAI-compatible Chat Completions and Responses APIs.

use std::collections::HashMap;
#[cfg(test)]
use std::time::{Duration, SystemTime};

#[cfg(test)]
use crate::transport::retry_delay;
use crate::transport::{self, EventReader, Framing, clip, read_error};
#[cfg(test)]
use futures::StreamExt;
use futures::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use stonetread_core::ContentPart;
use stonetread_core::model::{
    ChatMessage, FinishReason, ModelError, ModelEvent, ModelParams, ModelProvider, ModelRequest,
    ModelSpec, ModelStream, ModelToolContext,
};

use crate::{QWEN_API_KEY, QWEN_BASE_URL, api_key};
#[cfg(test)]
use stonetread_core::model::{Thinking, Usage};

mod complete;
mod options;
pub use options::{ChatContent, ChatOptions};
mod usage;
pub use usage::OpenAiUsage;
mod policy;
pub use policy::{ToolCapabilities, ToolEncoding, ToolLoading, ToolPolicy};

#[cfg(feature = "openai-responses")]
mod responses;

const OPENAI_DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";

/// Where Qwen Cloud's OpenAI-compatible API lives when `QWEN_BASE_URL` is not set.
const QWEN_DEFAULT_BASE_URL: &str = "https://token-plan.maas.qwencloudapi.com/compatible-mode/v1";

#[derive(Clone, Copy, Debug)]
enum Api {
    Chat,
    #[cfg(feature = "openai-responses")]
    Responses,
}

/// An OpenAI-compatible provider. Chat Completions is the default protocol.
///
/// A request that fails before any of its response has arrived is sent again, up to
/// [`max_retries`](Self::max_retries) times, when the failure is one that can pass: the
/// service was busy, or could not be reached. A response that breaks partway is not
/// retried, because part of it has already been passed on.
///
/// A run consumes one answer. If the service returns several choices, only choice zero
/// supplies text, reasoning, tool calls and the finish reason. Usage covers the whole request.
#[derive(Clone)]
pub struct OpenAiCompatible {
    name: String,
    api: Api,
    base_url: String,
    api_key: String,
    http: reqwest::Client,
    max_retries: Option<u32>,
    chat: Option<ChatOptions>,
    token_limit_field: &'static str,
    thinking_field: Option<String>,
    models: HashMap<String, ModelSpec>,
    tool_policies: HashMap<String, ToolPolicy>,
    #[cfg(feature = "openai-responses")]
    image_models: std::collections::HashSet<String>,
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
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(transport::CONNECT_TIMEOUT)
            .read_timeout(transport::READ_TIMEOUT)
            .build()
            .map_err(|error| ModelError::Config(error.to_string()))?;
        Ok(Self {
            name: name.into(),
            api: Api::Chat,
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            api_key: api_key.into(),
            http,
            max_retries: None,
            chat: None,
            token_limit_field: "max_tokens",
            thinking_field: None,
            models: HashMap::new(),
            tool_policies: HashMap::new(),
            #[cfg(feature = "openai-responses")]
            image_models: std::collections::HashSet::new(),
        })
    }

    /// Send requests to `/responses` using the typed `async-openai` wire format.
    /// The provider name stays unchanged. The runtime supplies the whole history,
    /// so server-side storage is off by default. An explicit `reasoning` extra
    /// overrides the mapping of `thinking` to medium or no reasoning effort.
    #[cfg(feature = "openai-responses")]
    #[must_use]
    pub fn responses(mut self) -> Self {
        self.api = Api::Responses;
        self
    }

    /// Offer the hosted image generation tool on Responses requests for
    /// this exact conversational model. Requires a host file store. Never
    /// enabled for compaction or a request restricted to specific functions.
    #[cfg(feature = "openai-responses")]
    #[must_use]
    pub fn image_generation(mut self, model: impl Into<String>) -> Self {
        self.image_models.insert(model.into());
        self
    }

    /// Configure a Chat Completions transport with explicit byte and time limits.
    /// Configured transports require a finish reason, don't follow redirects
    /// or retry implicitly, and do not expose remote error details.
    /// Not compatible with the Responses API.
    pub fn chat_options(mut self, options: ChatOptions) -> Result<Self, ModelError> {
        if !matches!(self.api, Api::Chat) {
            return Err(chat_only());
        }
        self.http = options.client(&self.base_url)?;
        self.chat = Some(options);
        Ok(self)
    }

    /// How many times a request that failed before answering is sent again.
    /// Default 2, or 0 with [`Self::chat_options`]. Explicit values take
    /// precedence in either builder order.
    #[must_use]
    pub fn max_retries(mut self, max_retries: u32) -> Self {
        self.max_retries = Some(max_retries);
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

    /// Choose the tool capabilities and loading policy of this exact model at this endpoint.
    #[must_use]
    pub fn tool_policy(mut self, model: impl Into<String>, policy: ToolPolicy) -> Self {
        self.tool_policies.insert(model.into(), policy);
        self
    }

    fn retries(&self) -> u32 {
        self.max_retries
            .unwrap_or(if self.chat.is_some() { 0 } else { 2 })
    }

    fn params(&self, request: &ModelRequest) -> ModelParams {
        transport::params(request, self.models.get(&request.model))
    }

    #[cfg(test)]
    fn body(&self, request: &ModelRequest) -> Value {
        self.chat_body(request, self.params(request), false)
    }

    fn chat_body(&self, request: &ModelRequest, params: ModelParams, strict: bool) -> Value {
        // Extra settings go in first, so a setting this crate names always wins.
        let mut body: Map<String, Value> = params.extra;
        body.insert("model".into(), json!(request.model));
        body.insert(
            "messages".into(),
            Value::Array(request.messages.iter().map(wire_message).collect()),
        );
        if matches!(self.framing(&request.model), Framing::Json(_)) {
            body.insert("stream".into(), json!(false));
            body.remove("stream_options");
        } else {
            body.insert("stream".into(), json!(true));
            body.insert("stream_options".into(), json!({"include_usage":true}));
        }
        if request.tools.is_empty() {
            // The tools offered by this run are authoritative, including an empty list.
            body.remove("tools");
        } else {
            let tools = request
                .tools
                .iter()
                .map(|tool| {
                    let mut function = json!({
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.parameters,
                    });
                    if strict {
                        function["strict"] = json!(true);
                    }
                    json!({"type": "function", "function": function})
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
            body.remove("max_tokens");
            body.insert(self.token_limit_field.into(), json!(max_tokens));
        }
        if let (Some(field), Some(thinking)) = (&self.thinking_field, params.thinking) {
            body.insert(field.clone(), json!(thinking));
        }
        Value::Object(body)
    }

    fn framing(&self, model: &str) -> Framing {
        self.chat
            .as_ref()
            .map_or_default(|config| config.framing(model))
    }

    async fn send(
        &self,
        body: &Value,
        reader: impl EventReader + Clone + Sync,
        files: bool,
    ) -> Result<ModelStream, ModelError> {
        let path = match self.api {
            Api::Chat => "chat/completions",
            #[cfg(feature = "openai-responses")]
            Api::Responses => "responses",
        };
        let url = format!("{}/{path}", self.base_url);
        let request = self.http.post(url).bearer_auth(&self.api_key);
        let request = match &self.chat {
            Some(config) => config.prepare(request, body, reader.framing())?,
            None => request.json(body),
        };
        transport::send(&self.name, request, self.retries(), reader, files).await
    }
}

impl std::fmt::Debug for OpenAiCompatible {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The key is left out on purpose.
        f.debug_struct("OpenAiCompatible")
            .field("name", &self.name)
            .field("api", &self.api)
            .field("base_url", &self.base_url)
            .field("max_retries", &self.retries())
            .field("thinking_field", &self.thinking_field)
            .finish_non_exhaustive()
    }
}

/// The OpenAI Chat Completions API, using `OPENAI_API_KEY` and optionally `OPENAI_BASE_URL`. Select a model with
/// `openai:<model-id>`. StoneTread's `max_tokens` sets OpenAI's `max_completion_tokens`.
pub fn openai() -> Result<OpenAiCompatible, ModelError> {
    let base_url = std::env::var("OPENAI_BASE_URL")
        .ok()
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| OPENAI_DEFAULT_BASE_URL.to_owned());
    let mut provider = OpenAiCompatible::new("openai", base_url, api_key("OPENAI_API_KEY")?)?;
    provider.token_limit_field = "max_completion_tokens";
    Ok(provider)
}

/// The Responses API at the same endpoint and credentials as [`openai`].
/// Select it with `openai-responses:<model-id>`.
///
/// The `openai-responses` Cargo feature enables this adapter. For a server
/// with a custom endpoint, opt in on `OpenAiCompatible` directly.
///
/// ```no_run
/// # fn example() -> Result<(), stonetread_core::model::ModelError> {
/// use stonetread_model_provider::OpenAiCompatible;
/// let provider = OpenAiCompatible::new("local", "http://localhost:8080/v1", "local")?
///     .responses()
///     .max_retries(1);
/// # Ok(())
/// # }
/// ```
#[cfg(feature = "openai-responses")]
pub fn openai_responses() -> Result<OpenAiCompatible, ModelError> {
    let mut provider = openai()?.responses();
    provider.name = "openai-responses".into();
    Ok(provider)
}

/// Qwen Cloud, from `QWEN_API_KEY` and, when set, `QWEN_BASE_URL`. The provider is named
/// `qwen`.
pub fn qwen_cloud() -> Result<OpenAiCompatible, ModelError> {
    let api_key = api_key(QWEN_API_KEY)?;
    let base_url = std::env::var(QWEN_BASE_URL)
        .ok()
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| QWEN_DEFAULT_BASE_URL.to_owned());
    Ok(OpenAiCompatible::new("qwen", base_url, api_key)?.thinking_field("enable_thinking"))
}

fn chat_only() -> ModelError {
    ModelError::Config("Chat Completions options cannot be used with Responses".into())
}

impl OpenAiCompatible {
    /// Replace one user message with application-vetted parts for this HTTP
    /// request only. The recorder, subsequent calls and other users receive
    /// no reference to the supplied parts. Call this from a provider wrapper
    /// that has checked ownership and resolved the inputs for this turn.
    /// If no options were specified, [`ChatOptions::default`] applies.
    pub fn stream_with_content(
        &self,
        request: ModelRequest,
        context: ModelToolContext,
        parts: ChatContent,
    ) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        Box::pin(async move {
            if self.chat.is_none() {
                return self
                    .clone()
                    .chat_options(ChatOptions::new())?
                    .exchange(request, context, Some(parts))
                    .await;
            }
            self.exchange(request, context, Some(parts)).await
        })
    }

    async fn exchange(
        &self,
        mut request: ModelRequest,
        mut context: ModelToolContext,
        parts: Option<ChatContent>,
    ) -> Result<ModelStream, ModelError> {
        if self.chat.is_some() && !matches!(self.api, Api::Chat) {
            return Err(chat_only());
        }
        #[cfg(feature = "openai-responses")]
        if matches!(self.api, Api::Chat) && self.image_models.contains(&request.model) {
            return Err(ModelError::Config(
                "hosted image generation requires Responses".into(),
            ));
        }
        if parts.is_some() && !context.parts.is_empty() {
            return Err(ModelError::Config(
                "conflicting sources of chat content".into(),
            ));
        }
        crate::files::validate_inputs(&request, &context)?;
        let parts = parts.map(|v| v.bind(&request.messages)).transpose()?;
        let policy = self
            .tool_policies
            .get(&request.model)
            .copied()
            .unwrap_or_default();
        let params = self.params(&request);
        #[cfg(feature = "openai-responses")]
        let images = matches!(self.api, Api::Responses)
            && self.image_models.contains(&request.model)
            && !context.is_compaction();
        #[cfg(not(feature = "openai-responses"))]
        let images = false;
        let selection = policy.select(
            &request,
            &context,
            &params.extra,
            matches!(self.api, Api::Chat),
            images,
        )?;
        if !context.history.is_empty() || !context.members.is_empty() {
            policy::filter_history(&mut request, &mut context);
        }
        match self.api {
            Api::Chat => {
                let mut body = self.chat_body(&request, params, policy.strict);
                if let Some(parts) = parts {
                    parts.apply(&request.messages, &mut body)?;
                }
                for (&index, input) in &context.parts {
                    if !matches!(request.messages[index], ChatMessage::User { .. }) {
                        return Err(ModelError::Config(
                            "Chat Completions tool results support only text".into(),
                        ));
                    }
                    let mut row = ChatContent::new(index);
                    for part in input {
                        row = match part {
                            ContentPart::Text(text) => row.text(text),
                            ContentPart::File(file) => {
                                let url = crate::files::encode(&context, file, true).await?;
                                if file.mime_type == "application/pdf" {
                                    row.file_data(&file.name, url)
                                } else {
                                    row.image_url(url)
                                }
                            }
                        };
                    }
                    row.bind(&request.messages)?
                        .apply(&request.messages, &mut body)?;
                }
                self.send(
                    &body,
                    ChunkReader {
                        scope: selection.scope,
                        framing: self.framing(&request.model),
                        protected: self
                            .chat
                            .as_ref()
                            .map_or_default(|config| config.protected_values(&self.api_key)),
                        ..ChunkReader::default()
                    },
                    !context.parts.is_empty(),
                )
                .await
            }
            #[cfg(feature = "openai-responses")]
            Api::Responses => {
                let (body, reader, files) =
                    responses::prepare(self, &request, params, context, selection, policy.strict)
                        .await?;
                self.send(&body, reader, files).await
            }
        }
    }
}

impl ModelProvider for OpenAiCompatible {
    fn supports_files(&self, _: &str) -> bool {
        true
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        self.stream_with_tools(request, ModelToolContext::default())
    }

    fn uses_tool_history(&self, model: &str) -> bool {
        !matches!(self.api, Api::Chat)
            && self
                .tool_policies
                .get(model)
                .is_some_and(|policy| policy.can_use_namespaces())
    }

    fn stream_with_tools(
        &self,
        request: ModelRequest,
        context: ModelToolContext,
    ) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        Box::pin(self.exchange(request, context, None))
    }

    fn model_spec(&self, model: &str) -> Option<ModelSpec> {
        self.models.get(model).cloned()
    }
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

/// Turns the chunks of one response into [`ModelEvent`]s.
#[derive(Clone, Debug, Default)]
struct ChunkReader {
    scope: policy::Scope,
    framing: Framing,
    protected: Vec<reqwest::header::HeaderValue>,
    calls: HashMap<u32, ChatCall>,
    finish: Option<FinishReason>,
    response_model: Option<String>,
    /// The end marker arrived.
    done: bool,
}

/// A compatible endpoint may send the ID, name and first arguments separately.
#[derive(Clone, Debug, Default)]
struct ChatCall {
    id: Option<String>,
    name: Option<String>,
}

impl ChunkReader {
    fn finish_reason(&self, reason: String) -> Result<FinishReason, ModelError> {
        if !matches!(reason.as_str(), "length" | "content_filter") {
            self.check_calls()?;
        }
        let strict = self.framing.configured();
        Ok(match reason.as_str() {
            "stop" if strict && !self.calls.is_empty() => {
                return Err(ModelError::Protocol(
                    "tool call with a text finish reason".into(),
                ));
            }
            "stop" => FinishReason::Stop,
            "tool_calls" | "function_call" if strict && self.calls.is_empty() => {
                return Err(ModelError::Protocol("missing tool call".into()));
            }
            "tool_calls" | "function_call" => FinishReason::ToolCalls,
            "length" => FinishReason::Length,
            "content_filter" => FinishReason::ContentFilter,
            _ if strict => return Err(ModelError::Protocol("unrecognized finish reason".into())),
            _ => FinishReason::Other(reason),
        })
    }

    fn tool_index(&self, index: Option<u32>, id: Option<&str>) -> Result<u32, ModelError> {
        let known = id.and_then(|id| {
            self.calls
                .iter()
                .find(|(_, call)| call.id.as_deref() == Some(id))
                .map(|(&index, _)| index)
        });
        if let Some(index) = index {
            if known.is_some_and(|other| other != index) {
                return Err(ModelError::Protocol(
                    "a tool call changed its stream index".into(),
                ));
            }
            return Ok(index);
        }
        if let Some(index) = known {
            return Ok(index);
        }
        if self.calls.is_empty() {
            return Ok(0);
        }
        if id.is_some() {
            return (0..=u32::MAX)
                .find(|index| !self.calls.contains_key(index))
                .ok_or_else(|| ModelError::Protocol("too many streamed tool calls".into()));
        }
        if self.calls.len() == 1
            && let Some(index) = self.calls.keys().next()
        {
            return Ok(*index);
        }
        Err(ModelError::Protocol(
            "a tool call fragment has no unambiguous index or ID".into(),
        ))
    }

    fn tool_delta(
        &mut self,
        piece: ToolCallDelta,
        events: &mut Vec<ModelEvent>,
    ) -> Result<(), ModelError> {
        let id = piece.id.filter(|id| !id.is_empty());
        let index = self.tool_index(piece.index, id.as_deref())?;
        let function = piece.function.unwrap_or_default();
        let name = function.name.filter(|name| !name.is_empty());
        let other_calls = self.calls.len() - usize::from(self.calls.contains_key(&index));
        let call = self.calls.entry(index).or_default();
        if matches!((&call.id, &id), (Some(a), Some(b)) if a != b)
            || matches!((&call.name, &name), (Some(a), Some(b)) if a != b)
        {
            return Err(ModelError::Protocol(
                "conflicting tool calls share one stream index".into(),
            ));
        }
        if call.id.is_none() {
            call.id = id;
        }
        if call.name.is_none()
            && let Some(name) = name
        {
            self.scope.check(&name, other_calls)?;
            call.name = Some(name.clone());
            events.push(ModelEvent::ToolCallStart {
                index,
                id: call
                    .id
                    .clone()
                    .unwrap_or_else(|| format!("call_{}", uuid::Uuid::now_v7().simple())),
                name,
            });
        }
        // The engine joins arguments by index even when they precede the name.
        if let Some(delta) = function.arguments.filter(|piece| !piece.is_empty()) {
            events.push(ModelEvent::ToolCallArgs { index, delta });
        }
        Ok(())
    }

    fn check_calls(&self) -> Result<(), ModelError> {
        if self.calls.values().any(|call| call.name.is_none()) {
            return Err(ModelError::Protocol(
                "a streamed tool call has no name".into(),
            ));
        }
        Ok(())
    }
}

impl EventReader for ChunkReader {
    fn framing(&self) -> Framing {
        self.framing
    }

    fn response_model(&self) -> Option<&str> {
        self.response_model.as_deref()
    }

    fn observed(&self) -> bool {
        !self.calls.is_empty()
    }

    fn done(&self) -> bool {
        self.done
    }

    fn finish(self) -> Option<FinishReason> {
        self.finish
            .or_else(|| (self.done && !self.framing.configured()).then_some(FinishReason::Stop))
    }

    fn read(&mut self, payload: &str) -> Result<Vec<ModelEvent>, ModelError> {
        if payload == "[DONE]" && !matches!(self.framing, Framing::Json(_)) {
            self.done = true;
            if self.finish.is_none() {
                self.check_calls()?;
            }
            return Ok(Vec::new());
        }
        let chunk: Chunk = if matches!(self.framing, Framing::Json(_)) {
            complete::decode(payload)?
        } else {
            serde_json::from_str(payload)
                .map_err(|error| ModelError::Protocol(format!("{error}: {}", clip(payload))))?
        };
        if chunk.error.is_some()
            || (chunk.choices.is_empty() && (chunk.code.is_some() || chunk.message.is_some()))
        {
            if self.framing.configured() {
                return Err(transport::stream_error(payload));
            }
            let (code, message) = read_error(payload);
            // The service answered 200 and then failed inside the stream.
            return Err(ModelError::Api {
                status: 200,
                code,
                message,
                request_id: chunk.id,
            });
        }

        if self.response_model.is_none()
            && let Some(Value::String(name)) = chunk.model
            && name.len() <= 256
            && !self
                .protected
                .iter()
                .filter_map(|h| h.to_str().ok())
                .map(str::trim)
                .any(|value| !value.is_empty() && name.contains(value))
        {
            self.response_model = Some(name);
        }
        let mut events = Vec::new();
        let mut choices = chunk.choices.into_iter().filter(|choice| choice.index == 0);
        if let Some(choice) = choices.next() {
            if self.framing.configured() && choices.next().is_some() {
                return Err(ModelError::Protocol("duplicate first choice".into()));
            }
            let delta = choice.delta.unwrap_or_default();
            if self.framing.configured()
                && self.finish.is_some()
                && (choice.finish_reason.is_some()
                    || delta.content.as_ref().is_some_and(|s| !s.is_empty())
                    || delta
                        .reasoning_content
                        .as_ref()
                        .is_some_and(|s| !s.is_empty()))
            {
                return Err(ModelError::Protocol(
                    "model output after the finish reason".into(),
                ));
            }
            if let Some(piece) = delta.reasoning_content.filter(|piece| !piece.is_empty()) {
                events.push(ModelEvent::Reasoning(piece));
            }
            if let Some(piece) = delta.content.filter(|piece| !piece.is_empty()) {
                events.push(ModelEvent::Text(piece));
            }
            for call in delta.tool_calls.unwrap_or_default() {
                if self.finish.is_some() {
                    return Err(ModelError::Protocol(
                        "tool call after the finish reason".into(),
                    ));
                }
                self.tool_delta(call, &mut events)?;
            }
            if let Some(reason) = choice.finish_reason {
                self.finish = Some(self.finish_reason(reason)?);
            }
        }
        // Never let a trailing placeholder replace a provider's earlier report.
        if let Some(usage) = chunk.usage
            && (!self.framing.configured() || usage.has_counts())
        {
            events.push(ModelEvent::Usage(usage.into()));
        }
        Ok(events)
    }
}

#[derive(Debug, Deserialize)]
struct Chunk {
    id: Option<String>,
    // A non-string model from a compatible endpoint is irrelevant to decoding.
    model: Option<Value>,
    #[serde(default)]
    choices: Vec<Choice>,
    usage: Option<OpenAiUsage>,
    error: Option<Value>,
    code: Option<Value>,
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Choice {
    // Some compatible services omit the index when they return a single choice.
    #[serde(default)]
    index: u32,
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

#[cfg(test)]
mod tests {
    use stonetread_core::model::{ModelParams, ToolCallRequest, ToolSpec};

    use super::*;

    #[test]
    fn retry_after_accepts_delta_seconds_and_http_dates() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        let delay = Duration::from_secs(8);
        assert_eq!(retry_delay("8", now), Some(delay));
        assert_eq!(
            retry_delay(&httpdate::fmt_http_date(now + delay), now),
            Some(delay)
        );
        assert_eq!(
            retry_delay(&httpdate::fmt_http_date(now - delay), now),
            Some(Duration::ZERO)
        );
        assert_eq!(retry_delay("tomorrow", now), None);
    }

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
    fn alternative_choices_do_not_contribute_text_tool_calls_or_the_finish_reason() {
        let (events, reader) = read_all(&[
            r#"{"choices":[{"index":1,"delta":{"tool_calls":[{"index":0,"function":{"name":"alternative","arguments":"{}"}}]}},{"index":0,"delta":{"content":"selected"},"finish_reason":"stop"}]}"#,
            r#"{"choices":[{"index":1,"delta":{"content":"other"},"finish_reason":"length"}],"usage":{"completion_tokens":5}}"#,
        ]);
        assert_eq!(
            events,
            [
                ModelEvent::Text("selected".into()),
                ModelEvent::Usage(Usage::new(0, 5))
            ]
        );
        assert_eq!(reader.finish, Some(FinishReason::Stop));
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

        let obsolete_tools = json!([{"type": "function", "function": {"name": "old"}}]);
        let no_tools = request(
            "unknown-model",
            ModelParams::new().extra("tools", obsolete_tools),
        );
        assert!(provider.body(&no_tools).get("tools").is_none());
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
    async fn local_response(
        status: &'static str,
        media: &'static str,
        body: &'static str,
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
                    let reply = format!(
                        "HTTP/1.1 {status}\r\nRetry-After: 0\r\nContent-Type: {media}\r\n\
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
            let (url, seen) = local_response(
                "503 Service Unavailable",
                "application/json",
                r#"{"error":{"message":"busy"}}"#,
            )
            .await;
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
    async fn a_rate_limit_retries_but_exhausted_credit_does_not() {
        use std::sync::atomic::Ordering;
        for (body, expected) in [
            (r#"{"error":{"code":"rate_limit_exceeded"}}"#, 2),
            (r#"{"error":{"code":"credit_balance_exhausted"}}"#, 1),
            (r#"{"error":{"code":"insufficient_quota"}}"#, 1),
        ] {
            let (url, seen) =
                local_response("429 Too Many Requests", "application/json", body).await;
            let provider = OpenAiCompatible::new("test", url, "key")
                .unwrap()
                .max_retries(1);
            let result = provider
                .stream(ModelRequest::new("m", [ChatMessage::user("hi")]))
                .await;
            assert!(matches!(result, Err(ModelError::Api { status: 429, .. })));
            assert_eq!(seen.load(Ordering::SeqCst), expected);
        }
    }

    #[tokio::test]
    async fn a_request_that_cannot_pass_is_not_tried_again() {
        let (url, seen) =
            local_response("400 Bad Request", "application/json", "bad request").await;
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

    #[tokio::test]
    async fn an_http_200_stream_delivers_text_usage_and_finish_on_the_public_path() {
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"},\"finish_reason\":\"length\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":1}}\n\n",
            "data: [DONE]\n\n"
        );
        let (url, _) = local_response("200 OK", "text/event-stream; charset=UTF-8", body).await;
        let provider = OpenAiCompatible::new("test", url, "key").unwrap();
        let events = provider
            .stream(ModelRequest::new("m", [ChatMessage::user("hi")]))
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await;
        assert_eq!(
            events,
            [
                Ok(ModelEvent::Text("hello".into())),
                Ok(ModelEvent::Usage(Usage::new(3, 1))),
                Ok(ModelEvent::Finish(FinishReason::Length))
            ]
        );
    }

    #[tokio::test]
    async fn an_early_provider_error_may_retry_but_emitted_text_cannot_repeat() {
        use std::sync::atomic::Ordering;
        for (body, expected, emitted) in [
            ("data: {\"code\":429,\"message\":\"busy\"}\n\n", 2, false),
            (
                "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
                1,
                true,
            ),
        ] {
            let (url, seen) = local_response("200 OK", "text/event-stream", body).await;
            let provider = OpenAiCompatible::new("test", url, "key")
                .unwrap()
                .max_retries(1);
            let stream = provider
                .stream(ModelRequest::new("m", [ChatMessage::user("hi")]))
                .await;
            if emitted {
                let mut stream = stream.unwrap();
                assert!(matches!(stream.next().await, Some(Ok(ModelEvent::Text(_)))));
                assert!(matches!(
                    stream.next().await,
                    Some(Err(ModelError::Transport(_)))
                ));
            } else {
                assert!(matches!(stream, Err(ModelError::Api { status: 200, .. })));
            }
            assert_eq!(seen.load(Ordering::SeqCst), expected);
        }
    }

    #[tokio::test]
    async fn dropping_a_partially_read_http_stream_closes_its_connection() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0; 8192];
            assert!(socket.read(&mut request).await.unwrap() > 0);
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n").await.unwrap();
            // The response stays open until the client cancels it.
            let _ = socket.read_to_end(&mut Vec::new()).await;
        });
        let provider = OpenAiCompatible::new("test", format!("http://{addr}"), "key").unwrap();
        let mut events = provider
            .stream(ModelRequest::new("m", [ChatMessage::user("hi")]))
            .await
            .unwrap();
        assert_eq!(
            events.next().await,
            Some(Ok(ModelEvent::Text("partial".into())))
        );
        drop(events);
        tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("the client closed its stream")
            .unwrap();
    }

    #[tokio::test]
    async fn a_provider_error_in_http_200_preserves_the_diagnosis() {
        for (media, body, diagnosis) in [
            (
                "application/json",
                r#"{"code":"bad","message":"invalid model"}"#,
                "invalid model",
            ),
            (
                "text/event-stream",
                "event: error\ndata: {\"detail\":\"unavailable\"}\n\n",
                "unavailable",
            ),
            (
                "text/html",
                "not an event stream",
                "expected text/event-stream",
            ),
        ] {
            let (url, _) = local_response("200 OK", media, body).await;
            let provider = OpenAiCompatible::new("test", url, "key")
                .unwrap()
                .max_retries(0);
            let result = provider
                .stream(ModelRequest::new("m", [ChatMessage::user("hi")]))
                .await;
            assert!(result.err().unwrap().to_string().contains(diagnosis));
        }
    }

    #[test]
    fn interleaved_fragments_need_an_unambiguous_call_identity() {
        let mut reader = ChunkReader::default();
        let data = |call: Value| json!({"choices":[{"delta":{"tool_calls":[call]}}]}).to_string();
        for (id, index) in [("a", 0), ("b", 1)] {
            assert!(
                matches!(&reader.read(&data(json!({"id":id,"function":{"name":"x"}}))).unwrap()[0],
                ModelEvent::ToolCallStart { index: seen, .. } if *seen == index)
            );
        }
        assert_eq!(
            reader
                .read(&data(json!({"id":"b","function":{"arguments":"{}"}})))
                .unwrap(),
            [ModelEvent::ToolCallArgs {
                index: 1,
                delta: "{}".into()
            }]
        );
        assert!(
            reader
                .read(&data(json!({"function":{"arguments":"{}"}})))
                .is_err()
        );
        assert!(
            reader
                .read(&data(
                    json!({"index":0,"id":"b","function":{"arguments":"{}"}})
                ))
                .is_err()
        );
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
