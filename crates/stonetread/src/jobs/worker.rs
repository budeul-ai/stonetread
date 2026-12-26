use std::{
    panic::AssertUnwindSafe,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures::{FutureExt, future::BoxFuture};
use serde::Serialize;
use stonetread_core::{Error, ErrorCode, FinishedRun, ObserverError, Result};
use stonetread_store::jobs::{Claim, JobStatus, JobStore, Settlement};
use tokio::{
    sync::{Notify, watch},
    task::JoinSet,
};

use super::{JobContext, JobError, JobId, Registry};
use crate::{RunObserver, RunRef, Runtime};

struct Worker {
    registry: Arc<Registry>,
    store: JobStore,
    wake: Notify,
    changed: Notify,
    cancelled: Notify,
    poll: Duration,
}

struct Inner {
    worker: Arc<Worker>,
    stop: watch::Sender<bool>,
    tasks: tokio::sync::Mutex<JoinSet<()>>,
}

/// Clones share workers. Dropping the last clone aborts them. For a graceful stop
/// call [`Self::shutdown`] after the runtime has finished its observers.
#[derive(Clone)]
pub struct JobQueue(Arc<Inner>);

impl JobQueue {
    pub(super) async fn start(
        registry: Arc<Registry>,
        store: JobStore,
        concurrency: usize,
        poll: Duration,
    ) -> Result<Self> {
        store.check().await?;
        let worker = Arc::new(Worker {
            registry,
            store,
            wake: Notify::new(),
            changed: Notify::new(),
            cancelled: Notify::new(),
            poll,
        });
        let (stop, _) = watch::channel(false);
        let mut tasks = JoinSet::new();
        for _ in 0..concurrency {
            tasks.spawn(worker.clone().run(stop.subscribe()));
        }
        Ok(Self(Arc::new(Inner {
            worker,
            stop,
            tasks: tokio::sync::Mutex::new(tasks),
        })))
    }

    /// Submit an event to all its handlers and return IDs in registration order.
    /// Reusing a key with different input is an error, including after completion.
    pub async fn emit<E: Serialize + Send + 'static>(
        &self,
        key: &str,
        event: E,
    ) -> Result<Vec<JobId>> {
        self.submit(self.ids::<E>(key)?, event).await
    }

    async fn submit<E: Serialize + Send + 'static>(
        &self,
        ids: Vec<JobId>,
        event: E,
    ) -> Result<Vec<JobId>> {
        if *self.0.stop.borrow() {
            return Err(Error::shut_down());
        }
        let worker = &self.0.worker;
        let batch = worker.registry.requests(&ids, &event, 0)?;
        worker.store.enqueue(&batch).await?;
        worker.wake.notify_one();
        Ok(ids)
    }

    /// Rebuild IDs without submitting, for example after a lost response.
    pub fn ids<E: 'static>(&self, key: &str) -> Result<Vec<JobId>> {
        self.0.worker.registry.ids::<E>(key, "")
    }

    /// Look up the jobs that [`Self::observer`] would submit for this run.
    /// Run IDs are scoped. A named conversation and an independent execution
    /// never share an event, even if both IDs coincide.
    pub fn ids_for_run<E: 'static>(&self, run: &RunRef) -> Result<Vec<JobId>> {
        let key = super::hash(&[&run.scope.storage_key(), run.run_id.as_str()]);
        self.0.worker.registry.ids::<E>(&key, "run")
    }

    fn check_id(&self, id: &JobId) -> Result<()> {
        if !self.0.worker.registry.by_route.contains_key(&id.route) {
            return Err(Error::invalid_argument("job does not belong to this queue"));
        }
        Ok(())
    }

    /// Read one receipt. `None` means it has not been submitted or has been pruned.
    pub async fn status(&self, id: &JobId) -> Result<Option<JobStatus>> {
        self.check_id(id)?;
        self.0.worker.store.status(&id.route, &id.id).await
    }

    /// Wait for a terminal receipt. Dropping this future leaves the job running.
    /// Use a caller-supplied timeout to bound a wait across restarts.
    pub async fn wait(&self, id: &JobId) -> Result<JobStatus> {
        let worker = &self.0.worker;
        loop {
            let changed = worker.changed.notified();
            let status = self
                .status(id)
                .await?
                .ok_or_else(|| Error::invalid_argument("unknown or pruned job"))?;
            if status.state.is_terminal() {
                return Ok(status);
            }
            if *self.0.stop.borrow() {
                return Err(Error::shut_down());
            }
            tokio::select! {
                () = changed => (),
                () = tokio::time::sleep(worker.poll) => (),
            }
        }
    }

    /// Prevent a pending or running attempt from committing or emitting children.
    /// In-flight external effects cannot be rolled back.
    pub async fn cancel(&self, id: &JobId) -> Result<bool> {
        self.check_id(id)?;
        let cancelled = self.0.worker.store.cancel(&id.route, &id.id).await?;
        if cancelled {
            self.0.worker.cancelled.notify_waiters();
            self.0.worker.changed.notify_waiters();
        }
        Ok(cancelled)
    }

    /// Remove at most `limit` terminal receipts of registered handlers. A pruned
    /// event key can start work again. Retain receipts longer than the replay window.
    pub async fn prune(&self, age: Duration, limit: u32) -> Result<u64> {
        let worker = &self.0.worker;
        let mut left = limit;
        for route in &worker.registry.routes {
            if left == 0 {
                break;
            }
            let count = worker.store.prune(route, age, left).await?;
            left = left.saturating_sub(u32::try_from(count).unwrap_or(u32::MAX));
        }
        Ok(u64::from(limit - left))
    }

    /// Adapt a run completion into an event for [`crate::RuntimeBuilder::observer`].
    /// Return `None` to skip it. Stable IDs come from the run and scope. The
    /// callback waits for admission only. Map redeliveries to the same event.
    pub fn observer<E, F>(&self, map: F) -> impl RunObserver + use<E, F>
    where
        E: Serialize + Send + 'static,
        F: Fn(&FinishedRun) -> Option<E> + Send + Sync + 'static,
    {
        Observer(self.clone(), map)
    }

    /// Stop taking work. Allow ten seconds for running jobs. Unfinished claims
    /// can be recovered after their leases expire, subject to the attempt limit.
    pub async fn shutdown(&self) {
        self.0.stop.send_replace(true);
        self.0.worker.changed.notify_waiters();
        let mut tasks = self.0.tasks.lock().await;
        let drain = async { while tasks.join_next().await.is_some() {} };
        if tokio::time::timeout(Duration::from_secs(10), drain)
            .await
            .is_err()
        {
            tasks.shutdown().await;
        }
    }
}

