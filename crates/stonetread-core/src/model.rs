//! Talking to a model: the request the engine builds, the pieces a model streams back, and
//! the registry that says which provider serves which model (overview.md "모델 제공자";
//! api.md "모델").
//!
//! This is deliberately smaller than any one provider's API. A provider crate maps it onto
//! its own wire format; the engine never sees that format.

use std::pin::Pin;
use std::sync::Arc;

use futures::Stream;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

use crate::policy::OutputSpeed;

/// One request to a chat model. It serializes, so a recorder or a custom provider can keep or
/// send it as JSON.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModelRequest {
    /// The model's name as its provider knows it.
    pub model: String,
    /// The conversation, as the model reads it.
    pub messages: Vec<ChatMessage>,
    /// The tools the model may call. Empty means none are offered.
    pub tools: Vec<ToolSpec>,
    /// Settings for this request.
    pub params: ModelParams,
}

/// A message as a model reads it. The transcript is richer than this (it knows who wrote
/// what, and holds reasoning and activity); the engine reduces it to these four.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum ChatMessage {
    /// Instructions.
    System {
        /// The text.
        content: String,
    },
    /// A person, or another participant.
    User {
        /// The text.
        content: String,
    },
    /// The model's own earlier answer.
    Assistant {
        /// The text.
        content: String,
        /// The tool calls it made.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<ToolCallRequest>,
    },
    /// A tool call's result.
    Tool {
        /// The call it answers.
        tool_call_id: String,
        /// The result.
        content: String,
    },
}

impl ModelRequest {
    /// A request to `model` with these messages: no tools offered, no settings of its own.
    pub fn new<I>(model: impl Into<String>, messages: I) -> Self
    where
        I: IntoIterator<Item = ChatMessage>,
    {
        Self {
            model: model.into(),
            messages: messages.into_iter().collect(),
            tools: Vec::new(),
            params: ModelParams::default(),
        }
    }

    /// The tools the model may call; added to those given before.
    #[must_use]
    pub fn tools<I>(mut self, tools: I) -> Self
    where
        I: IntoIterator<Item = ToolSpec>,
    {
        self.tools.extend(tools);
        self
    }

    /// Settings for this request.
    #[must_use]
    pub fn params(mut self, params: ModelParams) -> Self {
        self.params = params;
        self
    }

    /// The instructions: the text of the system messages at the start, joined by a blank line
    /// (api.md 테스트용 `request.instructions()`).
    #[must_use]
    pub fn instructions(&self) -> String {
        self.messages[..self.leading_system()]
            .iter()
            .map(ChatMessage::text)
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// The messages after the leading system messages (api.md 테스트용 `request.messages()`).
    #[must_use]
    pub fn messages(&self) -> &[ChatMessage] {
        &self.messages[self.leading_system()..]
    }

    fn leading_system(&self) -> usize {
        self.messages
            .iter()
            .take_while(|message| matches!(message, ChatMessage::System { .. }))
            .count()
    }
}

impl ChatMessage {
    /// A system message.
    pub fn system(content: impl Into<String>) -> Self {
        Self::System {
            content: content.into(),
        }
    }

    /// A user message.
    pub fn user(content: impl Into<String>) -> Self {
        Self::User {
            content: content.into(),
        }
    }

    /// An assistant message without tool calls.
    pub fn assistant(content: impl Into<String>) -> Self {
        Self::Assistant {
            content: content.into(),
            tool_calls: Vec::new(),
        }
    }

    /// A tool message.
    pub fn tool(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self::Tool {
            tool_call_id: tool_call_id.into(),
            content: content.into(),
        }
    }

