//! StoneTread: a Rust agent platform framework.
//!
//! An application holds one [`Runtime`]: the store, the model providers, the agents, and the
//! work in the background. It starts runs, answers questions, and streams each thread's events
//! to its screens as AG-UI.
//!
//! ```no_run
//! use std::time::Duration;
//! use stonetread::prelude::*;
//!
//! /// 도시의 지금 날씨를 알려 준다.
//! #[tool]
//! async fn weather(city: String) -> ToolResult<String> {
//!     Ok(format!("{city}: 맑음, 12도"))
//! }
//!
//! # async fn example() -> anyhow::Result<()> {
//! let agent = Agent::builder("assistant")
//!     .model("qwen3.7-plus")
//!     .instructions("짧게 답한다.")
//!     .tool(weather)
//!     .build()?;
//! let runtime = Runtime::builder()
//!     .store(MemoryStore::new())
//!     .model_provider(qwen_cloud()?)
//!     .agent(agent)
//!     .flush_interval(Duration::from_millis(100))
//!     .build()
//!     .await?;
//! let thread = ThreadId::generate();
//! let run = runtime
//!     .run(RunRequest::new(&thread, "assistant").message(Message::user("서울 날씨는?").author("user:1")))
//!     .await?;
//! println!("{}", run.wait().await?.text());
//! runtime.shutdown().await;
//! # Ok(())
//! # }
//! ```
//!
//! Optional `telemetry` provides an OpenTelemetry layer. `otlp` adds batched HTTP export.
//! Features: `mysql` (on by default: `MysqlStore`), `mcp` (`stonetread::mcp`), and `testing`
//! (moving time and killing a process in tests: `RuntimeBuilder::clock`, `Runtime::test_control`).

// So that `#[tool]`'s `::stonetread::..` paths work inside this crate's own tests and docs.
extern crate self as stonetread;

mod builder;
pub mod definition;
/// Transitional 0.4.x import. Use [`AgentResources`] before the next breaking release.
pub use definition::AgentResources as AgentUses;
#[cfg(feature = "mysql")]
pub use definition::MysqlAgents;
pub use definition::{
    AgentCatalog, AgentCatalogBuilder, AgentDir, AgentLayer, AgentRead, AgentResources,
    AgentRevision, AgentSource, AgentSpec, AgentSpecError, AgentStore, AgentValidator,
    CandidateRef, CheckedAgent, MemoryAgents, RunDefinition, RunDefinitionRead, StoredAgent,
    ToolRequirements, ToolSelection, ToolsetRequest,
};
mod hooks;
mod observer;
mod output;
mod runtime;
mod signal;
mod subagent;
mod task_graph;
mod task_watch;

pub mod agui;
#[cfg(feature = "a2ui")]
pub use stonetread_agui::a2ui;
pub mod artifact;
pub mod callbacks;
pub mod jobs;
pub mod memory;
#[cfg(feature = "mysql")]
pub use jobs::MysqlJobs;
pub use jobs::{
    JobBackend, JobContext, JobError, JobId, JobQueue, JobResult, JobState, JobStatus, Jobs,
    MemoryJobs,
};
#[cfg(feature = "mcp")]
pub mod mcp;
pub mod prelude;
#[cfg(feature = "telemetry")]
pub mod telemetry;
pub mod testing;

/// The framework's own tools (api.md "들어 있는 도구"): `stonetread::tools::ask_user()`.
pub mod tools {
    pub use stonetread_core::tools::{AskUser, ask_user};
}

pub use stonetread_core::agent::ToolBudgetSnapshot;
/// What a model provider is made of: implement [`ModelProvider`] with these (`ModelRequest`,
/// `ModelStream`, `ModelEvent`, `ModelError`, `ChatMessage`, ..).
pub use stonetread_core::model;

