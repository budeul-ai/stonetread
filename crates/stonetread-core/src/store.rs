//! Shared storage contract for the engine and event output. The schema and transaction
//! rules are described in `docs/design/storage.md`.
//!
//! `MemoryStore` and `MysqlStore` (crate `stonetread-store`) implement [`Store`] and keep the
//! same contract. Each statement of the contract has an id (T1, R3, W2, ..) and is written on
//! the method it governs. The store contract tests exercise these rules.
//!
//! # Rules of the shape
//!
//! - One method is one transaction. A method that changes several things changes all of them
//!   or none. No caller ever needs two store calls to be atomic together.
//! - [`ExecutionScope`] identifies either a named conversation or an independent operation.
//!   [`RunRef`] identifies a run within its scope. Tool call and question IDs are also scoped.
//!   The schema’s numeric IDs stay inside the store.
//! - Deadlock (MySQL 1213) and lock wait timeout (1205) mean "do the transaction again": a
//!   store retries them itself, a bounded number of times, and never reports them as a lost
//!   run. A transaction that needs both kinds of rows locks the scope row first, then the
//!   run rows. A transaction that only needs run rows can lock them directly.
//! - A store never calls application code and never does anything slow inside a transaction.
//!   The one callback is [`EventPlan`], which is pure: it runs inside the transaction while
//!   the scope row is locked. The plan must finish quickly without calling the store or waiting
//!   on any work.
//! - Every failure is an [`Error`] with `STORE_FAILED` unless a contract
//!   statement names another code.
//! - A value beyond [`limits`](crate::limits) (an id, a name, a payload, a JSON nesting, a
//!   duration) is `INVALID_ARGUMENT` (an id: `INVALID_ID`), never `STORE_FAILED`: it will never
//!   fit, so nothing may retry it. Both stores check the same limits.
//! - `flush_events` with no batch at all is `Ok(vec![])`.
//!
//! # A second process, and time
//!
//! Two processes are two handles on one database: two `MysqlStore` pools on one schema, or
//! two clones of one `MemoryStore`. A lease is judged by the store's clock only, which is the
//! database clock plus a shared [`ClockOffset`], so a test moves time instead of sleeping.

mod queries;
mod reconciliation;
mod usage;

pub use queries::{MessageQuery, QuestionQuery, QuestionSearch, RunQuery, ToolCallQuery};
pub use reconciliation::{RetryTarget, ToolObservation, VerifiedToolObservation};
pub use usage::{RunKind, RunUsage, TaskJournal, TaskUsage, ThreadUsage};

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use time::UtcDateTime;

use crate::JsonObject;
use crate::agent::AgentSnapshot;
use crate::error::{Error, Result};
use crate::event::{EventDraft, EventPlan, StoredEvent};
use crate::grant::{Grant, GrantLookup, GrantQuery, NewGrant};
use crate::id::{
    AgentKey, Author, ExecutionScope, GrantId, MessageId, QuestionId, RunId, ToolCallId,
};
use crate::message::{Message, StoredMessage};
use crate::model::{ToolSpec, Usage};
use crate::question::{
    Answer, ClientToolResult, PendingQuestion, PostedQuestion, QuestionBody, QuestionKind,
    QuestionStatus,
};
use crate::run::{RunStatus, RunSummary, RunSummaryQuery, StoredRunRequest};
use crate::tool::{AllowedBy, RunsOn, ToolCallStatus};

/// Maximum number of source positions scanned in one output page, or keys in a public read.
pub const MAX_OUTPUT_PAGE_SCAN: u32 = 100;

/// What a store method returns.
pub type StoreFuture<'a, T> = BoxFuture<'a, Result<T>>;

/// Cumulative extension available to a single task in milliseconds.
#[doc(hidden)]
pub const TASK_PAUSE_LIMIT_MS: i64 = 24 * 60 * 60 * 1_000;

/// The scheduler and a store accepting an answer project the same open pause.
/// Closed intervals have already been added to the persisted deadline.
#[doc(hidden)]
#[must_use]
pub fn task_pause_ms(since: Option<i64>, total: i64, now: i64) -> i64 {
    let left = TASK_PAUSE_LIMIT_MS.saturating_sub(total).max(0);
    since.map_or(0, |at| now.saturating_sub(at).clamp(0, left))
}

/// A run identified by its execution scope and ID. IDs are unique within a scope.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RunRef {
    /// The named conversation or independent operation that contains the run.
    pub scope: ExecutionScope,
    /// The run.
    pub run_id: RunId,
}

impl RunRef {
    /// Reconnects to an independent root run without a conversation ID.
    pub fn threadless(run_id: impl Into<RunId>) -> Self {
        let run_id = run_id.into();
        Self::new(ExecutionScope::standalone(&run_id), run_id)
    }

    /// Reconnects to an approval continuation inside an independent operation.
    pub fn standalone_child(root: impl Into<RunId>, run_id: impl Into<RunId>) -> Self {
        Self::new(ExecutionScope::standalone(&root.into()), run_id)
    }

    /// Whether this run owns an independent journal, including all its approval continuations.
    #[must_use]
    pub fn is_standalone_root(&self) -> bool {
        self.scope.standalone_root() == Some(&self.run_id)
    }

    /// The conversation, if this run has one.
    #[must_use]
    pub fn conversation_id(&self) -> Option<&crate::ThreadId> {
        self.scope.conversation_id()
    }

    /// Identifies a run inside the given execution scope.
    pub fn new(scope: impl Into<ExecutionScope>, run_id: impl Into<RunId>) -> Self {
        Self {
            scope: scope.into(),
            run_id: run_id.into(),
        }
    }
}

/// Error source when a team's step reservation lost its lease under the store lock.
/// A concurrent renewal can make a subsequent read look active again.
#[derive(Debug, thiserror::Error)]
#[error("the initiating run is no longer active")]
pub struct ExpiredTeamLease;

/// What a writer has to match to write for a run (storage.md "쓰기 확인").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fence {
    /// The run's `attempt` when the writer took it on.
    pub attempt: u32,
    /// The run's `write_seq` the writer expects.
    pub write_seq: u32,
}

impl Fence {
    /// What the writer holds after an `Applied` (or `AlreadyApplied`) write: `write_seq + 1`.
    #[must_use]
    pub fn next(self) -> Self {
        Self {
            attempt: self.attempt,
            write_seq: self.write_seq + 1,
        }
    }
}

/// The result of a write for a run.
#[derive(Debug, Clone, PartialEq)]
pub enum Fenced<T> {
    /// The run row matched; everything was written; `write_seq` is now the fence's + 1.
    Applied(T),
    /// Nothing matched, and the row shows this very batch was written before (the reply was
    /// lost): go on with `fence.next()`. The reply's value is lost with it; each method's doc
    /// says what the caller reads again (W2).
    /// The store compares sequence counters, so a writer must serialize each run's
    /// batches and retry the very same payload and fence after a lost commit response.
    AlreadyApplied,
    /// `attempt` or the status changed: the run is someone else's, or over. Stop.
    Lost,
    /// Anything else. Stop.
    OutOfStep,
}

impl<T> Fenced<T> {
    /// The value of an `Applied` write; `None` for every other result.
    pub fn applied(self) -> Option<T> {
        match self {
            Self::Applied(value) => Some(value),
            Self::AlreadyApplied | Self::Lost | Self::OutOfStep => None,
        }
    }

    /// Whether the write was `Applied`.
    #[must_use]
    pub fn is_applied(&self) -> bool {
        matches!(self, Self::Applied(_))
    }

    /// The same result with an `Applied` value changed by `f`; `AlreadyApplied`, `Lost` and
    /// `OutOfStep` stay as they are.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Fenced<U> {
        match self {
            Self::Applied(value) => Fenced::Applied(f(value)),
            Self::AlreadyApplied => Fenced::AlreadyApplied,
            Self::Lost => Fenced::Lost,
            Self::OutOfStep => Fenced::OutOfStep,
        }
    }
}

/// The client tool clock a constructor sets when the caller does not: api.md's default for the
/// Runtime's `client_tool_timeout`.
const DEFAULT_CLIENT_TOOL_TIMEOUT: Duration = Duration::from_secs(60);

// ---- records ----

/// A thread (`st_threads`).
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadRecord {
    /// The thread.
    pub scope: ExecutionScope,
    /// The last message sequence number handed out.
    pub last_message_seq: u64,
    /// The last event sequence number handed out.
    pub last_event_seq: u64,
    /// Events up to and including this one have been pruned.
    pub last_pruned_event_seq: u64,
    /// When the oldest event not pruned was written. `None` when there is none.
    pub oldest_event_at: Option<UtcDateTime>,
    /// The run in progress.
    pub running_run: Option<RunId>,
    /// The shared state as the last finished run left it.
    pub state: Option<serde_json::Value>,
    /// When it was archived.
    pub archived_at: Option<UtcDateTime>,
    /// When it was deleted.
    pub deleted_at: Option<UtcDateTime>,
    /// When it was made.
    pub created_at: UtcDateTime,
}

/// A thread as a screen that joins reads it, at one moment (RD8).
#[derive(Debug, Clone, PartialEq)]
pub struct StoredConversation {
    /// The thread row.
    pub thread: ThreadRecord,
    /// Its visible messages, in `seq` order, as `messages` returns them.
    pub messages: Vec<StoredMessage>,
    /// Its pending questions, and its questions that do not wait in any status.
    pub questions: Vec<QuestionRecord>,
}

/// The latest source position in a conversation, even when its message is hidden.
/// Missing conversations have a zero head. The host checks deletion after assembly.
#[derive(Debug, Clone, PartialEq)]
pub struct MessageTail {
    /// Exact conversation requested.
    pub thread: crate::ThreadId,
    /// Last assigned message sequence at the start of this backward walk.
    pub head: u64,
    /// The public user or assistant message at this position, excluding tool calls.
    pub message: Option<StoredMessage>,
}

impl MessageTail {
    /// Match the last source position before the exclusive upper bound.
    #[must_use]
    pub fn query(thread: &crate::ThreadId, head: u64) -> MessageQuery {
        let end = head.min(u64::MAX - 1);
        MessageQuery::new(thread)
            .after_seq(end.saturating_sub(1))
            .through_seq(end)
            .visible_only()
            .roles([crate::Role::User, crate::Role::Assistant])
    }
}

/// The part of a thread a tailer polls for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadHead {
    /// The thread.
    pub scope: ExecutionScope,
    /// The last event sequence number handed out.
    pub last_event_seq: u64,
    /// Events up to and including this one have been pruned.
    pub last_pruned_event_seq: u64,
    /// The run in progress.
    pub running_run: Option<RunId>,
    /// When it was deleted. A deleted thread's subscriptions end on the poll that sees it.
    pub deleted_at: Option<UtcDateTime>,
}

/// The event boundaries of one requester's foreground run, without its
/// input, model snapshot or results. A running run can outgrow this head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunEventRange {
    /// Position and pruning boundary of the exact execution scope.
    pub head: ThreadHead,
    /// Status of this run, without following a merge or continuation.
    pub status: RunStatus,
    /// First event, absent if the run has never started.
    pub first_event_seq: Option<u64>,
    /// Final event, once a started run has finished.
    pub last_event_seq: Option<u64>,
}

/// The conditions of an idle thread, read at once (api.md "`until_idle`").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // Four independent facts read at once, not a state.
pub struct ThreadActivity {
    /// A run is in progress.
    pub running: bool,
    /// A queued run could start now (O2, O3, O4, K5).
    pub startable: bool,
    /// A finished run of the thread has an observer row that was never tried and is not
    /// abandoned (V2).
    pub observers_untried: bool,
    /// A `delegate_task` call of the thread waits for its sub-agent: a pending `subagent` question
    /// (V4).
    pub subagents_pending: bool,
}

impl ThreadActivity {
    /// None of the four holds: nothing of the thread works now or will without a new input
    /// (`until_idle`'s verdict). A sub-agent at work keeps the thread busy: a run of the thread
    /// carries its parent on later.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        !self.running && !self.startable && !self.observers_untried && !self.subagents_pending
    }
}

/// A read-only check before a host publishes an input in another channel.
/// This is neither authorization nor a reservation. The actual request validates
/// its replay proof and binding again while holding the scope lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunAdmission {
    /// The exact run ID already exists, even if it belongs to another agent.
    Existing {
        /// The agent on that run.
        agent: AgentKey,
        /// The original requester.
        requested_by: Option<Author>,
    },
    /// The run ID is new. This agent has prior history in this conversation.
    First {
        /// Who requested the first run for this agent.
        requested_by: Option<Author>,
        /// Its immutable binding. An unbound history must stay unbound.
        agent_instance: Option<crate::AgentInstanceId>,
    },
    /// Neither an exact run nor a binding was found.
    Vacant,
}

/// A run (`st_runs`).
#[derive(Debug, Clone, PartialEq)]
pub struct RunRecord {
    /// The thread.
    pub scope: ExecutionScope,
    /// The run.
    pub run_id: RunId,
    /// The agent.
    pub agent: AgentKey,
    /// Where it stands.
    pub status: RunStatus,
    /// Who asked for it. `None`: nobody did (SQL '').
    pub requested_by: Option<Author>,
    /// The run whose stopped step it carries on.
    pub continues: Option<RunId>,
    /// The run it starts after.
    pub starts_after: Option<RunId>,
    /// The run it was merged into.
    pub merged_into: Option<RunId>,
    /// The model it resolved to, once prepared.
    pub model: Option<String>,
    /// What was asked for.
    pub request: StoredRunRequest,
    /// The agent as it was when the run started, once prepared.
    pub agent_snapshot: Option<AgentSnapshot>,
    /// The thread messages the run reads, up to this message sequence number.
    pub input_through_seq: u64,
    /// What it was asked and answered, once finished.
    pub summary: Option<RunSummary>,
    /// Where its events begin: the thread's `last_event_seq` + 1 when it started (O1). `None`
    /// only for a run that never started.
    pub first_event_seq: Option<u64>,
    /// Its last event, once finished.
    pub last_event_seq: Option<u64>,
    /// Steps and tokens, once finished.
    pub totals: Option<RunTotals>,
    /// Why it failed.
    pub error: Option<Error>,
    /// The process that holds it.
    pub lease_owner: Option<String>,
    /// How many times it has been taken on: it rises at every change of owner (the fence needs
    /// it).
    pub attempt: u32,
    /// How many times it was taken over after its owner failed: after a lapsed lease or an
    /// `AfterFailure` release (O6). The engine compares this with its `max_attempts`.
    pub failed_attempts: u32,
    /// `st_runs.lease_handed_over` as stored: the owner let the run go on purpose; a takeover
    /// of it is not a failed attempt, and any process may take it at its next sweep. Set by
    /// `release_run(.., Release::HandOver)` (O8), cleared by `take_over` (O6) and `start_run`.
    pub lease_handed_over: bool,
    /// Until when its owner holds it.
    pub lease_until: Option<UtcDateTime>,
    /// Raised by every write for the run.
    pub write_seq: u32,
    /// When a stop was asked for.
    pub cancel_requested_at: Option<UtcDateTime>,
    /// When it was asked for.
    pub created_at: UtcDateTime,
    /// When it started.
    pub started_at: Option<UtcDateTime>,
    /// When it finished.
    pub finished_at: Option<UtcDateTime>,
}

impl RunRecord {
    /// The run's reference.
    #[must_use]
    pub fn run_ref(&self) -> RunRef {
        RunRef {
            scope: self.scope.clone(),
            run_id: self.run_id.clone(),
        }
    }

    /// The fence a writer that read this row holds.
    #[must_use]
    pub fn fence(&self) -> Fence {
        Fence {
            attempt: self.attempt,
            write_seq: self.write_seq,
        }
    }
}

/// A finished run's totals (`st_runs.token_usage`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunTotals {
    /// Steps taken.
    pub steps: u32,
    /// Tokens used.
    pub usage: Usage,
}

/// A tool call (`st_tool_calls`).
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCallRecord {
    /// The thread.
    pub scope: ExecutionScope,
    /// The call.
    pub tool_call_id: ToolCallId,
    /// The run that made the call.
    pub run_id: RunId,
    /// The assistant message that made it.
    pub message_seq: u64,
    /// Its place among that message's calls.
    pub ordinal: u16,
    /// The tool's name.
    pub name: String,
    /// The arguments as the model wrote them.
    pub arguments: String,
    /// Where it runs.
    pub runs_on: RunsOn,
    /// The connection ID, recorded at gating or start.
    pub account: Option<String>,
    /// Connection owner at the first gate, independent of the approver.
    pub account_owner: Option<Author>,
    /// Fixed execution destination at the same gate.
    pub target: Option<crate::ToolTarget>,
    /// Where it stands.
    pub status: ToolCallStatus,
    /// How many times it was run again after its result was unknown: 0 or 1.
    pub retries: u8,
    /// How it came to run.
    pub allowed_by: Option<AllowedBy>,
    /// The remembered approval that let it through.
    pub grant_id: Option<GrantId>,
    /// The tool message that holds its result.
    pub result_seq: Option<u64>,
    /// Why it did not succeed.
    pub error: Option<String>,
    /// When the model made it.
    pub created_at: UtcDateTime,
    /// When it started running.
    pub started_at: Option<UtcDateTime>,
    /// When it finished.
    pub finished_at: Option<UtcDateTime>,
}

impl ToolCallRecord {
    /// Whether at least one destination dimension is bound.
    #[must_use]
    pub fn has_destination(&self) -> bool {
        self.account.is_some() || self.account_owner.is_some() || self.target.is_some()
    }

    /// Match the host's original connection, owner and target with a run snapshot.
    /// This does not check access or tool schema.
    #[must_use]
    pub fn matches_destination(&self, snapshot: &crate::AgentSnapshot) -> bool {
        snapshot.matches_destination(
            &self.name,
            self.runs_on,
            self.account.as_deref(),
            self.account_owner.as_ref(),
            self.target.as_ref(),
        )
    }

    /// The selected connection, excluding any fixed execution destination.
    #[must_use]
    pub fn connection(&self) -> Option<crate::ToolConnection> {
        crate::ToolConnection::from_binding(self.account.as_deref(), self.account_owner.as_ref())
    }
}

/// One inbox read with only the active roots for the candidate questions.
#[derive(Default)]
pub struct QuestionBatch {
    /// Stable store order and candidate, in creation order.
    pub items: Vec<(u64, QuestionRecord)>,
    /// Distinct active roots. The engine validates jobs and deadlines.
    pub teams: Vec<crate::TeamRecord>,
}