    /// The text of the message.
    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Self::System { content }
            | Self::User { content }
            | Self::Assistant { content, .. }
            | Self::Tool { content, .. } => content,
        }
    }

    /// The text a model reads in this message, for estimating how large a request is.
    #[must_use]
    pub fn text_len(&self) -> usize {
        match self {
            Self::System { content } | Self::User { content } | Self::Tool { content, .. } => {
                content.len()
            }
            Self::Assistant {
                content,
                tool_calls,
            } => {
                content.len()
                    + tool_calls
                        .iter()
                        .map(|call| call.name.len() + call.arguments.len())
                        .sum::<usize>()
            }
        }
    }
}

/// A tool call a model made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCallRequest {
    /// The call's id.
    pub id: String,
    /// The tool's name.
    pub name: String,
    /// The arguments exactly as the model wrote them. Usually JSON, not guaranteed to be.
    pub arguments: String,
}

impl ToolCallRequest {
    /// A tool call a model made: the call's id, the tool's name, and the arguments exactly as
    /// the model wrote them.
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        arguments: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            arguments: arguments.into(),
        }
    }
}

/// What a model is told about a tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    /// The name the model calls it by.
    pub name: String,
    /// What it does.
    pub description: String,
    /// A JSON Schema for the arguments.
    pub parameters: serde_json::Value,
}

impl ToolSpec {
    /// A tool's description for a model.
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: serde_json::Value,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            parameters,
        }
    }
}

/// Settings for one request. `None` leaves a setting to the model's default.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelParams {
    /// Sampling temperature.
    pub temperature: Option<f32>,
    /// Nucleus sampling.
    pub top_p: Option<f32>,
    /// The most output tokens.
    pub max_tokens: Option<u32>,
    /// Whether the model thinks before it answers.
    pub thinking: Option<bool>,
    /// Sent to the provider as they are, for settings this struct does not name.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl ModelParams {
    /// No setting given: each is left to the model's default.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sampling temperature.
    #[must_use]
    pub fn temperature(mut self, temperature: f32) -> Self {
        self.temperature = Some(temperature);
        self
    }

    /// Nucleus sampling.
    #[must_use]
    pub fn top_p(mut self, top_p: f32) -> Self {
        self.top_p = Some(top_p);
        self
    }

    /// The most output tokens.
    #[must_use]
    pub fn max_tokens(mut self, tokens: u32) -> Self {
        self.max_tokens = Some(tokens);
        self
    }

    /// Whether the model thinks before it answers.
    #[must_use]
    pub fn thinking(mut self, thinking: bool) -> Self {
        self.thinking = Some(thinking);
        self
    }

    /// One setting this struct does not name, sent to the provider as it is. A second one
    /// with the same key replaces the first.
    #[must_use]
    pub fn extra(mut self, key: impl Into<String>, value: impl Into<serde_json::Value>) -> Self {
        self.extra.insert(key.into(), value.into());
        self
    }
}

/// One piece of a model's streamed response, in the order it arrived.
#[derive(Debug, Clone, PartialEq)]
pub enum ModelEvent {
    /// A piece of the model's thinking.
    Reasoning(String),
    /// A piece of the answer.
    Text(String),
    /// A tool call begins. `index` tells this call's pieces from another call's.
    ToolCallStart {
        /// Which call, within the response.
        index: u32,
        /// The provider's id for the call.
        id: String,
        /// The tool's name.
        name: String,
    },
    /// A piece of a tool call's arguments.
    ToolCallArgs {
        /// Which call, within the response.
        index: u32,
        /// The piece.
        delta: String,
    },
    /// What the request used.
    Usage(Usage),
    /// The response is complete. Always the last event of a stream that did not fail.
    Finish(FinishReason),
}

/// Why a response ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinishReason {
    /// The model finished its answer.
    Stop,
    /// The model called tools.
    ToolCalls,
    /// The model ran out of output tokens.
    Length,
    /// The provider's filter stopped it.
    ContentFilter,
    /// Something else, as the provider named it.
    Other(String),
}

/// Tokens one request used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Input tokens.
    pub input_tokens: u64,
    /// Output tokens. Includes `reasoning_tokens`.
    pub output_tokens: u64,
    /// Output tokens spent thinking.
    pub reasoning_tokens: u64,
    /// The part of `input_tokens` the provider read from its cache.
    pub cached_tokens: u64,
}

