//! A separate queue for application functions. It never creates conversation rows.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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

struct Record {
    request: Pending,
    fingerprint: [u8; 32],
    status: JobStatus,
    due: Option<Instant>,
    finished: Option<Instant>,
    token: Option<String>,
}

impl Record {
    fn finish(&mut self, state: JobState, reason: Option<&str>, delay: Option<Duration>) {
        self.status.state = state;
        self.status.failure = reason.map(str::to_owned);
        self.token = None;
        self.due = delay.map(|d| Instant::now() + d);
        if state.is_terminal() {
            self.finished = Some(Instant::now());
            self.request.payload = Vec::new();
        }
    }
}

type Rows = BTreeMap<String, Record>;

/// A queue shared by all clones in this process. Use MySQL for crash recovery.
#[derive(Default, Clone)]
pub struct MemoryJobs(Arc<Mutex<Rows>>);

impl MemoryJobs {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Rows> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn insert(rows: &mut Rows, requests: &[Pending]) -> Result<()> {
        let mut seen = BTreeMap::new();
        for req in requests {
            let hash = req.fingerprint();
            if rows.get(&req.id).is_some_and(|row| row.fingerprint != hash)
                || seen.insert(&req.id, hash).is_some_and(|prev| prev != hash)
            {
                return Err(conflict());
            }
        }
        for req in requests {
            rows.entry(req.id.clone()).or_insert_with(|| Record {
                request: req.clone(),
                fingerprint: req.fingerprint(),
                status: JobStatus {
                    state: JobState::Queued,
                    attempt: 0,
                    failure: None,
                },
                due: Some(Instant::now()),
                finished: None,
                token: None,
            });
        }
        Ok(())
    }

    fn claim(&self, routes: &[String]) -> Option<Claim> {
        let mut rows = self.lock();
        let now = Instant::now();
        let row = rows
            .values_mut()
            .filter(|r| r.due.is_some_and(|d| d <= now) && routes.contains(&r.request.route))
            .min_by_key(|r| r.due)?;
        if row.status.attempt >= row.request.max_attempts {
            row.finish(JobState::Failed, Some("lease_expired"), None);
            return None;
        }
        row.status.attempt += 1;
        row.status.state = JobState::Running;
        let token = RunId::generate().to_string();
        row.token = Some(token.clone());
        row.due = Some(now + row.request.lease_time());
        Some(Claim {
            request: row.request.clone(),
            token,
            attempt: row.status.attempt,
        })
    }

    fn settle(&self, claim: &Claim, outcome: &Settlement<'_>) -> Result<bool> {
        let mut rows = self.lock();
        let id = &claim.request.id;
        if !rows.get(id).is_some_and(|r| {
            r.token.as_ref() == Some(&claim.token) && r.due.is_some_and(|d| d > Instant::now())
        }) {
            return Ok(false);
        }
        if let Settlement::Success(children) = outcome {
            Self::insert(&mut rows, children)?;
        }
        let (state, reason, delay) = outcome.decision(claim);
        if let Some(row) = rows.get_mut(id) {
            row.finish(state, reason, delay);
        }
        Ok(true)
    }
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
            Self::Memory(memory) => MemoryJobs::insert(&mut memory.lock(), batch),
            #[cfg(feature = "mysql")]
            Self::Mysql(db) => db.enqueue(batch).await,
        }
    }
    pub async fn claim(&self, routes: &[String]) -> Result<Option<Claim>> {
        match self {
            Self::Memory(memory) => Ok(memory.claim(routes)),
            #[cfg(feature = "mysql")]
            Self::Mysql(db) => db.claim(routes).await,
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
            Self::Memory(memory) => Ok(memory
                .lock()
                .get(id)
                .filter(|r| r.request.route == route)
                .map(|r| r.status.clone())),
            #[cfg(feature = "mysql")]
            Self::Mysql(db) => db.status(route, id).await,
        }
    }
    pub async fn cancel(&self, route: &str, id: &str) -> Result<bool> {
        match self {
            Self::Memory(memory) => {
                let mut rows = memory.lock();
                let Some(row) = rows
                    .get_mut(id)
                    .filter(|r| r.request.route == route && !r.status.state.is_terminal())
                else {
                    return Ok(false);
                };
                row.finish(JobState::Cancelled, None, None);
                Ok(true)
            }
            #[cfg(feature = "mysql")]
            Self::Mysql(db) => db.cancel(route, id).await,
        }
    }
    pub async fn prune(&self, route: &str, age: Duration, limit: u32) -> Result<u64> {
        match self {
            Self::Memory(memory) => {
                let mut removed = 0;
                memory.lock().retain(|_, row| {
                    let expired = row.request.route == route
                        && row.finished.is_some_and(|t| t.elapsed() >= age)
                        && removed < limit;
                    removed += u32::from(expired);
                    !expired
                });
                Ok(removed.into())
            }
            #[cfg(feature = "mysql")]
            Self::Mysql(db) => db.prune(route, age, limit).await,
        }
    }
}