/// A question (`st_questions`).
#[derive(Debug, Clone, PartialEq)]
pub struct QuestionRecord {
    /// The thread.
    pub scope: ExecutionScope,
    /// The question.
    pub question_id: QuestionId,
    /// The run that asked.
    pub run_id: RunId,
    /// The agent that asked.
    pub agent: AgentKey,
    /// Its kind.
    pub kind: QuestionKind,
    /// Whether the agent waits for it.
    pub blocking: bool,
    /// Whether answering it lets a tool call run.
    pub gates_call: bool,
    /// The tool call it belongs to.
    pub tool_call_id: Option<ToolCallId>,
    /// The persisted question details and its client-facing fields.
    pub body: QuestionBody,
    /// Where it stands.
    pub status: QuestionStatus,
    /// The answer as `Answer::to_stored` wrote it; `Answer::from_stored` reads it back as it
    /// was given.
    pub answer: Option<serde_json::Value>,
    /// Who answered.
    pub answered_by: Option<Author>,
    /// When.
    pub answered_at: Option<UtcDateTime>,
    /// A question that did not wait: the person's message that carries the answer.
    pub answer_message_seq: Option<u64>,
    /// A question that did not wait: the run that read the answer.
    pub read_by: Option<RunId>,
    /// When it expires.
    pub expires_at: Option<UtcDateTime>,
    /// When it was asked.
    pub created_at: UtcDateTime,
}

/// A host withdrawal has no human decision. A run stop instead cancels
/// the call itself, and an ordinary policy denial has no cancelled approval.
#[doc(hidden)]
#[must_use]
pub fn approval_withdrawn(question: &QuestionRecord, call: &ToolCallRecord) -> bool {
    question.kind == QuestionKind::Approval
        && question.gates_call
        && question.blocking
        && question.status == QuestionStatus::Cancelled
        && question.answer.is_none()
        && question.answered_by.is_none()
        && question.answered_at.is_none()
        && question.scope == call.scope
        && question.run_id == call.run_id
        && question.tool_call_id.as_ref() == Some(&call.tool_call_id)
        && call.status == ToolCallStatus::Denied
        && call.started_at.is_none()
        && call.finished_at.is_some()
}

impl QuestionRecord {
    /// Restriction on the stored retry, independent of the current worker's policy.
    #[doc(hidden)]
    #[must_use]
    pub fn is_observation_only(&self) -> bool {
        self.kind
            .observation_only(self.body.response_schema.as_ref())
    }

    /// Check the stored restriction before consulting an answer hook and
    /// again under the store lock. Only a host can provide an observation.
    #[doc(hidden)]
    pub fn check_observation_answer(&self, answer: &Answer) -> Result<()> {
        if self.is_observation_only() && !matches!(answer.kind, crate::AnswerKind::Reject { .. }) {
            return Err(Error::invalid_argument(
                "this question only permits rejection while awaiting an independent observation",
            ));
        }
        Ok(())
    }

    /// The question as `snapshot().pending_questions` and `may_answer` see it.
    #[must_use]
    pub fn to_pending(&self) -> PendingQuestion {
        PendingQuestion {
            scope: self.scope.clone(),
            created_at: self.created_at,
            agent_instance: self.body.agent_instance.clone(),
            origin: if self.body.origin == crate::CallOrigin::default() {
                crate::CallOrigin::direct(&self.scope, &self.agent)
            } else {
                self.body.origin.clone()
            },
            id: self.question_id.clone(),
            kind: self.kind,
            blocking: self.blocking,
            gates_call: self.gates_call,
            agent: self.agent.clone(),
            run_id: self.run_id.clone(),
            requested_by: self.body.requested_by.clone(),
            message: self.body.message.clone(),
            choices: self.body.choices.clone(),
            response_schema: self.body.response_schema.clone(),
            tool: self.body.tool.clone(),
            arguments: self.body.arguments.clone(),
            tool_call_id: self.tool_call_id.clone(),
            toolset: self.body.toolset.clone(),
            account: self.body.account.clone(),
            account_owner: self.body.account_owner.clone(),
            target: self.body.target.clone(),
            remember: self.body.remember.clone(),
            expires_at: self.expires_at,
            subagent: self.body.subagent.clone(),
        }
    }

    /// Whether it is an AG-UI interrupt: blocking, and an approval, an input or a retry (not
    /// a client tool call).
    #[must_use]
    pub fn is_interrupt(&self) -> bool {
        self.blocking
            && matches!(
                self.kind,
                QuestionKind::Approval | QuestionKind::Input | QuestionKind::Retry
            )
    }
}

/// A compaction summary (`st_compactions`).
#[derive(Debug, Clone, PartialEq)]
pub struct CompactionRecord {
    /// The agent whose reading of the thread it summarizes.
    pub agent: AgentKey,
    /// It stands for the messages up to and including this one.
    pub through_seq: u64,
    /// The summary.
    pub summary: String,
    /// How it was made.
    pub detail: serde_json::Value,
    /// The run that made it.
    pub run_id: Option<RunId>,
    /// When.
    pub created_at: UtcDateTime,
}

/// Why a model was called, as SQL's `st_model_calls.purpose` spells it.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    strum::EnumString,
    strum::IntoStaticStr,
)]
#[strum(serialize_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum ModelCallPurpose {
    /// A step of the agent loop.
    Step,
    /// A compaction summary.
    Compaction,
    /// A run summary.
    RunSummary,
}

impl ModelCallPurpose {
    /// The SQL spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// The purpose spelled as [`as_str`](Self::as_str) spells it, or `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        value.parse().ok()
    }
}

/// One request to a model (`st_model_calls`).
#[derive(Debug, Clone, PartialEq)]
pub struct ModelCallRecord {
    /// Its number.
    pub id: u64,
    /// The run.
    pub run_id: RunId,
    /// The run's attempt.
    pub attempt: u32,
    /// The step.
    pub step: u32,
    /// Why.
    pub purpose: ModelCallPurpose,
    /// A step: the messages the request was built from, up to this one.
    pub input_through_seq: Option<u64>,
    /// The provider.
    pub provider: String,
    /// The model.
    pub model: String,
    /// The tokens it used.
    pub usage: Usage,
    /// The tokens were counted here because the provider reported none.
    pub usage_estimated: bool,
    /// Timings, finish reason, the provider's request id, an error code.
    pub detail: Option<serde_json::Value>,
    /// When the request started.
    pub created_at: UtcDateTime,
    /// When it finished.
    pub finished_at: Option<UtcDateTime>,
}

/// A row of the observer outbox that is due.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObserverRow {
    /// The finished run.
    pub run: RunRef,
    /// The observer's name.
    pub observer: String,
    /// How many times it was tried.
    pub attempt: u32,
}

/// A range of event sequence numbers, both ends included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventRange {
    /// The first.
    pub first_seq: u64,
    /// The last.
    pub last_seq: u64,
}

// ---- inputs and outcomes: a request ----

/// A run asked for (`request_run`).
#[derive(Debug, Clone, PartialEq)]
pub struct NewRun {
    /// The thread; made if it does not exist (K1).
    pub scope: ExecutionScope,
    /// The application's run id, or one the engine generated.
    pub run_id: RunId,
    /// The application chose `run_id`.
    pub run_id_given: bool,
    /// The agent.
    pub agent: AgentKey,
    /// Who asked.
    pub requested_by: Option<Author>,
    /// Messages to store with it.
    pub messages: Vec<Message>,
    /// What is kept with the run.
    pub request: StoredRunRequest,
    /// The run it starts after.
    pub starts_after: Option<RunId>,
}

/// A host-authenticated text message submitted with a stable external event key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalMessageAdmission {
    /// The named conversation receiving the message.
    pub scope: ExecutionScope,
    /// The agent chosen by the host.
    pub agent: AgentKey,
    /// The verified author of the message and requester of the run.
    pub requester: Author,
    /// The host's namespace for these external keys, e.g. a bound channel account.
    pub source: String,
    /// Reused only for retransmission of the same event from this source.
    pub request_key: String,
    /// The immutable user message. Equality preserves its exact text.
    pub text: String,
    /// A fresh candidate for the run, independent of the event key.
    pub candidate_run_id: RunId,
}

impl ExternalMessageAdmission {
    /// Checks the conversation, identifiers and text bounds before admission.
    pub fn validate(&self) -> Result<()> {
        self.scope.validate_conversation()?;
        self.agent.validate()?;
        self.requester.validate()?;
        self.candidate_run_id.validate()?;
        crate::id::check("external source", &self.source)?;
        crate::id::check("external request key", &self.request_key)?;
        crate::limits::check_payload_text("a message's content", &self.text)
    }
}

/// The committed message and its reserved execution. The execution can later merge.
#[derive(Clone, Debug, PartialEq)]
pub struct ExternalMessageAccepted {
    /// The run this admission reserved, including a queued run that absorbed it.
    pub run: RunRecord,
    /// Sequence of the originally committed user message in the conversation.
    pub message_seq: u64,
    /// True when this result was reconstructed from an existing admission receipt.
    pub replayed: bool,
}

/// How a request was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestOutcome {
    /// A new queued run.
    Queued,
    /// A run with that id exists; nothing was stored (R2).
    Existing,
    /// The queued run of the same agent and requester took the request (R3).
    Absorbed,
}

/// What `request_run` did.
#[derive(Debug, Clone, PartialEq)]
pub struct RunRequested {
    /// How the request was taken.
    pub how: RequestOutcome,
    /// The queued run, the existing run, or the run that absorbed the request.
    pub run: RunRecord,
    /// The messages this call stored.
    pub stored: Vec<StoredMessage>,
    /// The thread's last message sequence number after the call.
    pub last_message_seq: u64,
}

// ---- answers, client tool results, people's messages ----

/// What happens to an answer to a question that is no longer pending (A2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClosedQuestions {
    /// It is listed in `skipped` and the rest goes on (`receive`).
    Skip,
    /// The call fails with `QUESTION_NOT_PENDING` (`answer()`).
    Fail,
}

/// How to store a message when the engine has already checked the question it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestionMessage {
    /// An explicit reply to a non-blocking question. Apply `ThreadInput::closed` if it closed.
    Reply,
    /// An ordinary message. Preserve its link, even if a question with that ID has since opened.
    Ordinary,
}

/// The submitted portions of a protocol POST before closed answers and history echoes
/// are filtered out. The store compares accepted effects on durable request retries.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ResponseSubmission {
    /// Original user-message IDs (excluding synthetic reply messages).
    pub user_ids: Vec<MessageId>,
    /// User messages explicitly linked to questions, with the submitted answer text.
    pub question_replies: Vec<(MessageId, QuestionId, String)>,
    /// Explicit resume answers, including already settled questions.
    pub answers: Vec<Answer>,
    /// Echoed tool call IDs and original tool message identity and content.
    pub tools: Vec<(ToolCallId, serde_json::Value)>,
    /// Last input was a tool result. Older tools in history alone do not imply a retry.
    pub last_tool: Option<ToolCallId>,
}

/// What arrived from outside a run (`record_input`).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ThreadInput {
    /// The run that asked the delegated questions in `answers`. For `record_input`,
    /// `scope` is that run's own journal. For `record_response`, `scope` is the
    /// parent's conversation. Commit the private answers and public receipt together.
    pub delegated: Option<RunRef>,
    /// Submitted material to correlate with its accepted work in `record_response`.
    pub submission: Option<ResponseSubmission>,
    /// Application-selected options for the ordinary response reservation only.
    pub response_options: Option<Box<crate::AguiRunOptions>>,
    /// The thread; made if it does not exist (K1).
    pub scope: ExecutionScope,
    /// Who sent it. `None` only for client tool results alone.
    pub by: Option<Author>,
    /// Answers to blocking questions (approval, input, retry).
    pub answers: Vec<Answer>,
    /// Client tools' results.
    pub tool_results: Vec<ClientToolResult>,
    /// Sub-agents' results, written by the engine only (A11).
    pub subagent_results: Vec<SubagentResult>,
    /// People's messages. A message with `question_id` answers that question, one that did
    /// not wait.
    pub messages: Vec<Message>,
    /// What happens to an answer to a closed question.
    pub closed: ClosedQuestions,
    /// Explicit replies and messages already classified as ordinary by the caller, keyed by
    /// the message identity `(for_agent, id)` (K4). For unmarked messages the store applies
    /// A7 to the current question.
    pub question_messages: BTreeMap<(Option<AgentKey>, MessageId), QuestionMessage>,
    /// For the client tool clock (F5).
    pub client_tool_timeout: Duration,
    /// The client tools the sender's screen offers now (an AG-UI request's `tools`); `None`
    /// from `answer()`, `append` and `submit_tool_results`. A queued run this call picks or
    /// makes takes them (C1, C3).
    pub client_tools: Option<Vec<ToolSpec>>,
}

impl ThreadInput {
    /// Nothing yet, from nobody: no answers, results or messages; an answer to a closed
    /// question fails the call (`ClosedQuestions::Fail`); the client tool clock is 60 seconds;
    /// no client tools given (`None`).
    pub fn new(scope: impl Into<ExecutionScope>) -> Self {
        Self {
            scope: scope.into(),
            delegated: None,
            submission: None,
            response_options: None,
            by: None,
            answers: Vec::new(),
            tool_results: Vec::new(),
            subagent_results: Vec::new(),
            messages: Vec::new(),
            closed: ClosedQuestions::Fail,
            question_messages: BTreeMap::new(),
            client_tool_timeout: DEFAULT_CLIENT_TOOL_TIMEOUT,
            client_tools: None,
        }
    }

    /// Settings for the response to new ordinary messages. Omitted options use the
    /// same reservation as `record_response` before options were available.
    #[must_use]
    pub fn response_options(mut self, options: crate::AguiRunOptions) -> Self {
        self.response_options =
            (options != crate::AguiRunOptions::default()).then(|| Box::new(options));
        self
    }

    /// Who sent it.
    #[must_use]
    pub fn by(mut self, author: impl Into<Author>) -> Self {
        self.by = Some(author.into());
        self
    }

    /// Answers to blocking questions; added to those given before.
    #[must_use]
    pub fn answers<I>(mut self, answers: I) -> Self
    where
        I: IntoIterator<Item = Answer>,
    {
        self.answers.extend(answers);
        self
    }

    /// Client tools' results; added to those given before.
    #[must_use]
    pub fn tool_results<I>(mut self, results: I) -> Self
    where
        I: IntoIterator<Item = ClientToolResult>,
    {
        self.tool_results.extend(results);
        self
    }

    /// Sub-agents' results; added to those given before.
    #[must_use]
    pub fn subagent_results<I>(mut self, results: I) -> Self
    where
        I: IntoIterator<Item = SubagentResult>,
    {
        self.subagent_results.extend(results);
        self
    }

    /// People's messages; added to those given before.
    #[must_use]
    pub fn messages<I>(mut self, messages: I) -> Self
    where
        I: IntoIterator<Item = Message>,
    {
        self.messages.extend(messages);
        self
    }

    /// Adds explicit replies rendered as user messages. Each must name its question.
    #[must_use]
    pub fn reply_messages(mut self, replies: impl IntoIterator<Item = Message>) -> Self {
        for message in replies {
            self.question_messages.insert(
                (message.for_agent.clone(), message.id.clone()),
                QuestionMessage::Reply,
            );
            self.messages.push(message);
        }
        self
    }

    /// What happens to an answer to a closed question.
    #[must_use]
    pub fn closed(mut self, closed: ClosedQuestions) -> Self {
        self.closed = closed;
        self
    }

    /// The client tool clock (F5).
    #[must_use]
    pub fn client_tool_timeout(mut self, timeout: Duration) -> Self {
        self.client_tool_timeout = timeout;
        self
    }

    /// The client tools the sender's screen offers now. Always sets `Some`, an empty iterator
    /// included (no client tool), adding to tools given before.
    #[must_use]
    pub fn client_tools<I>(mut self, tools: I) -> Self
    where
        I: IntoIterator<Item = ToolSpec>,
    {
        self.client_tools.get_or_insert_with(Vec::new).extend(tools);
        self
    }
}

/// What a sub-agent's run came to, for the `delegate_task` call that gave its task (A11).
#[derive(Debug, Clone, PartialEq)]
pub struct SubagentResult {
    /// The `delegate_task` call.
    pub tool_call_id: ToolCallId,
    /// `succeeded`, `failed` or `cancelled`.
    pub status: ToolCallStatus,
    /// The call's result: a tool message for the call.
    pub message: Message,
    /// The call's `error`, for a call that did not succeed.
    pub error: Option<String>,
}

/// The first terminal decision of one wire request. A child with no disclosed
/// questions means that another caller was entitled to see the card. Neither the
/// prompt nor the arguments are copied into a conversation receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponseEnd {
    /// Parent run at the point where this response stopped.
    pub parent: RunId,
    /// Last conversation event read for that parent.
    pub through_seq: u64,
    /// Private journal and exact run that asked, if the parent is suspended.
    pub child: Option<RunRef>,
    /// IDs originally offered to this caller, subject to a fresh visibility check.
    pub interrupts: Vec<QuestionId>,
}

/// Where a tracked response began. Only question IDs are saved; the response reads
/// the original questions in this scope, never a copy of their arguments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponseBoundary {
    /// A delegated resume follows the waiting parent without replaying its text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_parent: Option<RunId>,
    /// Stable response end, chosen before disclosing any delegated interrupts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<ResponseEnd>,
    /// The last committed event when this wire request was first accepted.
    pub through_seq: u64,
    /// Blocking questions for this caller at admission, including client tools.
    /// Only approvals, retries and inputs become interrupt cards on the wire.
    pub interrupts: Vec<QuestionId>,
    /// Agents blocked by a different requester's card. Its ID and body stay private.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_elsewhere: Vec<AgentKey>,
}

/// The committed input and the run responsible for newly accepted ordinary messages.
#[derive(Debug, Clone, PartialEq)]
pub struct ResponseRecorded {
    /// Execution targets of a tracked request, including a replay of earlier input.
    pub request_runs: Vec<RunId>,
    /// The accepted input and the runs that carry on answered questions or tools.
    pub input: InputOutcome,
    /// The new or absorbing run. Absent when the input added no ordinary messages.
    pub response_run: Option<RunRecord>,
}

/// What `record_input` did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InputOutcome {
    /// Messages stored that are not answers.
    pub messages: Vec<StoredMessage>,
    /// Messages stored as the answer to a question that did not wait.
    pub answer_messages: Vec<StoredMessage>,
    /// The questions answered.
    pub answered: Vec<QuestionId>,
    /// Answers that named a question no longer pending.
    pub skipped: Vec<QuestionId>,
    /// Results for calls that already had one, or no longer wait for the client (A6) or the
    /// sub-agent (A11).
    pub ignored_tool_results: Vec<ToolCallId>,
    /// The runs chosen or made to carry on, or to read an answer; no duplicates.
    pub continued: Vec<RunRecord>,
    /// The thread's last message sequence number after the call.
    pub last_message_seq: u64,
}

// ---- stop and expiry ----

/// Internal observer used for a sub-agent's finished run and for one cancelled before start.
/// A queued child has no normal finish, so X1 writes its delivery while cancelling the run.
pub const SUBAGENT_OBSERVER: &str = "stonetread.subagent";

