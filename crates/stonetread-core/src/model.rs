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

/// One request to a chat model. It serializes, so a recorder can keep it as JSON. A message's
/// `framework` key is the framework's own and is not part of any model API: a provider writes
/// the messages for its API itself and leaves it out.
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
    /// A person, or another participant; or the framework itself, when `framework` is set.
    User {
        /// The text.
        content: String,
        /// Which of the framework's own messages this is. `None`: someone in the conversation
        /// wrote it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        framework: Option<FrameworkMessage>,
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
        /// Set when the framework wrote this result in place of a missing one. `None`: the
        /// result the thread's record holds.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        framework: Option<FrameworkMessage>,
    },
}

/// Which of the framework's own messages a [`ChatMessage`] is. The framework writes these into
/// a request itself; nobody in the conversation wrote them. The text the model reads is the
/// same with or without the mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum FrameworkMessage {
    /// A hidden message passed on to this agent: what a context source gave for the run, a
    /// run summary from `RecentRuns` among them. On a user message.
    HiddenMessage,
    /// The summary that stands for the conversation before a compaction. On a user message.
    CompactionSummary,
    /// The conversation written out for the model that summarizes it: the user message of a
    /// compaction's own request.
    CompactionInput,
    /// A result that stands in for a tool call's missing one. On a tool message.
    StandInResult,
    /// The short message that tells the model to go on, added when a request would end on the
    /// agent's own answer. On a user message.
    Continue,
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
            framework: None,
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
            framework: None,
        }
    }

    /// Which of the framework's own messages this is, or `None` when the framework did not
    /// write it.
    #[must_use]
    pub fn framework(&self) -> Option<FrameworkMessage> {
        match self {
            Self::User { framework, .. } | Self::Tool { framework, .. } => *framework,
            Self::System { .. } | Self::Assistant { .. } => None,
        }
    }

    /// Whether the framework wrote this message itself, rather than anyone in the conversation.
    #[must_use]
    pub fn is_from_framework(&self) -> bool {
        self.framework().is_some()
    }

    /// The text of the message.
    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Self::System { content }
            | Self::User { content, .. }
            | Self::Assistant { content, .. }
            | Self::Tool { content, .. } => content,
        }
    }

    /// The text a model reads in this message, for estimating how large a request is.
    #[must_use]
    pub fn text_len(&self) -> usize {
        match self {
            Self::System { content } | Self::User { content, .. } | Self::Tool { content, .. } => {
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
#[non_exhaustive]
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
#[non_exhaustive]
pub struct ToolSpec {
    // Only the private run snapshot persists a host declaration. Client
    // requests and model tool schemas cannot supply this property.
    #[serde(skip)]
    pub(crate) host_effect: crate::ToolEffect,
    /// The name the model calls it by.
    pub name: String,
    /// What it does.
    pub description: String,
    /// A JSON Schema for the arguments.
    pub parameters: serde_json::Value,
}

impl ToolSpec {
    /// Starts what a model is told about a tool, by the name the model calls it by.
    pub fn builder(name: impl Into<String>) -> ToolSpecBuilder {
        ToolSpecBuilder {
            spec: Self {
                host_effect: crate::ToolEffect::Unknown,
                name: name.into(),
                description: String::new(),
                parameters: no_arguments_schema(),
            },
        }
    }
}

/// Builds a [`ToolSpec`]. Without `.description(..)` the description is empty; without
/// `.parameters(..)` the tool takes no arguments (`{"type": "object", "properties": {}}`).
#[derive(Debug, Clone)]
pub struct ToolSpecBuilder {
    spec: ToolSpec,
}

impl ToolSpecBuilder {
    /// What the tool does, as the model reads it.
    #[must_use]
    pub fn description(mut self, text: impl Into<String>) -> Self {
        self.spec.description = text.into();
        self
    }

    /// A JSON Schema for the arguments.
    #[must_use]
    pub fn parameters(mut self, schema: serde_json::Value) -> Self {
        self.spec.parameters = schema;
        self
    }

    /// The description for a model. Nothing is checked here.
    #[must_use]
    pub fn build(self) -> ToolSpec {
        self.spec
    }
}

/// The schema of a tool that takes no arguments: `{"type": "object", "properties": {}}`.
pub(crate) fn no_arguments_schema() -> serde_json::Value {
    serde_json::json!({ "type": "object", "properties": {} })
}

/// Settings for one request. `None` leaves a setting to the model's default.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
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
    /// A private edition produced by this call, validated again before publication.
    File(crate::FileRef),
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

/// Origin of a token count. Older records retain their counts without claiming a source.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum UsageSource {
    #[default]
    Unknown,
    Provider,
    Estimated,
    /// A total that includes different sources.
    Mixed,
}

/// Cache writes classified by retention. Each input token belongs to at most one
/// bucket. Missing or unrecognized lifetimes stay unclassified, even if a provider
/// normally uses a certain lifetime.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[non_exhaustive]
pub struct CacheWrites {
    pub five_minutes: u64,
    pub thirty_minutes: u64,
    pub one_hour: u64,
    pub twelve_hours: u64,
    pub unclassified: u64,
}

impl CacheWrites {
    /// Add a disjoint set of writes. Pass the lifetime reported by the provider.
    #[must_use]
    pub fn with(mut self, ttl_seconds: Option<u32>, tokens: u64) -> Self {
        let count = match ttl_seconds {
            Some(300) => &mut self.five_minutes,
            Some(1800) => &mut self.thirty_minutes,
            Some(3600) => &mut self.one_hour,
            Some(43200) => &mut self.twelve_hours,
            _ => &mut self.unclassified,
        };
        *count = count.saturating_add(tokens);
        self
    }

    /// Nonempty buckets as (lifetime in seconds, tokens). An unknown lifetime
    /// has no duration. Use [`Usage::cache_write`] to check completeness.
    pub fn by_ttl(&self) -> impl Iterator<Item = (Option<u32>, u64)> {
        [
            (Some(300), self.five_minutes),
            (Some(1800), self.thirty_minutes),
            (Some(3600), self.one_hour),
            (Some(43_200), self.twelve_hours),
            (None, self.unclassified),
        ]
        .into_iter()
        .filter(|(_, n)| *n != 0)
    }

    /// All known writes, including those without lifetime information.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.five_minutes
            .saturating_add(self.thirty_minutes)
            .saturating_add(self.one_hour)
            .saturating_add(self.twelve_hours)
            .saturating_add(self.unclassified)
    }

    fn add(&mut self, other: Self) {
        self.five_minutes = self.five_minutes.saturating_add(other.five_minutes);
        self.thirty_minutes = self.thirty_minutes.saturating_add(other.thirty_minutes);
        self.one_hour = self.one_hour.saturating_add(other.one_hour);
        self.twelve_hours = self.twelve_hours.saturating_add(other.twelve_hours);
        self.unclassified = self.unclassified.saturating_add(other.unclassified);
    }
}

/// Tokens a request used. Cache reads and writes are disjoint subsets of the
/// input. Totals retain known counts even if one contributing call omitted them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Usage {
    /// Input tokens, including cache reads and writes.
    pub input_tokens: u64,
    /// Output tokens. Includes `reasoning_tokens`.
    pub output_tokens: u64,
    /// Output tokens spent thinking.
    pub reasoning_tokens: u64,
    /// Known cache reads. Use [`Self::cache_read`] to distinguish missing from zero.
    pub cached_tokens: u64,
    #[serde(default)]
    pub source: UsageSource,
    /// Known cache writes. Use [`Self::cache_write`] to test completeness.
    #[serde(default)]
    pub cache_writes: CacheWrites,
    #[serde(default)]
    read_reported: bool,
    #[serde(default)]
    write_reported: bool,
}

