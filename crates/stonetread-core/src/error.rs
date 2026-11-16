//! Errors: the one error type of the public API, and the small errors an application's
//! hooks return.
//!
//! api.md "오류": the error is one enum with a code. [`Error`] carries an [`ErrorCode`], a
//! message and, when there is one, the error that caused it.

use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::id::{AgentKey, QuestionId, RunId, ThreadId};
use crate::model::ModelError;

/// The codes of api.md's table, one variant each. [`as_str`](Self::as_str) is the upper-case
/// code that is stored in `st_runs.error_code` and sent in `RUN_ERROR`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[non_exhaustive]
pub enum ErrorCode {
    /// An id is not 1 to 128 printable ASCII characters.
    InvalidId,
    /// The thread does not exist.
    ThreadNotFound,
    /// The run does not exist in the thread.
    RunNotFound,
    /// The question is no longer open.
    QuestionNotPending,
    /// A client tool's result named a call that is not in the thread.
    ToolCallNotFound,
    /// The thread is archived: no run starts in it.
    ThreadArchived,
    /// The thread is deleted.
    ThreadDeleted,
    /// No agent has the key, or the resolver did not find it.
    AgentNotFound,
    /// The application's resolver failed for another reason than "not found", or a
    /// `ContextSource` failed. The message names the cause.
    AgentSetupFailed,
    /// The model provider failed.
    ModelFailed,
    /// The store failed.
    StoreFailed,
    /// The agent loop went past `max_steps`.
    TooManySteps,
    /// The run was taken on more often than `max_attempts`.
    TooManyAttempts,
    /// A skill picked for the run is not one of the agent's.
    SkillNotFound,
    /// The toolset's server refused the credentials, also after asking the application again.
    ToolsetUnauthorized,
    /// The call to the toolset's server could not be sent at all.
    ToolsetUnavailable,
    /// The toolset tool fixed when the run started is gone or changed.
    ToolsetToolChanged,
    /// The toolset's account changed after the call was approved.
    ToolsetAccountChanged,
    /// A toolset tool's full name is the name of a server tool or a client tool.
    ToolNameConflict,
    /// This person may not answer this question.
    AnswerNotAllowed,
    /// An answer asked to remember an approval that offered nothing to remember.
    RememberNotOffered,
    /// A value given to a builder or a method breaks one of its rules.
    InvalidArgument,
    /// The framework met a state it should never be in: a bug in StoneTread or in a store
    /// implementation. The message says what. An application cannot fix it; it reports it.
    Internal,
    /// This runtime has been shut down: the call was not carried out here. Another process,
    /// or this one after a restart, serves it.
    ShutDown,
    /// A run observer's delivery failed. The testing helper `observers_delivered` returns it, so
    /// a test fails with the observer's own error instead of waiting through the retries.
    ObserverFailed,
}

impl ErrorCode {
    /// Every code, once each.
    pub const ALL: &[ErrorCode] = &[
        Self::InvalidId,
        Self::ThreadNotFound,
        Self::RunNotFound,
        Self::QuestionNotPending,
        Self::ToolCallNotFound,
        Self::ThreadArchived,
        Self::ThreadDeleted,
        Self::AgentNotFound,
        Self::AgentSetupFailed,
        Self::ModelFailed,
        Self::StoreFailed,
        Self::TooManySteps,
        Self::TooManyAttempts,
        Self::SkillNotFound,
        Self::ToolsetUnauthorized,
        Self::ToolsetUnavailable,
        Self::ToolsetToolChanged,
        Self::ToolsetAccountChanged,
        Self::ToolNameConflict,
        Self::AnswerNotAllowed,
        Self::RememberNotOffered,
        Self::InvalidArgument,
        Self::Internal,
        Self::ShutDown,
        Self::ObserverFailed,
    ];

