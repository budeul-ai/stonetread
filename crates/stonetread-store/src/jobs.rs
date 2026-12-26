//! A separate queue for application functions. It never creates conversation rows.
mod memory;
pub use memory::MemoryJobs;

use std::time::Duration;

use sha2::{Digest, Sha256};
use stonetread_core::{Error, Result};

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

#[derive(Clone)]
#[doc(hidden)]
pub struct Pending {
    pub id: String,
    pub route: String,
    pub payload: Vec<u8>,
    pub depth: u8,
    pub max_attempts: u16,
    pub timeout_ms: u32,
}

impl Pending {
    pub(crate) fn fingerprint(&self) -> [u8; 32] {
        Sha256::digest(&self.payload).into()
    }
    pub(crate) fn lease_time(&self) -> Duration {
        // Leave the handler's timeout and completion write distinct deadlines.
        Duration::from_millis(u64::from(self.timeout_ms)) + Duration::from_secs(5)
    }
}

#[doc(hidden)]
pub struct Claim {
    pub request: Pending,
    pub token: String,
    pub attempt: u16,
}

#[doc(hidden)]
pub enum Settlement<'a> {
    Success(&'a [Pending]),
    Retry(&'a str),
    Fail(&'a str),
}

impl<'a> Settlement<'a> {
    pub(crate) fn decision(&self, claim: &Claim) -> (JobState, Option<&'a str>, Option<Duration>) {
        match self {
            Self::Success(_) => (JobState::Completed, None, None),
            Self::Retry(reason) if claim.attempt < claim.request.max_attempts => {
                let delay = 1_u64 << (claim.attempt - 1).min(8);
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

pub(crate) fn conflict() -> Error {
    Error::invalid_argument("job key already used for different input")
}

/// One atomic queue operation. Expiring a final attempt is progress, even
/// when there was no handler to run. Only an idle queue should sleep.
#[doc(hidden)]
pub enum JobPoll {
    Claimed(Claim),
    Expired,
    /// Time until the earliest known retry or lease expiry on these routes.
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
        match self {
            Self::Memory(memory) => memory.enqueue(batch),
            #[cfg(feature = "mysql")]
            Self::Mysql(db) => db.enqueue(batch).await,
        }
    }
    pub async fn claim(&self, routes: &[String]) -> Result<Option<Claim>> {
        loop {
            match self.poll(routes).await? {
                JobPoll::Claimed(claim) => return Ok(Some(claim)),
                JobPoll::Expired => {}
                JobPoll::Idle(_) => return Ok(None),
            }
        }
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
