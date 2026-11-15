//! The storage port: what the runtime and the output layer need kept.
//!
//! One trait, implemented in memory and on `MySQL` by `stonetread-store`. Every method that
//! changes more than one thing does it in one transaction, and says so.

use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::Error;
use crate::event::{Answer, Interrupt};
use crate::id::{AgentKey, Author, RunId, ScopeKey, ThreadId, ToolCallId};
use crate::message::Message;
use crate::model::Usage;

/// What a store method returns.
pub type StoreFuture<'a, T> = BoxFuture<'a, Result<T, Error>>;

/// A thread to create if it does not exist yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewThread {
    pub id: ThreadId,
    /// The scope the thread belongs to. Fixed when the thread is created.
    pub scope: ScopeKey,
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ThreadRecord {
    pub id: ThreadId,
    pub scope: ScopeKey,
    pub title: Option<String>,
    /// The shared state as the last finished run left it. `Null` when there is none.
    pub state: Value,
    /// The seq of the thread's last message, and of its last stored event.
    pub message_seq: u64,
    pub event_seq: u64,
    pub created_at: DateTime<Utc>,
}

/// A message with its place in the thread.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredMessage {
    /// 1 for the thread's first message, then counting up without gaps.
    pub seq: u64,
    /// The run that produced it. `None` for what came from outside a run.
    pub run: Option<RunId>,
    pub created_at: DateTime<Utc>,
    pub message: Message,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Queued,
    Running,
    /// Ended on a question to a person. The answer starts a new run.
    Interrupted,
    Succeeded,
    Failed,
    Cancelled,
}

impl RunStatus {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Interrupted => "interrupted",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "interrupted" => Self::Interrupted,
            "succeeded" => Self::Succeeded,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => return None,
        })
    }

    /// Whether the run is still in flight.
    #[must_use]
    pub fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Running)
    }
}

/// A run to start.
#[derive(Debug, Clone, PartialEq)]
pub struct NewRun {
    pub id: RunId,
    pub thread: ThreadId,
    pub agent: AgentKey,
    /// The run this one resumes or continues.
    pub parent: Option<RunId>,
    pub initiator: Option<Author>,
    pub model: String,
    /// The agent as it was resolved for this run.
    pub agent_snapshot: Value,
    /// The process that runs it.
    pub worker: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunRecord {
    pub id: RunId,
    pub thread: ThreadId,
    pub scope: ScopeKey,
    pub agent: AgentKey,
    pub parent: Option<RunId>,
    pub status: RunStatus,
    pub initiator: Option<Author>,
    pub model: String,
    /// The run reads the thread's messages up to this seq. What others write after it
    /// started is for the next run.
    pub input_through_seq: u64,
    /// The run reads the scope's journal up to this seq, for the same reason.
    pub journal_seq_read: u64,
    /// What this agent's earlier runs in this thread had already read of the journal.
    /// Entries after it are new to the thread.
    pub journal_seq_seen: u64,
    pub steps: u32,
    pub usage: Usage,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub created_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// How a run ended, and what it leaves behind. Written in one transaction.
#[derive(Debug, Clone, PartialEq)]
pub struct RunFinish {
    /// `Interrupted`, `Succeeded`, `Failed` or `Cancelled`.
    pub status: RunStatus,
    /// A failed run's code and message.
    pub error: Option<(String, String)>,
    pub usage: Usage,
    pub steps: u32,
    /// The thread's shared state, when the run changed it.
    pub state: Option<Value>,
    /// What the run leaves in its scope's journal for the runs after it.
    pub digest: Option<String>,
    /// The questions the run ends on.
    pub interrupts: Vec<Interrupt>,
}

/// What finishing a run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FinishedRun {
    /// False when the run had already been finished; nothing was written then.
    pub applied: bool,
    /// The journal seq of the run's digest, when it left one.
    pub journal_seq: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptStatus {
    Pending,
    Resolved,
    Cancelled,
    Expired,
}

impl InterruptStatus {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Resolved => "resolved",
            Self::Cancelled => "cancelled",
            Self::Expired => "expired",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "pending" => Self::Pending,
            "resolved" => Self::Resolved,
            "cancelled" => Self::Cancelled,
            "expired" => Self::Expired,
            _ => return None,
        })
    }
}

/// A question, with where it came from and how it was answered.
#[derive(Debug, Clone, PartialEq)]
pub struct InterruptRecord {
    pub interrupt: Interrupt,
    pub thread: ThreadId,
    /// The run that asked.
    pub run: RunId,
    pub agent: AgentKey,
    pub status: InterruptStatus,
    pub response: Option<Value>,
    pub resolved_by: Option<Author>,
}

