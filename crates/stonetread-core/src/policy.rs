//! Policy values: how a run's context is kept small, how a finished run is summarized, and
//! how fast its text reaches a client (api.md "정책"; runtime.md "압축과 run 요약", "이벤트
//! 쓰기와 속도").
//!
//! They are values, so they can be stored in a run's agent snapshot and given as keyword
//! arguments in Python.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

use crate::error::{ContextError, Error, Result};
use crate::id::{AgentKey, ExecutionScope, RunId};
use crate::message::StoredMessage;

/// The longest name of a custom policy, in bytes.
const MAX_CUSTOM_NAME_LEN: usize = 64;

/// The tool result limit an agent has when it sets none, in bytes: 128 KiB.
pub const DEFAULT_TOOL_RESULT_LIMIT: usize = 128 * 1024;

/// How a run's context is put together and kept small.
///
/// Built from [`ContextPolicy::new`] (the defaults) with `.compaction(..)`, `.run_summary(..)`
/// and `.tool_result_limit(..)`; the fields are public for reading. It is `#[non_exhaustive]`,
/// so a setting added later breaks no application.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ContextPolicy {
    /// Resolved tokenizer identities, populated by the engine in a run snapshot. Empty on
    /// older snapshots, which retain the original byte estimate across a takeover.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub tokenizers: std::collections::BTreeMap<String, String>,
    /// When and how the start of a long thread is summarized.
    pub compaction: Compaction,
    /// How a finished run is summarized for later runs.
    pub run_summary: SummaryPolicy,
    /// The most bytes of a tool's result the agent's model reads; a longer result is cut at a
    /// character boundary with a marker, and the full result is kept nowhere. 1 KiB
    /// ([`MIN_TOOL_RESULT_BYTES`](crate::limits::MIN_TOOL_RESULT_BYTES)) to 1 MiB
    /// ([`MAX_TOOL_RESULT_BYTES`](crate::limits::MAX_TOOL_RESULT_BYTES)); the default is
    /// [`DEFAULT_TOOL_RESULT_LIMIT`] (128 KiB).
    pub tool_result_limit: usize,
}

impl Default for ContextPolicy {
    /// Automatic compaction (0.8 of the window, 20 recent messages kept, the agent's own
    /// model), a cut summary (400 characters of the request, 800 of the response) and a tool
    /// result limit of 128 KiB.
    fn default() -> Self {
        Self {
            tokenizers: std::collections::BTreeMap::new(),
            compaction: Compaction::auto(),
            run_summary: SummaryPolicy::cut(),
            tool_result_limit: DEFAULT_TOOL_RESULT_LIMIT,
        }
    }
}

impl ContextPolicy {
    /// The defaults, as [`ContextPolicy::default`]: automatic compaction, a cut summary and a
    /// tool result limit of 128 KiB.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// When and how the start of a long thread is summarized.
    #[must_use]
    pub fn compaction(mut self, compaction: Compaction) -> Self {
        self.compaction = compaction;
        self
    }

    /// How a finished run is summarized for later runs.
    #[must_use]
    pub fn run_summary(mut self, run_summary: SummaryPolicy) -> Self {
        self.run_summary = run_summary;
        self
    }

    /// The most bytes of a tool's result the agent's model reads, 1 KiB to 1 MiB; a longer
    /// result is cut at a character boundary with a marker, and the full result is kept
    /// nowhere.
    #[must_use]
    pub fn tool_result_limit(mut self, bytes: usize) -> Self {
        self.tool_result_limit = bytes;
        self
    }

    /// `INVALID_ARGUMENT` unless the compaction and the run summary pass their own checks
    /// ([`Compaction::validate`], [`SummaryPolicy::validate`]) and the tool result limit is
    /// 1 KiB to 1 MiB. `AgentBuilder::build` calls it on the agent's policy; the builders
    /// themselves check nothing.
    pub fn validate(&self) -> Result<()> {
        self.compaction.validate()?;
        self.run_summary.validate()?;
        let limits = crate::limits::MIN_TOOL_RESULT_BYTES..=crate::limits::MAX_TOOL_RESULT_BYTES;
        if !limits.contains(&self.tool_result_limit) {
            return Err(Error::invalid_argument(format!(
                "the tool result limit must be {} to {} bytes, not {}",
                crate::limits::MIN_TOOL_RESULT_BYTES,
                crate::limits::MAX_TOOL_RESULT_BYTES,
                self.tool_result_limit
            )));
        }
        Ok(())
    }
}

