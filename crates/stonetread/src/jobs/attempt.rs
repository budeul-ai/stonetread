//! Run one application handler and stage its children. Only the worker
//! checks ownership and commits the result to the store.
use std::{
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures::FutureExt;
use serde::Serialize;
use stonetread_store::jobs::{Claim, Scheduled};

use super::{JobError, JobResult, Registry};

const MAX_CHILDREN: usize = 64;

pub(super) async fn run(
    registry: &Arc<Registry>,
    claim: &Claim,
) -> Result<Vec<Scheduled>, JobError> {
    let req = &claim.request;
    let job = &registry.by_route[&req.route];
    let children = Arc::new(Mutex::new(Vec::new()));
    let cx = JobContext {
        registry: registry.clone(),
        children: children.clone(),
        id: req.id.clone(),
        attempt: claim.attempt,
        depth: req.depth,
    };
    let call = AssertUnwindSafe(async move { (job.call)(cx, &req.payload).await }).catch_unwind();
    match tokio::time::timeout(Duration::from_millis(req.timeout_ms.into()), call).await {
        Ok(Ok(result)) => result?,
        Ok(Err(_)) => return Err(JobError::stop("panic")),
        Err(_) => return Err(JobError::retry("timeout")),
    }

    // A handler that moved its context to another task can still be staging
    // children. Never commit an incomplete batch.
    let staged = Arc::into_inner(children).ok_or(JobError::stop("job_context_escaped"))?;
    Ok(staged
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner))
}

/// Context for one worker attempt. The stable ID can be used to deduplicate writes.
pub struct JobContext {
    registry: Arc<Registry>,
    id: String,
    attempt: u16,
    depth: u8,
    children: Arc<Mutex<Vec<Scheduled>>>,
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

    /// Look up an application service registered with [`super::Jobs::data`].
    pub fn data<T: Send + Sync + 'static>(&self) -> std::result::Result<&T, JobError> {
        self.registry
            .data
            .get::<T>()
            .ok_or(JobError::stop("missing_job_data"))
    }

    /// Stage a child event. Keys are local to this job. Only a successful
    /// attempt publishes the children, atomically with its receipt.
    pub fn emit<E: Serialize + 'static>(&self, key: &str, event: E) -> JobResult {
        self.emit_after(key, event, Duration::ZERO)
    }

    /// Stage a child whose delay starts when the parent succeeds. An unsuccessful
    /// attempt publishes nothing. Reusing a key must match both payload and delay.
    /// Zero behaves like [`Self::emit`]. Unsupported positive delays return an error.
    pub fn emit_after<E: Serialize + 'static>(
        &self,
        key: &str,
        event: E,
        delay: Duration,
    ) -> JobResult {
        if !delay.is_zero() && self.registry.delayed.is_none() {
            return Err(JobError::stop("delayed_jobs_unsupported"));
        }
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
        // Each route occurs once in this event. Check the whole batch
        // against previous emits before changing the staged set.
        let mut additions = Vec::new();
        for req in pending {
            if let Some(old) = children.iter().find(|old| old.request().id == req.id) {
                if old.request().payload != req.payload || old.delay() != delay {
                    return Err(JobError::stop("conflicting_child_event"));
                }
            } else {
                additions.push(
                    Scheduled::new(req, delay).map_err(|_| JobError::stop("invalid_job_delay"))?,
                );
            }
        }
        if children.len() + additions.len() > MAX_CHILDREN {
            return Err(JobError::stop("too_many_children"));
        }
        children.extend(additions);
        Ok(())
    }
}
