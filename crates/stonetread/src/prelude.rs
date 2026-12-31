//! Common APIs for building agents and running them from Rust applications.
//!
//! Not here: `Result` and `Error`, which would shadow the standard ones under a glob (write
//! `stonetread::Result`); `json!` (import `serde_json::json`); `stonetread::tools`,
//! `stonetread::agui`, `stonetread::testing` and `stonetread::mcp`, which are named as modules.

/// Transitional 0.4.x import. Use [`AgentResources`] before the next breaking release.
pub use crate::AgentResources as AgentUses;
#[cfg(feature = "openai-responses")]
pub use crate::openai_responses;
pub use crate::{
    AcceptedMessage, Agent, AgentKey, AgentResolver, AguiRunOptions, Answer, Approval, Author,
    CallOrigin, ClientToolResult, Compaction, ContextAddition, ContextError, ContextPolicy,
    ContextSource, Data, ErrorCode, ExecutionScope, ExternalMessage, FinishedRun, GateDecision,
    GateError, Gemini, Grant, GrantQuery, Input, Instruction, Interrupt, MemoryStore, Message,
    MessageId, ModelSpec, NewGrant, ObserverError, Outcome, OutputSpeed, PendingQuestion,
    PermissionDecision, PermissionInfo, PermissionMode, PermissionSource, Question, QuestionId,
    QuestionKind, Received, RecentRuns, Remember, RememberInfo, ResolveError, RunHandle, RunId,
    RunObserver, RunProgress, RunRef, RunRequest, RunResult, RunSnapshot, RunStart, RunStatus,
    RunTextCursor, RunTextEvent, RunTextStream, Runtime, Skill, SkillToolset, StoredMessage,
    Subagent, SubagentContext, SubagentRun, Subscribe, Subscription, SummaryPolicy, ThreadId,
    ThreadSnapshot, Tool, ToolCall, ToolCallId, ToolConnection, ToolContext, ToolEffect, ToolError,
    ToolEvent, ToolGroup, ToolInvocation, ToolInvocationSnapshot, ToolMember, ToolResult,
    ToolTarget, ToolsetPolicy, gemini, load_skills_from_dir, openai, qwen_cloud, shutdown_signal,
    tool, toolset,
};
pub use crate::{
    AgentCatalog, AgentCatalogBuilder, AgentDir, AgentLayer, AgentRead, AgentResources,
    AgentRevision, AgentSource, AgentSpec, AgentSpecError, AgentStore, AgentValidator,
    CandidateRef, CheckedAgent, MemoryAgents, RunDefinition, RunDefinitionRead, StoredAgent,
    ToolRequirements, ToolSelection, ToolsetRequest,
};
pub use crate::{
    Collaboration, TaskAction, TaskDecision, TaskEvent, TaskGraph, TaskHandle, TaskInputKey,
    TaskInputObservation, TaskInputReceipt, TaskInputStatus, TaskNode, TaskObservation,
    TaskOptions, TaskPlan, TaskSnapshot, TaskSource, TaskStatus, TaskToolOutcome, TaskWatch,
    TeamLink, ToolOutcomeReason,
};
pub use crate::{
    DispatchHandle, DispatchPlan, DispatchSnapshot, DispatchStatus, DispatchStep, StepStatus,
};
pub use crate::{FinishedTask, TaskObserver, WaitingTask};
pub use crate::{
    JobContext, JobError, JobId, JobQueue, JobResult, JobState, JobStatus, Jobs, MemoryJobs, job,
};
pub use crate::{
    MAX_OUTPUT_PAGE_SCAN, MessageCursor, MessagePage, OutputCursor, OutputMessage, OutputPage,
};
#[cfg(feature = "mysql")]
pub use crate::{MysqlAgents, MysqlJobs, MysqlStore};
pub use crate::{RunKind, RunUsage, TaskUsage, ThreadUsage};
pub use crate::{
    RunRelations, RunToolOutcome, ToolAdmission, ToolAttempt, ToolDispatch, ToolResultRef,
    VerifiedToolResult,
};
pub use crate::{agent_resolver_fn, context_source_fn, run_observer_fn};
pub use futures::future::BoxFuture;