/// Reserved outbox prefix for opt-in explicit stops, separate from a run's
/// original interruption delivery.
pub const STOP_OBSERVER_PREFIX: &str = "stonetread.stop.";

/// X1: follow only the first carrier of each run that delegated a task. Input pairs
/// (delegating run, carrier) are ordered by creation of the carrier, as in RD3.
/// Taking each edge once bounds the walk even on malformed historical data.
#[doc(hidden)]
pub fn delegation_chain<T: Clone + Eq + std::hash::Hash>(
    start: &T,
    links: impl IntoIterator<Item = (T, T)>,
) -> Vec<T> {
    let mut first = std::collections::HashMap::new();
    for (asking, carrier) in links {
        first.entry(asking).or_insert(carrier);
    }
    let mut chain = Vec::new();
    let mut current = start.clone();
    while let Some(next) = first.remove(&current) {
        chain.push(next.clone());
        current = next;
    }
    chain
}

/// What to stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelTarget {
    /// The currently active run of one plan, resolved under the scope lock.
    Dispatch(ExecutionScope, MessageId),
    /// One run.
    Run(RunRef),
    /// Every run of a thread.
    Thread(ExecutionScope),
}

/// What `cancel` did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CancelOutcome {
    /// Running runs: `cancel_requested_at` was set, and their owners end them.
    pub requested: Vec<RunRef>,
    /// Queued runs: cancelled directly.
    pub cancelled: Vec<RunRef>,
    /// Questions closed as cancelled.
    pub closed_questions: Vec<QuestionId>,
    /// Calls moved to cancelled.
    pub cancelled_calls: Vec<ToolCallId>,
}

/// A question that expired, and the run picked to carry on.
#[derive(Debug, Clone, PartialEq)]
pub struct ExpiredQuestion {
    /// The question, as it was.
    pub question: PendingQuestion,
    /// The run that carries on, when the question gated a call (X2).
    pub continued: Option<RunRecord>,
}

// ---- ownership ----

/// What `start_run` writes.
#[derive(Debug, Clone, PartialEq)]
pub struct RunStartWrite {
    /// The process taking the run, as it is recorded in `lease_owner`.
    pub lease_owner: String,
    /// How long it holds the run before it must renew.
    pub lease_duration: Duration,
    /// `RUN_STARTED`, and nothing else.
    pub run_started: Vec<EventDraft>,
}

/// Why a queued run cannot start now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotStartable {
    /// It is not queued.
    NotQueued,
    /// Another run of the thread is running (O2).
    ThreadBusy,
    /// Its agent has a pending blocking question in the thread (O3).
    AgentWaitsForAnswer,
    /// The run it starts after has not ended (O4).
    WaitsForRun,
    /// The thread is archived or deleted (K5).
    ThreadClosed,
}

/// What `start_run` did.
// One per call to `start_run`: its size does not matter.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum StartOutcome {
    /// It is running, owned by the caller.
    Started(RunRecord),
    /// It did not start.
    NotStartable(NotStartable),
}

/// Why an owner lets go of a run (`release_run`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release {
    /// The owner lets go on purpose, at shutdown or when a body hands the run back. The next
    /// takeover does not count as a failed attempt.
    HandOver,
    /// The owner lets go because the run's body failed in a way that must count, a panic. The
    /// next takeover counts as a failed attempt.
    AfterFailure,
}

/// What `renew_leases` found for one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseState {
    /// The lease moved on.
    Renewed {
        /// Someone asked for the run to stop.
        cancel_requested: bool,
    },
    /// The owner or the attempt no longer matches.
    Lost,
}

// ---- writes for a run ----

/// What `prepare_run` stores right after the start.
#[derive(Debug, Clone, PartialEq)]
pub struct RunPreparation {
    /// The model the agent resolved to.
    pub model: String,
    /// The agent as it is for this run.
    pub agent_snapshot: AgentSnapshot,
    /// What the context sources returned, as plain messages.
    pub hidden_messages: Vec<Message>,
}

/// What `prepare_run` did.
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    /// The first boundary: the thread's last message sequence number.
    pub input_through_seq: u64,
    /// The hidden messages newly stored.
    pub hidden_stored: Vec<MessageId>,
    /// The answers marked as read by this run.
    pub answers_read: Vec<QuestionId>,
}

/// A model call's row, written when its request starts.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelCallStart {
    /// Why.
    pub purpose: ModelCallPurpose,
    /// The step.
    pub step: u32,
    /// The provider.
    pub provider: String,
    /// The model.
    pub model: String,
}

/// A model call's usage, written when its response ends.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelCallFinish {
    /// The row (`StepInput::model_call_id`, or what `start_model_call` returned).
    pub id: u64,
    /// The tokens used.
    pub usage: Usage,
    /// They were counted here.
    pub usage_estimated: bool,
    /// Timings, finish reason, the provider's request id, an error code.
    pub detail: Option<serde_json::Value>,
}

/// What `begin_step` is given.
#[derive(Debug, Clone, PartialEq)]
pub struct StepStart {
    /// Merge a queued run of the same agent and requester (B2): the agent reads messages
    /// while it runs.
    pub merge_queued: bool,
    /// The step's model call.
    pub model_call: ModelCallStart,
}

/// What `begin_step` did.
#[derive(Debug, Clone, PartialEq)]
pub struct StepInput {
    /// The run's boundary after the call.
    pub input_through_seq: u64,
    /// The answers marked as read by this run.
    pub answers_read: Vec<QuestionId>,
    /// The queued runs merged into this one.
    pub merged: Vec<RunId>,
    /// The model call's row.
    pub model_call_id: u64,
}

/// A tool call the model made.
#[derive(Debug, Clone, PartialEq)]
pub struct NewToolCall {
    /// The framework's key for the call.
    pub tool_call_id: ToolCallId,
    /// The tool's name.
    pub name: String,
    /// The arguments as the model wrote them.
    pub arguments: String,
    /// Where it runs.
    pub runs_on: RunsOn,
}

/// What `write_step` stores.
#[derive(Debug, Clone, PartialEq)]
pub struct StepWrite {
    /// Reasoning (if any), then the assistant message; possibly `incomplete`.
    pub messages: Vec<Message>,
    /// The assistant message's calls, in order; stored `pending`.
    pub tool_calls: Vec<NewToolCall>,
    /// The step's events.
    pub events: Vec<EventDraft>,
    /// The step's model call usage.
    pub model_call: Option<ModelCallFinish>,
}

/// What `write_step` did.
#[derive(Debug, Clone, PartialEq)]
pub struct StepWritten {
    /// The messages' sequence numbers, in order.
    pub message_seqs: Vec<u64>,
    /// The events' sequence numbers.
    pub events: Option<EventRange>,
}

/// One call to move to `running`.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCallStart {
    /// The call.
    pub tool_call_id: ToolCallId,
    /// How it came to run.
    pub allowed_by: AllowedBy,
    /// With `AllowedBy::Grant`: the remembered approval.
    pub grant_id: Option<GrantId>,
    /// Written when not yet set (S6).
    pub account: Option<String>,
    /// Connection owner at the first gate, independent of the approver.
    pub account_owner: Option<Author>,
    /// Fixed execution destination at the same gate.
    pub target: Option<crate::ToolTarget>,
    /// Running again a call whose result was unknown.
    pub retry: bool,
}

/// What `start_tool_calls` found for one call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolCallStarted {
    /// It is running.
    Started,
    /// The remembered approval is revoked or expired (S3).
    GrantGone,
    /// It was already run again once (S4).
    RetryUsed,
    /// It was in a status it cannot start from (S2).
    WrongStatus(ToolCallStatus),
}

/// A change to one call.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCallUpdate {
    /// The call.
    pub tool_call_id: ToolCallId,
    /// The statuses the call may be in. Empty: none, so the call is not changed.
    pub expect: Vec<ToolCallStatus>,
    /// The new status; may equal the current one (only a result is added).
    pub status: ToolCallStatus,
    /// Written when not yet set (S6).
    pub account: Option<String>,
    /// Connection owner at the first gate, independent of the approver.
    pub account_owner: Option<Author>,
    /// Fixed execution destination at the same gate.
    pub target: Option<crate::ToolTarget>,
    /// Why it did not succeed.
    pub error: Option<String>,
    /// The result, a tool message; stored and pointed at by `result_seq`.
    pub result: Option<Message>,
    /// How the call came to run, written when not yet set (S7): a client tool call that
    /// passed its gates records `gate`.
    pub allowed_by: Option<AllowedBy>,
}

/// A question to store.
#[derive(Debug, Clone, PartialEq)]
pub struct NewQuestion {
    /// Derived from the tool call's key (storage.md "키").
    pub question_id: QuestionId,
    /// Its kind.
    pub kind: QuestionKind,
    /// Whether the agent waits for it.
    pub blocking: bool,
    /// Whether answering it lets a tool call run.
    pub gates_call: bool,
    /// The tool call it belongs to.
    pub tool_call_id: Option<ToolCallId>,
    /// What is sent to the client.
    pub body: QuestionBody,
    /// Already resolved against `question_timeout` by the engine.
    pub expires_in: Option<Duration>,
}

/// What `park_subagents` stores: a step's parked `delegate_task` calls (SP1).
#[derive(Debug, Clone, PartialEq)]
pub struct SubagentPark {
    /// One `subagent` question per call.
    pub questions: Vec<NewQuestion>,
    /// The events (`SUBAGENT_STARTED`).
    pub events: Vec<EventDraft>,
}

/// What `post_question` stores: a question that does not wait.
#[derive(Debug, Clone, PartialEq)]
pub struct PostQuestion {
    /// The question; `blocking` is false.
    pub question: NewQuestion,
    /// The activity message of kind `stonetread.question`.
    pub card: Message,
    /// `ask_user(wait=false)`: the "asked" result, in the same transaction.
    pub result: Option<ToolCallUpdate>,
    /// The events.
    pub events: Vec<EventDraft>,
}

/// The events of one run in one write cycle.
#[derive(Debug, Clone, PartialEq)]
pub struct EventBatch {
    /// The run.
    pub run: RunRef,
    /// The writer's fence.
    pub fence: Fence,
    /// The events, in order.
    pub events: Vec<EventDraft>,
}

/// A compaction summary to store.
#[derive(Debug, Clone, PartialEq)]
pub struct NewCompaction {
    /// The agent.
    pub agent: AgentKey,
    /// It stands for the messages up to and including this one.
    pub through_seq: u64,
    /// The summary.
    pub summary: String,
    /// How it was made.
    pub detail: serde_json::Value,
    /// The model call that wrote it: a row started with `start_model_call`, finished in the
    /// same transaction as the summary (M3).
    pub model_call: Option<ModelCallFinish>,
}

/// What `finish_run` writes.
#[derive(Debug, Clone, PartialEq)]
pub struct RunFinish {
    /// Succeeded, Interrupted, Failed or Cancelled. An `Interrupted` finish of a run whose
    /// stop has been asked for is written as `Cancelled`. The same applies to a stopped
    /// dispatch run succeeding with new client tool questions (F1).
    pub status: RunStatus,
    /// With Failed.
    pub error: Option<Error>,
    /// What is left, before the terminal event.
    pub events: Vec<EventDraft>,
    /// Messages to store, such as the one that was cut short.
    pub messages: Vec<Message>,
    /// Changes to calls.
    pub tool_call_updates: Vec<ToolCallUpdate>,
    /// Blocking questions the run ends on.
    pub questions: Vec<NewQuestion>,
    /// The run summary: request, response.
    pub summary: Option<(String, String)>,
    /// Steps and tokens.
    pub totals: RunTotals,
    /// The last model call's usage.
    pub model_call: Option<ModelCallFinish>,
    /// The thread's shared state, when the run changed it.
    pub state: Option<serde_json::Value>,
    /// The final content of activity messages.
    pub activities: Vec<(MessageId, JsonObject)>,
    /// The observers' names; one outbox row each.
    pub observers: Vec<String>,
    /// `next_attempt_at = now + this`, so the finishing process delivers first.
    pub observer_hold: Duration,
    /// For the client tool clock (F5).
    pub client_tool_timeout: Duration,
}

impl RunFinish {
    /// A finish with this status and nothing else: no error, events, messages, updates,
    /// questions, summary, model call, state, activities or observers; zero totals; no
    /// observer hold; a client tool clock of 60 seconds.
    #[must_use]
    pub fn new(status: RunStatus) -> Self {
        Self {
            status,
            error: None,
            events: Vec::new(),
            messages: Vec::new(),
            tool_call_updates: Vec::new(),
            questions: Vec::new(),
            summary: None,
            totals: RunTotals::default(),
            model_call: None,
            state: None,
            activities: Vec::new(),
            observers: Vec::new(),
            observer_hold: Duration::ZERO,
            client_tool_timeout: DEFAULT_CLIENT_TOOL_TIMEOUT,
        }
    }
}

/// What `finish_run` did.
#[derive(Debug, Clone, PartialEq)]
pub struct RunFinished {
    /// The run as it is now: the row as written, so a finish F1 rewrote shows `Cancelled`.
    pub run: RunRecord,
    /// Its events, the terminal one included.
    pub events: EventRange,
    /// Runs queued to read answers (F3).
    pub queued: Vec<RunRecord>,
}

/// What `prune_events` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PruneOutcome {
    /// Events up to and including this one are pruned.
    pub pruned_through: u64,
    /// How many were removed.
    pub removed: u32,
    /// There are more to prune.
    pub more: bool,
}

/// Added to the database clock by a store. Zero and never moved in production; a test moves
/// it forward to let a lease, a question or an event age. Clone it into every store handle
/// that should share the same time.
#[derive(Debug, Clone, Default)]
pub struct ClockOffset {
    micros: Arc<AtomicI64>,
}

impl ClockOffset {
    /// No offset.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Moves the clock forward, for every clone.
    pub fn advance(&self, by: Duration) {
        let micros = i64::try_from(by.as_micros()).unwrap_or(i64::MAX);
        self.micros.fetch_add(micros, Ordering::SeqCst);
    }

    /// The offset in microseconds.
    #[must_use]
    pub fn micros(&self) -> i64 {
        self.micros.load(Ordering::SeqCst)
    }
}

