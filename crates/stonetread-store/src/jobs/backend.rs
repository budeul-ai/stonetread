//! Public adapter boundary for durable application jobs.
use super::{Claim, DelayedJobs, JobPoll, JobStatus, JobStore, Pending, Settlement, StoreFuture};
use std::{sync::Arc, time::Duration};

/// Storage operations for a group of job workers. Each write is one atomic operation.
/// A backend shared by multiple workers uses a common storage clock for eligibility,
/// expiry, retries and retention. Never hold a storage lock while running a handler.
pub trait JobBackend: Send + Sync + 'static {
    #[cfg(feature = "mysql")]
    #[doc(hidden)]
    fn mysql_jobs(&self) -> Option<&crate::MysqlJobs> {
        None
    }

    /// Opt into storage-clock scheduling after [`Self::check`] succeeds. The worker group
    /// calls this once and shares the returned adapter with submitters and handlers.
    /// Without it the SDK rejects positive delays before admission.
    fn delayed(self: Arc<Self>) -> Option<Arc<dyn DelayedJobs>> {
        None
    }

    /// Check readiness before starting any worker.
    fn check(&self) -> StoreFuture<'_, ()>;

    /// Insert the entire batch or none of it. Existing IDs with the same
    /// [fingerprint](Pending::fingerprint) are left unchanged. Report a
    /// [conflict](super::conflict) for any other reuse, including within a batch.
    fn enqueue<'a>(&'a self, batch: &'a [Pending]) -> StoreFuture<'a, ()>;

    /// Pick a due request or expired attempt on the supplied routes only.
    /// Persist [a fresh token](Claim::next) and the [deadline](Pending::lease_time)
    /// before returning a claim. On exhaustion mark it failed with `lease_expired`,
    /// discard the payload, and return [`JobPoll::Expired`].
    fn poll<'a>(&'a self, routes: &'a [String]) -> StoreFuture<'a, JobPoll>;

    /// As [`Self::poll`], skipping exhausted attempts until work is found or the queue is idle.
    fn claim<'a>(&'a self, routes: &'a [String]) -> StoreFuture<'a, Option<Claim>> {
        Box::pin(async move {
            loop {
                match self.poll(routes).await? {
                    JobPoll::Claimed(claim) => return Ok(Some(claim)),
                    JobPoll::Expired => {}
                    JobPoll::Idle(_) => return Ok(None),
                }
            }
        })
    }

    /// True only while this job ID and token still own an unexpired execution lease.
    fn owns<'a>(&'a self, claim: &'a Claim) -> StoreFuture<'a, bool>;

    /// Commit [`Settlement::decision`] and all successful children together.
    /// Recheck ownership before child conflicts and at commit, including after lock waits.
    /// A cancelled or expired lease returns `false` without changing anything. A child
    /// conflict rolls back the batch and returns [`super::conflict`] to the owning worker.
    fn settle<'a>(&'a self, claim: &'a Claim, outcome: &'a Settlement<'_>)
    -> StoreFuture<'a, bool>;

    /// Read the receipt for the exact route and ID, if it has not been pruned.
    fn status<'a>(&'a self, route: &'a str, id: &'a str) -> StoreFuture<'a, Option<JobStatus>>;

    /// Cancel a queued or running job once. Revoke its lease and discard the payload.
    fn cancel<'a>(&'a self, route: &'a str, id: &'a str) -> StoreFuture<'a, bool>;

    /// Remove up to `limit` terminal receipts older than or equal to `age`, oldest first.
    fn prune<'a>(&'a self, route: &'a str, age: Duration, limit: u32) -> StoreFuture<'a, u64>;
}

impl JobBackend for JobStore {
    #[cfg(feature = "mysql")]
    fn mysql_jobs(&self) -> Option<&crate::MysqlJobs> {
        match self {
            Self::Mysql(jobs) => Some(jobs),
            Self::Memory(_) => None,
        }
    }

    fn delayed(self: Arc<Self>) -> Option<Arc<dyn DelayedJobs>> {
        Some(self)
    }

    fn check(&self) -> StoreFuture<'_, ()> {
        Box::pin(self.check())
    }

    fn enqueue<'a>(&'a self, batch: &'a [Pending]) -> StoreFuture<'a, ()> {
        Box::pin(self.enqueue(batch))
    }

    fn poll<'a>(&'a self, routes: &'a [String]) -> StoreFuture<'a, JobPoll> {
        Box::pin(self.poll(routes))
    }

    fn owns<'a>(&'a self, claim: &'a Claim) -> StoreFuture<'a, bool> {
        Box::pin(self.owns(claim))
    }

    fn settle<'a>(
        &'a self,
        claim: &'a Claim,
        outcome: &'a Settlement<'_>,
    ) -> StoreFuture<'a, bool> {
        Box::pin(self.settle(claim, outcome))
    }

    fn status<'a>(&'a self, route: &'a str, id: &'a str) -> StoreFuture<'a, Option<JobStatus>> {
        Box::pin(self.status(route, id))
    }

    fn cancel<'a>(&'a self, route: &'a str, id: &'a str) -> StoreFuture<'a, bool> {
        Box::pin(self.cancel(route, id))
    }

    fn prune<'a>(&'a self, route: &'a str, age: Duration, limit: u32) -> StoreFuture<'a, u64> {
        Box::pin(self.prune(route, age, limit))
    }
}