    /// The code as it is stored and sent, such as `QUESTION_NOT_PENDING`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidId => "INVALID_ID",
            Self::ThreadNotFound => "THREAD_NOT_FOUND",
            Self::RunNotFound => "RUN_NOT_FOUND",
            Self::QuestionNotPending => "QUESTION_NOT_PENDING",
            Self::ToolCallNotFound => "TOOL_CALL_NOT_FOUND",
            Self::ThreadArchived => "THREAD_ARCHIVED",
            Self::ThreadDeleted => "THREAD_DELETED",
            Self::AgentNotFound => "AGENT_NOT_FOUND",
            Self::AgentSetupFailed => "AGENT_SETUP_FAILED",
            Self::ModelFailed => "MODEL_FAILED",
            Self::StoreFailed => "STORE_FAILED",
            Self::TooManySteps => "TOO_MANY_STEPS",
            Self::TooManyAttempts => "TOO_MANY_ATTEMPTS",
            Self::SkillNotFound => "SKILL_NOT_FOUND",
            Self::ToolsetUnauthorized => "TOOLSET_UNAUTHORIZED",
            Self::ToolsetUnavailable => "TOOLSET_UNAVAILABLE",
            Self::ToolsetToolChanged => "TOOLSET_TOOL_CHANGED",
            Self::ToolsetAccountChanged => "TOOLSET_ACCOUNT_CHANGED",
            Self::ToolNameConflict => "TOOL_NAME_CONFLICT",
            Self::AnswerNotAllowed => "ANSWER_NOT_ALLOWED",
            Self::RememberNotOffered => "REMEMBER_NOT_OFFERED",
            Self::InvalidArgument => "INVALID_ARGUMENT",
            Self::Internal => "INTERNAL",
            Self::ShutDown => "SHUT_DOWN",
            Self::ObserverFailed => "OBSERVER_FAILED",
        }
    }

    /// The code spelled as [`as_str`](Self::as_str) spells it, or `None`.
    #[must_use]
    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|known| known.as_str() == code)
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The one error type of the public API. Clone, because a finished run's outcome carries it.
///
/// Two errors are equal when their code and message are: that is what a stored error reads
/// back as, without its source.
#[derive(Debug, Clone)]
pub struct Error {
    code: ErrorCode,
    message: String,
    source: Option<Arc<dyn std::error::Error + Send + Sync>>,
}

/// What StoneTread's fallible functions return. The error type can be named too
/// (`Result<Agent, ResolveError>`), so a glob import of this does not hide std's.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// How long a value shown in an `INVALID_ID` message may be, in characters.
const SHOWN_VALUE_CHARS: usize = 64;

impl Error {
    /// An error with this code and message.
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            source: None,
        }
    }

    /// Keeps the error that caused this one, for `source()`.
    #[must_use]
    pub fn with_source(mut self, source: impl std::error::Error + Send + Sync + 'static) -> Self {
        self.source = Some(Arc::new(source));
        self
    }

    /// The code.
    #[must_use]
    pub fn code(&self) -> ErrorCode {
        self.code
    }

    /// The message, for a person to read.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// `INVALID_ID`: `value` cannot be an id of this kind. The value is cut to 64 characters.
    #[must_use]
    pub fn invalid_id(kind: &'static str, value: &str) -> Self {
        let shown: String = value.chars().take(SHOWN_VALUE_CHARS).collect();
        Self::new(
            ErrorCode::InvalidId,
            format!(
                "`{shown}` cannot be a {kind} id: an id is 1 to 128 printable ASCII characters without spaces"
            ),
        )
    }

    /// `INVALID_ARGUMENT`, with a message that says which rule was broken.
    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidArgument, message)
    }

    /// `THREAD_NOT_FOUND`.
    #[must_use]
    pub fn thread_not_found(thread_id: &ThreadId) -> Self {
        Self::new(
            ErrorCode::ThreadNotFound,
            format!("thread `{thread_id}` does not exist"),
        )
    }

    /// `RUN_NOT_FOUND`.
    #[must_use]
    pub fn run_not_found(thread_id: &ThreadId, run_id: &RunId) -> Self {
        Self::new(
            ErrorCode::RunNotFound,
            format!("run `{run_id}` does not exist in thread `{thread_id}`"),
        )
    }

    /// `QUESTION_NOT_PENDING`.
    #[must_use]
    pub fn question_not_pending(question_id: &QuestionId) -> Self {
        Self::new(
            ErrorCode::QuestionNotPending,
            format!("question `{question_id}` is not waiting for an answer"),
        )
    }

    /// `STORE_FAILED`.
    pub fn store(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::StoreFailed, message)
    }

    /// `INTERNAL`: a state the framework should never be in, such as a fenced write refused
    /// with a code other than `STORE_FAILED`, or a run that ended `failed` without saying why.
    /// The message says what was met.
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }

    /// `OBSERVER_FAILED`: the delivery to run observer `observer` failed; `last_error` is its
    /// last error. Returned by the testing helper `observers_delivered`, so a test fails with
    /// the observer's own error instead of waiting through the retries.
    #[must_use]
    pub fn observer_failed(observer: &str, last_error: &str) -> Self {
        Self::new(
            ErrorCode::ObserverFailed,
            format!("observer `{observer}` failed: {last_error}"),
        )
    }

    /// `SHUT_DOWN`: this runtime has been shut down, so the call was not carried out here.
    /// Another process, or this one after a restart, serves it.
    #[must_use]
    pub fn shut_down() -> Self {
        Self::new(
            ErrorCode::ShutDown,
            "this runtime has been shut down; another process, or this one after a restart, serves the call",
        )
    }

    /// `AGENT_SETUP_FAILED`: the agent could not be put together for the run. `cause` is the
    /// resolver's or the context source's error.
    #[must_use]
    pub fn agent_setup_failed(agent: &AgentKey, cause: impl fmt::Display) -> Self {
        Self::new(
            ErrorCode::AgentSetupFailed,
            format!("agent `{agent}` could not be set up for the run: {cause}"),
        )
    }
}