impl Usage {
    /// What a request used: its input and output tokens; none spent thinking, none read from
    /// a cache.
    #[must_use]
    pub fn new(input_tokens: u64, output_tokens: u64) -> Self {
        Self {
            input_tokens,
            output_tokens,
            reasoning_tokens: 0,
            cached_tokens: 0,
        }
    }

    /// Output tokens spent thinking (a part of `output_tokens`).
    #[must_use]
    pub fn reasoning_tokens(mut self, tokens: u64) -> Self {
        self.reasoning_tokens = tokens;
        self
    }

    /// The part of `input_tokens` the provider read from its cache.
    #[must_use]
    pub fn cached_tokens(mut self, tokens: u64) -> Self {
        self.cached_tokens = tokens;
        self
    }

    /// Adds another request's usage to this one.
    pub fn add(&mut self, other: Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.reasoning_tokens += other.reasoning_tokens;
        self.cached_tokens += other.cached_tokens;
    }
}

/// What can go wrong talking to a model.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModelError {
    /// The provider answered with an error.
    #[error("the model provider refused the request ({status}{}): {message}", code.as_deref().map_or_else(String::new, |c| format!(", {c}")))]
    Api {
        /// The HTTP status.
        status: u16,
        /// The provider's error code.
        code: Option<String>,
        /// The provider's message.
        message: String,
        /// The provider's id for the request, for its support.
        request_id: Option<String>,
    },
    /// The request did not reach the provider, or the connection broke.
    #[error("could not reach the model provider: {0}")]
    Transport(String),
    /// The provider answered with something this crate cannot read.
    #[error("the model provider sent a response that could not be read: {0}")]
    Protocol(String),
    /// No registered provider serves the model.
    #[error("no provider serves the model `{0}`")]
    UnknownModel(String),
    /// The provider is not set up.
    #[error("the model provider is not configured: {0}")]
    Config(String),
    /// A failure a provider describes in its own words, printed as it is.
    #[error("{0}")]
    Other(String),
}

impl ModelError {
    /// Whether sending the same request again could succeed.
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Api { status, .. } => matches!(status, 408 | 429 | 500 | 502 | 503 | 504),
            Self::Transport(_) => true,
            Self::Protocol(_) | Self::UnknownModel(_) | Self::Config(_) | Self::Other(_) => false,
        }
    }

    /// A short machine-readable name, for a model call's detail.
    #[must_use]
    pub fn code(&self) -> &str {
        match self {
            Self::Api {
                code: Some(code), ..
            } => code,
            Self::Api { .. } => "model_api_error",
            Self::Transport(_) => "model_unreachable",
            Self::Protocol(_) => "model_protocol_error",
            Self::UnknownModel(_) => "model_not_registered",
            Self::Config(_) => "model_not_configured",
            Self::Other(_) => "model_failed",
        }
    }
}

/// A model's response as it streams.
pub type ModelStream = Pin<Box<dyn Stream<Item = Result<ModelEvent, ModelError>> + Send>>;

/// A service that runs models.
pub trait ModelProvider: Send + Sync {
    /// The provider's name, as it is recorded with each request.
    fn name(&self) -> &str;

    /// Sends a request and returns the response as it streams. The stream ends with
    /// [`ModelEvent::Finish`], or with an error.
    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>>;

    /// What this provider knows about a model that the service does not say. `None`: unknown.
    fn model_spec(&self, _model: &str) -> Option<ModelSpec> {
        None
    }
}

/// Whether a model can be told to think or not.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Thinking {
    /// Thinks unless told not to, and can be told.
    #[default]
    Optional,
    /// Always thinks. Asking it not to is an error, so the setting is not sent.
    Always,
    /// Never thinks. The setting is not sent.
    Never,
}