/// Records, queries and write results for implementing [`Store`].
///
/// A wrapper can forward groups of methods to an existing store. Team and
/// delegated approval support are optional. Forward [`Store::team_store`] and
/// [`Store::supports_delegated_approvals`] explicitly only if the wrapper
/// supports the corresponding reads and writes.
/// A wrapper preserving [`store::MessageQuery::public_id_hint`] can also
/// forward [`Store::supports_public_id_hint`] to avoid scanning by sequence.
///
/// ```
/// use stonetread::{MemoryStore, Runtime, Store, forward_store_methods};
/// use stonetread::store::TeamStore;
///
/// struct Wrapped<S> {
///     inner: S,
/// }
///
/// impl<S: Store> Store for Wrapped<S> {
///     forward_store_methods!((inner);
///         event_writes, run_state, sweeps, observers, grants,
///         thread_admin, reads, maintenance, event_pages
///     );
///
///     fn team_store(&self) -> Option<&dyn TeamStore> {
///         self.inner.team_store()
///     }
///
///     fn supports_delegated_approvals(&self) -> bool {
///         self.inner.supports_delegated_approvals()
///     }
///
///     fn supports_public_id_hint(&self) -> bool {
///         self.inner.supports_public_id_hint()
///     }
/// }
///
/// let store = Wrapped { inner: MemoryStore::new() };
/// assert!(store.team_store().is_some());
/// assert!(store.supports_delegated_approvals());
/// assert!(store.supports_public_id_hint());
/// let builder = Runtime::builder().store(store);
/// ```
pub mod store {
    pub use stonetread_core::store::*;
    pub use stonetread_core::{TeamMessage, TeamRecord, TeamSteer, TeamStore};
}

/// The events a store keeps and the output part translates: what [`Store`]'s methods take
/// (`EventPlan`, `EventDraft`, `StoredEvent`, ..).
pub use stonetread_core::event;

/// The limits a store can hold and the name rules, as checks and constants: `check_tool_name`,
/// `is_model_tool_name`, `MAX_DURATION`, .. An application checks a value before it reaches the
/// builder or the store; the Python binding uses the same rules.
pub use stonetread_core::limits;

/// The date and time types the framework's records carry (`FinishedRun::finished_at` is a
/// `time::UtcDateTime`), at the version the framework uses.
pub use time;

/// The sentences the engine tells a model that an application's own code may need to repeat:
/// [`PERMISSION_NOT_CHECKED`](sentences::PERMISSION_NOT_CHECKED), the reason a gate that could
/// not judge refuses with.
pub mod sentences {
    pub use stonetread_engine::sentences::*;
}

pub use builder::RuntimeBuilder;
pub use callbacks::{agent_resolver_fn, context_source_fn, run_observer_fn};
pub use hooks::{GateOutput, MayAnswerOutput};
pub use observer::{RunObserver, TaskObserver};
pub use output::{
    MAX_OUTPUT_PAGE_SCAN, MessageCursor, MessagePage, OutputCursor, OutputMessage, OutputPage,
};
pub use runtime::Runtime;
pub use signal::shutdown_signal;
pub use stonetread_core::{CallOrigin, Collaboration, TaskSource, TeamLink};
pub use stonetread_core::{
    DispatchAdmission, DispatchPlan, DispatchSnapshot, DispatchStatus, DispatchStep, StepStatus,
};
pub use stonetread_core::{RunKind, RunUsage, TaskUsage, ThreadUsage};
pub use stonetread_engine::{
    DispatchHandle, RetryAccess, TaskHandle, TaskOptions, TaskSnapshot, TaskStatus,
};
pub use stonetread_engine::{FinishedTask, WaitingTask};
pub use stonetread_engine::{
    RunRelations, RunToolOutcome, ToolDispatch, ToolResultRef, VerifiedToolResult,
};
pub use stonetread_engine::{
    TaskEvent, TaskInputKey, TaskInputObservation, TaskInputReceipt, TaskInputStatus,
};
pub use stonetread_engine::{
    TaskToolOutcome, TokenCounter, ToolInvocationSnapshot, ToolOutcomeReason, WorkerStatus,
};
pub use subagent::SubagentRun;
pub use task_graph::{TaskAction, TaskDecision, TaskGraph, TaskNode, TaskObservation, TaskPlan};
pub use task_watch::TaskWatch;