/// When the start of a long thread is replaced by a summary in what a model reads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Compaction {
    /// Never.
    Off,
    /// When a request would fill `trigger_at` of the model's context window.
    Auto {
        /// The fraction of the context window, 0.1 to 1.
        trigger_at: f32,
        /// How many of the latest messages are kept as they are.
        keep_recent: u32,
        /// The model that writes the summary. `None`: the agent's own.
        summary_model: Option<String>,
    },
    /// The application's own compaction, by its name (`Compaction::custom`).
    Custom(CustomCompactionPolicy),
}

impl Compaction {
    /// Automatic compaction at 0.8 of the window, keeping the 20 latest messages, summarized
    /// by the agent's own model.
    #[must_use]
    pub fn auto() -> Self {
        Self::Auto {
            trigger_at: 0.8,
            keep_recent: 20,
            summary_model: None,
        }
    }

    /// The application's own compaction, asked before each model request where `auto()`'s
    /// check runs. The agent snapshot keeps `name`; a process that takes the run over finds the
    /// code by it on the agent it resolves again. Rust only.
    pub fn custom(name: impl Into<String>, code: impl CustomCompaction) -> Self {
        Self::Custom(CustomCompactionPolicy {
            name: name.into(),
            code: Some(Arc::new(code)),
        })
    }

    /// The fraction of the context window that triggers compaction. Changes nothing on `Off`
    /// or `Custom`.
    #[must_use]
    pub fn trigger_at(mut self, fraction: f32) -> Self {
        if let Self::Auto { trigger_at, .. } = &mut self {
            *trigger_at = fraction;
        }
        self
    }

    /// How many of the latest messages are kept. Changes nothing on `Off` or `Custom`.
    #[must_use]
    pub fn keep_recent(mut self, messages: u32) -> Self {
        if let Self::Auto { keep_recent, .. } = &mut self {
            *keep_recent = messages;
        }
        self
    }

    /// The model that writes the summary. Changes nothing on `Off` or `Custom`.
    #[must_use]
    pub fn summary_model(mut self, model: impl Into<String>) -> Self {
        if let Self::Auto { summary_model, .. } = &mut self {
            *summary_model = Some(model.into());
        }
        self
    }

    /// `INVALID_ARGUMENT` unless `trigger_at` is between 0.1 and 1, a summary model's name
    /// passes `limits::check_model_name`, and a custom policy's name is 1 to 64 printable ASCII
    /// characters.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Auto { trigger_at, .. } if !(0.1..=1.0).contains(trigger_at) => {
                Err(Error::invalid_argument(format!(
                    "compaction's `trigger_at` must be between 0.1 and 1, not {trigger_at}"
                )))
            }
            Self::Auto {
                summary_model: Some(model),
                ..
            } => crate::limits::check_model_name(model),
            Self::Custom(policy) => check_custom_name("compaction", &policy.name),
            _ => Ok(()),
        }
    }
}

/// How a finished run is summarized: what it was asked and what it answered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
#[non_exhaustive]
pub enum SummaryPolicy {
    /// No summary.
    Off,
    /// The request and the response, each cut to a number of characters.
    Cut {
        /// The most characters of the request.
        request_chars: u32,
        /// The most characters of the response.
        response_chars: u32,
    },
    /// The application's own summary, by its name (`SummaryPolicy::custom`).
    Custom(CustomSummaryPolicy),
}

impl SummaryPolicy {
    /// 400 characters of the request and 800 of the response.
    #[must_use]
    pub fn cut() -> Self {
        Self::Cut {
            request_chars: 400,
            response_chars: 800,
        }
    }

    /// The application's own run summary, made without calling a model. The agent snapshot
    /// keeps `name`; a process that takes the run over finds the code by it. Rust only.
    pub fn custom(name: impl Into<String>, code: impl CustomSummary) -> Self {
        Self::Custom(CustomSummaryPolicy {
            name: name.into(),
            code: Some(Arc::new(code)),
        })
    }

    /// The most characters of the request. Changes nothing on `Off` or `Custom`.
    #[must_use]
    pub fn request_chars(mut self, chars: u32) -> Self {
        if let Self::Cut { request_chars, .. } = &mut self {
            *request_chars = chars;
        }
        self
    }