impl Usage {
    /// Provider-reported input and output, with no reported cache breakdown yet.
    #[must_use]
    pub fn new(input_tokens: u64, output_tokens: u64) -> Self {
        Self {
            input_tokens,
            output_tokens,
            source: UsageSource::Provider,
            ..Self::default()
        }
    }

    /// Mark counts calculated locally in the absence of provider usage.
    #[must_use]
    pub fn estimated(mut self) -> Self {
        self.source = UsageSource::Estimated;
        self
    }

    /// Output tokens spent thinking (a part of `output_tokens`).
    #[must_use]
    pub fn reasoning_tokens(mut self, tokens: u64) -> Self {
        self.reasoning_tokens = tokens;
        self
    }

    /// Set the reported cache reads. An explicit zero is a cache miss.
    #[must_use]
    pub fn cached_tokens(mut self, tokens: u64) -> Self {
        self.cached_tokens = tokens;
        self.read_reported = true;
        self
    }

    /// Set the reported total when no lifetime breakdown is available.
    #[must_use]
    pub fn cache_write_tokens(self, tokens: u64) -> Self {
        self.cache_writes(CacheWrites::default().with(None, tokens))
    }

    /// Set the reported cache writes, grouped by lifetime.
    #[must_use]
    pub fn cache_writes(mut self, writes: CacheWrites) -> Self {
        self.cache_writes = writes;
        self.write_reported = true;
        self
    }

