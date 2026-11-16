//! The store: what the engine and the output part need kept, as one trait with its records
//! (storage.md "트랜잭션과 규칙"; runtime.md "담당과 인계"; review.md 4).
//!
//! `MemoryStore` and `MysqlStore` (crate `stonetread-store`) implement [`Store`] and keep the
//! same contract. Each statement of the contract has an id (T1, R3, W2, ..) and is written on
//! the method it governs; the contract tests of phase 2 cite them.
//!
//! # Rules of the shape
//!
//! - One method is one transaction. A method that changes several things changes all of them
//!   or none. No caller ever needs two store calls to be atomic together.
//! - Identity is by the public ids: a thread by [`ThreadId`], a run by [`RunRef`] (a run id is
//!   unique within its thread only), a tool call by `(ThreadId, ToolCallId)`, a question by
//!   `(ThreadId, QuestionId)`. The BIGINT ids of the schema never leave a store.
//! - Deadlock (MySQL 1213) and lock wait timeout (1205) mean "do the transaction again": a
//!   store retries them itself, a bounded number of times, and never reports them as a lost
//!   run. Lock order inside a store: the thread row first, then run rows; a method that
//!   touches only run rows takes no thread row. (One order everywhere: two orders deadlock by
//!   construction.)
//! - A store never calls application code and never does anything slow inside a transaction.
//!   The one callback is [`EventPlan`], which is pure: it runs inside the transaction while
//!   the thread's row is locked, so it must be quick and must not call the store or wait on
//!   anything; a slow plan holds every writer of that thread.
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

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};

use crate::JsonObject;
use crate::agent::AgentSnapshot;
use crate::error::{Error, Result};
use crate::event::{EventDraft, EventPlan, StoredEvent};
use crate::grant::{Grant, GrantLookup, GrantQuery, NewGrant};
use crate::id::{AgentKey, Author, GrantId, MessageId, QuestionId, RunId, ThreadId, ToolCallId};
use crate::message::{Message, Role, StoredMessage};
use crate::model::{ToolSpec, Usage};
use crate::question::{
    Answer, ClientToolResult, PendingQuestion, PostedQuestion, QuestionBody, QuestionKind,
    QuestionStatus,
};
use crate::run::{RunStatus, RunSummary, RunSummaryQuery, StoredRunRequest};
use crate::tool::{AllowedBy, RunsOn, ToolCallStatus};

/// What a store method returns.
pub type StoreFuture<'a, T> = BoxFuture<'a, Result<T>>;

/// A run, by its thread and its id (a run id is unique within its thread only, K2).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RunRef {
    /// The thread.
    pub thread_id: ThreadId,
    /// The run.
    pub run_id: RunId,
}

impl RunRef {
    /// The run `run_id` of the thread `thread_id`.
    pub fn new(thread_id: impl Into<ThreadId>, run_id: impl Into<RunId>) -> Self {
        Self {
            thread_id: thread_id.into(),
            run_id: run_id.into(),
        }
    }
}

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
    pub thread_id: ThreadId,
    /// The last message sequence number handed out.
    pub last_message_seq: u64,
    /// The last event sequence number handed out.
    pub last_event_seq: u64,
    /// Events up to and including this one have been pruned.
    pub last_pruned_event_seq: u64,
    /// When the oldest event not pruned was written. `None` when there is none.
    pub oldest_event_at: Option<DateTime<Utc>>,
    /// The run in progress.
    pub running_run: Option<RunId>,
    /// The shared state as the last finished run left it.
    pub state: Option<serde_json::Value>,
    /// When it was archived.
    pub archived_at: Option<DateTime<Utc>>,
    /// When it was deleted.
    pub deleted_at: Option<DateTime<Utc>>,
    /// When it was made.
    pub created_at: DateTime<Utc>,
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

/// The part of a thread a tailer polls for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadHead {
    /// The thread.
    pub thread_id: ThreadId,
    /// The last event sequence number handed out.
    pub last_event_seq: u64,
    /// Events up to and including this one have been pruned.
    pub last_pruned_event_seq: u64,
    /// The run in progress.
    pub running_run: Option<RunId>,
    /// When it was deleted. A deleted thread's subscriptions end on the poll that sees it.
    pub deleted_at: Option<DateTime<Utc>>,
}

/// The three conditions of an idle thread, read at once (api.md "`until_idle`").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadActivity {
    /// A run is in progress.
    pub running: bool,
    /// A queued run could start now (O2, O3, O4, K5).
    pub startable: bool,
    /// A finished run of the thread has an observer row that was never tried and is not
    /// abandoned (V2).
    pub observers_untried: bool,
}

/// A run (`st_runs`).
#[derive(Debug, Clone, PartialEq)]
pub struct RunRecord {
    /// The thread.
    pub thread_id: ThreadId,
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
    pub lease_until: Option<DateTime<Utc>>,
    /// Raised by every write for the run.
    pub write_seq: u32,
    /// When a stop was asked for.
    pub cancel_requested_at: Option<DateTime<Utc>>,
    /// When it was asked for.
    pub created_at: DateTime<Utc>,
    /// When it started.
    pub started_at: Option<DateTime<Utc>>,
    /// When it finished.
    pub finished_at: Option<DateTime<Utc>>,
}