    /// The most characters of the response. Changes nothing on `Off` or `Custom`.
    #[must_use]
    pub fn response_chars(mut self, chars: u32) -> Self {
        if let Self::Cut { response_chars, .. } = &mut self {
            *response_chars = chars;
        }
        self
    }

    /// `INVALID_ARGUMENT` unless a custom policy's name is 1 to 64 printable ASCII characters.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Custom(policy) => check_custom_name("summary", &policy.name),
            _ => Ok(()),
        }
    }
}

/// A custom policy's name: 1 to 64 printable ASCII characters, like an id. The agent snapshot keeps it.
fn check_custom_name(kind: &str, name: &str) -> Result<()> {
    let fits = !name.is_empty() && name.len() <= MAX_CUSTOM_NAME_LEN;
    if fits && name.bytes().all(|byte| byte.is_ascii_graphic()) {
        Ok(())
    } else {
        let shown: String = name.chars().take(MAX_CUSTOM_NAME_LEN).collect();
        Err(Error::invalid_argument(format!(
            "the name of a custom {kind} policy must be 1 to 64 printable ASCII characters, not `{shown}`"
        )))
    }
}

/// The application's own compaction (`Compaction::custom`). Rust only.
pub trait CustomCompaction: Send + Sync + 'static {
    /// Called before a model request, where `Compaction::auto()`'s check runs. `Ok(None)`: do
    /// not compact now. `Ok(Some(out))`: the messages up to `out.through_seq` are replaced by
    /// `out.summary` in what this agent reads. An error is logged and the step goes on without
    /// compaction, as for `auto()`.
    fn compact<'a>(
        &'a self,
        input: &'a CompactionInput,
    ) -> BoxFuture<'a, std::result::Result<Option<CompactionOutput>, ContextError>>;
}

/// What a custom compaction is given.
#[derive(Debug, Clone)]
pub struct CompactionInput {
    /// The thread.
    pub scope: ExecutionScope,
    /// The run.
    pub run_id: RunId,
    /// The agent whose reading of the thread is compacted.
    pub agent: AgentKey,
    /// The messages this agent reads (`Message::is_read_by`) after its latest compaction, up to
    /// the run's boundary, in order. Hidden messages for this agent are included.
    pub messages: Vec<StoredMessage>,
    /// The latest compaction's summary, if there is one.
    pub previous_summary: Option<String>,
    /// How far the latest compaction reaches (0 when there is none).
    pub previous_through_seq: u64,
    /// The engine's token count of the request about to be sent (the count of
    /// `Compaction::auto()`).
    pub estimated_tokens: u64,
    /// The model's context window (`ModelSpec::context_window`).
    pub context_window: u32,
}

/// A custom compaction's decision to compact.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct CompactionOutput {
    /// The last message (seq) the summary stands for; one of `CompactionInput::messages`.
    pub through_seq: u64,
    /// The summary.
    pub summary: String,
}

impl CompactionOutput {
    /// The messages up to and including `through_seq`, replaced by `summary`.
    pub fn new(through_seq: u64, summary: impl Into<String>) -> Self {
        Self {
            through_seq,
            summary: summary.into(),
        }
    }
}

/// The application's own run summary (`SummaryPolicy::custom`). Synchronous: a run summary is
/// made without calling a model (runtime.md "run 요약").
pub trait CustomSummary: Send + Sync + 'static {
    /// The run's summary. `None`: the run leaves no summary.
    fn summarize(&self, input: &SummaryInput) -> Option<SummaryOutput>;
}

/// What a custom summary is given: what `SummaryPolicy::cut()` is given, not cut.
#[derive(Debug, Clone)]
pub struct SummaryInput {
    /// The thread.
    pub scope: ExecutionScope,
    /// The run.
    pub run_id: RunId,
    /// The agent.
    pub agent: AgentKey,
    /// The person messages the run read (the engine's definition), in order.
    pub request: Vec<StoredMessage>,
    /// The run's last complete answer (`RunResult::text()`).
    pub response: String,
}

/// A run summary's two texts.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SummaryOutput {
    /// What the run was asked.
    pub request: String,
    /// What it answered.
    pub response: String,
}

