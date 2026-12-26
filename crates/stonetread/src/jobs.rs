//! Typed background work. No agent, model, or conversation is required.
//!
//! ```
//! use stonetread::prelude::*;
//! # async fn demo() -> stonetread::Result<()> {
//! #[derive(serde::Serialize, serde::Deserialize)]
//! struct Changed { revision: u64 }
//!
//! #[job]
//! async fn index(event: Changed) -> JobResult {
//!     println!("Index revision {}", event.revision);
//!     Ok(())
//! }
//!
//! let queue = Jobs::new().on(index).start(MemoryJobs::new()).await?;
//! let ids = queue.emit("revision-3", Changed { revision: 3 }).await?;
//! assert_eq!(ids[0].name(), "index");
//! queue.shutdown().await;
//! # Ok(())
//! # }
//! # tokio::runtime::Runtime::new().unwrap().block_on(demo()).unwrap();
//! ```
//!
//! Use `mysql_store.jobs()` for recovery across processes. Each attempt can run
//! more than once after a crash. Use [`JobContext::id`] to deduplicate external
//! effects. The queue only commits the winning attempt's follow-up events.
mod worker;

use futures::future::BoxFuture;
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    any::TypeId,
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use stonetread_core::{DataMap, Error, Result};
use stonetread_store::jobs::Pending;

pub use crate::job;
#[cfg(feature = "mysql")]
pub use stonetread_store::MysqlJobs;
pub use stonetread_store::jobs::{JobState, JobStatus, JobStore, MemoryJobs};
pub use worker::JobQueue;

const MAX_HANDLERS: usize = 64;
const MAX_PAYLOAD: usize = 64 * 1024;
const MAX_DEPTH: u8 = 8;

/// A short reason suitable for a persisted receipt. Do not put private data here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobError {
    reason: &'static str,
    retry: bool,
}

impl JobError {
    /// Try again with exponential backoff, within the handler's attempt limit.
    #[must_use]
    pub fn retry(reason: &'static str) -> Self {
        Self {
            reason,
            retry: true,
        }
    }

    /// Terminate this job without retrying, e.g. after an ambiguous external write.
    #[must_use]
    pub fn stop(reason: &'static str) -> Self {
        Self {
            reason,
            retry: false,
        }
    }

    fn code(self) -> &'static str {
        if self.reason.is_empty() || self.reason.len() > 128 {
            "handler_error"
        } else {
            self.reason
        }
    }
}

impl std::fmt::Display for JobError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code())
    }
}
impl std::error::Error for JobError {}

/// Return type of a [`macro@job`] handler.
pub type JobResult = std::result::Result<(), JobError>;

type Call = dyn Fn(JobContext, &[u8]) -> BoxFuture<'static, JobResult> + Send + Sync;

/// A typed handler built by [`macro@job`]. Register its factory with [`Jobs::on`].
pub struct Job {
    name: &'static str,
    version: u32,
    attempts: u16,
    timeout_ms: u32,
    event: TypeId,
    call: Box<Call>,
}

impl Job {
    #[doc(hidden)]
    pub fn new<E, F, Fut>(
        name: &'static str,
        version: u32,
        attempts: u16,
        timeout_ms: u32,
        f: F,
    ) -> Self
    where
        E: Serialize + DeserializeOwned + Send + 'static,
        F: Fn(JobContext, E) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = JobResult> + Send + 'static,
    {
        let call = move |cx: JobContext, bytes: &[u8]| -> BoxFuture<'static, JobResult> {
            match serde_json::from_slice(bytes) {
                Ok(event) => Box::pin(f(cx, event)),
                Err(_) => Box::pin(async { Err(JobError::stop("invalid_event")) }),
            }
        };
        Self {
            name,
            version,
            attempts,
            timeout_ms,
            event: TypeId::of::<E>(),
            call: Box::new(call),
        }
    }
}

/// Identifies a single handler, schema version and event key in a queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobId {
    name: &'static str,
    version: u32,
    route: String,
    id: String,
}

impl JobId {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.id
    }
    #[must_use]
    pub fn name(&self) -> &'static str {
        self.name
    }
    #[must_use]
    pub fn version(&self) -> u32 {
        self.version
    }
}

/// Handler registration. The same event can start multiple handlers.
#[must_use]
pub struct Jobs {
    queue: String,
    handlers: Vec<Job>,
    data: DataMap,
    concurrency: usize,
    poll: Duration,
}

impl Default for Jobs {
    fn default() -> Self {
        Self::new()
    }
}

impl Jobs {
    pub fn new() -> Self {
        Self {
            queue: "default".into(),
            handlers: Vec::new(),
            data: DataMap::new(),
            concurrency: 1,
            poll: Duration::from_secs(1),
        }
    }

    /// Namespace jobs sharing a database, e.g. by service. Defaults to `default`.
    pub fn queue(mut self, name: impl Into<String>) -> Self {
        self.queue = name.into();
        self
    }

    /// Register a [`macro@job`] function. The event type comes from its signature.
    pub fn on(mut self, handler: impl FnOnce() -> Job) -> Self {
        self.handlers.push(handler());
        self
    }