impl RunRecord {
    /// The run's reference.
    #[must_use]
    pub fn run_ref(&self) -> RunRef {
        RunRef {
            thread_id: self.thread_id.clone(),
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
    pub thread_id: ThreadId,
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
    /// The account it uses.
    pub account: Option<String>,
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
    pub created_at: DateTime<Utc>,
    /// When it started running.
    pub started_at: Option<DateTime<Utc>>,
    /// When it finished.
    pub finished_at: Option<DateTime<Utc>>,
}

/// A question (`st_questions`).
#[derive(Debug, Clone, PartialEq)]
pub struct QuestionRecord {
    /// The thread.
    pub thread_id: ThreadId,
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
    /// What is sent to the client.
    pub body: QuestionBody,
    /// Where it stands.
    pub status: QuestionStatus,
    /// The answer as `Answer::to_stored` wrote it; `Answer::from_stored` reads it back as it
    /// was given.
    pub answer: Option<serde_json::Value>,
    /// Who answered.
    pub answered_by: Option<Author>,
    /// When.
    pub answered_at: Option<DateTime<Utc>>,
    /// A question that did not wait: the person's message that carries the answer.
    pub answer_message_seq: Option<u64>,
    /// A question that did not wait: the run that read the answer.
    pub read_by: Option<RunId>,
    /// When it expires.
    pub expires_at: Option<DateTime<Utc>>,
    /// When it was asked.
    pub created_at: DateTime<Utc>,
}

impl QuestionRecord {
    /// The question as `snapshot().pending_questions` and `may_answer` see it.
    #[must_use]
    pub fn to_pending(&self) -> PendingQuestion {
        PendingQuestion {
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
            remember: self.body.remember.clone(),
            expires_at: self.expires_at,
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
    pub created_at: DateTime<Utc>,
}

/// Why a model was called, as SQL's `st_model_calls.purpose` spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
        match self {
            Self::Step => "step",
            Self::Compaction => "compaction",
            Self::RunSummary => "run_summary",
        }
    }

    /// The purpose spelled as [`as_str`](Self::as_str) spells it, or `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "step" => Self::Step,
            "compaction" => Self::Compaction,
            "run_summary" => Self::RunSummary,
            _ => return None,
        })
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
    pub created_at: DateTime<Utc>,
    /// When it finished.
    pub finished_at: Option<DateTime<Utc>>,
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
    pub thread_id: ThreadId,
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

/// What arrived from outside a run (`record_input`).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ThreadInput {
    /// The thread; made if it does not exist (K1).
    pub thread_id: ThreadId,
    /// Who sent it. `None` only for client tool results alone.
    pub by: Option<Author>,
    /// Answers to blocking questions (approval, input, retry).
    pub answers: Vec<Answer>,
    /// Client tools' results.
    pub tool_results: Vec<ClientToolResult>,
    /// People's messages. A message with `question_id` answers that question, one that did
    /// not wait.
    pub messages: Vec<Message>,
    /// What happens to an answer to a closed question.
    pub closed: ClosedQuestions,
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
    pub fn new(thread_id: impl Into<ThreadId>) -> Self {
        Self {
            thread_id: thread_id.into(),
            by: None,
            answers: Vec::new(),
            tool_results: Vec::new(),
            messages: Vec::new(),
            closed: ClosedQuestions::Fail,
            client_tool_timeout: DEFAULT_CLIENT_TOOL_TIMEOUT,
            client_tools: None,
        }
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

    /// People's messages; added to those given before.
    #[must_use]
    pub fn messages<I>(mut self, messages: I) -> Self
    where
        I: IntoIterator<Item = Message>,
    {
        self.messages.extend(messages);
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
    /// Results for calls that already had one, or no longer wait for the client (A6).
    pub ignored_tool_results: Vec<ToolCallId>,
    /// The runs chosen or made to carry on, or to read an answer; no duplicates.
    pub continued: Vec<RunRecord>,
    /// The thread's last message sequence number after the call.
    pub last_message_seq: u64,
}

// ---- stop and expiry ----

/// What to stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelTarget {
    /// One run.
    Run(RunRef),
    /// Every run of a thread.
    Thread(ThreadId),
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
    /// stop has been asked for is written as `Cancelled` (F1).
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

// ---- queries: filters inside one thread. `None` means any. A list of ids (`ids`) is a scope:
// `Some(list)` reads only those, and an empty list matches nothing (a scope never widens when it
// is empty). A list of attributes (`roles`, `statuses`) filters inside the thread: empty is any.
// ----

/// Which messages to read.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct MessageQuery {
    /// The thread.
    pub thread_id: ThreadId,
    /// After this message sequence number.
    pub after_seq: u64,
    /// Up to and including this one.
    pub through_seq: Option<u64>,
    /// Made by this run.
    pub run: Option<RunId>,
    /// Of these roles (RD7). Empty: any role (an attribute filter inside the thread).
    pub roles: Vec<Role>,
    /// Only those a person sees.
    pub visible_only: bool,
    /// At most this many.
    pub limit: Option<u32>,
}

impl MessageQuery {
    /// Every message of the thread: no filter set.
    pub fn new(thread_id: impl Into<ThreadId>) -> Self {
        Self {
            thread_id: thread_id.into(),
            after_seq: 0,
            through_seq: None,
            run: None,
            roles: Vec::new(),
            visible_only: false,
            limit: None,
        }
    }

    /// After this message sequence number.
    #[must_use]
    pub fn after_seq(mut self, seq: u64) -> Self {
        self.after_seq = seq;
        self
    }

    /// Up to and including this message sequence number.
    #[must_use]
    pub fn through_seq(mut self, seq: u64) -> Self {
        self.through_seq = Some(seq);
        self
    }

    /// Made by this run.
    #[must_use]
    pub fn run(mut self, run_id: impl Into<RunId>) -> Self {
        self.run = Some(run_id.into());
        self
    }

    /// Of these roles, added to those given before. Empty: any role.
    #[must_use]
    pub fn roles<I>(mut self, roles: I) -> Self
    where
        I: IntoIterator<Item = Role>,
    {
        self.roles.extend(roles);
        self
    }

    /// Only those a person sees.
    #[must_use]
    pub fn visible_only(mut self) -> Self {
        self.visible_only = true;
        self
    }

    /// At most this many.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }
}

/// Which tool calls to read.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct ToolCallQuery {
    /// The thread.
    pub thread_id: ThreadId,
    /// These calls only (RD10). `None`: any call of the thread. `Some(list)`: these, and an
    /// empty list matches nothing.
    pub ids: Option<Vec<ToolCallId>>,
    /// Made by this run.
    pub run: Option<RunId>,
    /// Made by this agent's runs.
    pub agent: Option<AgentKey>,
    /// In these statuses. Empty: any status (an attribute filter inside the thread).
    pub statuses: Vec<ToolCallStatus>,
    /// Only calls without a result.
    pub without_result: bool,
}

impl ToolCallQuery {
    /// Every tool call of the thread: no filter set.
    pub fn new(thread_id: impl Into<ThreadId>) -> Self {
        Self {
            thread_id: thread_id.into(),
            ids: None,
            run: None,
            agent: None,
            statuses: Vec::new(),
            without_result: false,
        }
    }

