//! StoneTread's shared vocabulary.
//!
//! The engine is at the centre (overview.md "전체 구조"). It runs agents; around it sit the
//! store, which keeps the conversation and the runs, the output part, which puts what a run
//! produces on the wire, and the model providers. This crate is what they all agree on: the
//! identifiers, the messages, the agent and its tools, and the traits the parts meet at
//! ([`Store`], [`EventTranslator`], [`ModelProvider`], [`Toolset`], and the application's
//! [`AgentResolver`], [`ContextSource`] and [`RunFinishedHandler`]).
//!
//! It does no network or database I/O and knows no wire protocol. The one exception is
//! [`Skill::from_dir`], which reads a skill's local files.
//!
//! ```
//! use serde_json::json;
//! use stonetread_core::{Agent, PermissionDecision, Tool, ToolError};
//!
//! let weather = Tool::builder("weather")
//!     .description("Tells the weather in a city.")
//!     .input_schema(json!({
//!         "type": "object",
//!         "properties": { "city": { "type": "string" } },
//!         "required": ["city"],
//!     }))
//!     .function(|_cx, arguments| async move {
//!         let city = arguments["city"].as_str().unwrap_or("Seoul").to_owned();
//!         Ok::<_, ToolError>(format!("It is sunny in {city}."))
//!     })
//!     .gate(|arguments, _cx| match arguments["city"].as_str() {
//!         Some(_) => PermissionDecision::Open,
//!         None => PermissionDecision::deny("a city is needed"),
//!     });
//!
//! let agent = Agent::builder("assistant")
//!     .name("Assistant")
//!     .model("qwen3.7-plus")
//!     .instructions("Answer briefly.")
//!     .tool(weather)
//!     .build()?;
//! assert_eq!(agent.tools()[0].name(), "weather");
//! # Ok::<(), stonetread_core::Error>(())
//! ```

pub mod agent;
mod collaboration;
pub use collaboration::{
    Collaboration, TaskSource, TaskStatus, TeamLink, TeamMessage, TeamRecord, TeamSteer, TeamStore,
};
pub mod dispatch;
pub use dispatch::{
    DispatchAdmission, DispatchPlan, DispatchSnapshot, DispatchStatus, DispatchStep, StepStatus,
};
pub mod definition;
pub mod error;
pub mod event;
pub mod files;
mod parts;
pub use files::{FilePurpose, check_tool_files};
pub use parts::*;
pub mod gate;
pub mod grant;
pub mod id;
mod invocation;
pub use invocation::ToolInvocation;
pub mod limits;
pub mod message;
pub mod model;
pub mod policy;
pub mod question;
pub mod run;
pub mod skill;
pub mod store;
#[doc(hidden)]
pub mod store_forward;
mod timestamp;
pub mod tool;
pub mod toolset;

/// A JSON object.
pub type JsonObject = serde_json::Map<String, serde_json::Value>;