    /// Total cache reads, if every contributing call reported them.
    #[must_use]
    pub fn cache_read(&self) -> Option<u64> {
        self.read_reported.then_some(self.cached_tokens)
    }

    /// Total cache writes, if every contributing call reported them.
    #[must_use]
    pub fn cache_write(&self) -> Option<u64> {
        self.write_reported.then(|| self.cache_writes.total())
    }

    /// Input outside the cache, if the counts are complete and consistent.
    #[must_use]
    pub fn uncached_input(&self) -> Option<u64> {
        self.input_tokens
            .checked_sub(self.cache_read()?)?
            .checked_sub(self.cache_write()?)
    }

    /// Adds another request's usage to this one. An empty accumulator contributes
    /// neither an estimate nor a missing observation.
    pub fn add(&mut self, other: Usage) {
        if other == Self::default() {
            return;
        }
        if *self == Self::default() {
            *self = other;
            return;
        }
        if self.source != other.source {
            self.source = UsageSource::Mixed;
        }
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(other.reasoning_tokens);
        self.cached_tokens = self.cached_tokens.saturating_add(other.cached_tokens);
        self.cache_writes.add(other.cache_writes);
        self.read_reported &= other.read_reported;
        self.write_reported &= other.write_reported;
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
    /// An explicit provider prefix must never fall back to another provider.
    #[error("unknown model provider {0}")]
    UnknownProvider(String),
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
            Self::Api {
                status: 429, code, ..
            } => !matches!(
                code.as_deref(),
                Some("credit_balance_exhausted" | "insufficient_quota")
            ),
            Self::Api { status, code, .. } => {
                matches!(status, 408 | 500 | 502 | 503 | 504)
                    || *status == 200
                        && matches!(
                            code.as_deref(),
                            Some(
                                "408"
                                    | "429"
                                    | "500"
                                    | "502"
                                    | "503"
                                    | "504"
                                    | "rate_limit_exceeded"
                                    | "server_error"
                            )
                        )
            }
            Self::Transport(_) => true,
            Self::Protocol(_)
            | Self::UnknownModel(_)
            | Self::UnknownProvider(_)
            | Self::Config(_)
            | Self::Other(_) => false,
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
            Self::UnknownProvider(_) => "unknown_provider",
            Self::Config(_) => "model_not_configured",
            Self::Other(_) => "model_failed",
        }
    }
}