    /// Share application services with functions through [`JobContext::data`].
    pub fn data<T: Send + Sync + 'static>(mut self, value: T) -> Self {
        self.data = self.data.with(value);
        self
    }

    /// Maximum concurrent attempts on this worker group. Defaults to one.
    pub fn concurrency(mut self, limit: usize) -> Self {
        self.concurrency = limit;
        self
    }

    /// How often to check for work from other processes. Local submission wakes workers.
    pub fn poll_interval(mut self, interval: Duration) -> Self {
        self.poll = interval;
        self
    }

    /// Validate registrations and start workers. Apply MySQL migrations before starting.
    pub async fn start(self, store: impl Into<JobStore>) -> Result<JobQueue> {
        if self.handlers.is_empty()
            || self.handlers.len() > MAX_HANDLERS
            || !(1..=256).contains(&self.concurrency)
            || !(Duration::from_millis(10)..=Duration::from_secs(60)).contains(&self.poll)
            || self.queue.trim().is_empty()
            || self.queue.len() > 128
        {
            return Err(Error::invalid_argument(
                "expected a queue name, 1..=64 jobs, 1..=256 workers and a poll interval of 10ms..=60s",
            ));
        }
        let mut registry = Registry {
            data: self.data,
            by_route: BTreeMap::new(),
            routes: Vec::new(),
        };
        for job in self.handlers {
            if job.name.trim().is_empty()
                || job.name.len() > 128
                || job.version == 0
                || !(1..=100).contains(&job.attempts)
                || !(1..=86_400_000).contains(&job.timeout_ms)
            {
                return Err(Error::invalid_argument("invalid job definition"));
            }
            let route = hash(&[&self.queue, job.name, &job.version.to_string()]);
            if registry.by_route.contains_key(&route) {
                return Err(Error::invalid_argument(format!(
                    "duplicate job {} v{}",
                    job.name, job.version
                )));
            }
            registry.routes.push(route.clone());
            registry.by_route.insert(route, job);
        }
        JobQueue::start(
            Arc::new(registry),
            store.into(),
            self.concurrency,
            self.poll,
        )
        .await
    }
}

// Length-prefix each component. Neither a Rust type path nor a Rust TypeId is durable.
fn hash(fields: &[&str]) -> String {
    let mut hash = Sha256::new();
    for field in fields {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field.as_bytes());
    }
    hex::encode(hash.finalize())
}

struct Registry {
    routes: Vec<String>,
    by_route: BTreeMap<String, Job>,
    data: DataMap,
}

impl Registry {
    fn ids<E: 'static>(&self, key: &str, parent: &str) -> Result<Vec<JobId>> {
        if key.trim().is_empty() || key.len() > 512 {
            return Err(Error::invalid_argument(
                "job event key must be non-empty and at most 512 bytes",
            ));
        }
        let mut ids = Vec::new();
        for route in &self.routes {
            let job = &self.by_route[route];
            if job.event == TypeId::of::<E>() {
                ids.push(JobId {
                    name: job.name,
                    version: job.version,
                    route: route.clone(),
                    id: hash(&[route, parent, key]),
                });
            }
        }
        if ids.is_empty() {
            return Err(Error::invalid_argument(format!(
                "no job registered for {}",
                std::any::type_name::<E>()
            )));
        }
        Ok(ids)
    }

    fn requests<E: Serialize + 'static>(
        &self,
        ids: &[JobId],
        event: &E,
        depth: u8,
    ) -> Result<Vec<Pending>> {
        let mut value = serde_json::to_value(event)
            .map_err(|_| Error::invalid_argument("job event must be JSON serializable"))?;
        value.sort_all_objects();
        let payload =
            serde_json::to_vec(&value).map_err(|_| Error::invalid_argument("invalid job event"))?;
        if payload.len() > MAX_PAYLOAD || depth > MAX_DEPTH {
            return Err(Error::invalid_argument(
                "job event exceeds 64 KiB or 8 child levels",
            ));
        }
        Ok(ids
            .iter()
            .map(|id| {
                let job = &self.by_route[&id.route];
                Pending {
                    id: id.id.clone(),
                    route: id.route.clone(),
                    payload: payload.clone(),
                    depth,
                    max_attempts: job.attempts,
                    timeout_ms: job.timeout_ms,
                }
            })
            .collect())
    }
}

/// Context for one worker attempt. The stable ID can be used to deduplicate writes.
pub struct JobContext {
    registry: Arc<Registry>,
    id: String,
    attempt: u16,
    depth: u8,
    children: Arc<Mutex<Vec<Pending>>>,
}

impl JobContext {
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }
    #[must_use]
    pub fn attempt(&self) -> u16 {
        self.attempt
    }

    /// Look up an application service registered with [`Jobs::data`].
    pub fn data<T: Send + Sync + 'static>(&self) -> std::result::Result<&T, JobError> {
        self.registry
            .data
            .get::<T>()
            .ok_or(JobError::stop("missing_job_data"))
    }

    /// Stage a child event. Keys are local to this job. Only a successful
    /// attempt publishes the children, atomically with its receipt.
    pub fn emit<E: Serialize + 'static>(&self, key: &str, event: E) -> JobResult {
        let ids = self
            .registry
            .ids::<E>(key, &self.id)
            .map_err(|_| JobError::stop("invalid_child_route"))?;
        let pending = self
            .registry
            .requests(&ids, &event, self.depth + 1)
            .map_err(|_| JobError::stop("invalid_child_event"))?;
        let mut children = self
            .children
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if children.len() + pending.len() > MAX_HANDLERS {
            return Err(JobError::stop("too_many_children"));
        }
        for req in &pending {
            if children
                .iter()
                .any(|old| old.id == req.id && old.payload != req.payload)
            {
                return Err(JobError::stop("conflicting_child_event"));
            }
        }
        children.extend(pending);
        Ok(())
    }
}