impl PartialEq for Error {
    fn eq(&self, other: &Self) -> bool {
        self.code == other.code && self.message == other.message
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn std::error::Error + 'static))
    }
}

impl From<ModelError> for Error {
    fn from(error: ModelError) -> Self {
        Self::new(ErrorCode::ModelFailed, error.to_string()).with_source(error)
    }
}

impl From<ResolveError> for Error {
    /// `AGENT_NOT_FOUND` when the resolver said there is no such agent, `AGENT_SETUP_FAILED`
    /// otherwise; the message is the resolver's.
    fn from(error: ResolveError) -> Self {
        let code = if error.is_not_found() {
            ErrorCode::AgentNotFound
        } else {
            ErrorCode::AgentSetupFailed
        };
        Self::new(code, error.message)
    }
}

impl From<ContextError> for Error {
    /// `AGENT_SETUP_FAILED`, with the context source's message.
    fn from(error: ContextError) -> Self {
        Self::new(ErrorCode::AgentSetupFailed, error.message)
    }
}

// The errors of application hooks. None of them implements `std::error::Error`, so that each
// can be made from any error with `?` (examples/memory.md calls the application's database
// with `?` inside a resolver). They are messages the framework records.

/// A tool call failed. The message is given to the model as the call's result, so it can try
/// something else: write it for the model to read (api.md "도구").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolError {
    message: String,
    kind: ToolErrorKind,
}

/// How a tool call ended without a result: exactly one of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolErrorKind {
    /// It failed; the model reads the message.
    Failed,
    /// It stopped because the run was being stopped.
    Stopped,
    /// It cannot tell whether its work happened.
    Unknown,
}

impl ToolError {
    /// A failed call, with the message the model reads.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: ToolErrorKind::Failed,
        }
    }

    /// From any error that displays, such as an `anyhow::Error` or a boxed error, which `?`
    /// cannot convert: `.map_err(ToolError::from_error)?`.
    pub fn from_error(error: impl fmt::Display) -> Self {
        Self::new(error.to_string())
    }

    /// The tool noticed the run was being stopped and did nothing that needs undoing; the
    /// call is recorded `cancelled`, not `unknown` (runtime.md "중지").
    pub fn stopped(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: ToolErrorKind::Stopped,
        }
    }

    /// The tool cannot tell whether its work happened (for example its task was cancelled
    /// from outside); the engine records the call `unknown` and applies the unknown rules (a
    /// retry, a retry question, or the model reads that the result is unknown).
    pub fn unknown(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: ToolErrorKind::Unknown,
        }
    }

    /// The message.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Whether the tool said it stopped because the run was being stopped. Never together
    /// with [`is_unknown`](Self::is_unknown).
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.kind == ToolErrorKind::Stopped
    }

    /// Whether the tool said it cannot tell whether its work happened
    /// ([`ToolError::unknown`]). Never together with [`is_stopped`](Self::is_stopped).
    #[must_use]
    pub fn is_unknown(&self) -> bool {
        self.kind == ToolErrorKind::Unknown
    }
}