/// The store. One method is one transaction (see the module's rules).
///
/// The records and write inputs of this module that a store or the engine builds and an
/// application only reads (`ThreadRecord`, `RunRecord`, `NewRun`, `RunFinish`, the outcomes,
/// and the like) have no constructors and are not `#[non_exhaustive]`: a field added to one
/// breaks only a store of another crate, or a test that builds the record by hand.
///
/// Statements that hold for every method:
///
/// - **T1.** Every time a store writes or compares is its own clock, in UTC, whatever the
///   connection's time zone; `created_at` included. [`now`](Self::now) returns that clock. A
///   time "has passed" when it is at or before now (`time <= now`); a row is "older than d"
///   when its time is before `now - d` (`time < now - d`).
/// - **T2.** The store's clock is the database clock plus a [`ClockOffset`]. Durations are
///   always given by the caller; absolute times are computed by the store.
/// - **K1.** A thread is created by the first `request_run` or `record_input` that names it.
///   `thread()` of an unknown id is `None`. `cancel`, `archive_thread`, `delete_thread`,
///   `expire_question`, `conversation` on an unknown thread: `THREAD_NOT_FOUND`.
/// - **K2.** A run id is unique within its thread only: the same id may exist in two threads.
/// - **K3.** Message sequence numbers and event sequence numbers each run 1, 2, 3.. per
///   thread with no gap, and a reader never sees a number before every lower one is visible.
/// - **K4.** A message whose `(for_agent, id)` already exists in the thread is not stored
///   again and the first body stays. Reusing a message key with changed file parts
///   is refused, including switching between text-only and files. The same id may be
///   stored once for each of two agents.
/// - **K5.** An archived thread refuses `request_run` and starts no run (`THREAD_ARCHIVED`); a
///   deleted one `THREAD_DELETED`. `record_input` on either is refused the same way.
///   `conversation` of a deleted thread: `THREAD_DELETED`.
///
/// Every store supports both named conversations and standalone execution scopes. A standalone
/// root run and its continuations share a private journal. The journal keeps messages, events,
/// questions, calls, shared state, and the data needed for continuation and takeover. A standalone
/// root ID and a conversation ID with the same text address different scopes. Standalone journals
/// never create conversation rows or appear in conversation reads and summaries.
///
/// The write check, for every method that takes a [`Fence`]:
///
/// - **W1.** The write happens only if the run is `running` and its `attempt` and `write_seq`
///   equal the fence's; then `write_seq` rises by one in the same transaction (`Applied`).
/// - **W2.** The same call made again with the same fence writes nothing and is
///   `AlreadyApplied`: the run is `running`, `attempt` matches, and `write_seq` is one more
///   than the fence's. For `finish_run` the run is no longer `running` then: a finished run
///   whose `attempt` matches and whose `write_seq` is one more than the fence's is
///   `AlreadyApplied` (the finish was written and its reply lost). After `AlreadyApplied` the
///   caller reads again what the method's doc says. A writer serializes logical writes for
///   each attempt. Retrying a sequence number must supply the identical operation and payload:
///   the sequence check cannot establish payload equality.
/// - **W3.** After a takeover the old owner's fence gets `Lost` and changes nothing; the new
///   owner's writes are `Applied`. A finished run gives `Lost`, except as W2 says for
///   `finish_run`.
/// - **W4.** Any other mismatch is `OutOfStep` and changes nothing.
/// - **W5.** A method without a fence (`request_run`, `record_input`, `cancel`,
///   `expire_question`, `prune_events`, the grant and observer methods)
///   never changes a run's `write_seq`.
/// - **W7.** A fenced write for a run whose row is gone (its thread was purged) is `Lost`.
///   `start_run`, `take_over` and `cancel(Run)` of an unknown run: `RUN_NOT_FOUND`; for
///   `start_run` and `take_over` also when the thread is unknown.
pub trait Store: Send + Sync + 'static {
    /// Optional persistence for independent, resumable agent tasks.
    fn team_store(&self) -> Option<&dyn crate::TeamStore> {
        None
    }
    // ---- clock ----

    /// The store's clock: the database's UTC time plus the store's [`ClockOffset`] (T1, T2).
    fn now(&self) -> StoreFuture<'_, UtcDateTime>;

    // ---- from outside a run: one transaction each, the thread row held, never fenced ----

    /// Storage.md's row 요청: stores a request's messages and its queued run. Starting it is
    /// the engine calling [`start_run`](Self::start_run) afterwards.
    ///
    /// - **R1.** A new request stores its messages and a `queued` run in one transaction.
    ///   A request carrying a team link is rejected with `INVALID_ARGUMENT`. Only
    ///   [`TeamStore::admit_team_run`](crate::TeamStore::admit_team_run) accepts it.
    /// - **R2.** A request whose `run_id` exists in the conversation returns that run
    ///   (`Existing`) and stores nothing, messages included. When either request has
    ///   attachments, the authenticated requester, agent and original ordered file
    ///   input must match the admission, including after absorption. For a standalone root, the
    ///   store records the immutable admission atomically with the initial run and its messages.
    ///   A retry in the same scope returns the existing run only if the admission matches.
    ///   Message delivery IDs do not affect that comparison. A changed admission is
    ///   `INVALID_ARGUMENT`, with nothing stored.
    /// - **R3.** A conversation has at most one ordinary queued run per agent and requester.
    ///   Each dispatch has its own queue with at most one reservation. Dispatch reservations
    ///   do not absorb ordinary requests or merge with them at a step. A second ordinary request
    ///   for the same three is `Absorbed`: no new queued run; its picked skills are added to
    ///   the queued run's (no duplicates); its `starts_after`, when it has one, replaces the
    ///   queued run's, unless the queued run has `continues`, in which case it is dropped. A
    ///   `starts_after` that names the absorbing run itself is dropped as well: a run never
    ///   waits for itself. An absorbed request whose client tools are `Some` replaces the
    ///   queued run's (an empty list included: the latest screen's offer wins); `None` leaves
    ///   them. Messages are stored. Requests by different people queue separately; "nobody" is
    ///   a requester like any other.
    /// - **R4.** An absorbed request with `run_id_given` leaves a row with that id, status
    ///   `merged`, `merged_into` the queued run, and `finished_at` = now. Asking again with
    ///   that id returns that row (R2).
    /// - **R5.** `starts_after` naming a run that is not in the thread: `RUN_NOT_FOUND`,
    ///   nothing stored. A `starts_after` naming a `merged` run is stored as the run it merged
    ///   into (following `merged_into` to its end).
    /// - **R6.** Messages newly stored are told to subscribers by the `plan`:
    ///   `ThreadMoment::news` has one `Messages` entry with them (visible ones only). The plan
    ///   may be called once per try of the transaction (a store that retries after a deadlock
    ///   or a lock wait calls it again) and its result is used at most once, so a plan must be
    ///   a pure function of the moment; it is not called at all when nothing visible was
    ///   stored.
    /// - Also K1, K4, K5, W5.
    fn request_run<'a>(
        &'a self,
        request: NewRun,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, RunRequested>;

    /// Storage.md's row 답, and the client tool results and people's messages of `receive`,
    /// which are stored with the answers or not at all.
    ///
    /// - **A1.** All of one call is stored or none of it.
    /// - **A2.** An answer is taken only while its question is `pending`; the first one wins.
    ///   With `ClosedQuestions::Skip` an answer to a closed or unknown question is listed in
    ///   `skipped` and the rest goes on; with `Fail` the call fails with
    ///   `QUESTION_NOT_PENDING` and nothing is stored.
    /// - **A3.** An approval: `Approve` moves the call from `awaiting_approval` to `approved`;
    ///   `Reject` to `rejected` with the reason in `error`. A retry question: `Approve` to
    ///   `approved`; `Reject` back to `unknown`. A gate's input (`gates_call`) or a blocking
    ///   `ask_user`: `Reply` to `approved`; `Reject` to `rejected`. An approval or a retry
    ///   question takes `Approve` or `Reject`, and a `Reply` on it is `INVALID_ARGUMENT`; an
    ///   input question (a gate's input, a blocking `ask_user`) takes `Reply` or `Reject`, and
    ///   an `Approve` on it is `INVALID_ARGUMENT`; nothing is stored either way. The question
    ///   keeps the answer in its stored form (`Answer::to_stored`, which `Answer::from_stored`
    ///   reads back as it was given), who gave it and when. For an observation-only
    ///   retry, call [`QuestionRecord::check_observation_answer`] under the lock.
    ///   Only `Reject` is valid. An approval must fail with `INVALID_ARGUMENT`
    ///   and leave the wait open for [`Store::reconcile_retry`].
    /// - **A4.** `remember` is taken only on an `Approve` answer to an `Approval` question that
    ///   offers a key and allows the chosen scope. Any other answer carrying `remember` is refused with
    ///   `REMEMBER_NOT_OFFERED` and nothing is stored: a `Reject` or a `Reply`, an answer to
    ///   another kind of question, or an answer to a question that offered nothing (no
    ///   `RememberOffer`, or one whose key is empty).
    /// - **A5.** An approving answer with `remember` writes the grant in the same transaction:
    ///   agent = the asking agent; key and `any_requester` from the question's offer; account
    ///   = the call's (or none); requester = the asking run's, or anyone when offered; thread =
    ///   the owning scope for `Remember::Thread` (the original conversation for a linked
    ///   private journal, the journal itself for an independent run without a parent),
    ///   every thread for `Always`; `granted_by` = the
    ///   answerer; `question_id`; `expires_at = now + offer.expires_in` when given. A live row
    ///   for the same five things is renewed, not duplicated (G3). A remembering answer with
    ///   `ThreadInput::by` none: `INVALID_ARGUMENT` (the grant needs who gave it).
    ///   For delegated answers, lock the owner before the private journal. Verify that the
    ///   owner is open, the parent still waits or the task and its ancestors are active
    ///   and within their effective deadlines, and the answers belong to one asking run.
    ///   A closed wait cannot create a grant or a continuation.
    /// - **A6.** A client tool result: the question `answered`, with the stored answer
    ///   `Answer::reply(id, Value::Null).to_stored()` (the result is in the tool message and
    ///   the call row, not copied into the question); the call from `awaiting_client` to
    ///   `succeeded`; the result stored as a tool message with no author and no `run_id`, under
    ///   `ClientToolResult::message_id` when given, else under a generated id. A
    ///   `message_id` already stored in the thread while the call has no result:
    ///   `INVALID_ARGUMENT`, nothing stored (unlike K4). A result for a call that already has
    ///   one, or that no longer waits for the client, is listed in `ignored_tool_results` and
    ///   nothing of it is stored. A result naming a call that is not in the thread, or a call
    ///   that is `awaiting_subagent` (only the engine gives it a result, A11):
    ///   `TOOL_CALL_NOT_FOUND`, nothing stored.
    /// - **A11.** A sub-agent's result (`subagent_results`) closes the call's pending
    ///   `subagent` question (`QuestionId::for_call`) as A6 closes a client tool's: the
    ///   question `answered` with `Answer::reply(id, Value::Null).to_stored()`, answered by
    ///   `ThreadInput::by`; the call from `awaiting_subagent` to the result's `status`
    ///   (`succeeded`, `failed` or `cancelled`; any other is `INVALID_ARGUMENT`) with its
    ///   `error`; the result's tool message stored under its id with no `run_id`. That id is
    ///   in the server's reserved space (the engine gives `MessageId::for_subagent_result`,
    ///   `st-msg-` and the child run's id; the store checks the prefix), which this input
    ///   alone may use; a result under any other id: `INVALID_ARGUMENT`. When the
    ///   question is no longer pending (the parent was stopped, or it expired), nothing of the
    ///   result is stored and it is listed in `ignored_tool_results`: a result delivered twice
    ///   is taken once. A call that is not in the thread or has no `subagent` question:
    ///   `TOOL_CALL_NOT_FOUND`; a message that is not a tool message for the call:
    ///   `INVALID_ARGUMENT`; nothing stored either way. The run that carries the parent on is
    ///   picked as in C1 and C4 when the last pending `subagent` question closes. The plan
    ///   reports an accepted result as `Answered`. A pending question whose deadline has
    ///   arrived expires in this transaction (X2), even before a sweep. The plan reports
    ///   `Closed` and the late result is listed in `ignored_tool_results`.
    /// - **A7.** A message with `question_id` naming a pending non-blocking question answers
    ///   it: the question becomes `answered` with `answer_message_seq` and the stored answer
    ///   `Answer::reply(id, Value::String(text)).to_stored()`; who answered is the message's
    ///   author, or `ThreadInput::by` when it has none. Naming a closed, blocking or unknown
    ///   question, it is stored as an ordinary message. A message classified as
    ///   [`QuestionMessage::Ordinary`] keeps its link without answering a newly opened question.
    ///   A [`QuestionMessage::Reply`] must have a `question_id` (`INVALID_ARGUMENT` otherwise).
    ///   If its question is no longer pending, A2 applies inside the transaction.
    /// - **A8.** An `Answer` naming a non-blocking question: `INVALID_ARGUMENT` (the engine
    ///   turns such an answer into a message first). An `Answer` naming a `client_tool`
    ///   question: `INVALID_ARGUMENT` (its result comes as a `ClientToolResult`); one naming a
    ///   `subagent` question: `INVALID_ARGUMENT` (only the engine closes it, A11).
    /// - **A9.** After a call that leaves the thread without a pending interrupt, F5 applies.
    /// - **A10.** The `plan` is called after everything else, and only when the call stored
    ///   something visible; it may be called once per try of the transaction and its result is
    ///   used at most once, so it must be a pure function of the moment, with `news` listing the stored visible messages, each
    ///   answered question and each client tool result. A client tool result is told once, as
    ///   `ThreadNews::ClientToolResult`, and its question's id is in `InputOutcome::answered`.
    ///   A message that answers a question (A7) is told once, inside its `Answered` entry
    ///   (`answer_message`), and not in `Messages`.
    ///   The plan's events are appended inside the run in progress (`run_id` of that run) or as
    ///   a wrapping run (`run_id` NULL). W5 holds.
    /// - **C1.** An answer to a blocking question (and a client tool result) picks the run
    ///   that carries the stopped step on. A dispatch step picks or creates its own carrier,
    ///   retaining its `dispatch_id` and waiting for every blocking question to close. An
    ///   ordinary step picks the queued run of the asking agent whose requester
    ///   is the asking run's; if there is none, a new queued run with `continues` = the asking
    ///   run, the asking run's requester and request (the requester's display name,
    ///   `StoredRunRequest::requested_by_name`, comes with it) with `client_tools: None`: the
    ///   engine resolves them when the run starts. The picked run's `continues` becomes the
    ///   asking run, and it loses `starts_after`. A run that was already queued keeps its own
    ///   request and also inherits the original file input sequences exactly once.
    ///   When `ThreadInput::client_tools` is `Some`, each queued run this call picks or makes
    ///   to carry a step on or to read an answer (a queued run in `continued`) stores it as its
    ///   client tools, replacing what it had (an empty list included); with `None`, the rule
    ///   above stands (a new run stores `None`). A running run is not changed.
    /// - **C2.** Runs that were to start after the asking run now start after the picked run.
    /// - **C3.** An answer to a non-blocking question is read by a run of the asking agent
    ///   whose requester is the asking run's: the asking run if it is still running; else the
    ///   agent's running run if it has that requester; else its queued run for that requester;
    ///   else a new queued run as in C1, with the asking run's requester and request,
    ///   `requested_by_name` included, and `client_tools: None`; `ThreadInput::client_tools`
    ///   applies to a queued reader as in C1 (a running one is not changed). A run for another
    ///   requester never reads it. A dispatch step awaiting a blocking answer or with a
    ///   queued carrier of its own uses that same carrier for the non-blocking reply (C1),
    ///   in either answer order. A late reply cannot reopen a finished step. Any ordinary
    ///   reader created for it carries no `dispatch_id`. A queued run picked as the reader
    ///   keeps its `continues`. At the finish of a step's run whose sub-agents' last result
    ///   had reserved its carrier (C4), that carrier is the reader, and `queued` lists it once.
    /// - **C4.** The run that carries a stopped step on, or reads an answer, is picked or made
    ///   in the transaction that leaves it owed: this one (C1, C3), `expire_question` (X2), or
    ///   `finish_run` (F3, F6). There is no sweep that makes one later. If the last result
    ///   or expiry arrives while the parent runs, ordinary parents defer choosing a carrier
    ///   until their finish. A dispatch reserves a dedicated carrier immediately and keeps
    ///   its step with the asking run until that run finishes. Nothing carries on a
    ///   step of a dispatch that has ended: no run is picked for it, and an expiry of one of
    ///   its questions only expires the question (X2).
    /// - Also K1, K4, K5.
    fn record_input<'a>(
        &'a self,
        input: ThreadInput,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, InputOutcome>;

    /// Atomically record a checked answer batch and bind its request ID in the
    /// owning conversation (or standalone root). Compare the original ordered
    /// answers, before non-blocking replies were converted to messages.
    /// A matching receipt returns `None`, a conflict fails. An empty checked
    /// input only probes for a previous acceptance and must never create one.
    /// Stores without this atomicity refuse the call.
    fn record_answer_once<'a>(
        &'a self,
        _input: ThreadInput,
        _request_id: &'a str,
        _submitted: &'a [Answer],
        _plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Option<InputOutcome>> {
        Box::pin(async {
            Err(Error::invalid_argument(
                "store does not support keyed answers",
            ))
        })
    }

    /// Store answers, client results and an independent plan per newly added ordinary message.
    /// Routes are resolved by the application before acquiring the scope lock. Apply the
    /// input rules (A1–A10 and C1–C4) and reserve a first run for each new ordinary message
    /// in the same transaction. Already stored messages create no reservation. A missing
    /// route for a new ordinary message rolls back the whole input.
    fn dispatch_input<'a>(
        &'a self,
        _input: ThreadInput,
        _routes: BTreeMap<MessageId, crate::DispatchPlan>,
        _events: EventPlan<'a>,
    ) -> StoreFuture<'a, InputOutcome> {
        Box::pin(async {
            Err(Error::invalid_argument(
                "store does not support dispatch input",
            ))
        })
    }

    /// Atomically store one ordinary user message, its plan and first run. Repeating the
    /// message ID with the same author ID, content, metadata and plan returns the existing
    /// snapshot without a new reservation. A conflicting retry is `INVALID_ARGUMENT`.
    /// Each later step is reserved only after its predecessor and its carriers succeed.
    fn record_dispatch<'a>(
        &'a self,
        _thread: &'a crate::ThreadId,
        _message: Message,
        _dispatch: crate::DispatchPlan,
        _events: EventPlan<'a>,
    ) -> StoreFuture<'a, crate::DispatchAdmission> {
        Box::pin(async { Err(Error::invalid_argument("store does not support dispatch")) })
    }
    /// Read a committed plan by thread and message ID without starting any work. A missing
    /// plan is `INVALID_ARGUMENT`. A deleted thread is `THREAD_DELETED`; an archived thread
    /// with unfinished work that still needs to start is `THREAD_ARCHIVED`.
    fn dispatch_snapshot<'a>(
        &'a self,
        _thread: &'a crate::ThreadId,
        _message: &'a MessageId,
    ) -> StoreFuture<'a, crate::DispatchSnapshot> {
        Box::pin(async { Err(Error::invalid_argument("store does not support dispatch")) })
    }

    /// Reserve a private operation and its immutable host input together. A replay
    /// must match the entire invocation. Custom stores may decline this feature.
    fn request_tool_invocation<'a>(
        &'a self,
        _request: crate::ToolInvocation,
        _plan: EventPlan<'a>,
    ) -> StoreFuture<'a, RunRequested> {
        Box::pin(async {
            Err(Error::invalid_argument(
                "store does not support tool invocations",
            ))
        })
    }

    /// Private admission input for a standalone operation, never user-supplied
    /// messages. The same input is used for every continuation and takeover.
    fn tool_invocation<'a>(
        &'a self,
        _root: &'a RunId,
    ) -> StoreFuture<'a, Option<crate::ToolInvocation>> {
        Box::pin(async {
            Err(Error::invalid_argument(
                "store does not support tool invocations",
            ))
        })
    }

    /// Admits one external message and its response reservation in a single transaction.
    /// A replay in the same conversation and source returns the original receipt. Reusing
    /// the key for a different author ID, agent or text is `INVALID_ARGUMENT` and does not
    /// change the store. An unsupported store fails before writing anything.
    fn accept_external_message<'a>(
        &'a self,
        _request: ExternalMessageAdmission,
        _plan: EventPlan<'a>,
    ) -> StoreFuture<'a, ExternalMessageAccepted> {
        Box::pin(async {
            Err(Error::invalid_argument(
                "store does not support external message receipts",
            ))
        })
    }

    /// Whether the store supports delegated question lookup, atomic parent and
    /// child writes, and first-writer-wins response ends. Opt in explicitly.
    fn supports_delegated_approvals(&self) -> bool {
        false
    }

    /// Fix a tracked request's terminal event before sending it. Concurrent
    /// writers and retries receive the same first committed end. The caller
    /// still filters its question IDs using the current visibility policy.
    fn finish_response<'a>(
        &'a self,
        _scope: &'a ExecutionScope,
        _request: &'a RunId,
        _end: ResponseEnd,
    ) -> StoreFuture<'a, ResponseEnd> {
        Box::pin(async {
            Err(Error::invalid_argument(
                "store does not support delegated response receipts",
            ))
        })
    }

    /// Atomically apply input and reserve a response only for newly stored ordinary messages.
    /// Return the existing reservation for replayed messages and preserve its original agent.
    /// `input.response_options` follows the same merge and dependency rules as `request_run`.
    /// A tracked retry must specify the same options or the entire transaction rolls back.
    /// With `input.delegated`, accept only answers to that subagent run plus
    /// existing history. Reserve its private continuation and record its parent's
    /// public response target together. A replay must never apply an answer again.
    fn record_response<'a>(
        &'a self,
        input: ThreadInput,
        agent: AgentKey,
        candidate_run_id: RunId,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, ResponseRecorded>;

    /// Storage.md's row 중지.
    ///
    /// - **X1.** A stop is applied to a run like this: a running run gets
    ///   `cancel_requested_at`. A queued run becomes `cancelled`. If it is a sub-agent,
    ///   the same write adds one immediately due [`SUBAGENT_OBSERVER`] row. This also applies
    ///   to an interrupted sub-agent still waiting for input without a queued carrier. If
    ///   a partial answer reserved a carrier, only that carrier owes a cancellation delivery.
    ///   Other finished runs keep their status. In every case the run's pending questions
    ///   (blocking or not, a `subagent` one included) become `cancelled` and its calls in `awaiting_approval`,
    ///   `awaiting_client`, `awaiting_subagent` or `approved` become `cancelled`, and so does
    ///   the call of every blocking question it closes,
    ///   whichever run made the call. A stop reaches the step: `cancel(Run(r))` is applied to
    ///   `r`, to the run `r` continues, and to every run that continues `r`, one level each way
    ///   for ordinary runs. Follow the first continuation of each delegating run from `r`
    ///   as far as `wait` follows its results, even across several delegations. Later readers
    ///   of non-blocking replies do not extend that chain.
    ///   Cancelling an active dispatch also cancels its queued carrier
    ///   after a partial answer. Stopping a carrier cancels the asking run's approved calls and
    ///   closes its other pending questions, and stopping the asking run stops its carrier.
    ///   `cancel(Run)` of a `merged` run is applied to the run it was merged into, followed
    ///   through `merged_into` to its end, and reaches the step from there. `cancel(Thread)` is
    ///   applied to every run of the thread. An approved call never runs after a stop (S2
    ///   finds it `cancelled`).
    /// - **X3.** Closed questions are told through the `plan` (`news`: `Closed`), called only
    ///   when a question was closed (once per try of the transaction, its result used at most
    ///   once), and F5 applies: a stop that closes the thread's last pending interrupt starts
    ///   the clock of its pending client tool questions with `client_tool_timeout`.
    /// - Also K1 (`THREAD_NOT_FOUND`), W5, W7 (`RUN_NOT_FOUND` for an unknown run).
    fn cancel<'a>(
        &'a self,
        target: CancelTarget,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome>;

    /// Whether explicit cancellation and its timestamped observer rows are
    /// committed together. Wrappers must opt in only if they forward both
    /// [`cancel_observed`](Self::cancel_observed) and [`due_observer_times`](Self::due_observer_times).
    fn supports_stop_observers(&self) -> bool {
        false
    }

    /// Like [`cancel`](Self::cancel), also scheduling the selected observers for
    /// each newly stopped queued run and each interrupted run whose blocking
    /// question the stop closes. Outbox rows are immediately due in the same
    /// transaction. Ordinary running runs notify via their eventual finish.
    /// Each key must already include [`STOP_OBSERVER_PREFIX`]. An unprefixed
    /// application key is invalid even if no row would be written.
    fn cancel_observed<'a>(
        &'a self,
        target: CancelTarget,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
        observers: &'a [String],
    ) -> StoreFuture<'a, CancelOutcome> {
        if observers.is_empty() {
            return self.cancel(target, client_tool_timeout, plan);
        }
        Box::pin(async {
            Err(Error::invalid_argument(
                "this store does not support stop observers",
            ))
        })
    }

    /// Of the given runs, those whose stop was asked for. A plain read: the owner calls it
    /// every write cycle, so a stop asked on another process is seen within one cycle
    /// (runtime.md "중지").
    ///
    /// - **X4.** `cancel_requests` returns, of the given runs, those that are `running` and
    ///   have `cancel_requested_at` set. It changes nothing; unknown runs are left out, and an
    ///   empty list gives nothing.
    fn cancel_requests<'a>(&'a self, runs: &'a [RunRef]) -> StoreFuture<'a, Vec<RunRef>>;

    /// Storage.md's row 만료, for one question found with
    /// [`expired_questions`](Self::expired_questions).
    ///
    /// - **X2.** `expire_question` acts only on a pending question whose `expires_at` has
    ///   passed; otherwise `None`. The question becomes `expired`. Its tool call becomes
    ///   `expired` only when the question is blocking and the call is in the status that waits
    ///   on that kind of question: `awaiting_client` for `ClientTool`, `awaiting_subagent` for
    ///   `Subagent`, `awaiting_approval` for any other kind. Otherwise the call is left alone
    ///   (the call of a question that does not wait, among others). If the question
    ///   `gates_call`, or is the asking run's last pending `subagent` question, the run that
    ///   carries on is picked as in C1 and C4 (a new one inherits the asking run's request,
    ///   `requested_by_name` included, with `client_tools: None`) and returned. If the last
    ///   blocking question of a dispatch step expires without picking a carrier, an already
    ///   reserved carrier becomes ready. Without such a carrier the dispatch fails.
    ///   A delegated expiry rechecks the owning wait under the same locks as an answer.
    ///   If the owner is closed or stopped, cancel the interrupted step without reserving
    ///   its continuation and return `None`.
    /// - **X3.** Closed questions are told through the `plan` (`news`: `Closed`), called only
    ///   when a question was closed (once per try of the transaction, its result used at most
    ///   once), and F5 applies.
    /// - Also K1, W5.
    fn expire_question<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        question_id: &'a QuestionId,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Option<ExpiredQuestion>>;

    /// Withdraw one still-open approval when host policy no longer permits
    /// the exact request. Compare the original run, full public question,
    /// unstarted call and owning wait under the same lock as an answer (A2).
    /// Commit a cancelled question without an answer, a denied call, a
    /// single continuation reservation (C1), clock change (F5) and closed
    /// notification (X3) together. Never write or revoke a grant here.
    ///
    /// The first value is true for this withdrawal or its exact replay.
    /// The second is the continuation to wake only on a fresh transition.
    /// A different decision, overdue or stale question changes nothing.
    /// Custom stores opt in only if they support the atomic transition.
    fn withdraw_approval<'a>(
        &'a self,
        _run: &'a RunRef,
        _expected: &'a PendingQuestion,
        _client_tool_timeout: Duration,
        _plan: EventPlan<'a>,
    ) -> StoreFuture<'a, (bool, Option<RunRecord>)> {
        Box::pin(async {
            Err(Error::invalid_argument(
                "this store does not support withdrawing an approval",
            ))
        })
    }

    /// Record a host's independent observation for a pending retry. Atomically
    /// fence the exact original approval, call, waiting run and its deadline.
    /// Keep the call unknown, cancel only the retry without an answer, store a
    /// private tool message, and reserve its continuation exactly once. Return
    /// true also for an identical replay. Only a new observation has a wakeup.
    /// Stores must opt in and arbitrate against stop, expiry and user answers.
    fn reconcile_retry<'a>(
        &'a self,
        _target: &'a RetryTarget,
        _observation: &'a ToolObservation,
        _client_tool_timeout: Duration,
        _plan: EventPlan<'a>,
    ) -> StoreFuture<'a, (bool, Option<RunRecord>)> {
        Box::pin(async {
            Err(Error::invalid_argument(
                "this store cannot reconcile a pending retry",
            ))
        })
    }

    // ---- ownership ----

    /// Storage.md's row 시작.
    ///
    /// - **O1.** `start_run` moves `queued` to `running`, sets `lease_owner`, `attempt + 1`,
    ///   `lease_until = now + lease_duration`, `started_at`, appends `run_started`, sets
    ///   `first_event_seq` and the thread's `running_run`, all or nothing. It does not change
    ///   `write_seq` (0 for a run never written). `first_event_seq` is always set, to the
    ///   thread's `last_event_seq` + 1 as it was before the start's own events: the run's
    ///   first event when the start writes one, and where its events will begin when it writes
    ///   none. It is `None` only for a run that never started. It sets `failed_attempts` to 0
    ///   and clears the handed-over mark (O8).
    /// - **O2.** A thread has at most one running run. A second `start_run` in the thread is
    ///   `NotStartable(ThreadBusy)`, whichever process asks. A queued dispatch run must
    ///   also be the current ready step of its plan.
    /// - **O3.** A run does not start while its agent has a pending blocking question in the
    ///   thread (`AgentWaitsForAnswer`); another agent's run starts. A pending `subagent`
    ///   question is such a question: while its sub-agents work, none of the agent's runs in
    ///   the thread starts, and a person's new message to the agent waits in its queued run,
    ///   which carries the step on after the last result (A11, C1, C4).
    /// - **O4.** A run with `starts_after` does not start (`WaitsForRun`) while that run is
    ///   queued or running, or has a pending blocking question of any kind (approval, input,
    ///   client tool, retry, subagent) whatever its status. It may start once neither holds.
    /// - **O5.** A run with `continues` has no `starts_after`, always.
    /// - `start_run` answers with the first of these that holds, in this order: the run (or
    ///   its thread) does not exist (W7, `RUN_NOT_FOUND`); it is not queued (`NotQueued`); its
    ///   thread or parent is archived or deleted (K5, `ThreadClosed`), its parent's
    ///   `subagent` question is closed or past its deadline (`NotQueued`), O2 (`ThreadBusy`), O3
    ///   (`AgentWaitsForAnswer`); a dispatch reservation outside the ready step
    ///   (`NotQueued`); O4 (`WaitsForRun`).
    fn start_run<'a>(
        &'a self,
        run: &'a RunRef,
        start: RunStartWrite,
    ) -> StoreFuture<'a, StartOutcome>;

    /// Takes over a running run whose lease has passed (storage.md's row 시작).
    ///
    /// - **O6.** `take_over` succeeds only for a `running` run whose `lease_until` has passed
    ///   by the store's clock; it raises `attempt`, sets the new owner and lease, and leaves
    ///   `write_seq`. It raises `failed_attempts` unless the lease was handed over (O8), and
    ///   clears the handed-over mark either way. Of two processes that try, one gets the run
    ///   and the other `None`. The engine compares `failed_attempts` with its `max_attempts`, so
    ///   a run handed along by deploys does not fail; `attempt` still rises at every change of
    ///   owner because the fence needs it.
    /// - Also W7 (`RUN_NOT_FOUND` for an unknown run).
    fn take_over<'a>(
        &'a self,
        run: &'a RunRef,
        lease_owner: &'a str,
        lease_duration: Duration,
    ) -> StoreFuture<'a, Option<RunRecord>>;

    /// Moves the leases of the runs a process holds, given as `(run, attempt)`. One state per
    /// run, in order.
    ///
    /// - **O7.** `renew_leases` moves `lease_until` only where owner and attempt match; a run
    ///   that does not match is `Lost`. It reports `cancel_requested`. It does not touch
    ///   `write_seq`.
    fn renew_leases<'a>(
        &'a self,
        lease_owner: &'a str,
        runs: &'a [(RunRef, u32)],
        lease_duration: Duration,
    ) -> StoreFuture<'a, Vec<LeaseState>>;

    /// Lets go of a run so another process can take it over at once.
    ///
    /// - **O8.** `release_run` sets `lease_until` to now where owner and attempt match; the
    ///   run can then be taken over at once. With `Release::HandOver` it also marks the lease
    ///   as handed over, so the takeover that follows does not count as a failure (O6).
    fn release_run<'a>(
        &'a self,
        run: &'a RunRef,
        lease_owner: &'a str,
        attempt: u32,
        how: Release,
    ) -> StoreFuture<'a, ()>;

    // ---- writes for a run: every one starts with the write check (W1 to W4, W7) ----

    /// Right after the start: the agent snapshot, the hidden messages and the first boundary.
    /// Not a row of storage.md's table: the agent is resolved after the run is running.
    ///
    /// - **P1.** `prepare_run` stores the snapshot and model, stores the hidden messages (K4;
    ///   each gets `visible = false`, `for_agent` and this run's `run_id`), marks as read by this run every answered
    ///   non-blocking question of this agent in the thread that no run has read and whose
    ///   asking run had this run's requester, and sets `input_through_seq` to the thread's last
    ///   message seq.
    ///
    /// After `AlreadyApplied` (W2): `run()` gives `input_through_seq`; the hidden messages and
    /// the answers read are stored (`messages()`, `questions()`).
    fn prepare_run<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        preparation: RunPreparation,
    ) -> StoreFuture<'a, Fenced<Prepared>>;

    /// Storage.md's row 단계의 시작. Called for every step, because it also writes the step's
    /// model call row.
    ///
    /// - **B1.** `begin_step` always stores the model call row, with the run's
    ///   `input_through_seq` as it is after this call.
    /// - **B2.** `begin_step` raises `input_through_seq` only when there is input for this
    ///   run: an answer as in P1, or (with `merge_queued`) a queued run of the same thread,
    ///   agent and requester that has no `starts_after`, picked skill, file input or `continues`.
    ///   Then, in the same transaction: the boundary becomes the thread's last message seq; the
    ///   answers get `read_by` this run; that queued run becomes `merged` with `merged_into`
    ///   this run and `finished_at` = now; runs that were to start after the merged run now
    ///   start after this run.
    /// - **B3.** A queued run of another requester, or of another agent, is never merged.
    ///   After a merge the same person can queue again.
    ///
    /// After `AlreadyApplied` (W2): `run()` gives the boundary (`input_through_seq`) and
    /// `model_calls()` the step's row (this attempt and step, without `finished_at`). Which
    /// runs were merged and which answers were read (`merged`, `answers_read`) cannot be
    /// learned again.
    fn begin_step<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        step: StepStart,
    ) -> StoreFuture<'a, Fenced<StepInput>>;

    /// Storage.md's row 단계: the assistant message, its calls and its events.
    ///
    /// - **S1.** `write_step` stores the messages with this run's id, the tool calls
    ///   (`pending`, ordinals in order, keys as given), the events, and the model call's
    ///   usage (M3), all or nothing. Tool calls without an assistant message among the
    ///   messages, or with an assistant message that is already stored (K4):
    ///   `INVALID_ARGUMENT`, nothing written.
    ///
    /// After `AlreadyApplied` (W2): `messages()` of this run gives the messages' sequence
    /// numbers (by their ids). The events' range (`events`) cannot be learned again.
    fn write_step<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        step: StepWrite,
    ) -> StoreFuture<'a, Fenced<StepWritten>>;

    /// Storage.md's row 단계: marks calls running before their tools start. One result per
    /// call, in order.
    ///
    /// - **S2.** `start_tool_calls` moves a call to `running` from `pending` (`AllowedBy::Gate`
    ///   or `Grant`), from `approved` (`Approval`), or from `unknown` or `approved` with
    ///   `retry` set; it records `allowed_by`, `grant_id`, `started_at`. A call in any other
    ///   status is `WrongStatus` and is left alone. A second move of the same approved call
    ///   finds nothing. A call that is not in the thread: the whole write fails with
    ///   `TOOL_CALL_NOT_FOUND` and changes nothing.
    ///   A delegated batch using an approval, a grant or a retry also checks the owning
    ///   wait before starting. If the owner has stopped, cancel pending and approved
    ///   calls in the batch and report `WrongStatus` for each call, with its stored status.
    /// - **S3.** With `AllowedBy::Grant` the same statement requires the grant to be live (not
    ///   revoked, not expired); otherwise `GrantGone` and the call is left alone.
    /// - **S4.** With `retry`, `retries` goes from 0 to 1 in the same statement and the call's
    ///   `error` is cleared (`unknown` or `approved` to `running`), so a retry that succeeds
    ///   does not keep an earlier attempt's reason. A retry start that is refused (`RetryUsed`
    ///   when `retries` is already 1, `GrantGone`, a status it cannot start from) changes
    ///   nothing, the call's `error` included.
    /// - **S6.** The connection ID, its owner and the fixed target are bound together by
    ///   the first write that carries a destination and never changed afterwards.
    ///
    /// After `AlreadyApplied` (W2): `tool_calls()` gives each call's status as it is now. A
    /// call that is `running` was started by this batch; a call that is not can only be
    /// reported as `WrongStatus(status)`, so whether it was `GrantGone` or `RetryUsed` cannot
    /// be told again. (A call's row keeps only its first `started_at`, so it does not say which
    /// attempt started it.)
    fn start_tool_calls<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        calls: Vec<ToolCallStart>,
    ) -> StoreFuture<'a, Fenced<Vec<ToolCallStarted>>>;

    /// Storage.md's row 단계: a tool's result, its status and its events. One result per
    /// update, in order: whether the call was changed.
    ///
    /// - **S5.** `update_tool_calls` changes a call only if its status is one of `expect`
    ///   (reported `true`); it stores `result` as a tool message and sets `result_seq` only if
    ///   the call has no result yet; a result for a call that already has one is ignored. A
    ///   `result` whose message id is already stored in the thread while the call has no
    ///   result: `INVALID_ARGUMENT`, nothing written (unlike K4). A call never becomes final
    ///   with a `result` given and `result_seq` empty. A call may belong to an earlier run of
    ///   the thread.
    /// - **S6.** The connection ID, its owner and the fixed target are bound together by
    ///   the first write that carries a destination and never changed afterwards.
    /// - **S7.** `allowed_by` of a `ToolCallUpdate` (here, in `post_question` and in
    ///   `finish_run`) is written when the call has none yet and never changed after.
    ///
    /// After `AlreadyApplied` (W2): `tool_calls()` gives the calls as they are now.
    fn update_tool_calls<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        updates: Vec<ToolCallUpdate>,
        events: Vec<EventDraft>,
    ) -> StoreFuture<'a, Fenced<Vec<bool>>>;

    /// Storage.md's row 단계: a question that does not wait, with its card.
    ///
    /// - **Q1.** `post_question` stores the question (`pending`, and not blocking whatever the
    ///   caller set), its card
    ///   message and the events in one transaction, and with `result` the tool result too. If
    ///   the question id already exists, the question and the card are not written again; the
    ///   rest still applies.
    ///
    /// After `AlreadyApplied` (W2): nothing to read; the caller knows the question's id.
    fn post_question<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        post: PostQuestion,
    ) -> StoreFuture<'a, Fenced<PostedQuestion>>;

    /// Parks a step's `delegate_task` calls while their sub-agents work (subagents.md "세워 두기").
    ///
    /// - **SP1.** `park_subagents` stores each question as a pending blocking `subagent`
    ///   question asked by the run (`gates_call` false, `expires_at = now + expires_in`),
    ///   moves its call from `pending` to `awaiting_subagent`, and appends the events, in one
    ///   transaction. A `subagent` question of the same call that the thread has already is
    ///   not written again, and its call is left as it is (a park made again after a lost
    ///   reply). Only this method writes a `subagent` question: `finish_run` and
    ///   `post_question` refuse one (`INVALID_ARGUMENT`).
    /// - **SP2.** A question that is not `subagent`, is not blocking, has no tool call, has
    ///   another id than its call's own (`QuestionId::for_call`) or no `expires_in`; a
    ///   question whose id the thread has for anything but that call's `subagent` question; a
    ///   call that is not in the thread, or that is not `pending`: `INVALID_ARGUMENT`, nothing
    ///   written.
    /// - **SP3.** In an archived thread, or when the run has been asked to stop
    ///   (`cancel_requested_at`), each question is stored `cancelled` and its call becomes
    ///   `cancelled`, as K6 or X1 would close them; the events are appended as given. The
    ///   run's dispatch is cancelled, as a stop of the run would, with the run queued for it:
    ///   a step whose `delegate_task` calls were closed does not succeed. F6 tells them at the
    ///   run's finish.
    ///
    /// After `AlreadyApplied` (W2): nothing to read.
    fn park_subagents<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        park: SubagentPark,
    ) -> StoreFuture<'a, Fenced<()>>;

    /// Storage.md's row 쓰기 주기: every batch in one transaction and one round trip. One
    /// result per batch, in order.
    ///
    /// - **W6.** `flush_events` judges each batch by W1 to W4 on its own; a batch that is not
    ///   `Applied` writes nothing and does not undo the others. If the call fails, nothing of
    ///   any batch was written. A batch with no events: `INVALID_ARGUMENT` for the whole call,
    ///   nothing written. No batch at all: `Ok(vec![])`.
    ///
    /// After `AlreadyApplied` for a batch (W2): the batch was written; `events()` gives its
    /// range when it is needed.
    fn flush_events(&self, batches: Vec<EventBatch>) -> StoreFuture<'_, Vec<Fenced<EventRange>>>;

    /// A compaction summary (storage.md "모델 호출과 압축").
    ///
    /// - **M1.** `save_compaction` stores one summary per thread, agent and `through_seq`; the
    ///   same three again does not write the summary again. Two agents may each have one for
    ///   the same range. With `model_call`, the row started by `start_model_call` is finished
    ///   (M3) in the same transaction, a repeated `save_compaction` included.
    ///
    /// After `AlreadyApplied` (W2): nothing to read.
    fn save_compaction<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        compaction: NewCompaction,
    ) -> StoreFuture<'a, Fenced<()>>;

    /// Writes a model call's row when its request starts, for a request that is not a step's
    /// (a compaction, a run summary): a response that is cut off still leaves a record
    /// (storage.md "모델 호출과 압축"). Returns the row's id.
    ///
    /// - **M2.** `start_model_call` stores a model call row of the run with the run's
    ///   `attempt`, the given purpose, step, provider and model, `created_at` = now, and no
    ///   `input_through_seq` and no `finished_at`. A step's row is written by `begin_step`
    ///   (B1), not by this.
    ///
    /// After `AlreadyApplied` (W2): `model_calls()` gives the row (this attempt, purpose and
    /// step, without `finished_at`).
    fn start_model_call<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        call: ModelCallStart,
    ) -> StoreFuture<'a, Fenced<u64>>;

    /// Finishes a model call's row: its usage, or the estimate when the response did not
    /// finish.
    ///
    /// - **M3.** `finish_model_call` writes `usage`, `usage_estimated`, `detail` and
    ///   `finished_at` = now on the row `id` of this run. `write_step`, `save_compaction` and
    ///   `finish_run` finish a row the same way when they are given a `ModelCallFinish`.
    ///
    /// After `AlreadyApplied` (W2): nothing to read.
    fn finish_model_call<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        finish: ModelCallFinish,
    ) -> StoreFuture<'a, Fenced<()>>;

    /// Storage.md's row 끝.
    ///
    /// - **F1.** `finish_run` writes, all or nothing: the remaining events, then the events
    ///   the `plan` returns (the terminal event; `open_interrupts` already includes the new
    ///   interrupts this finish stores, `running_run` is `Some(this run)`, and
    ///   `finished_status` is `Some` of the status written), `last_event_seq`, status, error,
    ///   summary, totals, `finished_at`, the messages, the tool call updates, the new
    ///   questions, the thread's state (when given), the activity contents, one outbox row per
    ///   observer with `next_attempt_at = now + observer_hold`, and it clears the lease and the
    ///   thread's `running_run`. A status of `queued`, `running` or `merged`:
    ///   `INVALID_ARGUMENT`.
    ///
    ///   An `Interrupted` sub-agent omits only its internal [`SUBAGENT_OBSERVER`] row.
    ///   Its terminal continuation delivers the result. A concurrent stop that changes
    ///   the finish to `Cancelled` still creates the delivery.
    ///   An `Interrupted` finish of a run whose `cancel_requested_at` is set or whose parent
    ///   scope has closed, as read in this transaction, is written as `Cancelled`. The same
    ///   applies to a stopped dispatch run finishing with `Succeeded` and new client tool questions. This keeps a cancelled
    ///   plan from reopening. Its `questions` are not stored. Each call a
    ///   dropped question names (`NewQuestion::tool_call`; the call is `pending` or `unknown`)
    ///   becomes `cancelled`. `error` and `summary` are not written. Everything else of the
    ///   finish is written as given. All other finishes are written as given. The plan's
    ///   `finished_status` and `RunFinished::run` show the status written.
    /// - **F2.** A new blocking question with a tool call moves that call to `awaiting_client`
    ///   (kind `ClientTool`) or `awaiting_approval` (any other kind), from `pending` or
    ///   `unknown`. A second question with the same id is refused (the whole finish fails). A
    ///   `subagent` question is refused (`INVALID_ARGUMENT`): only `park_subagents` writes one,
    ///   and its call stays `awaiting_subagent` through the finish.
    /// - **F6.** A finish with status `failed` or `cancelled` first closes this run's parked
    ///   calls that are still open: each pending `subagent` question becomes `cancelled` and
    ///   its `awaiting_subagent` call `cancelled`, so no parked call outlives a run that did
    ///   not end well (the caller stops their sub-agents). The plan's `news` is then one
    ///   `ThreadNews::Closed` (status `Cancelled`) for each `subagent` question of this run
    ///   that is `cancelled`, in no set order: those this finish closed, those SP3 stored
    ///   closed, and those a stop closed while this run ran, whose stop could not tell them
    ///   (its news would have gone inside this run, before the run suspends them). The events
    ///   the plan returns for them are appended in this run, after its terminal event.
    ///   Nothing else is news here.
    ///   An ordinary parent that already received every result or expiry chooses its
    ///   carrier here on `succeeded` or `interrupted` (C4). A stop, failure or closed scope
    ///   leaves a separate user request in its own queue without attaching it to the parent.
    ///   The run's dispatch: a step whose run ends `succeeded` after the last result of its
    ///   sub-agents came in (C4) goes on with the run that result reserved, which is returned
    ///   in `queued`; when the dispatch ends with this finish, that reserved run is cancelled.
    /// - **F3.** If the agent has an answered non-blocking question that no run has read,
    ///   and the finishing status is `succeeded`, `finish_run` queues the run that reads it
    ///   (C3) and returns it in `queued`. A run that ends `failed`, `cancelled` or
    ///   `interrupted` queues no reader for the answer. After `interrupted` the carrier reads it (P1),
    ///   after the other two the agent's next run does.
    /// - **F4.** No outbox row is written for a merged run; the run that merged it gets its
    ///   rows when it finishes.
    /// - **F5.** The client tool clock. A pending `ClientTool` question has `expires_at` only
    ///   while the thread has no pending interrupt. Creating it: `now + client_tool_timeout`
    ///   if none is pending, else NULL. Any transaction that creates an interrupt sets
    ///   `expires_at` of the thread's pending client tool questions to NULL. The transaction
    ///   that closes the thread's last pending interrupt (answer, expiry, stop) sets it to
    ///   `now + client_tool_timeout`.
    ///
    /// After `AlreadyApplied` (W2; for this method the run is then finished): `run()` gives the
    /// run, and `runs()` the agent's queued runs, among them those F3 queued.
    fn finish_run<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        finish: RunFinish,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Fenced<RunFinished>>;

    // ---- what every process looks for every few seconds (storage.md "주기적으로 찾는 것") ----
    // These are candidates only: the method that acts on one checks again in its own
    // transaction.

    /// Queued runs that could start now: a run that carries a stopped step on first, then
    /// oldest first.
    ///
    /// - **O9.** `startable_runs` lists a run only if O2, O3, O4 and K5 allow it, including
    ///   the ready-step check for dispatches. Runs with `continues` come first, then oldest first.
    fn startable_runs(&self, limit: u32) -> StoreFuture<'_, Vec<RunRef>>;

    /// Running runs whose lease passed more than `grace` ago (O6 checks again).
    fn expired_leases(&self, grace: Duration, limit: u32) -> StoreFuture<'_, Vec<RunRef>>;

    /// Pending questions whose `expires_at` has passed (X2 checks again).
    fn expired_questions(&self, limit: u32) -> StoreFuture<'_, Vec<(ExecutionScope, QuestionId)>>;

    /// Threads with events older than `older_than` to prune.
    ///
    /// - **E2.** `threads_to_prune` finds threads by `oldest_event_at`.
    fn threads_to_prune(
        &self,
        older_than: Duration,
        limit: u32,
    ) -> StoreFuture<'_, Vec<ExecutionScope>>;

    /// Removes old events of one thread (storage.md "이벤트 지우기").
    ///
    /// - **E1.** `prune_events` removes events older than `older_than` from
    ///   `last_pruned_event_seq + 1` upward, never an event of the run in progress (from its
    ///   `first_event_seq` on), at most `max_rows`; it moves `last_pruned_event_seq` and
    ///   `oldest_event_at` (NULL when none is left; the next event written sets it). Events of
    ///   wrapping runs are pruned like any other. An unknown thread: nothing removed
    ///   (`pruned_through` 0, `removed` 0, `more` false).
    /// - Also W5.
    fn prune_events<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        older_than: Duration,
        max_rows: u32,
    ) -> StoreFuture<'a, PruneOutcome>;

    // ---- observer outbox (storage.md "observer") ----

    /// Outbox rows that are due.
    ///
    /// - **V1.** `due_observers` lists rows whose `next_attempt_at` has come and that are not
    ///   abandoned.
    fn due_observers(&self, limit: u32) -> StoreFuture<'_, Vec<ObserverRow>>;

    /// Due rows for the named observers, applying the filter before `limit`. An empty
    /// list matches nothing.
    fn due_observers_for<'a>(
        &'a self,
        names: &'a [String],
        limit: u32,
    ) -> StoreFuture<'a, Vec<ObserverRow>>;

    /// Like [`due_observers_for`](Self::due_observers_for), with the original
    /// scheduling time for stores implementing [`cancel_observed`](Self::cancel_observed).
    /// This lets a stop after a long pause start its own retry period.
    fn due_observer_times<'a>(
        &'a self,
        names: &'a [String],
        limit: u32,
    ) -> StoreFuture<'a, Vec<(ObserverRow, Option<UtcDateTime>)>> {
        Box::pin(async move {
            Ok(self
                .due_observers_for(names, limit)
                .await?
                .into_iter()
                .map(|row| (row, None))
                .collect())
        })
    }

    /// Moves a due row's `next_attempt_at` to now + `hold_for`. False: it was not due (someone
    /// else has it).
    ///
    /// - **V3.** Of two processes that `claim_observer` a due row, one gets `true`.
    fn claim_observer<'a>(
        &'a self,
        run: &'a RunRef,
        observer: &'a str,
        hold_for: Duration,
    ) -> StoreFuture<'a, bool>;

    /// The observer returned: the row is removed (V3).
    fn observer_delivered<'a>(&'a self, run: &'a RunRef, observer: &'a str) -> StoreFuture<'a, ()>;

    /// `attempt + 1` and `last_error`; the next try at now + `retry_in`, or abandoned when
    /// `None`.
    ///
    /// - **V3.** `observer_failed` raises `attempt`, keeps the error, and either sets the next
    ///   try or abandons the row; an abandoned row is never due again.
    fn observer_failed<'a>(
        &'a self,
        run: &'a RunRef,
        observer: &'a str,
        error: &'a str,
        retry_in: Option<Duration>,
    ) -> StoreFuture<'a, ()>;

    /// Rows not delivered and not abandoned (`testing::observers_delivered` waits for 0).
    fn undelivered_observers(&self) -> StoreFuture<'_, u64>;

    // ---- remembered approvals (storage.md "기억한 승인") ----

    /// The remembered approval that matches, the narrowest first.
    ///
    /// - **G1.** `find_grant` returns a live, unexpired row that matches agent, key, connection ID,
    ///   connection owner, target (all byte for byte, none = ''), requester (the lookup's, or a row for anyone) and thread
    ///   (the lookup's, or a row for every thread). A run nobody asked for matches only rows
    ///   for anyone.
    /// - **G2.** The narrower row wins: this thread before every thread, this requester before
    ///   anyone.
    fn find_grant<'a>(&'a self, lookup: &'a GrantLookup) -> StoreFuture<'a, Option<Grant>>;

    /// Recover the approver for a call that already started. The grant must belong to
    /// this agent and either this scope or all scopes. A revoked or expired grant can
    /// identify its author. A retry still requires a live match via [`find_grant`](Self::find_grant).
    ///
    /// The default covers grants visible in settings. Stores with private standalone
    /// grants should override this lookup to recover their approvers too.
    fn grant_approver<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        agent: &'a AgentKey,
        grant_id: GrantId,
    ) -> StoreFuture<'a, Option<Author>> {
        Box::pin(async move {
            scope.validate()?;
            agent.validate()?;
            let query = GrantQuery::new().agent(agent).include_revoked();
            Ok(self
                .grants(&query)
                .await?
                .into_iter()
                .find(|grant| {
                    grant.id == grant_id
                        && grant.agent == *agent
                        && grant.thread.as_ref().is_none_or(|bound| bound == scope)
                })
                .map(|grant| grant.granted_by))
        })
    }

    /// Remembered approvals for a settings screen.
    /// The query must pass [`GrantQuery::validate`]. Private approvals in standalone
    /// scopes remain available to [`find_grant`](Self::find_grant) within their scope.
    fn grants<'a>(&'a self, query: &'a GrantQuery) -> StoreFuture<'a, Vec<Grant>>;

    /// Puts in a remembered approval without a question.
    ///
    /// - **G3.** One live row per (agent, key, connection ID, owner, target, requester-or-anyone, thread-or-every).
    ///   `put_grant` and A5 renew it (new `granted_by`, `expires_at`, `question_id`). A revoked
    ///   row does not stand in the way of a new one. `put_grant` stores `expires_at = now +
    ///   NewGrant::expires_in` when it is given (T2).
    /// - **G4.** `put_grant` refuses a `NewGrant` that `NewGrant::validate` refuses: one that
    ///   does not say whose requests (a requester or anyone) and where (a thread or every
    ///   thread), or says both of a pair, or has no granter, or whose key (`check_grant_key`),
    ///   account (`limits::check_toolset_account`: at most 255 characters) or lifetime
    ///   (`limits::check_duration`) breaks its rule: `INVALID_ARGUMENT`; a bad id:
    ///   `INVALID_ID`. A `NewGrant` naming an unknown thread: `THREAD_NOT_FOUND`; a deleted
    ///   thread: `THREAD_DELETED`. An archived thread is allowed.
    fn put_grant(&self, grant: NewGrant) -> StoreFuture<'_, Grant>;

    /// Revokes a remembered approval.
    ///
    /// - **RD5.** `revoke_grant` returns false when there is no live row with that id (unknown,
    ///   or already revoked).
    /// - **G5.** `revoke_grant` sets `revoked_at`/`revoked_by` once; the row stays and no
    ///   longer matches.
    fn revoke_grant<'a>(&'a self, grant_id: GrantId, by: &'a Author) -> StoreFuture<'a, bool>;

    // ---- threads ----

    /// A named conversation, or `None` when it is unknown or the scope is standalone (K1).
    fn thread<'a>(&'a self, scope: &'a ExecutionScope) -> StoreFuture<'a, Option<ThreadRecord>>;

    /// The last committed shared state in the conversation or private execution journal.
    /// Returns `None` when the scope has no stored state or does not exist.
    fn scope_state<'a>(
        &'a self,
        scope: &'a ExecutionScope,
    ) -> StoreFuture<'a, Option<serde_json::Value>>;

    /// The heads of several threads, in one read (the event tailer's poll).
    ///
    /// - **RD4.** `thread_heads` returns each known scope once, in no promised order.
    ///   An empty list gives nothing. It includes the deletion timestamp after a
    ///   conversation or private journal is purged (D1 and D2 keep the scope).
    fn thread_heads<'a>(
        &'a self,
        thread_ids: &'a [ExecutionScope],
    ) -> StoreFuture<'a, Vec<ThreadHead>>;

    /// The four conditions of an idle thread: no run in progress, none startable, no observer
    /// row untried, no `delegate_task` call waiting for its sub-agent.
    ///
    /// - **V2.** `thread_activity().observers_untried` is true while a finished run of the
    ///   thread has an outbox row with `attempt = 0` that is not abandoned.
    /// - **V4.** `thread_activity().subagents_pending` is true while the thread has a pending
    ///   `subagent` question.
    fn thread_activity<'a>(&'a self, scope: &'a ExecutionScope) -> StoreFuture<'a, ThreadActivity>;

    /// A consistent read of retained runs, synchronous children and asynchronous tasks
    /// in this conversation for this authenticated requester. Count an execution's
    /// committed totals exactly once, regardless of task or instance reuse. Reads of an
    /// unknown or deleted conversation and a requester with no runs return an empty view.
    /// Custom stores may opt into this read by providing the same requester isolation.
    fn thread_usage<'a>(
        &'a self,
        _thread: &'a crate::ThreadId,
        _by: &'a Author,
    ) -> StoreFuture<'a, ThreadUsage> {
        Box::pin(async {
            Err(Error::invalid_argument(
                "this store does not support usage reports",
            ))
        })
    }

    /// Read the task's journal and turn IDs from one requester-scoped snapshot.
    /// Missing, deleted and other requesters' tasks all return `None`. A store
    /// can narrow the read to one task while retaining the same ownership checks.
    fn task_journal<'a>(
        &'a self,
        thread: &'a crate::ThreadId,
        task_id: &'a str,
        by: &'a Author,
    ) -> StoreFuture<'a, Option<TaskJournal>> {
        Box::pin(async move {
            Ok(self
                .thread_usage(thread, by)
                .await?
                .into_task_journal(task_id))
        })
    }

    /// A single task from the same view. A request for another person's task returns
    /// the same error as a request for a missing task.
    fn task_usage<'a>(
        &'a self,
        thread: &'a crate::ThreadId,
        task_id: &'a str,
        by: &'a Author,
    ) -> StoreFuture<'a, TaskUsage> {
        Box::pin(async move {
            self.thread_usage(thread, by)
                .await?
                .tasks
                .into_iter()
                .find(|task| task.task_id == task_id)
                .ok_or_else(|| Error::invalid_argument("unknown task"))
        })
    }

    /// Archives the thread: no run starts in it (K5).
    ///
    /// - **K6.** `archive_thread` also closes the thread's parked `delegate_task` calls: each pending
    ///   `subagent` question becomes `cancelled` and its `awaiting_subagent` call `cancelled`,
    ///   in the same write, with `ThreadNews::Closed` through the `plan`; the outcome lists
    ///   them (`closed_questions`, `cancelled_calls`), so that the caller stops their
    ///   sub-agents. No foreground run is asked to stop. Archiving again closes what was parked since.
    ///   Close outstanding approvals and their carriers in linked journals atomically.
    ///   Each private journal receives only its own events through the plan.
    ///   The dispatch of a step that was parked is cancelled in the same write: nothing will
    ///   carry that step on. The run queued for that dispatch (the carrier an answer had
    ///   reserved for the step, C1) is cancelled with it and listed in `cancelled`.
    ///   A queued ordinary carrier of a run that delegated is also cancelled and listed,
    ///   including a carrier reserved by a partial answer while a child was working.
    fn archive_thread<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome>;

    /// Marks the thread deleted and stops it like `cancel(Thread)`. Its contents go with
    /// [`purge_thread`](Self::purge_thread).
    ///
    /// - **D1.** `delete_thread` marks the thread, stops it (X1) and keeps the row; after
    ///   `purge_thread` returns false the thread has no messages, runs, calls, questions,
    ///   events, compactions or grants, and its id still cannot be used again (K5).
    ///   `delete_thread` clears the thread's shared state and closes private approvals as
    ///   in K6. On a thread that is already deleted
    ///   it succeeds and changes nothing, so the caller can go on with the purge.
    fn delete_thread<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome>;

    /// Removes up to `max_rows` rows of a deleted thread's contents. True: there is more.
    ///
    /// - **D1.** After `purge_thread` returns false the thread has nothing left but its row.
    ///   It removes, in this order, events, calls, outbox rows, model calls, compactions,
    ///   questions, messages, runs, grants and teams, each row counting toward `max_rows`, and clears
    ///   the thread's `running_run` when it removes that run. A thread that exists and is not
    ///   deleted: `INVALID_ARGUMENT`. An unknown thread: `false`.
    /// - **G6.** Purging a deleted thread removes its grants; a grant for every thread stays
    ///   and its `question_id` becomes none.
    /// - **D2.** A run requested with a [`SubagentParent`](crate::SubagentParent) goes in a
    ///   standalone scope of its own (else `INVALID_ARGUMENT`), which `request_run` links to the
    ///   parent's scope; it refuses the request with `THREAD_NOT_FOUND` when the parent's scope
    ///   is unknown, `THREAD_ARCHIVED` when archived and `THREAD_DELETED` when deleted or
    ///   purged. Before creating a child, the same transaction checks that the parent run's
    ///   question still waits on this call and has time left (`QUESTION_NOT_PENDING` on
    ///   failure). Replaying an existing admission follows R2. The parent scope link
    ///   also covers private team journals. `purge_thread` and `purge_standalone` of
    ///   the parent first close each linked scope (marked as a purged standalone operation, its
    ///   runs stopped as X1 stops them), remove its contents within the same `max_rows`, and
    ///   drop the link of one that is empty; they return true while a linked scope has
    ///   contents, and only then remove the parent's own rows. A sub-agent's scope of a live
    ///   parent stays; `purge_standalone` of its root removes it on its own.
    fn purge_thread<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        max_rows: u32,
    ) -> StoreFuture<'a, bool>;

    /// Explicit administrative retention. A missing cutoff preserves that kind of
    /// history. Returns the number of rows removed. Live grants, referenced approvals
    /// and model diagnostics from operations with unsettled work are protected.
    /// Cutoffs are exclusive. Eligible grants are removed first, then eligible model
    /// calls in ascending finish time and ID order across all scopes.
    fn prune_history(
        &self,
        _inactive_grants_before: Option<time::UtcDateTime>,
        _completed_model_calls_before: Option<time::UtcDateTime>,
        _max_rows: u32,
    ) -> StoreFuture<'_, u32> {
        Box::pin(async {
            Err(crate::Error::invalid_argument(
                "this store does not support history retention",
            ))
        })
    }

    /// Removes a batch of an old, settled standalone operation, including its child runs.
    /// The root ID remains reserved. Returns true when another batch is needed. False
    /// means that there is no eligible work (missing, too recent, active, or fully purged).
    /// Custom stores may implement this optional retention operation.
    ///
    /// - **D2.** An operation is settled only with its sub-agents' scopes (each has no
    ///   unfinished run, no pending question, no waiting call, no undelivered observer row, and
    ///   no run finished at or after the cutoff); their contents go before its own, as
    ///   `purge_thread` removes them.
    fn purge_standalone<'a>(
        &'a self,
        _root: &'a RunId,
        _finished_before: UtcDateTime,
        _max_rows: u32,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async {
            Err(crate::Error::invalid_argument(
                "this store does not support standalone retention",
            ))
        })
    }

    // ---- reads: plain reads of committed rows, outside a transaction ----

    /// What a screen that joins needs, read at one moment: the catch-up starts from this and
    /// from the events after `thread.last_event_seq`.
    ///
    /// - **RD8.** `conversation` reads at one moment: no write is visible in one part and
    ///   missing in another. It gives the thread row; its visible messages in `seq` order, as
    ///   `messages` returns them; and its questions that are pending, and those that do not
    ///   wait in any status. An unknown thread: `THREAD_NOT_FOUND` (K1); a deleted thread:
    ///   `THREAD_DELETED` (K5).
    fn conversation<'a>(&'a self, scope: &'a ExecutionScope)
    -> StoreFuture<'a, StoredConversation>;

    /// A run, or `None`.
    fn run<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Option<RunRecord>>;

    /// The exact foreground run's event bounds for an authenticated requester.
    /// Missing, deleted, private or other requesters' runs return `None`.
    /// A store may project both rows in one read. The default reads the head
    /// first so a concurrent finish can only extend the range. Readers must
    /// still recheck deletion after fetching events.
    fn run_event_range<'a>(
        &'a self,
        run: &'a RunRef,
        by: &'a Author,
    ) -> StoreFuture<'a, Option<RunEventRange>> {
        Box::pin(async move {
            run.scope.validate()?;
            run.run_id.validate()?;
            by.validate()?;
            if run
                .scope
                .standalone_root()
                .is_some_and(crate::ToolInvocation::is_root)
            {
                return Ok(None);
            }
            let Some(head) = self
                .thread_heads(std::slice::from_ref(&run.scope))
                .await?
                .into_iter()
                .find(|head| head.scope == run.scope && head.deleted_at.is_none())
            else {
                return Ok(None);
            };
            Ok(self
                .run(run)
                .await?
                .filter(|row| {
                    row.scope == run.scope
                        && row.run_id == run.run_id
                        && row.requested_by.as_ref() == Some(by)
                        && row.request.team.is_none()
                        && row.request.subagent_parent.is_none()
                })
                .map(|row| RunEventRange {
                    head,
                    status: row.status,
                    first_event_seq: row.first_event_seq,
                    last_event_seq: row.last_event_seq,
                }))
        })
    }

    /// Check the exact run first, then the first run of this agent in this
    /// conversation. Standalone operations never borrow a conversation binding.
    /// A caller must verify the requester, input and live access before replay.
    /// Archived and deleted conversations fail with their respective K5 errors.
    /// The default uses the store's own filtered reads and may observe races.
    fn run_admission<'a>(
        &'a self,
        run: &'a RunRef,
        agent: &'a AgentKey,
    ) -> StoreFuture<'a, RunAdmission> {
        Box::pin(async move {
            agent.validate()?;
            if run.scope.conversation_id().is_some()
                && let Some(thread) = self.thread(&run.scope).await?
            {
                if thread.deleted_at.is_some() {
                    return Err(Error::new(
                        crate::ErrorCode::ThreadDeleted,
                        "thread is deleted",
                    ));
                }
                if thread.archived_at.is_some() {
                    return Err(Error::new(
                        crate::ErrorCode::ThreadArchived,
                        "thread is archived",
                    ));
                }
            }
            if let Some(existing) = self.run(run).await? {
                return Ok(RunAdmission::Existing {
                    agent: existing.agent,
                    requested_by: existing.requested_by,
                });
            }
            if run.scope.conversation_id().is_some()
                && let Some(first) = self
                    .runs(&RunQuery::new(&run.scope).agent(agent).limit(1))
                    .await?
                    .into_iter()
                    .next()
            {
                return Ok(RunAdmission::First {
                    requested_by: first.requested_by,
                    agent_instance: first.request.agent_instance,
                });
            }
            Ok(RunAdmission::Vacant)
        })
    }

    /// Read exact, distinct scopes and run IDs, together with their blocking
    /// questions. Missing runs are omitted. Never settles or creates a run.
    fn progress_rows<'a>(
        &'a self,
        runs: &'a [RunRef],
    ) -> StoreFuture<'a, Vec<(RunRecord, Vec<QuestionRecord>)>> {
        Box::pin(async move {
            let mut rows = Vec::new();
            for run in runs {
                if let Some(row) = self.run(run).await? {
                    let query = QuestionQuery::new(&run.scope)
                        .run(&run.run_id)
                        .blocking(true);
                    rows.push((row, self.questions(&query).await?));
                }
            }
            Ok(rows)
        })
    }

    /// A thread's runs that match the query.
    ///
    /// - **RD3.** `runs` returns rows in the order they were made; with
    ///   `highest_input_first`, by `input_through_seq` from the highest (ties: the newer made
    ///   first). `created_before` keeps the runs made strictly before its time. `limit` takes
    ///   the first rows of that order.
    fn runs<'a>(&'a self, query: &'a RunQuery) -> StoreFuture<'a, Vec<RunRecord>>;

    /// Run-to-input associations for dispatches in a model's message window. Include
    /// every step and continuation. Stores can supply just the keys instead of snapshots.
    fn dispatch_links<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        inputs: &'a [MessageId],
    ) -> StoreFuture<'a, Vec<(RunId, MessageId)>> {
        Box::pin(async move {
            let wanted: std::collections::HashSet<_> = inputs.iter().collect();
            Ok(self
                .runs(&RunQuery::new(scope))
                .await?
                .into_iter()
                .filter_map(|run| {
                    let id = run.request.dispatch_id?;
                    wanted.contains(&id).then_some((run.run_id, id))
                })
                .collect())
        })
    }

    /// The open caller questions and event boundary captured atomically with a wire request.
    /// An older receipt or a store without this read keeps the original execution replay.
    fn response_boundary<'a>(
        &'a self,
        _scope: &'a ExecutionScope,
        _request: &'a RunId,
    ) -> StoreFuture<'a, Option<ResponseBoundary>> {
        Box::pin(async { Ok(None) })
    }

    /// The earliest run of this agent in this scope that continues `asking` (RD3).
    /// Only this run announces the sub-agents' results. Later readers of a non-blocking
    /// reply can have the same `continues` value. Backends can look up the key directly.
    fn first_continuation<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        agent: &'a AgentKey,
        asking: &'a RunId,
    ) -> StoreFuture<'a, Option<RunId>> {
        Box::pin(async move {
            asking.validate()?;
            Ok(self
                .runs(&RunQuery::new(scope).agent(agent))
                .await?
                .into_iter()
                .find(|run| run.continues.as_ref() == Some(asking))
                .map(|run| run.run_id))
        })
    }

    /// Whether [`Self::messages`] always applies [`MessageQuery::public_id_hint`]
    /// before limiting rows. Only then does an empty result establish that
    /// there is no matching public message anywhere in the requested range.
    /// Wrappers that discard the hint should keep the default.
    fn supports_public_id_hint(&self) -> bool {
        false
    }

    /// A thread's messages that match the query.
    ///
    /// - **RD1.** `messages` returns rows in `seq` order. An assistant message read back has
    ///   its `tool_calls` filled from the call rows in ordinal order, with `toolset` from
    ///   [`split_toolset_tool`](crate::split_toolset_tool) for `runs_on = toolset` and
    ///   the recorded connection ID, owner ID and destination when present.
    /// - **RD7.** With `roles` given, `messages` returns only messages of those roles, still in
    ///   `seq` order.
    fn messages<'a>(&'a self, query: &'a MessageQuery) -> StoreFuture<'a, Vec<StoredMessage>>;

    /// Inspect one source position per conversation in input order, preserving repeats.
    /// Filter out agent-only messages and assistant calls, even if the latter have
    /// visible progress text. Do not look further back when this leaves an empty slot.
    /// Wrappers may rely on the default to respect their own thread and message reads.
    /// Callers check tombstones through [`Self::thread_heads`] after collecting all slots.
    fn message_tails<'a>(
        &'a self,
        threads: &'a [crate::ThreadId],
    ) -> StoreFuture<'a, Vec<MessageTail>> {
        Box::pin(async move {
            if threads.len() > MAX_OUTPUT_PAGE_SCAN as usize {
                return Err(Error::invalid_argument("at most 100 threads per read"));
            }
            let mut rows = Vec::with_capacity(threads.len());
            for thread in threads {
                thread.validate()?;
                let record = self.thread(&ExecutionScope::from(thread)).await?;
                let head = record
                    .filter(|r| r.deleted_at.is_none())
                    .map_or(0, |r| r.last_message_seq);
                let message = if head == 0 {
                    None
                } else {
                    let mut page = self.messages(&MessageTail::query(thread, head)).await?;
                    if page.len() > 1 {
                        return Err(Error::store("unexpected message tail count"));
                    }
                    page.pop()
                        .filter(|m| m.for_agent.is_none() && m.tool_calls.is_empty())
                };
                rows.push(MessageTail {
                    thread: thread.clone(),
                    head,
                    message,
                });
            }
            Ok(rows)
        })
    }

    /// Exact public message reads in input order, including repeats and misses.
    /// Preserve the same projection, visibility and tool calls as [`Self::messages`].
    /// The default reads through the wrapper, even when it filters an entire page.
    /// The runtime checks all thread tombstones after this read.
    fn public_messages<'a>(
        &'a self,
        keys: &'a [(crate::ThreadId, MessageId)],
    ) -> StoreFuture<'a, Vec<Option<StoredMessage>>> {
        Box::pin(async move {
            if keys.len() > MAX_OUTPUT_PAGE_SCAN as usize {
                return Err(Error::invalid_argument("at most 100 message keys per read"));
            }
            let mut rows = Vec::with_capacity(keys.len());
            for (thread, id) in keys {
                rows.push(queries::public_message(self, thread, id).await?);
            }
            Ok(rows)
        })
    }

    /// A thread's tool calls that match the query.
    ///
    /// - **RD2.** `tool_calls` returns rows in `(message_seq, ordinal)` order.
    /// - **RD10.** With `ids` `None`, `tool_calls` reads any call of the thread; with
    ///   `Some(list)`, only those calls, and an empty list matches nothing.
    fn tool_calls<'a>(&'a self, query: &'a ToolCallQuery) -> StoreFuture<'a, Vec<ToolCallRecord>>;

    /// A thread's questions that match the query.
    ///
    /// - **RD3.** `questions` returns rows in the order they were made.
    /// - **RD10.** With `ids` `None`, `questions` reads any question of the thread; with
    ///   `Some(list)`, only those questions, and an empty list matches nothing.
    fn questions<'a>(&'a self, query: &'a QuestionQuery) -> StoreFuture<'a, Vec<QuestionRecord>>;

    /// Ordered candidates for a responder's inbox. The returned ordinal is a
    /// store-local tie breaker, never a question ID or an authorization token.
    /// Consult current owners, parent links and open scopes before applying
    /// the page bound. The engine checks delegation state and visibility.
    fn question_candidates<'a>(
        &'a self,
        _query: &'a QuestionSearch,
    ) -> StoreFuture<'a, QuestionBatch> {
        Box::pin(async {
            Err(Error::invalid_argument(
                "the store does not support question search",
            ))
        })
    }

    /// Repeat question selection after a policy check. A store may replace
    /// unchanged active teams with their root keys in the second return value.
    /// Confirm the exact root, conversation and revision from `known` in the
    /// same read. Omit missing or inactive roots from both collections.
    /// The default respects any projections applied by `question_candidates`.
    fn recheck_questions<'a>(
        &'a self,
        query: &'a QuestionSearch,
        _known: &'a BTreeMap<String, (crate::ThreadId, u64)>,
    ) -> StoreFuture<'a, (QuestionBatch, Vec<String>)> {
        Box::pin(async move { Ok((self.question_candidates(query).await?, Vec::new())) })
    }

    /// Read only private blocking tool questions from journals linked to this
    /// conversation. Verify the stored parent link as well as the question origin.
    /// With no IDs return pending questions. With IDs return matching questions
    /// including closed ones, so a redelivery can be distinguished from a new answer.
    /// The engine checks visibility and expiration before presenting a card.
    fn delegated_questions<'a>(
        &'a self,
        _thread: &'a crate::ThreadId,
        _ids: &'a [QuestionId],
    ) -> StoreFuture<'a, Vec<QuestionRecord>> {
        Box::pin(async {
            Err(Error::invalid_argument(
                "the store does not support delegated approvals",
            ))
        })
    }

    /// The latest compaction summary of the agent in the thread.
    ///
    /// - **RD6.** `latest_compaction` is the one with the highest `through_seq`.
    fn latest_compaction<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        agent: &'a AgentKey,
    ) -> StoreFuture<'a, Option<CompactionRecord>>;

    /// A run's model calls, in order.
    fn model_calls<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Vec<ModelCallRecord>>;

    /// Events with `after_seq < seq <= through_seq` (or to the end), in order, at most
    /// `limit`.
    fn events<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        after_seq: u64,
        through_seq: Option<u64>,
        limit: u32,
    ) -> StoreFuture<'a, Vec<StoredEvent>>;

    /// A contiguous prefix with a payload byte budget. One larger first event is allowed
    /// so the cursor always advances. A short page can have a successor.
    fn event_page<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        after_seq: u64,
        through_seq: Option<u64>,
        limit: u32,
        byte_limit: usize,
    ) -> StoreFuture<'a, Vec<StoredEvent>> {
        Box::pin(async move {
            let rows = self.events(scope, after_seq, through_seq, limit).await?;
            let mut bytes = 0_usize;
            Ok(rows
                .into_iter()
                .enumerate()
                .take_while(|(i, row)| {
                    bytes = bytes.saturating_add(row.payload.to_string().len());
                    *i == 0 || bytes <= byte_limit
                })
                .map(|(_, row)| row)
                .collect())
        })
    }

    /// Newest first: the summaries of succeeded runs of the query's agent in named
    /// conversations. The query must pass [`RunSummaryQuery::validate`].
    ///
    /// - **RD9.** With `threads` `None`, `run_summaries` reads runs of any conversation.
    ///   With `Some(list)` it reads only runs of the named conversations in the list. An
    ///   empty list matches nothing. Exclude deleted conversations before applying
    ///   the limit. Archived conversations remain readable.
    fn run_summaries<'a>(&'a self, query: &'a RunSummaryQuery) -> StoreFuture<'a, Vec<RunSummary>>;
}