/// An AG-UI event as it was sent, with its place in the thread's order.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredEvent {
    pub seq: u64,
    /// The first of the events this row stands for. Pieces of one message that followed
    /// one another are stored as one row; `first_seq..=seq` is what it covers.
    pub first_seq: u64,
    pub run: Option<RunId>,
    /// The AG-UI type, such as `TEXT_MESSAGE_CONTENT`.
    pub event_type: String,
    /// The event as JSON.
    pub payload: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    Pending,
    AwaitingApproval,
    Running,
    Succeeded,
    Failed,
    Rejected,
    Cancelled,
}

impl ToolCallStatus {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Rejected => "rejected",
            Self::Cancelled => "cancelled",
        }
    }
}

/// A change in where a tool call stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCallUpdate {
    pub status: ToolCallStatus,
    /// True when the client runs the tool.
    pub client: bool,
    /// The seq of the tool message that holds the result.
    pub result_seq: Option<u64>,
    pub error: Option<String>,
}

/// A summary that stands in for the start of a thread when a model reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compaction {
    /// Messages up to and including this seq are what the summary stands for.
    pub through_seq: u64,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCompaction {
    pub through_seq: u64,
    pub summary: String,
    pub model: Option<String>,
    pub run: Option<RunId>,
    pub tokens_before: Option<u32>,
    pub tokens_after: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JournalKind {
    /// What a finished run was asked and what it answered. Written when the run finishes.
    RunDigest,
    /// Something an agent chose to record.
    Note,
    /// A summary that stands for every earlier entry.
    Rollup,
}

impl JournalKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RunDigest => "run_digest",
            Self::Note => "note",
            Self::Rollup => "rollup",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "run_digest" => Self::RunDigest,
            "note" => Self::Note,
            "rollup" => Self::Rollup,
            _ => return None,
        })
    }
}

/// One entry of a scope's journal: what a run left for the runs after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalEntry {
    /// 1 for the scope's first entry, then counting up without gaps.
    pub seq: u64,
    pub kind: JournalKind,
    pub agent: Option<AgentKey>,
    pub thread: Option<ThreadId>,
    pub thread_title: Option<String>,
    pub run: Option<RunId>,
    pub content: String,
    pub created_at: DateTime<Utc>,
}

/// Which journal entries to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalQuery {
    /// Entries after this seq, up to and including `through_seq`.
    pub after_seq: u64,
    pub through_seq: u64,
    /// Only what this agent wrote.
    pub agent: Option<AgentKey>,
    /// Leave out what was written in this thread. It is in the thread's transcript.
    pub exclude_thread: Option<ThreadId>,
    /// At most this many, the latest ones.
    pub limit: usize,
}

/// A note to add to a scope's journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewNote {
    pub agent: Option<AgentKey>,
    pub thread: Option<ThreadId>,
    pub run: Option<RunId>,
    pub content: String,
}

/// A memory document: Markdown that agents write and people can read and correct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryDoc {
    pub path: String,
    pub content: String,
    /// Counts writes, from 1.
    pub version: u32,
    pub updated_by: Option<Author>,
    pub updated_at: DateTime<Utc>,
}

/// A write to a memory document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryWrite {
    pub path: String,
    pub content: String,
    /// The version the writer read. The write fails if the document has moved on.
    /// `Some(0)` means the document must not exist yet. `None` writes regardless.
    pub expected_version: Option<u32>,
    pub by: Option<Author>,
    pub run: Option<RunId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelCallPurpose {
    /// A step of the agent loop.
    Turn,
    /// The runtime summarizing a thread.
    Compaction,
}

impl ModelCallPurpose {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Turn => "turn",
            Self::Compaction => "compaction",
        }
    }
}

/// One request to a model: what it cost and how long it took.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCallRecord {
    pub run: RunId,
    pub step: u32,
    pub purpose: ModelCallPurpose,
    pub provider: String,
    pub model: String,
    pub usage: Usage,
    pub first_token_ms: Option<u32>,
    pub duration_ms: u32,
    pub finish_reason: Option<String>,
    pub error_code: Option<String>,
}