/// What a tool returns.
pub type ToolResult<T> = std::result::Result<T, ToolError>;

/// An `AgentResolver` could not give the agent (api.md "agent").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveError {
    not_found: bool,
    message: String,
}

impl ResolveError {
    /// There is no such agent: the run fails with `AGENT_NOT_FOUND`.
    #[must_use]
    pub fn not_found(agent: &AgentKey) -> Self {
        Self {
            not_found: true,
            message: format!("no agent `{agent}` was found"),
        }
    }

    /// The agent could not be put together for another reason.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            not_found: false,
            message: message.into(),
        }
    }

    /// From any error that displays, such as an `anyhow::Error` or a boxed error, which `?`
    /// cannot convert: `.map_err(ResolveError::from_error)?`.
    pub fn from_error(error: impl fmt::Display) -> Self {
        Self::new(error.to_string())
    }

    /// Whether the resolver said there is no such agent.
    #[must_use]
    pub fn is_not_found(&self) -> bool {
        self.not_found
    }

    /// The message.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

/// A `ContextSource` failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextError {
    message: String,
}

impl ContextError {
    /// A failure with this message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// From any error that displays, such as an `anyhow::Error` or a boxed error, which `?`
    /// cannot convert: `.map_err(ContextError::from_error)?`.
    pub fn from_error(error: impl fmt::Display) -> Self {
        Self::new(error.to_string())
    }

    /// The message.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

/// A run observer failed; it is tried again later.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObserverError {
    message: String,
}

impl ObserverError {
    /// A failure with this message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// From any error that displays, such as an `anyhow::Error` or a boxed error, which `?`
    /// cannot convert: `.map_err(ObserverError::from_error)?`.
    pub fn from_error(error: impl fmt::Display) -> Self {
        Self::new(error.to_string())
    }

    /// The message.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

/// The application's gate or its `may_answer` failed. A failed gate refuses the call; a failed
/// `may_answer` means "may not" (api.md "권한").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateError {
    message: String,
}

impl GateError {
    /// A failure with this message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// From any error that displays, such as an `anyhow::Error` or a boxed error, which `?`
    /// cannot convert: `.map_err(GateError::from_error)?`.
    pub fn from_error(error: impl fmt::Display) -> Self {
        Self::new(error.to_string())
    }

    /// The message.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl<E: std::error::Error + Send + Sync + 'static> From<E> for ToolError {
    fn from(error: E) -> Self {
        Self::new(error.to_string())
    }
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl<E: std::error::Error + Send + Sync + 'static> From<E> for ResolveError {
    fn from(error: E) -> Self {
        Self::new(error.to_string())
    }
}

impl fmt::Display for ContextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl<E: std::error::Error + Send + Sync + 'static> From<E> for ContextError {
    fn from(error: E) -> Self {
        Self::new(error.to_string())
    }
}

impl fmt::Display for ObserverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl<E: std::error::Error + Send + Sync + 'static> From<E> for ObserverError {
    fn from(error: E) -> Self {
        Self::new(error.to_string())
    }
}