impl SummaryOutput {
    /// A run summary: what the run was asked, and what it answered.
    pub fn new(request: impl Into<String>, response: impl Into<String>) -> Self {
        Self {
            request: request.into(),
            response: response.into(),
        }
    }
}

/// How a custom policy is stored: its name only.
#[derive(Serialize, Deserialize)]
struct Named {
    name: String,
}

/// A custom compaction as a policy value: its name, and its code when this process has it.
/// Equality, hashing and serde go by the name only.
#[derive(Clone, Serialize, Deserialize)]
#[serde(into = "Named", from = "Named")]
pub struct CustomCompactionPolicy {
    name: String,
    code: Option<Arc<dyn CustomCompaction>>,
}

impl CustomCompactionPolicy {
    /// The name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The code. `None` for a value read back from storage (an agent snapshot).
    #[must_use]
    pub fn code(&self) -> Option<&Arc<dyn CustomCompaction>> {
        self.code.as_ref()
    }
}

impl fmt::Debug for CustomCompactionPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CustomCompactionPolicy")
            .field("name", &self.name)
            .field("has_code", &self.code.is_some())
            .finish()
    }
}

impl PartialEq for CustomCompactionPolicy {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl Eq for CustomCompactionPolicy {}

impl Hash for CustomCompactionPolicy {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name.hash(state);
    }
}

impl From<CustomCompactionPolicy> for Named {
    fn from(policy: CustomCompactionPolicy) -> Self {
        Self { name: policy.name }
    }
}

impl From<Named> for CustomCompactionPolicy {
    fn from(named: Named) -> Self {
        Self {
            name: named.name,
            code: None,
        }
    }
}

/// A custom run summary as a policy value: its name, and its code when this process has it.
/// Equality, hashing and serde go by the name only.
#[derive(Clone, Serialize, Deserialize)]
#[serde(into = "Named", from = "Named")]
pub struct CustomSummaryPolicy {
    name: String,
    code: Option<Arc<dyn CustomSummary>>,
}

impl CustomSummaryPolicy {
    /// The name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The code. `None` for a value read back from storage (an agent snapshot).
    #[must_use]
    pub fn code(&self) -> Option<&Arc<dyn CustomSummary>> {
        self.code.as_ref()
    }
}

impl fmt::Debug for CustomSummaryPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CustomSummaryPolicy")
            .field("name", &self.name)
            .field("has_code", &self.code.is_some())
            .finish()
    }
}

impl PartialEq for CustomSummaryPolicy {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl Eq for CustomSummaryPolicy {}

impl Hash for CustomSummaryPolicy {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name.hash(state);
    }
}

impl From<CustomSummaryPolicy> for Named {
    fn from(policy: CustomSummaryPolicy) -> Self {
        Self { name: policy.name }
    }
}

impl From<Named> for CustomSummaryPolicy {
    fn from(named: Named) -> Self {
        Self {
            name: named.name,
            code: None,
        }
    }
}

/// How fast streamed text is let out to clients (runtime.md "이벤트 쓰기와 속도").
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum OutputSpeed {
    /// As it arrives from the model.
    #[default]
    Unlimited,
    /// At a steady rate.
    CharsPerSec {
        /// Characters a second.
        chars_per_sec: f64,
        /// How far the text shown may fall behind the text received. When the model writes
        /// faster, the rate rises so the gap stays within this.
        #[serde(with = "duration_millis")]
        max_lag: Duration,
    },
}

impl OutputSpeed {
    /// A steady rate that may fall up to two seconds behind the model.
    pub fn chars_per_sec(chars: impl Into<f64>) -> Self {
        Self::CharsPerSec {
            chars_per_sec: chars.into(),
            max_lag: Duration::from_secs(2),
        }
    }

    /// How far the text shown may fall behind. Changes nothing on `Unlimited`.
    #[must_use]
    pub fn max_lag(mut self, lag: Duration) -> Self {
        if let Self::CharsPerSec { max_lag, .. } = &mut self {
            *max_lag = lag;
        }
        self
    }

