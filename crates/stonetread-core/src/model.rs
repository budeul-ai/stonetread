//! Talking to a model: the request the runtime builds, the pieces a model streams back,
//! and the registry that says which provider serves which model.
//!
//! This is deliberately smaller than any one provider's API. A provider crate maps it onto
//! its own wire format; the runtime never sees that format.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;

use futures::Stream;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

use crate::streaming::StreamingConfig;

/// One request to a chat model.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelRequest {
    /// The model's name as its provider knows it.
    pub model: String,
    pub messages: Vec<ChatMessage>,
    /// The tools the model may call. Empty means none are offered.
    pub tools: Vec<ToolSpec>,
    pub params: ModelParams,
}

/// A message as a model reads it. The transcript is richer than this (it knows who wrote
/// what, and holds reasoning and activity); the context builder reduces it to these four.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum ChatMessage {
    System {
        content: String,
    },
    User {
        content: String,
    },
    Assistant {
        content: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<ToolCallRequest>,
    },
    Tool {
        tool_call_id: String,
        content: String,
    },
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self::System {
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self::User {
            content: content.into(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self::Assistant {
            content: content.into(),
            tool_calls: Vec::new(),
        }
    }

    pub fn tool(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self::Tool {
            tool_call_id: tool_call_id.into(),
            content: content.into(),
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
    pub id: String,
    pub name: String,
    /// The arguments exactly as the model wrote them. Usually JSON, not guaranteed to be.
    pub arguments: String,
}

/// What a model is told about a tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// A JSON Schema for the arguments.
    pub parameters: serde_json::Value,
}

impl ToolSpec {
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
    pub temperature: Option<f32>,
    pub top_p: Option<f32>,
    pub max_tokens: Option<u32>,
    /// Whether the model thinks before it answers.
    pub thinking: Option<bool>,
    /// Sent to the provider as they are, for settings this struct does not name.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub extra: serde_json::Map<String, serde_json::Value>,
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
        index: u32,
        id: String,
        name: String,
    },
    /// A piece of a tool call's arguments.
    ToolCallArgs {
        index: u32,
        delta: String,
    },
    Usage(Usage),
    /// The response is complete. Always the last event of a stream that did not fail.
    Finish(FinishReason),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinishReason {
    Stop,
    ToolCalls,
    /// The model ran out of output tokens.
    Length,
    ContentFilter,
    Other(String),
}

/// Tokens one request used.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    /// Includes `reasoning_tokens`.
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    /// The part of `input_tokens` the provider read from its cache.
    pub cached_tokens: u64,
}

impl Usage {
    pub fn add(&mut self, other: Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.reasoning_tokens += other.reasoning_tokens;
        self.cached_tokens += other.cached_tokens;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModelError {
    /// The provider answered with an error.
    #[error("the model provider refused the request ({status}{}): {message}", code.as_deref().map(|c| format!(", {c}")).unwrap_or_default())]
    Api {
        status: u16,
        code: Option<String>,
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
    #[error("no provider serves the model `{0}`")]
    UnknownModel(String),
    #[error("the model provider is not configured: {0}")]
    Config(String),
}

impl ModelError {
    /// Whether sending the same request again could succeed.
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Api { status, .. } => matches!(status, 408 | 429 | 500 | 502 | 503 | 504),
            Self::Transport(_) => true,
            Self::Protocol(_) | Self::UnknownModel(_) | Self::Config(_) => false,
        }
    }

    /// A short machine-readable name, for a run's error code.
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

/// What StoneTread knows about a model that the provider does not say.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelInfo {
    /// How many tokens fit in one request, input and output together.
    pub context_window: u32,
    pub thinking: Thinking,
    /// How this model's output is paced, unless the agent says otherwise.
    pub streaming: Option<StreamingConfig>,
    /// Settings every request to this model starts from.
    pub params: ModelParams,
}

impl Default for ModelInfo {
    fn default() -> Self {
        Self {
            // Not a property of any model: a cautious size for one nobody described.
            context_window: 32_000,
            thinking: Thinking::default(),
            streaming: None,
            params: ModelParams::default(),
        }
    }
}

/// A model, resolved: who serves it and what is known about it.
#[derive(Clone)]
pub struct ResolvedModel {
    pub provider: Arc<dyn ModelProvider>,
    /// The name to send to the provider.
    pub model: String,
    pub info: ModelInfo,
}

impl std::fmt::Debug for ResolvedModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedModel")
            .field("provider", &self.provider.name())
            .field("model", &self.model)
            .field("info", &self.info)
            .finish()
    }
}

/// Which provider serves which model.
///
/// A model is named `provider:model`, or just `model` for the default provider. A model
/// that was not described with [`ModelRegistry::model`] still resolves, with
/// [`ModelInfo::default`].
#[derive(Clone, Default)]
pub struct ModelRegistry {
    providers: HashMap<String, Arc<dyn ModelProvider>>,
    default_provider: Option<String>,
    models: HashMap<String, ModelInfo>,
}

impl ModelRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a provider. The first one added is the default.
    #[must_use]
    pub fn provider(mut self, provider: Arc<dyn ModelProvider>) -> Self {
        let name = provider.name().to_owned();
        self.default_provider.get_or_insert_with(|| name.clone());
        self.providers.insert(name, provider);
        self
    }

    /// Describes a model. `name` is as a request names it: `provider:model` or `model`.
    #[must_use]
    pub fn model(mut self, name: impl Into<String>, info: ModelInfo) -> Self {
        self.models.insert(name.into(), info);
        self
    }

    pub fn resolve(&self, name: &str) -> Result<ResolvedModel, ModelError> {
        let (provider_name, model) = match name.split_once(':') {
            Some((provider, model)) if self.providers.contains_key(provider) => (provider, model),
            _ => (
                self.default_provider
                    .as_deref()
                    .ok_or_else(|| ModelError::UnknownModel(name.to_owned()))?,
                name,
            ),
        };
        let provider = self
            .providers
            .get(provider_name)
            .ok_or_else(|| ModelError::UnknownModel(name.to_owned()))?;
        let info = self
            .models
            .get(name)
            .or_else(|| self.models.get(model))
            .cloned()
            .unwrap_or_default();
        Ok(ResolvedModel {
            provider: Arc::clone(provider),
            model: model.to_owned(),
            info,
        })
    }
}

impl std::fmt::Debug for ModelRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut providers: Vec<_> = self.providers.keys().collect();
        providers.sort();
        f.debug_struct("ModelRegistry")
            .field("providers", &providers)
            .field("default_provider", &self.default_provider)
            .field("models", &self.models.len())
            .finish()
    }
}