/// What StoneTread knows about a model that the service does not say (operations.md:
/// `ModelSpec::new().context_window(131_072).output_speed(..)`).
///
/// A provider applies its own spec of a model to each request for it: the request's settings
/// start from `params` and the request's own override them, and `thinking` is not sent for a
/// model that always or never thinks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelSpec {
    /// How many tokens fit in one request, input and output together.
    pub context_window: u32,
    /// Whether it can be told to think.
    pub thinking: Thinking,
    /// How this model's output is paced, unless the run or the agent says otherwise.
    pub output_speed: Option<OutputSpeed>,
    /// Settings every request to this model starts from.
    pub params: ModelParams,
}

impl Default for ModelSpec {
    fn default() -> Self {
        Self {
            // Not a property of any model: a cautious size for one nobody described.
            context_window: 32_000,
            thinking: Thinking::default(),
            output_speed: None,
            params: ModelParams::default(),
        }
    }
}

impl ModelSpec {
    /// The defaults: a 32,000-token window, optional thinking, no speed of its own.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// How many tokens fit in one request.
    #[must_use]
    pub fn context_window(mut self, tokens: u32) -> Self {
        self.context_window = tokens;
        self
    }

    /// The model's own output speed.
    #[must_use]
    pub fn output_speed(mut self, speed: OutputSpeed) -> Self {
        self.output_speed = Some(speed);
        self
    }

    /// Whether it can be told to think.
    #[must_use]
    pub fn thinking(mut self, thinking: Thinking) -> Self {
        self.thinking = thinking;
        self
    }

    /// Settings every request starts from.
    #[must_use]
    pub fn params(mut self, params: ModelParams) -> Self {
        self.params = params;
        self
    }

    /// `INVALID_ARGUMENT` when its output speed breaks `OutputSpeed::validate`'s rule.
    pub fn validate(&self) -> crate::error::Result<()> {
        match &self.output_speed {
            Some(speed) => speed.validate(),
            None => Ok(()),
        }
    }
}

/// A model, resolved: who serves it and what is known about it.
#[derive(Clone)]
pub struct ResolvedModel {
    /// The provider that serves it.
    pub provider: Arc<dyn ModelProvider>,
    /// The name to send to the provider.
    pub model: String,
    /// What the provider knows about it, or [`ModelSpec::default`].
    pub spec: ModelSpec,
}

impl std::fmt::Debug for ResolvedModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedModel")
            .field("provider", &self.provider.name())
            .field("model", &self.model)
            .field("spec", &self.spec)
            .finish()
    }
}

/// Which provider serves which model.
///
/// A model name is, in this order: `provider:model` when the prefix names a registered
/// provider; the name of a registered provider itself (the agent model `"scripted"` with
/// `ScriptedProvider`); otherwise a model of the first provider registered.
#[derive(Clone, Default)]
pub struct ModelRegistry {
    /// In the order they were added; the first is the default.
    providers: Vec<Arc<dyn ModelProvider>>,
}

impl ModelRegistry {
    /// A registry without providers.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a provider. The first one added is the default.
    #[must_use]
    pub fn provider(mut self, provider: Arc<dyn ModelProvider>) -> Self {
        self.providers.push(provider);
        self
    }

    /// The provider and model a name means, with the provider's spec of it.
    pub fn resolve(&self, name: &str) -> Result<ResolvedModel, ModelError> {
        let named = |wanted: &str| {
            self.providers
                .iter()
                .find(|provider| provider.name() == wanted)
        };
        let (provider, model) = if let Some((provider, model)) = name
            .split_once(':')
            .and_then(|(prefix, model)| named(prefix).map(|provider| (provider, model)))
        {
            (provider, model)
        } else if let Some(provider) = named(name) {
            (provider, name)
        } else {
            let provider = self
                .providers
                .first()
                .ok_or_else(|| ModelError::UnknownModel(name.to_owned()))?;
            (provider, name)
        };
        Ok(ResolvedModel {
            provider: Arc::clone(provider),
            model: model.to_owned(),
            spec: provider.model_spec(model).unwrap_or_default(),
        })
    }
}

