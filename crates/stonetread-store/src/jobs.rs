//! A separate queue for application functions. It never creates conversation rows.
mod backend;
mod memory;
mod schedule;
pub use backend::JobBackend;
pub use memory::MemoryJobs;
pub(crate) use schedule::{Batch, Commit};
pub use schedule::{DelayedJobs, Scheduled};
pub use stonetread_core::store::StoreFuture;

use std::time::Duration;

use sha2::{Digest, Sha256};
use stonetread_core::{Error, Result, RunId};

#[cfg(feature = "mysql")]
use crate::mysql::jobs::MysqlJobs;

/// The durable state of one handler for one event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl JobState {
    #[must_use]
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// A receipt contains no event data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobStatus {
    pub state: JobState,
    /// Zero until the first worker takes the job.
    pub attempt: u16,
    /// A short, public reason code from the most recent failed attempt.
    pub failure: Option<String>,
}

/// One immutable request routed by the SDK. Keep the fingerprint after removing the payload.
#[derive(Clone)]
pub struct Pending {
    /// Stable across retries and resubmissions. Unique within the backend.
    pub id: String,
    /// Opaque queue, function name and schema version. Only matching workers may claim it.
    pub route: String,
    /// Canonical JSON. Discard this data on terminal settlement or cancellation.
    pub payload: Vec<u8>,
    pub depth: u8,
    pub max_attempts: u16,
    pub timeout_ms: u32,
}

impl Pending {
    /// Compare duplicate submissions even after the payload has been discarded.
    #[must_use]
    pub fn fingerprint(&self) -> [u8; 32] {
        Sha256::digest(&self.payload).into()
    }
    /// Duration of a new lease, including time to commit the handler's result.
    #[must_use]
    pub fn lease_time(&self) -> Duration {
        // Leave the handler's timeout and completion write distinct deadlines.
        Duration::from_millis(u64::from(self.timeout_ms)) + Duration::from_secs(5)
    }
}

/// A single attempt. Fence writes with both the job ID and the fresh token.
pub struct Claim {
    pub request: Pending,
    pub token: String,
    pub attempt: u16,
}

impl Claim {
    /// Reserve the next attempt, or return `None` when the previous attempt was the last one.
    /// The backend still checks the due time and persists the lease atomically.
    #[must_use]
    pub fn next(request: Pending, previous: u16) -> Option<Self> {
        (previous < request.max_attempts).then(|| Self {
            request,
            token: RunId::generate().to_string(),
            attempt: previous + 1,
        })
    }
}

/// A handler's result. Children are part of the successful parent's transaction.
pub enum Settlement<'a> {
    Success(&'a [Pending]),
    Retry(&'a str),
    Fail(&'a str),
}

impl<'a> Settlement<'a> {
    /// State, public failure code and relative retry delay to persist for a live lease.
    #[must_use]
    pub fn decision(&self, claim: &Claim) -> (JobState, Option<&'a str>, Option<Duration>) {
        match self {
            Self::Success(_) => (JobState::Completed, None, None),
            Self::Retry(reason) if claim.attempt < claim.request.max_attempts => {
                let delay = 1_u64 << claim.attempt.saturating_sub(1).min(8);
                (
                    JobState::Queued,
                    Some(reason),
                    Some(Duration::from_secs(delay)),
                )
            }
            Self::Retry(reason) | Self::Fail(reason) => (JobState::Failed, Some(reason), None),
        }
    }
}

/// Reject a conflicting event before publishing any part of its batch.
#[must_use]
pub fn conflict() -> Error {
    Error::invalid_argument("job key already used for different input")
}

/// One atomic queue operation. Expiring a final attempt is progress, even
/// when there was no handler to run. Only an idle queue should sleep.
pub enum JobPoll {
    Claimed(Claim),
    Expired,
    /// Time until the earliest known admission delay, retry or lease expiry on these routes.
    Idle(Option<Duration>),
}

/// Storage selected when starting a worker group.
#[derive(Clone)]
pub enum JobStore {
    Memory(MemoryJobs),
    #[cfg(feature = "mysql")]
    Mysql(MysqlJobs),
}

impl From<MemoryJobs> for JobStore {
    fn from(value: MemoryJobs) -> Self {
        Self::Memory(value)
    }
}

#[cfg(feature = "mysql")]
impl From<MysqlJobs> for JobStore {
    fn from(value: MysqlJobs) -> Self {
        Self::Mysql(value)
    }
}

// Keep the same asynchronous interface when only the synchronous memory backend is built.
#[cfg_attr(
    not(feature = "mysql"),
    allow(clippy::unused_async, clippy::unused_async_trait_impl)
)]
#[doc(hidden)]
impl JobStore {
    pub async fn check(&self) -> Result<()> {
        match self {
            Self::Memory(_) => Ok(()),
            #[cfg(feature = "mysql")]
            Self::Mysql(db) => db.check().await,
        }
    }
    pub async fn enqueue(&self, batch: &[Pending]) -> Result<()> {
        self.insert(Batch::Immediate(batch)).await
    }
    async fn insert(&self, batch: Batch<'_>) -> Result<()> {
        match self {
            Self::Memory(memory) => memory.enqueue(batch),
            #[cfg(feature = "mysql")]
            Self::Mysql(db) => db.enqueue(batch).await,
        }
    }
    pub async fn claim(&self, routes: &[String]) -> Result<Option<Claim>> {
        JobBackend::claim(self, routes).await
    }
    pub async fn poll(&self, routes: &[String]) -> Result<JobPoll> {
        match self {
            Self::Memory(memory) => Ok(memory.poll(routes)),
            #[cfg(feature = "mysql")]
            Self::Mysql(db) => db.poll(routes).await,
        }
    }
    pub async fn owns(&self, claim: &Claim) -> Result<bool> {
        match self {
            Self::Memory(memory) => Ok(memory.owns(claim)),
            #[cfg(feature = "mysql")]
            Self::Mysql(db) => db.owns(claim).await,
        }
    }
    pub async fn settle(&self, claim: &Claim, outcome: &Settlement<'_>) -> Result<bool> {
        self.commit(claim, Commit::new(claim, outcome)).await
    }
    async fn commit(&self, claim: &Claim, outcome: Commit<'_>) -> Result<bool> {
        match self {
            Self::Memory(memory) => memory.settle(claim, outcome),
            #[cfg(feature = "mysql")]
            Self::Mysql(db) => db.settle(claim, outcome).await,
        }
    }
    pub async fn status(&self, route: &str, id: &str) -> Result<Option<JobStatus>> {
        match self {
            Self::Memory(memory) => Ok(memory.status(route, id)),
            #[cfg(feature = "mysql")]
            Self::Mysql(db) => db.status(route, id).await,
        }
    }
    pub async fn cancel(&self, route: &str, id: &str) -> Result<bool> {
        match self {
            Self::Memory(memory) => Ok(memory.cancel(route, id)),
            #[cfg(feature = "mysql")]
            Self::Mysql(db) => db.cancel(route, id).await,
        }
    }
    pub async fn prune(&self, route: &str, age: Duration, limit: u32) -> Result<u64> {
        match self {
            Self::Memory(memory) => Ok(memory.prune(route, age, limit)),
            #[cfg(feature = "mysql")]
            Self::Mysql(db) => db.prune(route, age, limit).await,
        }
    }
}