pub use agent::{
    Agent, AgentBuilder, AgentResolver, AgentSnapshot, BuiltinContextSource, ContextAddition,
    ContextSource, Instruction, MAX_SUBAGENT_DESCRIPTION_CHARS, RecentRuns, RunFinishedHandler,
    RunStart, SUBAGENT_TIMEOUT_RANGE, SkillToolset, Subagent, SubagentContext, SubagentSnapshot,
    ToolsetSnapshot,
};
pub use error::{
    ContextError, Error, ErrorCode, GateError, ObserverError, ResolveError, Result, ToolError,
    ToolResult,
};
pub use event::{
    EventDraft, EventPlan, EventTranslator, ReadBackBase, RunEvent, RunScope, StoredEvent,
    SubagentEnd, ThreadMoment, ThreadNews, WireOutcome,
};
pub use gate::{
    AppGateFn, Approval, Ask, GateDecision, MayAnswerFn, MayViewQuestionFn, PermissionDecision,
    PermissionInfo, PermissionMode, PermissionSource, Remember, RememberInfo, RememberOffer,
};
pub use grant::{Grant, GrantLookup, GrantQuery, NewGrant, check_grant_key};
pub use id::{
    AgentInstanceId, AgentKey, Author, ExecutionScope, GrantId, MAX_ID_LEN, MessageId, QuestionId,
    RunId, ThreadId, ToolCallId,
};
pub use limits::MAX_ACCOUNT_LEN;
pub use message::{Activity, Message, Role, StoredMessage};
pub use model::{
    CacheWrites, ChatMessage, FinishReason, FrameworkMessage, ModelError, ModelEvent, ModelParams,
    ModelProvider, ModelRegistry, ModelRequest, ModelSpec, ModelStream, ResolvedModel, Thinking,
    ToolCallRequest, ToolSpec, ToolSpecBuilder, Usage, UsageSource,
};
pub use policy::{
    Compaction, CompactionInput, CompactionOutput, ContextPolicy, CustomCompaction,
    CustomCompactionPolicy, CustomSummary, CustomSummaryPolicy, DEFAULT_TOOL_RESULT_LIMIT,
    OutputSpeed, SummaryInput, SummaryOutput, SummaryPolicy,
};
pub use question::{
    Answer, AnswerKind, CallOrigin, ClientToolResult, Interrupt, PendingQuestion, PostedQuestion,
    Question, QuestionBody, QuestionKind, QuestionStatus, SubagentTask,
};
pub use run::{
    AguiRunOptions, FinishedRun, Outcome, RunRequest, RunResult, RunStatus, RunSummary,
    RunSummaryQuery, StoredRunRequest, SubagentParent, Subscribe, SubscribeStart,
};
pub use skill::{
    Skill, SkillBuilder, SkillContent, SkillFile, SkillSnapshot, load_skills_from_dir,
};
pub use store::{
    CancelOutcome, CancelTarget, ClockOffset, ClosedQuestions, CompactionRecord, EventBatch,
    EventRange, ExpiredQuestion, ExternalMessageAccepted, ExternalMessageAdmission, Fence, Fenced,
    InputOutcome, IntoStore, LeaseState, MessageQuery, ModelCallFinish, ModelCallPurpose,
    ModelCallRecord, ModelCallStart, NewCompaction, NewQuestion, NewRun, NewToolCall, NotStartable,
    ObserverRow, PostQuestion, Prepared, PruneOutcome, QuestionMessage, QuestionQuery,
    QuestionRecord, Release, RequestOutcome, ResponseEnd, ResponseRecorded, ResponseSubmission,
    RunFinish, RunFinished, RunPreparation, RunQuery, RunRecord, RunRef, RunRequested,
    RunStartWrite, RunTotals, StartOutcome, StepInput, StepStart, StepWrite, StepWritten, Store,
    StoreFuture, StoredConversation, SubagentPark, SubagentResult, ThreadActivity, ThreadHead,
    ThreadInput, ThreadRecord, ToolCallQuery, ToolCallRecord, ToolCallStart, ToolCallStarted,
    ToolCallUpdate,
};
pub use store::{RunKind, RunUsage, TaskUsage, ThreadUsage};
pub use tool::{
    AllowedBy, DELEGATE_TOOL_NAME, Data, DataMap, Input, IntoTool, RESERVED_TOOL_NAMES, RunsOn,
    Tool, ToolAdmission, ToolAttempt, ToolBuilder, ToolCall, ToolCallStatus, ToolConnection,
    ToolContext, ToolContextParts, ToolEffect, ToolEvent, ToolGroup, ToolHost, ToolMember,
    ToolOutput, ToolPreparation, ToolTarget, tools,
};
pub use toolset::{
    ToolAnnotations, Toolset, ToolsetCall, ToolsetCallError, ToolsetListing, ToolsetOutput,
    ToolsetPolicy, ToolsetTool, ToolsetToolBuilder, check_toolset_name, split_toolset_tool,
};