/// A model's response as it streams.
pub type ModelStream = Pin<Box<dyn Stream<Item = Result<ModelEvent, ModelError>> + Send>>;

/// Extra tool information for one model request. Kept separate from [`ModelRequest`]
/// so recorders and providers that only support flat functions keep their existing wire format.
/// Contains neither executable tools nor local target or approval keys.
#[derive(Clone, Default)]
#[non_exhaustive]
pub struct ModelToolContext {
    /// Visible public user inputs in this request, keyed by the message ID in
    /// the current execution scope. Indices are into `ModelRequest.messages`
    /// before provider-specific filtering. Removed and hidden messages have
    /// no entry. These IDs are local routing data, never model instructions
    /// or authorization. Empty for compaction and direct provider calls.
    pub input_positions: std::collections::BTreeMap<crate::MessageId, usize>,
    /// Selected parts, indexed in the final request before provider-specific filtering.
    pub parts: std::collections::BTreeMap<usize, Vec<crate::ContentPart>>,
    pub(crate) files: Option<crate::files::ModelFiles>,
    /// Visible local tools, keyed by the name used by the engine.
    pub members: std::collections::BTreeMap<String, crate::tool::ToolMember>,
    /// Provider-specific replay data for earlier assistant turns, keyed by the first
    /// internal tool call ID in each turn. Never send these keys to a model as metadata.
    pub history: std::collections::BTreeMap<String, serde_json::Value>,
    output: Arc<std::sync::OnceLock<serde_json::Value>>,
    origin: Option<ModelOrigin>,
}

// Process-local routing information. Do not derive Debug or Serialize.
#[derive(Clone)]
enum ModelOrigin {
    Step(Arc<crate::RunStart>),
    Compaction(Arc<crate::RunStart>),
    Team(Arc<crate::TeamLink>),
}

impl ModelToolContext {
    /// Start a request without groups or history.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The engine's start for this attempt, including built-in compaction.
    ///
    /// Check current access before forwarding a request, including those that
    /// contain tool results. The start identifies the run. The host decides
    /// whether the requester still has access. Keep this information local.
    /// Direct provider calls using [`Self::new`] have no start.
    #[must_use]
    pub fn run_start(&self) -> Option<&crate::RunStart> {
        match self.origin.as_ref()? {
            ModelOrigin::Step(start) | ModelOrigin::Compaction(start) => Some(start),
            ModelOrigin::Team(_) => None,
        }
    }

    /// A summary request from built-in context compaction. Check the owning
    /// run but do not attach the agent's ordinary input or tool history.
    #[must_use]
    pub fn is_compaction(&self) -> bool {
        matches!(self.origin, Some(ModelOrigin::Compaction(_)))
    }

    #[doc(hidden)]
    #[must_use]
    pub fn for_step(start: Arc<crate::RunStart>) -> Self {
        Self {
            origin: Some(ModelOrigin::Step(start)),
            ..Self::default()
        }
    }

    #[doc(hidden)]
    #[must_use]
    pub fn for_compaction(start: Arc<crate::RunStart>) -> Self {
        Self {
            origin: Some(ModelOrigin::Compaction(start)),
            ..Self::default()
        }
    }

    /// The scheduler's task address for this model step, if any.
    ///
    /// The host can select task-local resources without putting identifiers
    /// in the prompt. This is `None` for ordinary runs and compaction.
    /// Use [`Self::run_start`] to check the owner of a compaction request.
    /// Never serialize the link into a provider request or use it as proof
    /// of access. Check the requester and current permissions separately.
    #[must_use]
    pub fn team(&self) -> Option<&crate::TeamLink> {
        match self.origin.as_ref()? {
            ModelOrigin::Step(start) => start.team(),
            ModelOrigin::Compaction(_) => None,
            ModelOrigin::Team(link) => Some(link),
        }
    }