pub use stonetread_agui::{
    Frame, RunSnapshot, RunTextCursor, RunTextEvent, RunTextStream, RunToolCall, Subscription,
    ThreadSnapshot, ThreadUpdated, ThreadWatch,
};
// The types the extension traits (`Store`, `Toolset`, `CustomSummary`,..) and a tool's test
// name.
pub use stonetread_core::forward_store_methods;
pub use stonetread_core::store::{RetryTarget, ToolObservation, VerifiedToolObservation};
pub use stonetread_core::{
    Activity, AgentSnapshot, AllowedBy, AnswerKind, Ask, BuiltinContextSource, CompactionInput,
    CompactionOutput, CustomCompactionPolicy, CustomSummaryPolicy, DataMap, GrantLookup,
    QuestionBody, RunsOn, SkillContent, SkillFile, SkillSnapshot, StoredRunRequest, SummaryInput,
    SummaryOutput, ToolAnnotations, ToolCallStatus, ToolHost, ToolOutput, ToolsetCall,
    ToolsetCallError, ToolsetListing, ToolsetOutput, ToolsetSnapshot,
};
pub use stonetread_core::{
    Agent, AgentBuilder, AgentKey, AgentResolver, AguiRunOptions, Answer, Approval, Author,
    CacheWrites, ClientToolResult, ClockOffset, Compaction, ContextAddition, ContextError,
    ContextPolicy, ContextSource, CustomCompaction, CustomSummary, DEFAULT_TOOL_RESULT_LIMIT, Data,
    Error, ErrorCode, ExecutionScope, FinishedRun, GateDecision, GateError, Grant, GrantId,
    GrantQuery, Input, Instruction, Interrupt, IntoStore, IntoTool, Message, MessageId,
    ModelParams, ModelProvider, ModelSpec, NewGrant, ObserverError, Outcome, OutputSpeed,
    PendingQuestion, PermissionDecision, PermissionInfo, PermissionMode, PermissionSource,
    PostedQuestion, Question, QuestionId, QuestionKind, QuestionStatus, RecentRuns, Remember,
    RememberInfo, RememberOffer, ResolveError, Result, Role, RunId, RunRef, RunRequest, RunResult,
    RunStart, RunStatus, RunSummary, RunSummaryQuery, Skill, SkillBuilder, SkillToolset, Store,
    StoredMessage, Subagent, SubagentContext, SubagentParent, SubagentSnapshot, SubagentTask,
    Subscribe, SubscribeStart, SummaryPolicy, Thinking, ThreadActivity, ThreadId, Tool,
    ToolAdmission, ToolAttempt, ToolBuilder, ToolCall, ToolCallId, ToolConnection, ToolContext,
    ToolContextParts, ToolEffect, ToolError, ToolEvent, ToolGroup, ToolInvocation, ToolMember,
    ToolResult, ToolTarget, Toolset, ToolsetPolicy, ToolsetTool, ToolsetToolBuilder, Usage,
    UsageSource, load_skills_from_dir,
};
pub use stonetread_engine::{
    AcceptedMessage, ExternalMessage, Received, RunHandle, RunProgress, current_run_data,
};
pub use stonetread_macros::{job, tool, toolset};
#[cfg(feature = "openai-responses")]
pub use stonetread_model_provider::openai_responses;
pub use stonetread_model_provider::{
    ChatContent, ChatOptions, Gemini, OpenAiCompatible, OpenAiUsage, ToolCapabilities,
    ToolEncoding, ToolLoading, ToolPolicy, gemini, openai, qwen_cloud,
};
pub use stonetread_store::MemoryStore;
#[cfg(feature = "mysql")]
pub use stonetread_store::MysqlStore;