impl fmt::Display for GateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl<E: std::error::Error + Send + Sync + 'static> From<E> for GateError {
    fn from(error: E) -> Self {
        Self::new(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct AppError;

    impl fmt::Display for AppError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("the application's database is down")
        }
    }

    impl std::error::Error for AppError {}

    fn fails() -> std::result::Result<(), AppError> {
        Err(AppError)
    }

    #[test]
    fn every_error_code_is_spelled_as_in_the_api_table() {
        let spelled: Vec<&str> = ErrorCode::ALL.iter().map(|code| code.as_str()).collect();
        assert_eq!(
            spelled,
            [
                "INVALID_ID",
                "THREAD_NOT_FOUND",
                "RUN_NOT_FOUND",
                "QUESTION_NOT_PENDING",
                "TOOL_CALL_NOT_FOUND",
                "THREAD_ARCHIVED",
                "THREAD_DELETED",
                "AGENT_NOT_FOUND",
                "AGENT_SETUP_FAILED",
                "MODEL_FAILED",
                "STORE_FAILED",
                "TOO_MANY_STEPS",
                "TOO_MANY_ATTEMPTS",
                "SKILL_NOT_FOUND",
                "TOOLSET_UNAUTHORIZED",
                "TOOLSET_UNAVAILABLE",
                "TOOLSET_TOOL_CHANGED",
                "TOOLSET_ACCOUNT_CHANGED",
                "TOOL_NAME_CONFLICT",
                "ANSWER_NOT_ALLOWED",
                "REMEMBER_NOT_OFFERED",
                "INVALID_ARGUMENT",
                "INTERNAL",
                "SHUT_DOWN",
                "OBSERVER_FAILED",
            ]
        );
    }

    #[test]
    fn error_codes_round_trip_through_parse() {
        for &code in ErrorCode::ALL {
            assert_eq!(ErrorCode::parse(code.as_str()), Some(code));
        }
        assert_eq!(ErrorCode::parse("invalid_id"), None);
    }

    #[test]
    fn an_error_code_serializes_as_its_code() {
        for &code in ErrorCode::ALL {
            assert_eq!(
                serde_json::to_value(code).unwrap(),
                serde_json::json!(code.as_str())
            );
        }
    }

    #[test]
    fn an_error_displays_code_and_message() {
        let error = Error::new(ErrorCode::ThreadArchived, "thread `t-1` is archived");
        assert_eq!(
            error.to_string(),
            "THREAD_ARCHIVED: thread `t-1` is archived"
        );
    }

    #[test]
    fn a_cloned_error_keeps_code_message_and_source() {
        let error = Error::store("the database failed").with_source(AppError);
        let clone = error.clone();
        assert_eq!(clone.code(), ErrorCode::StoreFailed);
        assert_eq!(clone.message(), "the database failed");
        let source = std::error::Error::source(&clone).unwrap();
        assert_eq!(source.to_string(), "the application's database is down");
    }

    #[test]
    fn model_error_becomes_model_failed() {
        let error = Error::from(ModelError::Transport("connection reset".into()));
        assert_eq!(error.code(), ErrorCode::ModelFailed);
        let source = std::error::Error::source(&error).unwrap();
        assert!(source.downcast_ref::<ModelError>().is_some());
    }

    #[test]
    fn a_hook_error_is_made_from_any_std_error_by_question_mark_tool_error() {
        fn hook() -> ToolResult<()> {
            fails()?;
            Ok(())
        }
        assert_eq!(
            hook().unwrap_err().message(),
            "the application's database is down"
        );
    }

    #[test]
    fn a_hook_error_is_made_from_any_std_error_by_question_mark_resolve_error() {
        fn hook() -> std::result::Result<(), ResolveError> {
            fails()?;
            Ok(())
        }
        let error = hook().unwrap_err();
        assert!(!error.is_not_found());
        assert_eq!(error.message(), "the application's database is down");
    }

    #[test]
    fn a_hook_error_is_made_from_any_std_error_by_question_mark_resolve_error_from_error() {
        // An agent that does not build inside a resolver: `.build()?` (examples/memory.md).
        fn hook() -> std::result::Result<(), ResolveError> {
            Err(Error::invalid_argument("an agent needs a model"))?;
            Ok(())
        }
        assert_eq!(
            hook().unwrap_err().message(),
            "INVALID_ARGUMENT: an agent needs a model"
        );
    }

    #[test]
    fn a_hook_error_is_made_from_any_std_error_by_question_mark_context_error() {
        fn hook() -> std::result::Result<(), ContextError> {
            fails()?;
            Ok(())
        }
        assert_eq!(
            hook().unwrap_err().message(),
            "the application's database is down"
        );
    }

    #[test]
    fn a_hook_error_is_made_from_any_std_error_by_question_mark_observer_error() {
        fn hook() -> std::result::Result<(), ObserverError> {
            fails()?;
            Ok(())
        }
        assert_eq!(
            hook().unwrap_err().message(),
            "the application's database is down"
        );
    }

    #[test]
    fn a_hook_error_is_made_from_any_std_error_by_question_mark_gate_error() {
        fn hook() -> std::result::Result<(), GateError> {
            fails()?;
            Ok(())
        }
        assert_eq!(
            hook().unwrap_err().message(),
            "the application's database is down"
        );
    }

    #[test]
    fn agent_setup_failed_names_the_agent_and_the_cause() {
        let error = Error::agent_setup_failed(
            &AgentKey::from("researcher"),
            ContextError::new("the notice board did not answer"),
        );
        assert_eq!(error.code(), ErrorCode::AgentSetupFailed);
        assert!(error.message().contains("researcher"));
        assert!(error.message().contains("the notice board did not answer"));
    }

    #[test]
    fn internal_is_the_code_of_a_state_that_should_not_be() {
        let error = Error::internal("a fenced write was refused with THREAD_NOT_FOUND");
        assert_eq!(error.code(), ErrorCode::Internal);
        assert_eq!(
            error.to_string(),
            "INTERNAL: a fenced write was refused with THREAD_NOT_FOUND"
        );
    }

    #[test]
    fn observer_failed_names_the_observer_and_its_last_error() {
        let error = Error::observer_failed("feed", "the feed database is down");
        assert_eq!(error.code(), ErrorCode::ObserverFailed);
        assert_eq!(error.code().as_str(), "OBSERVER_FAILED");
        assert!(error.message().contains("`feed`"));
        assert!(error.message().contains("the feed database is down"));
    }

    #[test]
    fn shut_down_is_its_own_code() {
        let error = Error::shut_down();
        assert_eq!(error.code(), ErrorCode::ShutDown);
        assert_eq!(error.code().as_str(), "SHUT_DOWN");
        assert!(error.message().contains("shut down"));
    }

    #[test]
    fn resolve_error_not_found_says_so() {
        let error = ResolveError::not_found(&AgentKey::from("researcher"));
        assert!(error.is_not_found());
        assert!(error.message().contains("researcher"));
        assert!(!ResolveError::new("the database is down").is_not_found());
    }

    #[test]
    fn a_hook_error_is_made_from_anything_that_displays() {
        // A boxed error and a type that only displays (as `anyhow::Error` does) do not convert
        // with `?`; `from_error` takes both.
        fn hook() -> ToolResult<()> {
            let boxed: std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> =
                Err("the mailer is down".into());
            boxed.map_err(ToolError::from_error)?;
            Ok(())
        }
        assert_eq!(hook().unwrap_err().message(), "the mailer is down");
        assert!(!ToolError::from_error("x").is_stopped());
        assert!(!ResolveError::from_error("x").is_not_found());
        assert_eq!(ContextError::from_error(42).message(), "42");
        assert_eq!(ObserverError::from_error("x").message(), "x");
        assert_eq!(GateError::from_error("x").message(), "x");
    }

    #[test]
    fn resolve_and_context_errors_become_errors_with_their_codes() {
        let not_found = Error::from(ResolveError::not_found(&AgentKey::from("researcher")));
        assert_eq!(not_found.code(), ErrorCode::AgentNotFound);
        let failed = Error::from(ResolveError::new("the database is down"));
        assert_eq!(failed.code(), ErrorCode::AgentSetupFailed);
        assert_eq!(failed.message(), "the database is down");
        let context = Error::from(ContextError::new("the notice board did not answer"));
        assert_eq!(context.code(), ErrorCode::AgentSetupFailed);
    }

    #[test]
    fn result_takes_an_error_type_too() {
        let plain: Result<u8> = Ok(1);
        let named: Result<u8, ResolveError> = Err(ResolveError::new("no"));
        assert!(plain.is_ok() && named.is_err());
    }

    #[test]
    fn a_stopped_tool_error_says_so() {
        assert!(ToolError::stopped("stopped before sending").is_stopped());
        assert!(!ToolError::new("the mail server refused").is_stopped());
    }

    #[test]
    fn an_unknown_tool_error_is_neither_stopped_nor_plain() {
        let unknown = ToolError::unknown("the task was cancelled from outside");
        assert!(unknown.is_unknown() && !unknown.is_stopped());
        assert_eq!(unknown.message(), "the task was cancelled from outside");
        let stopped = ToolError::stopped("stopped before sending");
        assert!(stopped.is_stopped() && !stopped.is_unknown());
        for plain in [ToolError::new("refused"), ToolError::from_error("refused")] {
            assert!(!plain.is_stopped() && !plain.is_unknown());
        }
    }

    #[test]
    fn errors_are_equal_by_code_and_message() {
        let with_source = Error::store("the database failed").with_source(AppError);
        assert_eq!(with_source, Error::store("the database failed"));
        assert_ne!(
            Error::store("the database failed"),
            Error::new(ErrorCode::ModelFailed, "the database failed")
        );
    }
}