/// The storage layer.
pub trait Store: Send + Sync + 'static {
    // ---- threads ----

    /// Returns the thread, creating it and its scope if they do not exist. An existing
    /// thread keeps its scope; a title is set when one is given.
    fn ensure_thread(&self, thread: NewThread) -> StoreFuture<'_, ThreadRecord>;

    fn thread<'a>(&'a self, thread: &'a ThreadId) -> StoreFuture<'a, Option<ThreadRecord>>;

    // ---- messages ----

    /// Adds messages to the end of a thread, with their tool calls, in one transaction.
    /// A message whose id is already in the thread is left as it is and returned as
    /// stored, so sending the same message twice adds it once.
    fn append_messages<'a>(
        &'a self,
        thread: &'a ThreadId,
        run: Option<&'a RunId>,
        messages: Vec<Message>,
    ) -> StoreFuture<'a, Vec<StoredMessage>>;

    /// The thread's messages after `after_seq`, in order.
    fn messages<'a>(
        &'a self,
        thread: &'a ThreadId,
        after_seq: u64,
    ) -> StoreFuture<'a, Vec<StoredMessage>>;

    /// Replaces an activity message's content.
    fn update_activity<'a>(
        &'a self,
        thread: &'a ThreadId,
        message: &'a Message,
    ) -> StoreFuture<'a, ()>;

    fn update_tool_call<'a>(
        &'a self,
        thread: &'a ThreadId,
        call: &'a ToolCallId,
        update: ToolCallUpdate,
    ) -> StoreFuture<'a, ()>;

    // ---- runs ----

    /// Starts a run and fixes what it can see: the thread's messages and the scope's
    /// journal as they are now. Fails with [`Error::AgentBusy`] when the agent already
    /// has a run in flight in the thread.
    fn create_run(&self, run: NewRun) -> StoreFuture<'_, RunRecord>;

    /// Finishes a run, in one transaction: its status and usage, the thread's state, the
    /// questions it ends on, and its digest in the scope's journal. Because the digest is
    /// written with the status, no run that starts afterwards can miss it.
    fn finish_run<'a>(&'a self, run: &'a RunId, finish: RunFinish) -> StoreFuture<'a, FinishedRun>;

    fn run<'a>(&'a self, run: &'a RunId) -> StoreFuture<'a, Option<RunRecord>>;

    /// Says that `worker` is still running `runs`.
    fn heartbeat<'a>(&'a self, worker: &'a str, runs: &'a [RunId]) -> StoreFuture<'a, ()>;

    /// Fails the runs in flight whose worker has not been heard from since `silent_since`,
    /// and returns them. Called when a runtime starts.
    fn close_abandoned_runs(&self, silent_since: DateTime<Utc>) -> StoreFuture<'_, Vec<RunRecord>>;

    // ---- interrupts ----

    /// The questions in a thread that have not been answered.
    fn pending_interrupts<'a>(
        &'a self,
        thread: &'a ThreadId,
    ) -> StoreFuture<'a, Vec<InterruptRecord>>;

    /// Records answers, all or none. Fails with [`Error::InterruptNotPending`] when any
    /// of them was already answered, so of two people answering at once only one does.
    fn answer_interrupts<'a>(
        &'a self,
        thread: &'a ThreadId,
        answers: &'a [Answer],
        by: Option<&'a Author>,
    ) -> StoreFuture<'a, Vec<InterruptRecord>>;

    // ---- events ----

    /// Adds events to a thread's log and records each run's span in it.
    fn append_events<'a>(
        &'a self,
        thread: &'a ThreadId,
        events: Vec<StoredEvent>,
    ) -> StoreFuture<'a, ()>;

    /// The thread's events after `after_seq`, in order, at most `limit`.
    fn events<'a>(
        &'a self,
        thread: &'a ThreadId,
        after_seq: u64,
        limit: usize,
    ) -> StoreFuture<'a, Vec<StoredEvent>>;

    /// The events of the runs that had started and not ended at `seq`, in order: what a
    /// client that holds the thread as of `seq` has not been given yet.
    fn events_of_runs_open_at<'a>(
        &'a self,
        thread: &'a ThreadId,
        seq: u64,
    ) -> StoreFuture<'a, Vec<StoredEvent>>;

    // ---- context ----

    fn latest_compaction<'a>(&'a self, thread: &'a ThreadId)
    -> StoreFuture<'a, Option<Compaction>>;

    fn save_compaction<'a>(
        &'a self,
        thread: &'a ThreadId,
        compaction: NewCompaction,
    ) -> StoreFuture<'a, ()>;

    /// Journal entries of a scope, oldest first.
    fn journal<'a>(
        &'a self,
        scope: &'a ScopeKey,
        query: JournalQuery,
    ) -> StoreFuture<'a, Vec<JournalEntry>>;

    /// Adds a note to a scope's journal and returns its seq.
    fn add_note<'a>(&'a self, scope: &'a ScopeKey, note: NewNote) -> StoreFuture<'a, u64>;

    // ---- memory documents ----

    /// The scope's documents, without their content, by path.
    fn memory_list<'a>(&'a self, scope: &'a ScopeKey) -> StoreFuture<'a, Vec<MemoryDoc>>;

    fn memory_read<'a>(
        &'a self,
        scope: &'a ScopeKey,
        path: &'a str,
    ) -> StoreFuture<'a, Option<MemoryDoc>>;

    /// Writes a document and returns its new version. Every version is kept.
    fn memory_write<'a>(&'a self, scope: &'a ScopeKey, write: MemoryWrite) -> StoreFuture<'a, u32>;

    // ---- usage ----

    fn record_model_call(&self, call: ModelCallRecord) -> StoreFuture<'_, ()>;
}
