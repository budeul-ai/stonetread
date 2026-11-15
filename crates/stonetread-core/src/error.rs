//! What can go wrong, by layer.

use crate::id::{InterruptId, RunId, ThreadId};
use crate::model::ModelError;

/// An error from StoneTread.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "`{value}` cannot be a {kind} id: an id is 1 to 128 printable ASCII characters without spaces"
    )]
    InvalidId { kind: &'static str, value: String },
    /// The request cannot be carried out as it stands. The message says why.
    #[error("{0}")]
    Invalid(String),
    #[error("thread `{0}` does not exist")]
    ThreadNotFound(ThreadId),
    #[error("run `{0}` does not exist")]
    RunNotFound(RunId),
    /// The agent already has a run in flight in this thread.
    #[error("the agent is already running in thread `{thread}` (run `{run}`)")]
    AgentBusy { thread: ThreadId, run: RunId },
    /// The agent asked a person something in this thread and has not been answered.
    #[error("the agent is waiting for an answer in thread `{thread}`")]
    AwaitingAnswer {
        thread: ThreadId,
        interrupts: Vec<InterruptId>,
    },
    /// An answer named a question that is not open: unknown, or already answered.
    #[error("interrupt `{0}` is not waiting for an answer")]
    InterruptNotPending(InterruptId),
    #[error(transparent)]
    Model(#[from] ModelError),
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The run made as many model requests as its agent allows without finishing.
    #[error("the run reached its limit of {0} steps without finishing")]
    StepLimit(u32),
    /// The run was stopped.
    #[error("the run was cancelled")]
    Cancelled,
}

impl Error {
    /// A short machine-readable name. Sent to clients as a run's error code.
    #[must_use]
    pub fn code(&self) -> &str {
        match self {
            Self::InvalidId { .. } | Self::Invalid(_) => "invalid_request",
            Self::ThreadNotFound(_) => "thread_not_found",
            Self::RunNotFound(_) => "run_not_found",
            Self::AgentBusy { .. } => "agent_busy",
            Self::AwaitingAnswer { .. } => "awaiting_answer",
            Self::InterruptNotPending(_) => "interrupt_not_pending",
            Self::Model(error) => error.code(),
            Self::Store(_) => "store_error",
            Self::StepLimit(_) => "max_steps_exceeded",
            Self::Cancelled => "cancelled",
        }
    }
}

/// An error from the storage layer.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// A write named the version of a document it had read, and the document has changed.
    #[error("`{path}` was changed by someone else: it is at version {actual}, not {expected}")]
    VersionConflict {
        path: String,
        expected: u32,
        actual: u32,
    },
    /// The database could not be reached, or refused the statement.
    #[error("the database failed: {0}")]
    Database(String),
    /// A stored row could not be read back as the type it should hold.
    #[error("stored data could not be read: {0}")]
    Corrupt(String),
    /// The schema in the database is newer than this build knows.
    #[error("the database schema is at version {found}, and this build knows up to {known}")]
    SchemaTooNew { found: u32, known: u32 },
}