/// What a runtime can be given as its store: a store, or a shared one (`Arc<S>`,
/// `Arc<dyn Store>`) when the application chooses its store at run time.
pub trait IntoStore {
    /// The store, shared.
    fn into_store(self) -> Arc<dyn Store>;
}

impl<S: Store> IntoStore for S {
    fn into_store(self) -> Arc<dyn Store> {
        Arc::new(self)
    }
}

impl<S: Store> IntoStore for Arc<S> {
    fn into_store(self) -> Arc<dyn Store> {
        self
    }
}

impl IntoStore for Arc<dyn Store> {
    fn into_store(self) -> Arc<dyn Store> {
        self
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::agent::{AgentResolver, ContextSource, RunFinishedHandler};
    use crate::event::EventTranslator;
    use crate::message::Role;
    use crate::model::ModelProvider;
    use crate::tool::ToolHost;
    use crate::toolset::Toolset;

    /// Every value of an enum, its SQL spelling and its parse: the literal list must be the
    /// ENUM of `0001_init.sql`, in order, and `parse(as_str(x)) == x`.
    fn spelled<T: Copy + PartialEq + std::fmt::Debug>(
        all: &[T],
        as_str: fn(T) -> &'static str,
        parse: fn(&str) -> Option<T>,
        schema: &[&str],
    ) {
        let spelled: Vec<&str> = all.iter().map(|&value| as_str(value)).collect();
        assert_eq!(spelled, schema);
        for &value in all {
            assert_eq!(parse(as_str(value)), Some(value));
        }
        assert_eq!(parse("not-a-value"), None);
    }

    const RUN_STATUSES: [RunStatus; 7] = [
        RunStatus::Queued,
        RunStatus::Running,
        RunStatus::Interrupted,
        RunStatus::Succeeded,
        RunStatus::Failed,
        RunStatus::Cancelled,
        RunStatus::Merged,
    ];

    const TOOL_CALL_STATUSES: [ToolCallStatus; 13] = [
        ToolCallStatus::Pending,
        ToolCallStatus::AwaitingApproval,
        ToolCallStatus::AwaitingClient,
        ToolCallStatus::Approved,
        ToolCallStatus::Running,
        ToolCallStatus::Succeeded,
        ToolCallStatus::Failed,
        ToolCallStatus::Rejected,
        ToolCallStatus::Denied,
        ToolCallStatus::Cancelled,
        ToolCallStatus::Expired,
        ToolCallStatus::Unknown,
        ToolCallStatus::AwaitingSubagent,
    ];

    const QUESTION_KINDS: [QuestionKind; 5] = [
        QuestionKind::Approval,
        QuestionKind::Input,
        QuestionKind::ClientTool,
        QuestionKind::Retry,
        QuestionKind::Subagent,
    ];

    const QUESTION_STATUSES: [QuestionStatus; 4] = [
        QuestionStatus::Pending,
        QuestionStatus::Answered,
        QuestionStatus::Cancelled,
        QuestionStatus::Expired,
    ];

    const ROLES: [Role; 7] = [
        Role::System,
        Role::Developer,
        Role::User,
        Role::Assistant,
        Role::Tool,
        Role::Reasoning,
        Role::Activity,
    ];

    // Each literal list is copied from the ENUM of `0001_init.sql`, in its order, with the
    // values `0008_subagents.sql` appends.
    #[test]
    fn sql_enums_are_spelled_as_in_the_schema() {
        spelled(
            &RUN_STATUSES,
            RunStatus::as_str,
            RunStatus::parse,
            &[
                "queued",
                "running",
                "interrupted",
                "succeeded",
                "failed",
                "cancelled",
                "merged",
            ],
        );
        spelled(
            &TOOL_CALL_STATUSES,
            ToolCallStatus::as_str,
            ToolCallStatus::parse,
            &[
                "pending",
                "awaiting_approval",
                "awaiting_client",
                "approved",
                "running",
                "succeeded",
                "failed",
                "rejected",
                "denied",
                "cancelled",
                "expired",
                "unknown",
                "awaiting_subagent",
            ],
        );
        spelled(
            &[RunsOn::Server, RunsOn::Client, RunsOn::Toolset],
            RunsOn::as_str,
            RunsOn::parse,
            &["server", "client", "toolset"],
        );
        spelled(
            &[AllowedBy::Gate, AllowedBy::Approval, AllowedBy::Grant],
            AllowedBy::as_str,
            AllowedBy::parse,
            &["gate", "approval", "grant"],
        );
        spelled(
            &QUESTION_KINDS,
            QuestionKind::as_str,
            QuestionKind::parse,
            &["approval", "input", "client_tool", "retry", "subagent"],
        );
        spelled(
            &QUESTION_STATUSES,
            QuestionStatus::as_str,
            QuestionStatus::parse,
            &["pending", "answered", "cancelled", "expired"],
        );
        spelled(
            &ROLES,
            Role::as_str,
            Role::parse,
            &[
                "system",
                "developer",
                "user",
                "assistant",
                "tool",
                "reasoning",
                "activity",
            ],
        );
        spelled(
            &[
                ModelCallPurpose::Step,
                ModelCallPurpose::Compaction,
                ModelCallPurpose::RunSummary,
            ],
            ModelCallPurpose::as_str,
            ModelCallPurpose::parse,
            &["step", "compaction", "run_summary"],
        );
    }

    #[test]
    fn serde_spells_sql_enums_as_the_schema_does() {
        assert_eq!(serde_json::to_value(RunStatus::Merged).unwrap(), "merged");
        assert_eq!(
            serde_json::to_value(ToolCallStatus::AwaitingApproval).unwrap(),
            "awaiting_approval"
        );
        assert_eq!(
            serde_json::to_value(QuestionKind::ClientTool).unwrap(),
            "client_tool"
        );
        assert_eq!(
            serde_json::to_value(ModelCallPurpose::RunSummary).unwrap(),
            "run_summary"
        );
    }

    #[test]
    fn run_totals_round_trip_through_json_in_their_stored_shape() {
        let legacy = serde_json::json!({
            "steps": 3,
            "usage": {
                "input_tokens": 10,
                "output_tokens": 5,
                "reasoning_tokens": 2,
                "cached_tokens": 1,
            },
        });
        let totals: RunTotals = serde_json::from_value(legacy).unwrap();
        assert_eq!(totals.steps, 3);
        let usage = totals.usage;
        assert_eq!((usage.input_tokens, usage.output_tokens), (10, 5));
        assert_eq!((usage.reasoning_tokens, usage.cached_tokens), (2, 1));
        assert_eq!(usage.source, crate::model::UsageSource::Unknown);
        assert_eq!((usage.cache_read(), usage.cache_write()), (None, None));
        let json = serde_json::to_value(totals).unwrap();
        assert_eq!(serde_json::from_value::<RunTotals>(json).unwrap(), totals);
    }

    #[test]
    fn fenced_gives_the_value_of_an_applied_write_only() {
        assert_eq!(Fenced::Applied(7).applied(), Some(7));
        assert!(Fenced::Applied(7).is_applied());
        for other in [
            Fenced::<u8>::AlreadyApplied,
            Fenced::Lost,
            Fenced::OutOfStep,
        ] {
            assert!(!other.is_applied());
            assert_eq!(other.applied(), None);
        }
    }

    #[test]
    fn fenced_map_changes_only_an_applied_value() {
        assert_eq!(Fenced::Applied(2).map(|n| n * 10), Fenced::Applied(20));
        assert_eq!(
            Fenced::<u8>::AlreadyApplied.map(|n| n * 10),
            Fenced::AlreadyApplied
        );
        assert_eq!(Fenced::<u8>::Lost.map(|n| n * 10), Fenced::Lost);
        assert_eq!(Fenced::<u8>::OutOfStep.map(|n| n * 10), Fenced::OutOfStep);
    }

    #[test]
    fn a_query_made_with_new_filters_nothing() {
        let thread = ExecutionScope::from("t-1");
        let messages = MessageQuery::new(&thread);
        assert_eq!(
            messages,
            MessageQuery {
                scope: thread.clone(),
                after_seq: 0,
                through_seq: None,
                run: None,
                roles: Vec::new(),
                context_for: None,
                visible_only: false,
                public_id_hint: None,
                limit: None,
            }
        );
        let calls = ToolCallQuery::new("t-1");
        assert_eq!(calls.ids, None);
        assert!(calls.statuses.is_empty() && !calls.without_result);
        assert_eq!((calls.run, calls.agent), (None, None));
        let questions = QuestionQuery::new("t-1");
        assert_eq!(questions.ids, None);
        assert_eq!(
            (
                questions.status,
                questions.agent,
                questions.tool_call,
                questions.blocking
            ),
            (None, None, None, None)
        );
        let runs = RunQuery::new(&thread);
        assert_eq!(runs.scope, thread);
        assert!(runs.statuses.is_empty() && runs.agent.is_none() && runs.limit.is_none());
    }

    #[test]
    fn a_thread_input_and_a_finish_start_empty() {
        let input = ThreadInput::new("t-1");
        assert_eq!(input.scope, ExecutionScope::from("t-1"));
        assert_eq!(input.by, None);
        assert!(
            input.answers.is_empty() && input.tool_results.is_empty() && input.messages.is_empty()
        );
        assert_eq!(input.closed, ClosedQuestions::Fail);
        assert_eq!(input.client_tool_timeout, Duration::from_mins(1));
        assert_eq!(input.client_tools, None);
        let finish = RunFinish::new(RunStatus::Succeeded);
        assert_eq!(finish.status, RunStatus::Succeeded);
        assert_eq!(finish.error, None);
        assert!(
            finish.events.is_empty() && finish.messages.is_empty() && finish.observers.is_empty()
        );
        assert_eq!(finish.totals, RunTotals::default());
        assert_eq!(finish.observer_hold, Duration::ZERO);
        assert_eq!(finish.client_tool_timeout, Duration::from_mins(1));
        assert_eq!(InputOutcome::default().last_message_seq, 0);
        assert_eq!(CancelOutcome::default().requested, Vec::<RunRef>::new());
    }

    #[test]
    fn fence_next_raises_write_seq_only() {
        let fence = Fence {
            attempt: 3,
            write_seq: 7,
        };
        assert_eq!(
            fence.next(),
            Fence {
                attempt: 3,
                write_seq: 8,
            }
        );
    }

    #[test]
    fn a_clock_offset_is_shared_by_its_clones() {
        let offset = ClockOffset::new();
        let clone = offset.clone();
        assert_eq!(offset.micros(), 0);
        clone.advance(Duration::from_secs(16));
        assert_eq!(offset.micros(), 16_000_000);
        offset.advance(Duration::from_millis(1));
        assert_eq!(clone.micros(), 16_001_000);
    }

    fn question(kind: QuestionKind, blocking: bool) -> QuestionRecord {
        QuestionRecord {
            scope: "t-1".into(),
            question_id: "call-1".into(),
            run_id: "r-1".into(),
            agent: "assistant".into(),
            kind,
            blocking,
            gates_call: kind == QuestionKind::Approval,
            tool_call_id: Some("call-1".into()),
            body: QuestionBody {
                agent_instance: None,
                message: "메일을 보낸다: team@example.com".into(),
                origin: crate::CallOrigin::default(),
                choices: vec!["예".into(), "아니오".into()],
                response_schema: Some(serde_json::json!({ "type": "string" })),
                tool: Some("send_mail".into()),
                arguments: Some(r#"{"to":"team@example.com"}"#.into()),
                requested_by: Some(Author::user("1").name("민수")),
                toolset: Some("mail".into()),
                account: Some("team@example.com".into()),
                account_owner: Some(Author::user("2")),
                target: None,
                remember: None,
                authorization_fingerprint: None,
                subagent: None,
            },
            status: QuestionStatus::Pending,
            answer: None,
            answered_by: None,
            answered_at: None,
            answer_message_seq: None,
            read_by: None,
            expires_at: Some(UtcDateTime::now()),
            created_at: UtcDateTime::now(),
        }
    }

    #[test]
    fn an_interrupt_is_a_blocking_approval_input_or_retry() {
        assert!(question(QuestionKind::Approval, true).is_interrupt());
        assert!(question(QuestionKind::Input, true).is_interrupt());
        assert!(question(QuestionKind::Retry, true).is_interrupt());
        assert!(!question(QuestionKind::ClientTool, true).is_interrupt());
        assert!(!question(QuestionKind::Subagent, true).is_interrupt());
        assert!(!question(QuestionKind::Input, false).is_interrupt());
    }

    #[test]
    fn a_question_record_becomes_a_pending_question() {
        let record = question(QuestionKind::Approval, true);
        let pending = record.to_pending();
        assert_eq!(pending.id, record.question_id);
        assert_eq!(pending.kind, QuestionKind::Approval);
        assert!(pending.blocking && pending.gates_call);
        assert_eq!(pending.agent, record.agent);
        assert_eq!(pending.run_id, record.run_id);
        assert_eq!(
            pending.requested_by.as_ref().unwrap().display_name(),
            Some("민수")
        );
        assert_eq!(pending.message, record.body.message);
        assert_eq!(pending.choices, record.body.choices);
        assert_eq!(pending.response_schema, record.body.response_schema);
        assert_eq!(pending.tool.as_deref(), Some("send_mail"));
        assert_eq!(pending.arguments, record.body.arguments);
        assert_eq!(pending.tool_call_id, record.tool_call_id);
        assert_eq!(pending.toolset.as_deref(), Some("mail"));
        assert_eq!(pending.account.as_deref(), Some("team@example.com"));
        assert_eq!(pending.account_owner, Some(Author::user("2")));
        assert_eq!(pending.expires_at, record.expires_at);
    }

    #[test]
    fn a_run_record_gives_its_ref_and_fence() {
        let now = UtcDateTime::now();
        let record = RunRecord {
            scope: "t-1".into(),
            run_id: "r-1".into(),
            agent: "assistant".into(),
            status: RunStatus::Running,
            requested_by: None,
            continues: None,
            starts_after: None,
            merged_into: None,
            model: None,
            request: StoredRunRequest::default(),
            agent_snapshot: None,
            input_through_seq: 0,
            summary: None,
            first_event_seq: Some(1),
            last_event_seq: None,
            totals: None,
            error: None,
            lease_owner: Some("pod-1".into()),
            attempt: 2,
            failed_attempts: 1,
            lease_handed_over: false,
            lease_until: Some(now),
            write_seq: 5,
            cancel_requested_at: None,
            created_at: now,
            started_at: Some(now),
            finished_at: None,
        };
        assert_eq!(
            record.run_ref(),
            RunRef {
                scope: "t-1".into(),
                run_id: "r-1".into(),
            }
        );
        assert_eq!(
            record.fence(),
            Fence {
                attempt: 2,
                write_seq: 5,
            }
        );
        let mut refs = HashSet::new();
        refs.insert(record.run_ref());
        assert!(refs.contains(&record.run_ref()));
    }

    #[test]
    fn a_shared_store_can_be_given_as_the_store() {
        // An application that chooses its store at run time hands over `Arc<dyn Store>`.
        fn is_into_store<S: IntoStore>() {}
        is_into_store::<Arc<dyn Store>>();
    }

    #[test]
    fn the_traits_are_object_safe() {
        // Each line compiles only if the trait can be a trait object.
        let _: Option<&dyn Store> = None;
        let _: Option<Arc<dyn Toolset>> = None;
        let _: Option<&dyn AgentResolver> = None;
        let _: Option<&dyn ContextSource> = None;
        let _: Option<&dyn RunFinishedHandler> = None;
        let _: Option<&dyn EventTranslator> = None;
        let _: Option<&dyn ModelProvider> = None;
        let _: Option<&dyn ToolHost> = None;
        // A plan is a plain closure.
        let plan = |_: &crate::event::ThreadMoment| Vec::new();
        let _: EventPlan<'_> = &plan;
    }

    #[test]
    fn a_run_ref_built_with_new_equals_the_literal() {
        assert_eq!(
            RunRef::new("t-1", "r-1"),
            RunRef {
                scope: ExecutionScope::from("t-1"),
                run_id: RunId::from("r-1"),
            }
        );
    }

    #[test]
    fn queries_built_with_setters_equal_the_literal() {
        assert_eq!(
            MessageQuery::new("t-1")
                .after_seq(3)
                .through_seq(9)
                .run("r-1")
                .roles([Role::User, Role::Assistant])
                .visible_only()
                .limit(20),
            MessageQuery {
                scope: ExecutionScope::from("t-1"),
                after_seq: 3,
                through_seq: Some(9),
                run: Some(RunId::from("r-1")),
                roles: vec![Role::User, Role::Assistant],
                context_for: None,
                visible_only: true,
                public_id_hint: None,
                limit: Some(20),
            }
        );
        assert_eq!(
            ToolCallQuery::new("t-1")
                .ids(["c-1"])
                .run("r-1")
                .agent("assistant")
                .statuses([ToolCallStatus::Pending])
                .without_result(),
            ToolCallQuery {
                scope: ExecutionScope::from("t-1"),
                ids: Some(vec![ToolCallId::from("c-1")]),
                run: Some(RunId::from("r-1")),
                agent: Some(AgentKey::from("assistant")),
                statuses: vec![ToolCallStatus::Pending],
                without_result: true,
            }
        );
        assert_eq!(
            ToolCallQuery::new("t-1").ids(Vec::<ToolCallId>::new()).ids,
            Some(Vec::new())
        );
        assert_eq!(
            QuestionQuery::new("t-1")
                .ids(["q-1"])
                .status(QuestionStatus::Pending)
                .agent("assistant")
                .tool_call("c-1")
                .blocking(true)
                .kind(QuestionKind::Subagent)
                .run("r-1"),
            QuestionQuery {
                scope: ExecutionScope::from("t-1"),
                ids: Some(vec![QuestionId::from("q-1")]),
                status: Some(QuestionStatus::Pending),
                agent: Some(AgentKey::from("assistant")),
                tool_call: Some(ToolCallId::from("c-1")),
                blocking: Some(true),
                kind: Some(QuestionKind::Subagent),
                run: Some(RunId::from("r-1")),
            }
        );
        assert_eq!(
            QuestionQuery::new("t-1").ids(Vec::<QuestionId>::new()).ids,
            Some(Vec::new())
        );
        let before = UtcDateTime::from_unix_timestamp(1_800_000_000).unwrap();
        let latest = RunQuery::new("t-1")
            .created_before(before)
            .highest_input_first()
            .limit(1);
        assert_eq!(
            (
                latest.created_before,
                latest.highest_input_first,
                latest.limit
            ),
            (Some(before), true, Some(1))
        );
        assert_eq!(
            RunQuery::new("t-1")
                .agent("assistant")
                .statuses([RunStatus::Queued])
                .limit(5),
            RunQuery {
                scope: ExecutionScope::from("t-1"),
                agent: Some(AgentKey::from("assistant")),
                statuses: vec![RunStatus::Queued],
                created_before: None,
                highest_input_first: false,
                limit: Some(5),
            }
        );
    }

    #[test]
    fn a_thread_input_built_with_setters_equals_the_literal() {
        let answer = Answer::approve("q-1");
        let result = ClientToolResult::new("c-1", "done");
        let message = Message::user("고마워요");
        let delegated = SubagentResult {
            tool_call_id: "c-2".into(),
            status: ToolCallStatus::Succeeded,
            message: Message::tool("c-2", "found"),
            error: None,
        };
        let tool = ToolSpec::builder("open_project")
            .description("Open a project.")
            .parameters(serde_json::json!({}))
            .build();
        assert_eq!(
            ThreadInput::new("t-1")
                .by(Author::user("1"))
                .answers([answer.clone()])
                .tool_results([result.clone()])
                .subagent_results([delegated.clone()])
                .messages([message.clone()])
                .closed(ClosedQuestions::Skip)
                .client_tool_timeout(Duration::from_secs(30))
                .client_tools([tool.clone()]),
            ThreadInput {
                delegated: None,
                submission: None,
                response_options: None,
                scope: ExecutionScope::from("t-1"),
                by: Some(Author::user("1")),
                answers: vec![answer],
                tool_results: vec![result],
                subagent_results: vec![delegated],
                messages: vec![message],
                question_messages: BTreeMap::new(),
                closed: ClosedQuestions::Skip,
                client_tool_timeout: Duration::from_secs(30),
                client_tools: Some(vec![tool]),
            }
        );
        assert_eq!(
            ThreadInput::new("t-1")
                .client_tools(Vec::<ToolSpec>::new())
                .client_tools,
            Some(Vec::new())
        );
    }
}