/// What `#[tool]`'s expansion names. Not part of the API.
#[doc(hidden)]
pub mod __private {
    pub use serde;
    pub use serde_json;

    /// The types a `#[tool]` may return in `ToolResult<T>` (one error, at the return type, that says what is allowed).
    #[diagnostic::on_unimplemented(
        message = "a #[tool] returns `ToolResult<T>`, where T is `String`, `&'static str`, `serde_json::Value` or `ToolOutput`, not `{Self}`",
        label = "not a tool's result"
    )]
    pub trait ToolReturn {
        /// What the model reads.
        fn into_output(self) -> crate::ToolOutput;
    }

    impl ToolReturn for String {
        fn into_output(self) -> crate::ToolOutput {
            self.into()
        }
    }

    impl ToolReturn for &'static str {
        fn into_output(self) -> crate::ToolOutput {
            self.into()
        }
    }

    impl ToolReturn for serde_json::Value {
        fn into_output(self) -> crate::ToolOutput {
            self.into()
        }
    }

    impl ToolReturn for crate::ToolOutput {
        fn into_output(self) -> crate::ToolOutput {
            self
        }
    }
}

/// The return types `#[tool]` refuses: each is one error, at the return
/// type, saying what a tool returns ("a #[tool] returns `ToolResult<T>`, where T is `String`,
/// `&'static str`, `serde_json::Value` or `ToolOutput`; fail with `Err(ToolError::new(..))`").
///
/// `ToolResult<()>`:
///
/// ```compile_fail
/// use stonetread::prelude::*;
/// /// Does nothing.
/// #[tool]
/// async fn unit(query: String) -> ToolResult<()> { let _ = query; Ok(()) }
/// ```
///
/// Another crate's `Result`:
///
/// ```compile_fail
/// use stonetread::prelude::*;
/// /// Searches.
/// #[tool]
/// async fn search(query: String) -> anyhow::Result<String> { Ok(query) }
/// ```
///
/// A plain value:
///
/// ```compile_fail
/// use stonetread::prelude::*;
/// /// Searches.
/// #[tool]
/// async fn search(query: String) -> String { query }
/// ```
///
/// An argument whose Rust type has no generated input schema:
///
/// ```compile_fail
/// use stonetread::prelude::*;
/// /// Looks up a local path.
/// #[tool]
/// async fn lookup(path: std::path::PathBuf) -> ToolResult<String> {
///     Ok(path.display().to_string())
/// }
/// ```
///
/// A gate must accept the generated argument record and the tool context:
///
/// ```compile_fail,E0308
/// use stonetread::prelude::*;
/// fn confirm(_name: &str, _cx: &ToolContext) -> PermissionDecision { PermissionDecision::Open }
/// /// Sends a notification.
/// #[tool(gate = confirm)]
/// async fn notify(name: String) -> ToolResult<String> { Ok(name) }
/// ```
///
/// No return type:
///
/// ```compile_fail
/// use stonetread::prelude::*;
/// /// Does nothing.
/// #[tool]
/// async fn nothing() {}
/// ```
///
/// The four it takes:
///
/// ```
/// use stonetread::prelude::*;
/// /// Text.
/// #[tool]
/// async fn text(query: String) -> ToolResult<String> { Ok(query) }
/// /// A static text.
/// #[tool]
/// async fn fixed() -> ToolResult<&'static str> { Ok("ok") }
/// /// JSON.
/// #[tool]
/// async fn value(query: String) -> ToolResult<serde_json::Value> { Ok(serde_json::json!({ "q": query })) }
/// /// The whole output.
/// #[tool]
/// async fn output(query: String) -> Result<stonetread::ToolOutput, ToolError> {
///     Ok(stonetread::ToolOutput::from(query))
/// }
/// let _ = (text(), fixed(), value(), output());
/// ```
#[cfg(doctest)]
pub struct ToolReturnTypes;