    /// These calls only; an empty list matches nothing. Always sets `Some`, adding to ids
    /// given before.
    #[must_use]
    pub fn ids<I, T>(mut self, ids: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: Into<ToolCallId>,
    {
        self.ids
            .get_or_insert_with(Vec::new)
            .extend(ids.into_iter().map(Into::into));
        self
    }

    /// Made by this run.
    #[must_use]
    pub fn run(mut self, run_id: impl Into<RunId>) -> Self {
        self.run = Some(run_id.into());
        self
    }

    /// Made by this agent's runs.
    #[must_use]
    pub fn agent(mut self, agent: impl Into<AgentKey>) -> Self {
        self.agent = Some(agent.into());
        self
    }

    /// In these statuses, added to those given before. Empty: any status.
    #[must_use]
    pub fn statuses<I>(mut self, statuses: I) -> Self
    where
        I: IntoIterator<Item = ToolCallStatus>,
    {
        self.statuses.extend(statuses);
        self
    }

    /// Only calls without a result.
    #[must_use]
    pub fn without_result(mut self) -> Self {
        self.without_result = true;
        self
    }
}

/// Which questions to read.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct QuestionQuery {
    /// The thread.
    pub thread_id: ThreadId,
    /// These questions only (RD10). `None`: any question of the thread. `Some(list)`: these,
    /// and an empty list matches nothing.
    pub ids: Option<Vec<QuestionId>>,
    /// In this status.
    pub status: Option<QuestionStatus>,
    /// Asked by this agent.
    pub agent: Option<AgentKey>,
    /// Of this call.
    pub tool_call: Option<ToolCallId>,
    /// Blocking or not.
    pub blocking: Option<bool>,
}

impl QuestionQuery {
    /// Every question of the thread: no filter set.
    pub fn new(thread_id: impl Into<ThreadId>) -> Self {
        Self {
            thread_id: thread_id.into(),
            ids: None,
            status: None,
            agent: None,
            tool_call: None,
            blocking: None,
        }
    }

    /// These questions only; an empty list matches nothing. Always sets `Some`, adding to ids
    /// given before.
    #[must_use]
    pub fn ids<I, T>(mut self, ids: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: Into<QuestionId>,
    {
        self.ids
            .get_or_insert_with(Vec::new)
            .extend(ids.into_iter().map(Into::into));
        self
    }

    /// In this status.
    #[must_use]
    pub fn status(mut self, status: QuestionStatus) -> Self {
        self.status = Some(status);
        self
    }

    /// Asked by this agent.
    #[must_use]
    pub fn agent(mut self, agent: impl Into<AgentKey>) -> Self {
        self.agent = Some(agent.into());
        self
    }

    /// Of this call.
    #[must_use]
    pub fn tool_call(mut self, tool_call_id: impl Into<ToolCallId>) -> Self {
        self.tool_call = Some(tool_call_id.into());
        self
    }

    /// Blocking or not.
    #[must_use]
    pub fn blocking(mut self, blocking: bool) -> Self {
        self.blocking = Some(blocking);
        self
    }
}

/// Which runs to read.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct RunQuery {
    /// The thread.
    pub thread_id: ThreadId,
    /// Of this agent.
    pub agent: Option<AgentKey>,
    /// In these statuses. Empty: any status (an attribute filter inside the thread).
    pub statuses: Vec<RunStatus>,
    /// At most this many.
    pub limit: Option<u32>,
}

impl RunQuery {
    /// Every run of the thread: no filter set.
    pub fn new(thread_id: impl Into<ThreadId>) -> Self {
        Self {
            thread_id: thread_id.into(),
            agent: None,
            statuses: Vec::new(),
            limit: None,
        }
    }

    /// Of this agent.
    #[must_use]
    pub fn agent(mut self, agent: impl Into<AgentKey>) -> Self {
        self.agent = Some(agent.into());
        self
    }

    /// In these statuses, added to those given before. Empty: any status.
    #[must_use]
    pub fn statuses<I>(mut self, statuses: I) -> Self
    where
        I: IntoIterator<Item = RunStatus>,
    {
        self.statuses.extend(statuses);
        self
    }