struct Observer<F>(JobQueue, F);
impl<E, F> RunObserver for Observer<F>
where
    E: Serialize + Send + 'static,
    F: Fn(&FinishedRun) -> Option<E> + Send + Sync + 'static,
{
    fn run_finished<'a>(
        &'a self,
        _: &'a Runtime,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, std::result::Result<(), ObserverError>> {
        Box::pin(async move {
            if let Some(event) = (self.1)(run) {
                let ids = self
                    .0
                    .ids_for_run::<E>(&RunRef::new(&run.scope, &run.run_id))?;
                self.0
                    .submit(ids, event)
                    .await
                    .map_err(|e| ObserverError::new(e.to_string()))?;
            }
            Ok(())
        })
    }
}

impl Worker {
    async fn run(self: Arc<Self>, mut stop: watch::Receiver<bool>) {
        while !*stop.borrow() {
            match self.store.claim(&self.registry.routes).await {
                Ok(Some(claim)) => {
                    // Pass the wake-up on so a burst can fill the worker group.
                    self.wake.notify_one();
                    if let Err(error) = self.execute(&claim).await {
                        tracing::warn!(job_id = %claim.request.id, code = ?error.code(), "job settlement failed");
                    }
                    self.changed.notify_waiters();
                    continue;
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(code = ?error.code(), "job claim failed"),
            }
            tokio::select! {
                _ = stop.changed() => break,
                () = self.wake.notified() => (),
                () = tokio::time::sleep(self.poll) => (),
            }
        }
    }

    // Stopping a future cannot undo remote effects. The lease check in settle
    // remains authoritative even when a local cancellation notification is missed.
    async fn revoked(&self, claim: &Claim) {
        loop {
            tokio::select! {
                () = self.cancelled.notified() => (),
                () = tokio::time::sleep(Duration::from_secs(1)) => (),
            }
            let req = &claim.request;
            if let Ok(status) = self.store.status(&req.route, &req.id).await
                && status.is_none_or(|s| {
                    s.state != super::JobState::Running || s.attempt != claim.attempt
                })
            {
                return;
            }
        }
    }

    async fn execute(&self, claim: &Claim) -> Result<()> {
        let req = &claim.request;
        let job = &self.registry.by_route[&req.route];
        let children = Arc::new(Mutex::new(Vec::new()));
        let cx = JobContext {
            registry: self.registry.clone(),
            children: children.clone(),
            id: req.id.clone(),
            attempt: claim.attempt,
            depth: req.depth,
        };
        let call =
            AssertUnwindSafe(async move { (job.call)(cx, &req.payload).await }).catch_unwind();
        let outcome = match tokio::select! {
            outcome = tokio::time::timeout(Duration::from_millis(req.timeout_ms.into()), call) => outcome,
            () = self.revoked(claim) => return Ok(()),
        } {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(JobError::stop("panic")),
            Err(_) => Err(JobError::retry("timeout")),
        };
        let staged = Arc::into_inner(children).map(|lock| {
            lock.into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        });
        let settlement = match (outcome, &staged) {
            (Ok(()), Some(batch)) => Settlement::Success(batch),
            (Ok(()), None) => Settlement::Fail("job_context_escaped"),
            (Err(e), _) if e.retry => Settlement::Retry(e.code()),
            (Err(e), _) => Settlement::Fail(e.code()),
        };
        match self.store.settle(claim, &settlement).await {
            Err(error) if error.code() == ErrorCode::InvalidArgument => {
                self.store
                    .settle(claim, &Settlement::Fail("conflicting_child_event"))
                    .await?;
            }
            Err(error) => return Err(error),
            Ok(true) if matches!(settlement, Settlement::Success(batch) if !batch.is_empty()) => {
                self.wake.notify_one();
            }
            _ => {}
        }
        Ok(())
    }
}