impl std::fmt::Debug for ModelRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let providers: Vec<&str> = self
            .providers
            .iter()
            .map(|provider| provider.name())
            .collect();
        f.debug_struct("ModelRegistry")
            .field("providers", &providers)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed {
        name: &'static str,
        spec: Option<ModelSpec>,
    }

    impl ModelProvider for Fixed {
        fn name(&self) -> &str {
            self.name
        }

        fn stream(&self, _request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
            Box::pin(async { Err(ModelError::Config("a test provider sends nothing".into())) })
        }

        fn model_spec(&self, model: &str) -> Option<ModelSpec> {
            self.spec.clone().filter(|_| model == "qwen3.7-plus")
        }
    }

    fn registry() -> ModelRegistry {
        ModelRegistry::new()
            .provider(Arc::new(Fixed {
                name: "qwen",
                spec: Some(ModelSpec::new().context_window(131_072)),
            }))
            .provider(Arc::new(Fixed {
                name: "scripted",
                spec: None,
            }))
    }

    #[test]
    fn a_name_with_a_provider_prefix_goes_to_that_provider() {
        let resolved = registry().resolve("scripted:anything").unwrap();
        assert_eq!(resolved.provider.name(), "scripted");
        assert_eq!(resolved.model, "anything");
    }

    #[test]
    fn a_provider_s_own_name_is_a_model_of_it() {
        let resolved = registry().resolve("scripted").unwrap();
        assert_eq!(resolved.provider.name(), "scripted");
        assert_eq!(resolved.model, "scripted");
    }

    #[test]
    fn any_other_name_goes_to_the_first_provider() {
        let resolved = registry().resolve("qwen3.6-flash").unwrap();
        assert_eq!(resolved.provider.name(), "qwen");
        assert_eq!(resolved.model, "qwen3.6-flash");
        // A colon whose prefix is not a provider is part of the model's name.
        let resolved = registry().resolve("llama3:8b").unwrap();
        assert_eq!(resolved.provider.name(), "qwen");
        assert_eq!(resolved.model, "llama3:8b");
        assert!(matches!(
            ModelRegistry::new().resolve("qwen3.6-flash"),
            Err(ModelError::UnknownModel(_))
        ));
    }

    #[test]
    fn the_spec_comes_from_the_provider_or_the_default() {
        assert_eq!(
            registry()
                .resolve("qwen:qwen3.7-plus")
                .unwrap()
                .spec
                .context_window,
            131_072
        );
        assert_eq!(
            registry()
                .resolve("qwen3.7-plus")
                .unwrap()
                .spec
                .context_window,
            131_072
        );
        assert_eq!(
            registry().resolve("qwen3.6-flash").unwrap().spec,
            ModelSpec::default()
        );
        assert_eq!(ModelSpec::default().context_window, 32_000);
    }

    #[test]
    fn a_request_gives_its_instructions_and_the_other_messages() {
        let request = ModelRequest {
            model: "qwen3.7-plus".into(),
            messages: vec![
                ChatMessage::system("너는 조수다."),
                ChatMessage::system("짧게 답한다."),
                ChatMessage::user("안녕"),
                ChatMessage::assistant("안녕하세요"),
            ],
            tools: Vec::new(),
            params: ModelParams::default(),
        };
        assert_eq!(request.instructions(), "너는 조수다.\n\n짧게 답한다.");
        assert_eq!(
            request.messages(),
            [
                ChatMessage::user("안녕"),
                ChatMessage::assistant("안녕하세요")
            ]
        );
        let bare = ModelRequest {
            messages: vec![ChatMessage::user("안녕")],
            ..request
        };
        assert_eq!(bare.instructions(), "");
        assert_eq!(bare.messages().len(), 1);
    }

    #[test]
    fn a_spec_with_a_speed_that_breaks_its_rules_is_refused() {
        assert!(
            ModelSpec::new()
                .output_speed(OutputSpeed::chars_per_sec(f64::NAN))
                .validate()
                .is_err()
        );
        ModelSpec::new()
            .output_speed(OutputSpeed::chars_per_sec(40))
            .validate()
            .unwrap();
    }

    #[test]
    fn another_model_error_displays_its_text_unchanged() {
        let text = "the scripted model `writer` was asked for reply 3, but its script has 2";
        let error = ModelError::Other(text.into());
        assert_eq!(error.to_string(), text);
        assert!(!error.is_retryable());
        assert_eq!(
            crate::error::Error::from(error).code(),
            crate::error::ErrorCode::ModelFailed
        );
    }

    #[test]
    fn a_chat_message_gives_its_text() {
        assert_eq!(ChatMessage::user("안녕").text(), "안녕");
        assert_eq!(ChatMessage::tool("call-1", "결과").text(), "결과");
        assert_eq!(ChatMessage::assistant("답").text(), "답");
        assert_eq!(ChatMessage::system("지침").text(), "지침");
    }

    #[test]
    fn a_model_spec_is_built_with_its_methods() {
        let spec = ModelSpec::new()
            .context_window(131_072)
            .output_speed(OutputSpeed::chars_per_sec(40))
            .thinking(Thinking::Always)
            .params(ModelParams {
                temperature: Some(0.2),
                ..ModelParams::default()
            });
        assert_eq!(spec.context_window, 131_072);
        assert_eq!(spec.output_speed, Some(OutputSpeed::chars_per_sec(40)));
        assert_eq!(spec.thinking, Thinking::Always);
        assert_eq!(spec.params.temperature, Some(0.2));
    }

    #[test]
    fn model_params_built_with_setters_equal_the_literal() {
        let mut extra = serde_json::Map::new();
        extra.insert("seed".into(), serde_json::json!(7));
        assert_eq!(
            ModelParams::new()
                .temperature(0.2)
                .top_p(0.9)
                .max_tokens(512)
                .thinking(false)
                .extra("seed", 7),
            ModelParams {
                temperature: Some(0.2),
                top_p: Some(0.9),
                max_tokens: Some(512),
                thinking: Some(false),
                extra,
            }
        );
        assert_eq!(ModelParams::new(), ModelParams::default());
    }

    #[test]
    fn usage_and_a_tool_call_built_with_new_equal_the_literal() {
        assert_eq!(
            Usage::new(100, 40).reasoning_tokens(10).cached_tokens(60),
            Usage {
                input_tokens: 100,
                output_tokens: 40,
                reasoning_tokens: 10,
                cached_tokens: 60,
            }
        );
        assert_eq!(
            ToolCallRequest::new("call-1", "search", "{}"),
            ToolCallRequest {
                id: "call-1".into(),
                name: "search".into(),
                arguments: "{}".into(),
            }
        );
    }

    #[test]
    fn a_model_request_built_with_setters_equals_the_literal_and_serializes() {
        let tool = ToolSpec::new("search", "Search.", serde_json::json!({ "type": "object" }));
        let request = ModelRequest::new("qwen3.7-plus", [ChatMessage::user("안녕")])
            .tools([tool.clone()])
            .params(ModelParams::new().temperature(0.5));
        assert_eq!(
            request,
            ModelRequest {
                model: "qwen3.7-plus".into(),
                messages: vec![ChatMessage::user("안녕")],
                tools: vec![tool],
                params: ModelParams::new().temperature(0.5),
            }
        );
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(json["model"], "qwen3.7-plus");
        assert_eq!(
            json["messages"][0],
            serde_json::json!({ "role": "user", "content": "안녕" })
        );
        assert_eq!(json["tools"][0]["name"], "search");
        assert_eq!(json["params"]["temperature"], 0.5);
    }
}