    /// At most this many.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = Some(limit);
        self
    }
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
///   again and the first body stays. The same id may be stored once for each of two agents.
/// - **K5.** An archived thread refuses `request_run` and starts no run (`THREAD_ARCHIVED`); a
///   deleted one `THREAD_DELETED`. `record_input` on either is refused the same way.
///   `conversation` of a deleted thread: `THREAD_DELETED`.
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
///   caller reads again what the method's doc says.
/// - **W3.** After a takeover the old owner's fence gets `Lost` and changes nothing; the new
///   owner's writes are `Applied`. A finished run gives `Lost`, except as W2 says for
///   `finish_run`.
/// - **W4.** Any other mismatch is `OutOfStep` and changes nothing.
/// - **W5.** A method without a fence (`request_run`, `record_input`, `cancel`,
///   `expire_question`, `queue_continuations`, `prune_events`, the grant and observer methods)
///   never changes a run's `write_seq`.
/// - **W7.** A fenced write for a run whose row is gone (its thread was purged) is `Lost`.
///   `start_run`, `take_over` and `cancel(Run)` of an unknown run: `RUN_NOT_FOUND`; for
///   `start_run` and `take_over` also when the thread is unknown.
pub trait Store: Send + Sync + 'static {
    // ---- clock ----

    /// The store's clock: the database's UTC time plus the store's [`ClockOffset`] (T1, T2).
    fn now(&self) -> StoreFuture<'_, DateTime<Utc>>;

    // ---- from outside a run: one transaction each, the thread row held, never fenced ----

    /// Storage.md's row 요청: stores a request's messages and its queued run. Starting it is
    /// the engine calling [`start_run`](Self::start_run) afterwards.
    ///
    /// - **R1.** A new request stores its messages and a `queued` run in one transaction.
    /// - **R2.** A request whose `run_id` exists in the thread returns that run (`Existing`)
    ///   and stores nothing, messages included.
    /// - **R3.** A thread has at most one queued run per agent and requester. A second request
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
    ///   reads back as it was given), who gave it and when.
    /// - **A4.** `remember` on an answer whose question offered nothing:
    ///   `REMEMBER_NOT_OFFERED`, nothing stored. A `RememberOffer` with an empty key is
    ///   nothing offered. `remember` is only taken with `Approve` on an `Approval` question.
    /// - **A5.** An approving answer with `remember` writes the grant in the same transaction:
    ///   agent = the asking agent; key and `any_requester` from the question's offer; account
    ///   = the call's (or none); requester = the asking run's, or anyone when offered; thread =
    ///   this one for `Remember::Thread`, every thread for `Always`; `granted_by` = the
    ///   answerer; `question_id`; `expires_at = now + offer.expires_in` when given. A live row
    ///   for the same five things is renewed, not duplicated (G3). A remembering answer with
    ///   `ThreadInput::by` none: `INVALID_ARGUMENT` (the grant needs who gave it).
    /// - **A6.** A client tool result: the question `answered`, with the stored answer
    ///   `Answer::reply(id, Value::Null).to_stored()` (the result is in the tool message and
    ///   the call row, not copied into the question); the call from `awaiting_client` to
    ///   `succeeded`; the result stored as a tool message with no author and no `run_id`, under
    ///   `ClientToolResult::message_id` when given, else under a generated id. A
    ///   `message_id` already stored in the thread while the call has no result:
    ///   `INVALID_ARGUMENT`, nothing stored (unlike K4). A result for a call that already has
    ///   one, or that no longer waits for the client, is listed in `ignored_tool_results` and
    ///   nothing of it is stored. A result naming a call that is not in the thread:
    ///   `TOOL_CALL_NOT_FOUND`, nothing stored.
    /// - **A7.** A message with `question_id` naming a pending non-blocking question answers
    ///   it: the question becomes `answered` with `answer_message_seq` and the stored answer
    ///   `Answer::reply(id, Value::String(text)).to_stored()`; who answered is the message's
    ///   author, or `ThreadInput::by` when it has none. Naming a closed, blocking or unknown
    ///   question, it is stored as an ordinary message.
    /// - **A8.** An `Answer` naming a non-blocking question: `INVALID_ARGUMENT` (the engine
    ///   turns such an answer into a message first). An `Answer` naming a `client_tool`
    ///   question: `INVALID_ARGUMENT` (its result comes as a `ClientToolResult`).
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
    ///   that carries the stopped step on: the queued run of the asking agent whose requester
    ///   is the asking run's; if there is none, a new queued run with `continues` = the asking
    ///   run, the asking run's requester and request (the requester's display name,
    ///   `StoredRunRequest::requested_by_name`, comes with it) with `client_tools: None`: the
    ///   engine resolves them when the run starts. The picked run gets `continues` (if it had
    ///   none) and loses `starts_after`. When the picked run's `continues` names a run that has
    ///   no owed step of its own (the queued run was made only to read an answer, C3), its
    ///   `continues` becomes the asking run; a queued run that already continues a stopped
    ///   step still owed keeps it (O3 keeps two such steps of one agent and requester from
    ///   existing at once). A run that was already queued keeps its own request as it is.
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
    ///   requester never reads it.
    /// - Also K1, K4, K5.
    fn record_input<'a>(
        &'a self,
        input: ThreadInput,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, InputOutcome>;

    /// Storage.md's row 중지.
    ///
    /// - **X1.** A stop is applied to a run like this: a running run gets
    ///   `cancel_requested_at`; a queued run becomes `cancelled`; a run in any other status
    ///   keeps it. In every case the run's pending questions (blocking or not) become
    ///   `cancelled` and its calls in `awaiting_approval`, `awaiting_client` or `approved`
    ///   become `cancelled`, and so does the call of every blocking question it closes,
    ///   whichever run made the call. A stop reaches the step: `cancel(Run(r))` is applied to
    ///   `r`, to the run `r` continues, and to every run that continues `r`, one level each way
    ///   and no further. So stopping a carrier cancels the asking run's approved calls and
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
    ///   on that kind of question: `awaiting_client` for `ClientTool`, `awaiting_approval` for
    ///   any other kind. Otherwise the call is left alone (the call of a question that does not
    ///   wait, among others). If the question `gates_call`, the run that carries on is picked
    ///   as in C1 (a new one inherits the asking run's request, `requested_by_name` included,
    ///   with `client_tools: None`) and returned.
    /// - **X3.** Closed questions are told through the `plan` (`news`: `Closed`), called only
    ///   when a question was closed (once per try of the transaction, its result used at most
    ///   once), and F5 applies.
    /// - Also K1, W5.
    fn expire_question<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        question_id: &'a QuestionId,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Option<ExpiredQuestion>>;

    /// Makes the run that carries on wherever one is owed and none exists (storage.md
    /// "주기적으로 찾는 것": the two "owed a run" finds, as one write per run made).
    ///
    /// - **C4.** `queue_continuations` applies C1 and C3 where a run is owed and none exists:
    ///   - A stopped step is owed a run: an agent with no pending blocking question that has
    ///     calls without a result in `approved`, `rejected`, `unknown` after a declined retry
    ///     (a call in `unknown` whose latest blocking question is a `retry` whose stored answer
    ///     is a `Reject`), or `expired` when the call's question `gates_call` (an approval or a
    ///     retry). With Q the asking run, it is owed only while no run in any status has
    ///     `continues` = Q, and the agent's queued run for Q's requester does not already carry
    ///     another step on; then C1 is applied (that queued run is picked, or a new one made,
    ///     with `client_tools: None`).
    ///     The sweep gives an asking run at most one carrier: a carrier that was cancelled,
    ///     failed or finished without writing the results is not replaced, and the agent's
    ///     next run reads those calls as calls without a result. `rejected`, `expired` and
    ///     declined-retry calls that a stop left without a result stay as they are. An expired
    ///     client tool call and an expired waiting `ask_user` are owed nothing: the agent's
    ///     next run reads them.
    ///   - An answered non-blocking question nobody read, whose asking run is over, is owed a
    ///     run only while, since the answer was given, the agent has had no run for the asking
    ///     run's requester: none queued or running now, and none whose `finished_at` is at or
    ///     after the question's `answered_at`; then C3 is applied (a new run stores
    ///     `client_tools: None`).
    ///   - Archived and deleted threads are skipped: no run starts there.
    /// - Also W5.
    fn queue_continuations(&self, limit: u32) -> StoreFuture<'_, Vec<RunRecord>>;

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
    ///   `NotStartable(ThreadBusy)`, whichever process asks.
    /// - **O3.** A run does not start while its agent has a pending blocking question in the
    ///   thread (`AgentWaitsForAnswer`); another agent's run starts.
    /// - **O4.** A run with `starts_after` does not start (`WaitsForRun`) while that run is
    ///   queued or running, or has a pending blocking question of any kind (approval, input,
    ///   client tool, retry) whatever its status. It may start once neither holds.
    /// - **O5.** A run with `continues` has no `starts_after`, always.
    /// - `start_run` answers with the first of these that holds, in this order: the run (or
    ///   its thread) does not exist (W7, `RUN_NOT_FOUND`); it is not queued (`NotQueued`); its
    ///   thread is archived or deleted (K5, `ThreadClosed`); O2 (`ThreadBusy`); O3
    ///   (`AgentWaitsForAnswer`); O4 (`WaitsForRun`).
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
    ///   agent and requester that has no `starts_after`, no picked skill and no `continues`.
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
    /// - **S3.** With `AllowedBy::Grant` the same statement requires the grant to be live (not
    ///   revoked, not expired); otherwise `GrantGone` and the call is left alone.
    /// - **S4.** With `retry`, `retries` goes from 0 to 1 in the same statement; a call whose
    ///   `retries` is already 1 is `RetryUsed` and is left alone.
    /// - **S6.** `account` is written by the first write that carries it and never changed
    ///   after.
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
    /// - **S6.** `account` is written by the first write that carries it and never changed
    ///   after.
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
    ///   An `Interrupted` finish of a run whose `cancel_requested_at` is set, as read in this
    ///   transaction, is written as `Cancelled`. Its `questions` are not stored. Each call a
    ///   dropped question names (`NewQuestion::tool_call`; the call is `pending` or `unknown`)
    ///   becomes `cancelled`. `error` and `summary` are not written. Everything else of the
    ///   finish is written as given. Any other finish is written as given. This is the one
    ///   case where the store writes a finish differently from what it was given; the plan's
    ///   `finished_status` and `RunFinished::run` show the status written.
    /// - **F2.** A new blocking question with a tool call moves that call to `awaiting_client`
    ///   (kind `ClientTool`) or `awaiting_approval` (any other kind), from `pending` or
    ///   `unknown`. A second question with the same id is refused (the whole finish fails).
    /// - **F3.** If the agent has an answered non-blocking question that no run has read,
    ///   and the finishing status is `succeeded`, `finish_run` queues the run that reads it
    ///   (C3) and returns it in `queued`. A run that ends `failed`, `cancelled` or
    ///   `interrupted` queues nothing: after `interrupted` the carrier reads the answer (P1),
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
    /// - **O9.** `startable_runs` lists a run only if O2, O3, O4 and K5 allow it; runs with
    ///   `continues` come first, then oldest first.
    fn startable_runs(&self, limit: u32) -> StoreFuture<'_, Vec<RunRef>>;

    /// Running runs whose lease passed more than `grace` ago (O6 checks again).
    fn expired_leases(&self, grace: Duration, limit: u32) -> StoreFuture<'_, Vec<RunRef>>;

    /// Pending questions whose `expires_at` has passed (X2 checks again).
    fn expired_questions(&self, limit: u32) -> StoreFuture<'_, Vec<(ThreadId, QuestionId)>>;

    /// Threads with events older than `older_than` to prune.
    ///
    /// - **E2.** `threads_to_prune` finds threads by `oldest_event_at`.
    fn threads_to_prune(&self, older_than: Duration, limit: u32) -> StoreFuture<'_, Vec<ThreadId>>;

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
        thread_id: &'a ThreadId,
        older_than: Duration,
        max_rows: u32,
    ) -> StoreFuture<'a, PruneOutcome>;

    // ---- observer outbox (storage.md "observer") ----

    /// Outbox rows that are due.
    ///
    /// - **V1.** `due_observers` lists rows whose `next_attempt_at` has come and that are not
    ///   abandoned.
    fn due_observers(&self, limit: u32) -> StoreFuture<'_, Vec<ObserverRow>>;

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
    /// - **G1.** `find_grant` returns a live, unexpired row that matches agent, key, account
    ///   (byte for byte; none = ''), requester (the lookup's, or a row for anyone) and thread
    ///   (the lookup's, or a row for every thread). A run nobody asked for matches only rows
    ///   for anyone.
    /// - **G2.** The narrower row wins: this thread before every thread, this requester before
    ///   anyone.
    fn find_grant<'a>(&'a self, lookup: &'a GrantLookup) -> StoreFuture<'a, Option<Grant>>;

    /// Remembered approvals for a settings screen.
    fn grants<'a>(&'a self, query: &'a GrantQuery) -> StoreFuture<'a, Vec<Grant>>;

    /// Puts in a remembered approval without a question.
    ///
    /// - **G3.** One live row per (agent, key, account, requester-or-anyone, thread-or-every).
    ///   `put_grant` and A5 renew it (new `granted_by`, `expires_at`, `question_id`). A revoked
    ///   row does not stand in the way of a new one. `put_grant` stores `expires_at = now +
    ///   NewGrant::expires_in` when it is given (T2).
    /// - **G4.** `put_grant` refuses a `NewGrant` that `NewGrant::validate` refuses: one that
    ///   does not say whose requests (a requester or anyone) and where (a thread or every
    ///   thread), or says both of a pair, or has no granter, or whose key (`check_grant_key`),
    ///   account (`limits::check_account`: at most 255 characters) or lifetime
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

    /// A thread, or `None` (K1).
    fn thread<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, Option<ThreadRecord>>;

    /// The heads of several threads, in one read (the event tailer's poll).
    ///
    /// - **RD4.** `thread_heads` leaves unknown thread ids out and promises no order. An empty
    ///   list gives nothing. A
    ///   deleted thread is returned with `deleted_at` set for as long as its row exists, also
    ///   after its contents are purged (D1 keeps the row).
    fn thread_heads<'a>(&'a self, thread_ids: &'a [ThreadId]) -> StoreFuture<'a, Vec<ThreadHead>>;

    /// The three conditions of an idle thread.
    ///
    /// - **V2.** `thread_activity().observers_untried` is true while a finished run of the
    ///   thread has an outbox row with `attempt = 0` that is not abandoned.
    fn thread_activity<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, ThreadActivity>;

    /// Archives the thread: no run starts in it (K5).
    fn archive_thread<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, ()>;

    /// Marks the thread deleted and stops it like `cancel(Thread)`. Its contents go with
    /// [`purge_thread`](Self::purge_thread).
    ///
    /// - **D1.** `delete_thread` marks the thread, stops it (X1) and keeps the row; after
    ///   `purge_thread` returns false the thread has no messages, runs, calls, questions,
    ///   events, compactions or grants, and its id still cannot be used again (K5).
    ///   `delete_thread` clears the thread's shared state. On a thread that is already deleted
    ///   it succeeds and changes nothing, so the caller can go on with the purge.
    fn delete_thread<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome>;

    /// Removes up to `max_rows` rows of a deleted thread's contents. True: there is more.
    ///
    /// - **D1.** After `purge_thread` returns false the thread has nothing left but its row.
    ///   It removes, in this order, events, calls, outbox rows, model calls, compactions,
    ///   questions, messages, runs and grants, each row counting toward `max_rows`, and clears
    ///   the thread's `running_run` when it removes that run. A thread that exists and is not
    ///   deleted: `INVALID_ARGUMENT`. An unknown thread: `false`.
    /// - **G6.** Purging a deleted thread removes its grants; a grant for every thread stays
    ///   and its `question_id` becomes none.
    fn purge_thread<'a>(&'a self, thread_id: &'a ThreadId, max_rows: u32) -> StoreFuture<'a, bool>;

    // ---- reads: plain reads of committed rows, outside a transaction ----

    /// What a screen that joins needs, read at one moment: the catch-up starts from this and
    /// from the events after `thread.last_event_seq`.
    ///
    /// - **RD8.** `conversation` reads at one moment: no write is visible in one part and
    ///   missing in another. It gives the thread row; its visible messages in `seq` order, as
    ///   `messages` returns them; and its questions that are pending, and those that do not
    ///   wait in any status. An unknown thread: `THREAD_NOT_FOUND` (K1); a deleted thread:
    ///   `THREAD_DELETED` (K5).
    fn conversation<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, StoredConversation>;

    /// A run, or `None`.
    fn run<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Option<RunRecord>>;

    /// A thread's runs that match the query.
    ///
    /// - **RD3.** `runs` returns rows in the order they were made.
    fn runs<'a>(&'a self, query: &'a RunQuery) -> StoreFuture<'a, Vec<RunRecord>>;

    /// A thread's messages that match the query.
    ///
    /// - **RD1.** `messages` returns rows in `seq` order. An assistant message read back has
    ///   its `tool_calls` filled from the call rows in ordinal order, with `toolset` from
    ///   [`split_toolset_tool`](crate::split_toolset_tool) for `runs_on = toolset` and
    ///   `account_owner` none.
    /// - **RD7.** With `roles` given, `messages` returns only messages of those roles, still in
    ///   `seq` order.
    fn messages<'a>(&'a self, query: &'a MessageQuery) -> StoreFuture<'a, Vec<StoredMessage>>;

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

    /// The latest compaction summary of the agent in the thread.
    ///
    /// - **RD6.** `latest_compaction` is the one with the highest `through_seq`.
    fn latest_compaction<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        agent: &'a AgentKey,
    ) -> StoreFuture<'a, Option<CompactionRecord>>;

    /// A run's model calls, in order.
    fn model_calls<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Vec<ModelCallRecord>>;

    /// Events with `after_seq < seq <= through_seq` (or to the end), in order, at most
    /// `limit`.
    fn events<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        after_seq: u64,
        through_seq: Option<u64>,
        limit: u32,
    ) -> StoreFuture<'a, Vec<StoredEvent>>;

    /// Newest first: the summaries of succeeded runs of the query's agent in its threads.
    ///
    /// - **RD9.** With `threads` `None`, `run_summaries` reads runs of any thread; with
    ///   `Some(list)`, only runs of those threads, and an empty list matches nothing (a list
    ///   given as a scope never widens when it is empty).
    fn run_summaries<'a>(&'a self, query: &'a RunSummaryQuery) -> StoreFuture<'a, Vec<RunSummary>>;
}