    /// `INVALID_ARGUMENT` for a rate that is not a finite number above zero: text would
    /// never come out, or the throttle would divide by it. The lag must fit the persisted
    /// unsigned millisecond representation.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::CharsPerSec { chars_per_sec, .. }
                if !(chars_per_sec.is_finite() && *chars_per_sec > 0.0) =>
            {
                Err(Error::invalid_argument(format!(
                    "an output speed must be a finite number of characters a second above zero, not {chars_per_sec}"
                )))
            }
            Self::CharsPerSec { max_lag, .. } if *max_lag > Duration::from_millis(u64::MAX) => Err(
                Error::invalid_argument("the output lag is too long to store in milliseconds"),
            ),
            _ => Ok(()),
        }
    }
}

/// A `Duration` stored as whole milliseconds.
pub(crate) mod duration_millis {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    pub(crate) fn serialize<S: Serializer>(
        value: &Duration,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(u64::try_from(value.as_millis()).unwrap_or(u64::MAX))
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Duration, D::Error> {
        Ok(Duration::from_millis(u64::deserialize(deserializer)?))
    }
}

/// An `Option<Duration>` stored as whole milliseconds, or null.
pub(crate) mod option_duration_millis {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    #[allow(clippy::ref_option)] // serde's `with` hands the field over by reference
    pub(crate) fn serialize<S: Serializer>(
        value: &Option<Duration>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(duration) => super::duration_millis::serialize(duration, serializer),
            None => serializer.serialize_none(),
        }
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Duration>, D::Error> {
        Ok(Option::<u64>::deserialize(deserializer)?.map(Duration::from_millis))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use futures::future::FutureExt;
    use serde_json::json;

    use crate::error::ErrorCode;

    use super::*;

    struct Trim;

    impl CustomCompaction for Trim {
        fn compact<'a>(
            &'a self,
            _input: &'a CompactionInput,
        ) -> BoxFuture<'a, std::result::Result<Option<CompactionOutput>, ContextError>> {
            futures::future::ready(Ok(None)).boxed()
        }
    }

    struct Brief;

    impl CustomSummary for Brief {
        fn summarize(&self, input: &SummaryInput) -> Option<SummaryOutput> {
            Some(SummaryOutput {
                request: String::new(),
                response: input.response.clone(),
            })
        }
    }

    fn compaction_policy(compaction: Compaction) -> CustomCompactionPolicy {
        let Compaction::Custom(policy) = compaction else {
            unreachable!("not a custom compaction")
        };
        policy
    }

    fn summary_policy(summary: SummaryPolicy) -> CustomSummaryPolicy {
        let SummaryPolicy::Custom(policy) = summary else {
            unreachable!("not a custom summary")
        };
        policy
    }

    #[test]
    fn a_custom_policy_serializes_as_its_mode_and_name() {
        assert_eq!(
            serde_json::to_value(Compaction::custom("trim", Trim)).unwrap(),
            json!({ "mode": "custom", "name": "trim" })
        );
        assert_eq!(
            serde_json::to_value(SummaryPolicy::custom("brief", Brief)).unwrap(),
            json!({ "mode": "custom", "name": "brief" })
        );
    }

    #[test]
    fn a_custom_policy_read_back_has_no_code() {
        let policy = ContextPolicy::new()
            .compaction(Compaction::custom("trim", Trim))
            .run_summary(SummaryPolicy::custom("brief", Brief));
        assert!(
            compaction_policy(policy.compaction.clone())
                .code()
                .is_some()
        );
        assert!(summary_policy(policy.run_summary.clone()).code().is_some());

        let json = serde_json::to_value(&policy).unwrap();
        let back: ContextPolicy = serde_json::from_value(json).unwrap();
        assert_eq!(back, policy);
        let compaction = compaction_policy(back.compaction);
        assert_eq!(compaction.name(), "trim");
        assert!(compaction.code().is_none());
        let summary = summary_policy(back.run_summary);
        assert_eq!(summary.name(), "brief");
        assert!(summary.code().is_none());
    }