    #[doc(hidden)]
    #[must_use]
    pub fn with_team(mut self, team: Option<crate::TeamLink>) -> Self {
        self.origin = team.map(|link| ModelOrigin::Team(Arc::new(link)));
        self
    }

    /// Provide the ordered items needed to reconstruct a completed turn with tool calls.
    /// All clones share a single slot. Record only replayable items, never HTTP headers,
    /// authentication material or raw event streams.
    pub fn record(&self, value: serde_json::Value) -> Result<(), ModelError> {
        crate::limits::check_json("model tool history", &value)
            .map_err(|err| ModelError::Protocol(err.to_string()))?;
        self.output
            .set(value)
            .map_err(|_| ModelError::Protocol("duplicate model tool history".into()))
    }

    /// The provider's completed turn, if any.
    #[must_use]
    pub fn recorded(&self) -> Option<&serde_json::Value> {
        self.output.get()
    }
}

/// A service that runs models.
pub trait ModelProvider: Send + Sync {
    /// Opt into ordered parts. Wrappers must forward the full context with the request.
    fn supports_files(&self, _model: &str) -> bool {
        false
    }

    /// The provider's name, as it is recorded with each request.
    fn name(&self) -> &str;

    /// Logical `GenAI` inference operation, used only for tracing. Providers that
    /// use a different API may report e.g. `generate_content` instead of `chat`.
    fn inference_operation(&self) -> &'static str {
        "chat"
    }

    /// Sends a request and returns the response as it streams. The stream ends with
    /// [`ModelEvent::Finish`], or with an error.
    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>>;

    /// Whether this model can replay provider-specific tool history. Enables reading
    /// completed model turns after an approval, compaction or worker handoff.
    fn uses_tool_history(&self, _model: &str) -> bool {
        false
    }

    /// Stream a request with the run start, group and replay information.
    /// The engine uses this for agent steps and built-in compaction. Providers
    /// implementing only [`Self::stream`] still receive flat functions by default.
    /// Wrappers should forward the context unchanged.
    fn stream_with_tools(
        &self,
        request: ModelRequest,
        _context: ModelToolContext,
    ) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        self.stream(request)
    }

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
#[non_exhaustive]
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
        let (provider, model) = if let Some((prefix, model)) = name.split_once(':') {
            let provider =
                named(prefix).ok_or_else(|| ModelError::UnknownProvider(prefix.to_owned()))?;
            if model.trim().is_empty() {
                return Err(ModelError::UnknownModel(name.to_owned()));
            }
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
    fn provider_task_address_stays_with_the_call_and_out_of_replay() {
        let link = crate::TeamLink {
            thread: "room".into(),
            root: "root".into(),
            task: "second".into(),
            instance: "first".into(),
        };
        let plain = ModelToolContext::new();
        assert!(plain.run_start().is_none() && !plain.is_compaction());
        let manual = plain.with_team(Some(link.clone()));
        assert_eq!(manual.team(), Some(&link));
        assert!(manual.run_start().is_none());

        let start = Arc::new(
            crate::RunStart::new(
                "room".into(),
                "run".into(),
                "guide".into(),
                Some(crate::Author::user("reader")),
                2,
            )
            .with_team(Some(link.clone())),
        );
        let summary = ModelToolContext::for_compaction(start.clone());
        assert!(summary.is_compaction() && summary.team().is_none());
        assert_eq!(summary.run_start().unwrap().team(), Some(&link));
        let context = ModelToolContext::for_step(start);
        let wrapper = context.clone();
        assert!(!wrapper.is_compaction());
        assert!(std::ptr::eq(
            wrapper.run_start().unwrap(),
            summary.run_start().unwrap()
        ));
        assert_eq!(wrapper.team(), Some(&link));
        assert!(ModelToolContext::default().team().is_none());
        assert!(wrapper.history.is_empty());
        wrapper.record(serde_json::json!({"call":"ok"})).unwrap();
        assert_eq!(context.recorded(), Some(&serde_json::json!({"call":"ok"})));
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
        assert!(matches!(
            registry().resolve("llama3:8b"),
            Err(ModelError::UnknownProvider(_))
        ));
        let resolved = registry().resolve("qwen:llama3:8b").unwrap();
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
        let request = ModelRequest::new(
            "qwen3.7-plus",
            [
                ChatMessage::system("너는 조수다."),
                ChatMessage::system("짧게 답한다."),
                ChatMessage::user("안녕"),
                ChatMessage::assistant("안녕하세요"),
            ],
        );
        assert_eq!(request.instructions(), "너는 조수다.\n\n짧게 답한다.");
        assert_eq!(
            request.messages(),
            [
                ChatMessage::user("안녕"),
                ChatMessage::assistant("안녕하세요")
            ]
        );
        let bare = ModelRequest::new("qwen3.7-plus", [ChatMessage::user("안녕")]);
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
    fn usage_preserves_evidence_without_inventing_totals() {
        let mut total = Usage::default();
        let miss = Usage::new(100, 20).cached_tokens(0).cache_write_tokens(0);
        total.add(miss);
        total.add(Usage::default());
        assert_eq!(total, miss);
        assert_eq!(total.uncached_input(), Some(100));
        let writes = CacheWrites::default()
            .with(Some(300), 20)
            .with(Some(43_200), 30)
            .with(Some(10), 1);
        total.add(Usage::new(100, 10).cached_tokens(25).cache_writes(writes));
        assert_eq!(total.cache_write(), Some(51));
        assert_eq!(total.cache_read(), Some(25));
        assert_eq!(total.uncached_input(), Some(124));
        assert_eq!(total.cache_writes.unclassified, 1);
        assert_eq!(total.source, UsageSource::Provider);
        total.add(Usage::new(2, 1).estimated());
        assert_eq!(total.source, UsageSource::Mixed);
        assert_eq!(total.cached_tokens, 25);
        assert_eq!(total.cache_writes, writes);
        assert_eq!(
            (
                total.cache_write(),
                total.cache_read(),
                total.uncached_input()
            ),
            (None, None, None)
        );
        let encoded = serde_json::to_vec(&total).unwrap();
        assert_eq!(serde_json::from_slice::<Usage>(&encoded).unwrap(), total);
    }

    #[test]
    fn inconsistent_or_oversized_cache_counts_do_not_wrap() {
        let mut usage = Usage::new(10, 1).cached_tokens(8).cache_write_tokens(3);
        assert_eq!(usage.uncached_input(), None);
        usage.add(
            Usage::new(u64::MAX, 0).cached_tokens(0).cache_writes(
                CacheWrites::default()
                    .with(Some(1800), u64::MAX)
                    .with(Some(1800), 1),
            ),
        );
        assert_eq!(usage.cache_write(), Some(u64::MAX));
        assert_eq!(usage.uncached_input(), None);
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
                read_reported: true,
                source: UsageSource::Provider,
                ..Usage::default()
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
        let tool = ToolSpec::builder("search")
            .description("Search.")
            .parameters(serde_json::json!({ "type": "object" }))
            .build();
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

    #[test]
    fn a_tool_spec_builder_fills_the_defaults() {
        let spec = ToolSpec::builder("search").build();
        assert_eq!(spec.name, "search");
        assert_eq!(spec.description, "");
        assert_eq!(
            spec.parameters,
            serde_json::json!({ "type": "object", "properties": {} })
        );
    }

    #[test]
    fn a_tool_spec_built_with_setters_equals_the_literal() {
        let schema =
            serde_json::json!({ "type": "object", "properties": { "q": { "type": "string" } } });
        let spec = ToolSpec::builder("search")
            .description("Search.")
            .parameters(schema.clone())
            .build();
        assert_eq!(
            spec,
            ToolSpec {
                host_effect: crate::ToolEffect::Unknown,
                name: "search".into(),
                description: "Search.".into(),
                parameters: schema.clone(),
            }
        );
        assert_eq!(
            serde_json::to_value(&spec).unwrap(),
            serde_json::json!({ "name": "search", "description": "Search.", "parameters": schema })
        );
    }

    fn marked_user(text: &str, kind: FrameworkMessage) -> ChatMessage {
        ChatMessage::User {
            content: text.into(),
            framework: Some(kind),
        }
    }

    fn marked_tool(id: &str, text: &str, kind: FrameworkMessage) -> ChatMessage {
        ChatMessage::Tool {
            tool_call_id: id.into(),
            content: text.into(),
            framework: Some(kind),
        }
    }

    #[test]
    fn a_message_from_a_constructor_is_not_from_the_framework() {
        for message in [
            ChatMessage::user("안녕"),
            ChatMessage::system("규칙"),
            ChatMessage::assistant("네"),
            ChatMessage::tool("c1", "ok"),
        ] {
            assert_eq!(message.framework(), None, "{message:?}");
            assert!(!message.is_from_framework(), "{message:?}");
        }
    }

    #[test]
    fn a_marked_message_says_which_of_the_frameworks_messages_it_is() {
        let user = marked_user("Continue.", FrameworkMessage::Continue);
        assert_eq!(user.framework(), Some(FrameworkMessage::Continue));
        assert!(user.is_from_framework());
        let plain = ChatMessage::user("Continue.");
        assert_eq!(
            (user.text(), user.text_len()),
            (plain.text(), plain.text_len())
        );

        let tool = marked_tool("c1", "Not run.", FrameworkMessage::StandInResult);
        assert_eq!(tool.framework(), Some(FrameworkMessage::StandInResult));
        assert!(tool.is_from_framework());
        let plain = ChatMessage::tool("c1", "Not run.");
        assert_eq!(
            (tool.text(), tool.text_len()),
            (plain.text(), plain.text_len())
        );
    }

    #[test]
    fn a_marked_message_does_not_equal_the_unmarked_one() {
        assert_ne!(
            ChatMessage::user("Continue."),
            marked_user("Continue.", FrameworkMessage::Continue)
        );
    }

    #[test]
    fn the_mark_is_serialized_only_when_it_is_set() {
        use serde_json::json;

        assert_eq!(
            serde_json::to_value(ChatMessage::user("안녕")).unwrap(),
            json!({ "role": "user", "content": "안녕" })
        );
        assert_eq!(
            serde_json::to_value(ChatMessage::tool("c1", "ok")).unwrap(),
            json!({ "role": "tool", "tool_call_id": "c1", "content": "ok" })
        );
        assert_eq!(
            serde_json::to_value(marked_user("Continue.", FrameworkMessage::Continue)).unwrap(),
            json!({ "role": "user", "content": "Continue.", "framework": "continue" })
        );
        assert_eq!(
            serde_json::to_value(marked_tool(
                "c1",
                "Not run.",
                FrameworkMessage::StandInResult
            ))
            .unwrap()["framework"],
            "stand_in_result"
        );
        for (kind, spelled) in [
            (FrameworkMessage::HiddenMessage, "hidden_message"),
            (FrameworkMessage::CompactionSummary, "compaction_summary"),
            (FrameworkMessage::CompactionInput, "compaction_input"),
            (FrameworkMessage::StandInResult, "stand_in_result"),
            (FrameworkMessage::Continue, "continue"),
        ] {
            assert_eq!(serde_json::to_value(kind).unwrap(), spelled);
            let message = marked_user("x", kind);
            let json = serde_json::to_value(&message).unwrap();
            assert_eq!(
                serde_json::from_value::<ChatMessage>(json).unwrap(),
                message
            );
        }
        let read: ChatMessage =
            serde_json::from_value(json!({ "role": "user", "content": "안녕" })).unwrap();
        assert_eq!(read.framework(), None);
    }
}