/// A shared store is a store: an application can choose its store at run time and hand the
/// engine an `Arc<dyn Store>`. Every method is forwarded.
impl<S: Store + ?Sized> Store for Arc<S> {
    fn now(&self) -> StoreFuture<'_, DateTime<Utc>> {
        (**self).now()
    }

    fn request_run<'a>(
        &'a self,
        request: NewRun,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, RunRequested> {
        (**self).request_run(request, plan)
    }

    fn record_input<'a>(
        &'a self,
        input: ThreadInput,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, InputOutcome> {
        (**self).record_input(input, plan)
    }

    fn cancel<'a>(
        &'a self,
        target: CancelTarget,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome> {
        (**self).cancel(target, client_tool_timeout, plan)
    }

    fn cancel_requests<'a>(&'a self, runs: &'a [RunRef]) -> StoreFuture<'a, Vec<RunRef>> {
        (**self).cancel_requests(runs)
    }

    fn expire_question<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        question_id: &'a QuestionId,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Option<ExpiredQuestion>> {
        (**self).expire_question(thread_id, question_id, client_tool_timeout, plan)
    }

    fn queue_continuations(&self, limit: u32) -> StoreFuture<'_, Vec<RunRecord>> {
        (**self).queue_continuations(limit)
    }

    fn start_run<'a>(
        &'a self,
        run: &'a RunRef,
        start: RunStartWrite,
    ) -> StoreFuture<'a, StartOutcome> {
        (**self).start_run(run, start)
    }

    fn take_over<'a>(
        &'a self,
        run: &'a RunRef,
        lease_owner: &'a str,
        lease_duration: Duration,
    ) -> StoreFuture<'a, Option<RunRecord>> {
        (**self).take_over(run, lease_owner, lease_duration)
    }

    fn renew_leases<'a>(
        &'a self,
        lease_owner: &'a str,
        runs: &'a [(RunRef, u32)],
        lease_duration: Duration,
    ) -> StoreFuture<'a, Vec<LeaseState>> {
        (**self).renew_leases(lease_owner, runs, lease_duration)
    }

    fn release_run<'a>(
        &'a self,
        run: &'a RunRef,
        lease_owner: &'a str,
        attempt: u32,
        how: Release,
    ) -> StoreFuture<'a, ()> {
        (**self).release_run(run, lease_owner, attempt, how)
    }

    fn prepare_run<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        preparation: RunPreparation,
    ) -> StoreFuture<'a, Fenced<Prepared>> {
        (**self).prepare_run(run, fence, preparation)
    }

    fn begin_step<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        step: StepStart,
    ) -> StoreFuture<'a, Fenced<StepInput>> {
        (**self).begin_step(run, fence, step)
    }

    fn write_step<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        step: StepWrite,
    ) -> StoreFuture<'a, Fenced<StepWritten>> {
        (**self).write_step(run, fence, step)
    }

    fn start_tool_calls<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        calls: Vec<ToolCallStart>,
    ) -> StoreFuture<'a, Fenced<Vec<ToolCallStarted>>> {
        (**self).start_tool_calls(run, fence, calls)
    }

    fn update_tool_calls<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        updates: Vec<ToolCallUpdate>,
        events: Vec<EventDraft>,
    ) -> StoreFuture<'a, Fenced<Vec<bool>>> {
        (**self).update_tool_calls(run, fence, updates, events)
    }

    fn post_question<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        post: PostQuestion,
    ) -> StoreFuture<'a, Fenced<PostedQuestion>> {
        (**self).post_question(run, fence, post)
    }

    fn flush_events(&self, batches: Vec<EventBatch>) -> StoreFuture<'_, Vec<Fenced<EventRange>>> {
        (**self).flush_events(batches)
    }

    fn save_compaction<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        compaction: NewCompaction,
    ) -> StoreFuture<'a, Fenced<()>> {
        (**self).save_compaction(run, fence, compaction)
    }

    fn start_model_call<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        call: ModelCallStart,
    ) -> StoreFuture<'a, Fenced<u64>> {
        (**self).start_model_call(run, fence, call)
    }

    fn finish_model_call<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        finish: ModelCallFinish,
    ) -> StoreFuture<'a, Fenced<()>> {
        (**self).finish_model_call(run, fence, finish)
    }

    fn finish_run<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        finish: RunFinish,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Fenced<RunFinished>> {
        (**self).finish_run(run, fence, finish, plan)
    }

    fn startable_runs(&self, limit: u32) -> StoreFuture<'_, Vec<RunRef>> {
        (**self).startable_runs(limit)
    }

    fn expired_leases(&self, grace: Duration, limit: u32) -> StoreFuture<'_, Vec<RunRef>> {
        (**self).expired_leases(grace, limit)
    }

    fn expired_questions(&self, limit: u32) -> StoreFuture<'_, Vec<(ThreadId, QuestionId)>> {
        (**self).expired_questions(limit)
    }

    fn threads_to_prune(&self, older_than: Duration, limit: u32) -> StoreFuture<'_, Vec<ThreadId>> {
        (**self).threads_to_prune(older_than, limit)
    }

    fn prune_events<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        older_than: Duration,
        max_rows: u32,
    ) -> StoreFuture<'a, PruneOutcome> {
        (**self).prune_events(thread_id, older_than, max_rows)
    }

    fn due_observers(&self, limit: u32) -> StoreFuture<'_, Vec<ObserverRow>> {
        (**self).due_observers(limit)
    }

    fn claim_observer<'a>(
        &'a self,
        run: &'a RunRef,
        observer: &'a str,
        hold_for: Duration,
    ) -> StoreFuture<'a, bool> {
        (**self).claim_observer(run, observer, hold_for)
    }

    fn observer_delivered<'a>(&'a self, run: &'a RunRef, observer: &'a str) -> StoreFuture<'a, ()> {
        (**self).observer_delivered(run, observer)
    }

    fn observer_failed<'a>(
        &'a self,
        run: &'a RunRef,
        observer: &'a str,
        error: &'a str,
        retry_in: Option<Duration>,
    ) -> StoreFuture<'a, ()> {
        (**self).observer_failed(run, observer, error, retry_in)
    }

    fn undelivered_observers(&self) -> StoreFuture<'_, u64> {
        (**self).undelivered_observers()
    }

    fn find_grant<'a>(&'a self, lookup: &'a GrantLookup) -> StoreFuture<'a, Option<Grant>> {
        (**self).find_grant(lookup)
    }

    fn grants<'a>(&'a self, query: &'a GrantQuery) -> StoreFuture<'a, Vec<Grant>> {
        (**self).grants(query)
    }

    fn put_grant(&self, grant: NewGrant) -> StoreFuture<'_, Grant> {
        (**self).put_grant(grant)
    }

    fn revoke_grant<'a>(&'a self, grant_id: GrantId, by: &'a Author) -> StoreFuture<'a, bool> {
        (**self).revoke_grant(grant_id, by)
    }

    fn thread<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, Option<ThreadRecord>> {
        (**self).thread(thread_id)
    }

    fn thread_heads<'a>(&'a self, thread_ids: &'a [ThreadId]) -> StoreFuture<'a, Vec<ThreadHead>> {
        (**self).thread_heads(thread_ids)
    }

    fn thread_activity<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, ThreadActivity> {
        (**self).thread_activity(thread_id)
    }

    fn archive_thread<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, ()> {
        (**self).archive_thread(thread_id)
    }

    fn delete_thread<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome> {
        (**self).delete_thread(thread_id, plan)
    }

    fn purge_thread<'a>(&'a self, thread_id: &'a ThreadId, max_rows: u32) -> StoreFuture<'a, bool> {
        (**self).purge_thread(thread_id, max_rows)
    }

    fn conversation<'a>(&'a self, thread_id: &'a ThreadId) -> StoreFuture<'a, StoredConversation> {
        (**self).conversation(thread_id)
    }

    fn run<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Option<RunRecord>> {
        (**self).run(run)
    }

    fn runs<'a>(&'a self, query: &'a RunQuery) -> StoreFuture<'a, Vec<RunRecord>> {
        (**self).runs(query)
    }

    fn messages<'a>(&'a self, query: &'a MessageQuery) -> StoreFuture<'a, Vec<StoredMessage>> {
        (**self).messages(query)
    }

    fn tool_calls<'a>(&'a self, query: &'a ToolCallQuery) -> StoreFuture<'a, Vec<ToolCallRecord>> {
        (**self).tool_calls(query)
    }

    fn questions<'a>(&'a self, query: &'a QuestionQuery) -> StoreFuture<'a, Vec<QuestionRecord>> {
        (**self).questions(query)
    }

    fn latest_compaction<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        agent: &'a AgentKey,
    ) -> StoreFuture<'a, Option<CompactionRecord>> {
        (**self).latest_compaction(thread_id, agent)
    }

    fn model_calls<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Vec<ModelCallRecord>> {
        (**self).model_calls(run)
    }

    fn events<'a>(
        &'a self,
        thread_id: &'a ThreadId,
        after_seq: u64,
        through_seq: Option<u64>,
        limit: u32,
    ) -> StoreFuture<'a, Vec<StoredEvent>> {
        (**self).events(thread_id, after_seq, through_seq, limit)
    }

    fn run_summaries<'a>(&'a self, query: &'a RunSummaryQuery) -> StoreFuture<'a, Vec<RunSummary>> {
        (**self).run_summaries(query)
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

    const TOOL_CALL_STATUSES: [ToolCallStatus; 12] = [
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
    ];

    const QUESTION_KINDS: [QuestionKind; 4] = [
        QuestionKind::Approval,
        QuestionKind::Input,
        QuestionKind::ClientTool,
        QuestionKind::Retry,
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

    // Each literal list is copied from the ENUM of `0001_init.sql`, in its order.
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
            &["approval", "input", "client_tool", "retry"],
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
        let totals = RunTotals {
            steps: 3,
            usage: Usage {
                input_tokens: 10,
                output_tokens: 5,
                reasoning_tokens: 2,
                cached_tokens: 1,
            },
        };
        let json = serde_json::to_value(totals).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "steps": 3,
                "usage": {
                    "input_tokens": 10,
                    "output_tokens": 5,
                    "reasoning_tokens": 2,
                    "cached_tokens": 1,
                },
            })
        );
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
        let thread = ThreadId::from("t-1");
        let messages = MessageQuery::new(&thread);
        assert_eq!(
            messages,
            MessageQuery {
                thread_id: thread.clone(),
                after_seq: 0,
                through_seq: None,
                run: None,
                roles: Vec::new(),
                visible_only: false,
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
        assert_eq!(runs.thread_id, thread);
        assert!(runs.statuses.is_empty() && runs.agent.is_none() && runs.limit.is_none());
    }

    #[test]
    fn a_thread_input_and_a_finish_start_empty() {
        let input = ThreadInput::new("t-1");
        assert_eq!(input.thread_id, ThreadId::from("t-1"));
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
            thread_id: "t-1".into(),
            question_id: "call-1".into(),
            run_id: "r-1".into(),
            agent: "assistant".into(),
            kind,
            blocking,
            gates_call: kind == QuestionKind::Approval,
            tool_call_id: Some("call-1".into()),
            body: QuestionBody {
                message: "메일을 보낸다: team@example.com".into(),
                choices: vec!["예".into(), "아니오".into()],
                response_schema: Some(serde_json::json!({ "type": "string" })),
                tool: Some("send_mail".into()),
                arguments: Some(r#"{"to":"team@example.com"}"#.into()),
                requested_by: Some(Author::user("1").name("민수")),
                toolset: Some("mail".into()),
                account: Some("team@example.com".into()),
                account_owner: Some(Author::user("2")),
                remember: None,
            },
            status: QuestionStatus::Pending,
            answer: None,
            answered_by: None,
            answered_at: None,
            answer_message_seq: None,
            read_by: None,
            expires_at: Some(Utc::now()),
            created_at: Utc::now(),
        }
    }

    #[test]
    fn an_interrupt_is_a_blocking_approval_input_or_retry() {
        assert!(question(QuestionKind::Approval, true).is_interrupt());
        assert!(question(QuestionKind::Input, true).is_interrupt());
        assert!(question(QuestionKind::Retry, true).is_interrupt());
        assert!(!question(QuestionKind::ClientTool, true).is_interrupt());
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
        let now = Utc::now();
        let record = RunRecord {
            thread_id: "t-1".into(),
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
                thread_id: "t-1".into(),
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
    fn a_shared_store_is_a_store() {
        // An application chooses its store at run time and hands the engine `Arc<dyn Store>`.
        fn is_store<S: Store + ?Sized>() {}
        is_store::<Arc<dyn Store>>();
        is_store::<Arc<Arc<dyn Store>>>();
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
                thread_id: ThreadId::from("t-1"),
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
                thread_id: ThreadId::from("t-1"),
                after_seq: 3,
                through_seq: Some(9),
                run: Some(RunId::from("r-1")),
                roles: vec![Role::User, Role::Assistant],
                visible_only: true,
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
                thread_id: ThreadId::from("t-1"),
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
                .blocking(true),
            QuestionQuery {
                thread_id: ThreadId::from("t-1"),
                ids: Some(vec![QuestionId::from("q-1")]),
                status: Some(QuestionStatus::Pending),
                agent: Some(AgentKey::from("assistant")),
                tool_call: Some(ToolCallId::from("c-1")),
                blocking: Some(true),
            }
        );
        assert_eq!(
            QuestionQuery::new("t-1").ids(Vec::<QuestionId>::new()).ids,
            Some(Vec::new())
        );
        assert_eq!(
            RunQuery::new("t-1")
                .agent("assistant")
                .statuses([RunStatus::Queued])
                .limit(5),
            RunQuery {
                thread_id: ThreadId::from("t-1"),
                agent: Some(AgentKey::from("assistant")),
                statuses: vec![RunStatus::Queued],
                limit: Some(5),
            }
        );
    }

    #[test]
    fn a_thread_input_built_with_setters_equals_the_literal() {
        let answer = Answer::approve("q-1");
        let result = ClientToolResult::new("c-1", "done");
        let message = Message::user("고마워요");
        let tool = ToolSpec::new("open_project", "Open a project.", serde_json::json!({}));
        assert_eq!(
            ThreadInput::new("t-1")
                .by(Author::user("1"))
                .answers([answer.clone()])
                .tool_results([result.clone()])
                .messages([message.clone()])
                .closed(ClosedQuestions::Skip)
                .client_tool_timeout(Duration::from_secs(30))
                .client_tools([tool.clone()]),
            ThreadInput {
                thread_id: ThreadId::from("t-1"),
                by: Some(Author::user("1")),
                answers: vec![answer],
                tool_results: vec![result],
                messages: vec![message],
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