    #[test]
    fn custom_policies_compare_by_name() {
        struct OtherTrim;
        impl CustomCompaction for OtherTrim {
            fn compact<'a>(
                &'a self,
                _input: &'a CompactionInput,
            ) -> BoxFuture<'a, std::result::Result<Option<CompactionOutput>, ContextError>>
            {
                futures::future::ready(Err(ContextError::new("never"))).boxed()
            }
        }
        assert_eq!(
            Compaction::custom("trim", Trim),
            Compaction::custom("trim", OtherTrim)
        );
        assert_ne!(
            Compaction::custom("trim", Trim),
            Compaction::custom("other", Trim)
        );
        assert_eq!(
            SummaryPolicy::custom("brief", Brief),
            SummaryPolicy::custom("brief", Brief)
        );
        assert_ne!(
            SummaryPolicy::custom("brief", Brief),
            SummaryPolicy::custom("long", Brief)
        );
        let mut names = HashSet::new();
        names.insert(compaction_policy(Compaction::custom("trim", Trim)));
        assert!(names.contains(&compaction_policy(Compaction::custom("trim", OtherTrim))));
    }

    #[test]
    fn a_custom_name_must_be_1_to_64_printable_ascii() {
        for good in ["trim", "app.trim-v2", &"x".repeat(64)] {
            Compaction::custom(good, Trim).validate().unwrap();
            SummaryPolicy::custom(good, Brief).validate().unwrap();
        }
        for bad in ["", "has space", "요약", &"x".repeat(65)] {
            let error = Compaction::custom(bad, Trim).validate().unwrap_err();
            assert_eq!(error.code(), ErrorCode::InvalidArgument, "{bad:?}");
            let error = SummaryPolicy::custom(bad, Brief).validate().unwrap_err();
            assert_eq!(error.code(), ErrorCode::InvalidArgument, "{bad:?}");
        }
        SummaryPolicy::cut().validate().unwrap();
        SummaryPolicy::Off.validate().unwrap();
    }

    #[test]
    fn cut_and_auto_builders_leave_a_custom_policy_alone() {
        let compaction = Compaction::custom("trim", Trim)
            .trigger_at(0.5)
            .keep_recent(3)
            .summary_model("qwen3.6-flash");
        assert_eq!(compaction, Compaction::custom("trim", Trim));
        assert!(compaction_policy(compaction).code().is_some());
        let summary = SummaryPolicy::custom("brief", Brief)
            .request_chars(1)
            .response_chars(2);
        assert_eq!(summary, SummaryPolicy::custom("brief", Brief));
        let code = summary_policy(summary);
        let input = SummaryInput {
            scope: "t-1".into(),
            run_id: "r-1".into(),
            agent: "assistant".into(),
            request: Vec::new(),
            response: "답".into(),
        };
        assert_eq!(
            code.code().unwrap().summarize(&input).unwrap().response,
            "답"
        );
    }

    #[test]
    fn a_speed_that_is_not_finite_and_above_zero_is_refused() {
        for rate in [0.0, -5.0, f64::NAN, f64::INFINITY] {
            let error = OutputSpeed::chars_per_sec(rate).validate().unwrap_err();
            assert_eq!(error.code(), ErrorCode::InvalidArgument, "{rate}");
        }
        OutputSpeed::chars_per_sec(0.5).validate().unwrap();
        OutputSpeed::Unlimited.validate().unwrap();
    }

    #[test]
    fn output_speed_defaults_to_unlimited() {
        assert_eq!(OutputSpeed::default(), OutputSpeed::Unlimited);
    }

    #[test]
    fn chars_per_sec_takes_an_integer_and_lags_two_seconds() {
        assert_eq!(
            OutputSpeed::chars_per_sec(40),
            OutputSpeed::CharsPerSec {
                chars_per_sec: 40.0,
                max_lag: Duration::from_secs(2),
            }
        );
    }

    #[test]
    fn paced_output_requires_a_representable_lag() {
        assert!(
            OutputSpeed::chars_per_sec(1)
                .max_lag(Duration::MAX)
                .validate()
                .is_err()
        );
        assert!(
            OutputSpeed::chars_per_sec(1)
                .max_lag(Duration::from_millis(u64::MAX))
                .validate()
                .is_ok()
        );
    }

    #[test]
    fn max_lag_on_unlimited_changes_nothing() {
        assert_eq!(
            OutputSpeed::Unlimited.max_lag(Duration::from_secs(5)),
            OutputSpeed::Unlimited
        );
        assert_eq!(
            OutputSpeed::chars_per_sec(40).max_lag(Duration::from_secs(5)),
            OutputSpeed::CharsPerSec {
                chars_per_sec: 40.0,
                max_lag: Duration::from_secs(5),
            }
        );
    }

    #[test]
    fn context_policy_defaults_to_auto_compaction_and_cut_summary() {
        let policy = ContextPolicy::new();
        assert_eq!(policy, ContextPolicy::default());
        assert_eq!(policy.compaction, Compaction::auto());
        assert_eq!(policy.run_summary, SummaryPolicy::cut());
        assert_eq!(policy.tool_result_limit, 131_072);
    }

    #[test]
    fn a_context_policy_is_built_with_its_setters() {
        let policy = ContextPolicy::new()
            .compaction(Compaction::Off)
            .run_summary(SummaryPolicy::Off)
            .tool_result_limit(4096);
        assert_eq!(policy.compaction, Compaction::Off);
        assert_eq!(policy.run_summary, SummaryPolicy::Off);
        assert_eq!(policy.tool_result_limit, 4096);
    }

    #[test]
    fn the_tool_result_limit_is_1_kib_to_1_mib() {
        for bytes in [1024, 131_072, 1_048_576] {
            ContextPolicy::default()
                .tool_result_limit(bytes)
                .validate()
                .unwrap();
        }
        for bytes in [0, 1023, 1_048_577] {
            assert_eq!(
                ContextPolicy::default()
                    .tool_result_limit(bytes)
                    .validate()
                    .unwrap_err()
                    .code(),
                crate::error::ErrorCode::InvalidArgument
            );
        }
    }

    #[test]
    fn auto_compaction_defaults_to_0_8_and_20() {
        assert_eq!(
            Compaction::auto(),
            Compaction::Auto {
                trigger_at: 0.8,
                keep_recent: 20,
                summary_model: None,
            }
        );
    }

    #[test]
    fn cut_summary_defaults_to_400_and_800() {
        assert_eq!(
            SummaryPolicy::cut(),
            SummaryPolicy::Cut {
                request_chars: 400,
                response_chars: 800,
            }
        );
    }

    #[test]
    fn a_trigger_outside_0_1_to_1_is_refused() {
        for fraction in [0.0, 0.09, 1.01, f32::NAN] {
            let error = Compaction::auto()
                .trigger_at(fraction)
                .validate()
                .unwrap_err();
            assert_eq!(error.code(), ErrorCode::InvalidArgument, "{fraction}");
        }
        for fraction in [0.1, 0.5, 1.0] {
            Compaction::auto().trigger_at(fraction).validate().unwrap();
        }
        Compaction::Off.validate().unwrap();
    }

    #[test]
    fn builder_methods_on_off_change_nothing() {
        assert_eq!(
            Compaction::Off
                .trigger_at(0.5)
                .keep_recent(3)
                .summary_model("qwen3.6-flash"),
            Compaction::Off
        );
        assert_eq!(
            SummaryPolicy::Off.request_chars(1).response_chars(2),
            SummaryPolicy::Off
        );
    }

    #[test]
    fn policy_values_round_trip_through_json() {
        let policy = ContextPolicy::new()
            .compaction(
                Compaction::auto()
                    .trigger_at(0.75)
                    .keep_recent(8)
                    .summary_model("qwen3.6-flash"),
            )
            .run_summary(SummaryPolicy::cut().request_chars(100))
            .tool_result_limit(2048);
        let json = serde_json::to_value(&policy).unwrap();
        assert_eq!(
            serde_json::from_value::<ContextPolicy>(json).unwrap(),
            policy
        );

        let speed = OutputSpeed::chars_per_sec(60).max_lag(Duration::from_millis(1500));
        let json = serde_json::to_value(speed).unwrap();
        assert_eq!(json["max_lag"], 1500);
        assert_eq!(serde_json::from_value::<OutputSpeed>(json).unwrap(), speed);

        let off = ContextPolicy::new()
            .compaction(Compaction::Off)
            .run_summary(SummaryPolicy::Off);
        let json = serde_json::to_value(&off).unwrap();
        assert_eq!(serde_json::from_value::<ContextPolicy>(json).unwrap(), off);
    }

    #[test]
    fn compaction_and_summary_outputs_built_with_new_equal_the_literal() {
        assert_eq!(
            CompactionOutput::new(12, "앞부분 요약"),
            CompactionOutput {
                through_seq: 12,
                summary: "앞부분 요약".into(),
            }
        );
        assert_eq!(
            SummaryOutput::new("물었다", "답했다"),
            SummaryOutput {
                request: "물었다".into(),
                response: "답했다".into(),
            }
        );
    }
}
