use std::{sync::Arc, time::Duration};

use futures::future::BoxFuture;
use serde::Serialize;
use stonetread_core::{Error, ErrorCode, FinishedRun, ObserverError, Result};
use stonetread_store::jobs::{Claim, JobBackend, JobPoll, JobStatus, Scheduled, Settlement};
use tokio::{
    sync::{Notify, watch},
    task::JoinSet,
};

use tracing::Instrument as _;

use super::{JobId, Registry, attempt};
use crate::{RunObserver, RunRef, Runtime};

struct Worker {
    registry: Arc<Registry>,
    store: Arc<dyn JobBackend>,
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
        mut registry: Registry,
        store: Arc<dyn JobBackend>,
        concurrency: usize,
        poll: Duration,
    ) -> Result<Self> {
        store.check().await?;
        registry.delayed = store.clone().delayed();
        let worker = Arc::new(Worker {
            registry: Arc::new(registry),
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
        self.emit_after(key, event, Duration::ZERO).await
    }

    /// Stage an immediate event in the caller's MySQL transaction. The queue
    /// must use the same MySQL server and database. Workers see committed
    /// events on their next poll or when the caller waits for a committed
    /// job locally. Do not wait for them before committing.
    ///
    /// Roll back the entire transaction on error. The SDK never retries a
    /// host transaction. On a lost response, reuse the original key and event.
    #[cfg(feature = "mysql")]
    pub async fn emit_in<E: Serialize + Send + 'static>(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::MySql>,
        key: &str,
        event: E,
    ) -> Result<Vec<JobId>> {
        let ids = self.ids::<E>(key)?;
        let batch = self.requests(&ids, &event)?;
        self.0
            .worker
            .store
            .mysql_jobs()
            .ok_or_else(|| Error::invalid_argument("expected a MySQL job queue"))?
            .enqueue_in(tx, &batch)
            .await?;
        Ok(ids)
    }

    fn requests<E: Serialize + 'static>(
        &self,
        ids: &[JobId],
        event: &E,
    ) -> Result<Vec<super::Pending>> {
        if *self.0.stop.borrow() {
            return Err(Error::shut_down());
        }
        self.0.worker.registry.requests(ids, event, 0)
    }

    /// Submit an event for execution no earlier than `delay` after first admission,
    /// measured by the backend clock. Identical retries retain the original due time.
    /// A different payload or delay conflicts. Zero is equivalent to [`Self::emit`].
    /// A backend without [`JobBackend::delayed`] rejects positive delays.
    pub async fn emit_after<E: Serialize + Send + 'static>(
        &self,
        key: &str,
        event: E,
        delay: Duration,
    ) -> Result<Vec<JobId>> {
        self.submit(self.ids::<E>(key)?, event, delay).await
    }

    async fn submit<E: Serialize + Send + 'static>(
        &self,
        ids: Vec<JobId>,
        event: E,
        delay: Duration,
    ) -> Result<Vec<JobId>> {
        let worker = &self.0.worker;
        let batch = self.requests(&ids, &event)?;
        if delay.is_zero() {
            worker.store.enqueue(&batch).await?;
        } else {
            let backend = worker.registry.delayed.as_ref().ok_or_else(|| {
                Error::invalid_argument("job backend does not support delayed submissions")
            })?;
            let scheduled = batch
                .into_iter()
                .map(|req| Scheduled::new(req, delay))
                .collect::<Result<Vec<_>>>()?;
            backend.enqueue_after(&scheduled).await?;
        }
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
        let mut first = true;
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
            // A host transaction cannot wake local workers at commit. Wait
            // observes the committed event and can prompt one immediate poll.
            if first && status.attempt == 0 {
                worker.wake.notify_one();
            }
            first = false;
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
    /// event key can start work again. Within each route the oldest receipts
    /// go first. Retain receipts through the last possible retry, cancellation
    /// and child execution. Use a fresh event key for a new occurrence: after
    /// pruning, old IDs still address a reused key, including its surviving children.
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
                    .submit(ids, event, Duration::ZERO)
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
            let poll = self.store.poll(&self.registry.routes);
            let wait = match poll
                .instrument(tracing::debug_span!(target: "stonetread_db", "stonetread.db.job"))
                .await
            {
                Ok(JobPoll::Claimed(claim))
                    if !self.registry.by_route.contains_key(&claim.request.route) =>
                {
                    // A faulty adapter must not dispatch another queue's request or kill this worker.
                    tracing::warn!("job backend returned an unregistered route");
                    self.poll
                }
                Ok(JobPoll::Claimed(claim)) => {
                    // Pass the wake-up on so a burst can fill the worker group.
                    self.wake.notify_one();
                    if let Err(error) = self.execute(&claim).await {
                        tracing::warn!(job_id = %claim.request.id, code = ?error.code(), "job execution or settlement failed");
                    }
                    self.changed.notify_waiters();
                    continue;
                }
                Ok(JobPoll::Expired) => {
                    self.changed.notify_waiters();
                    continue;
                }
                Ok(JobPoll::Idle(next)) => next.map_or(self.poll, |d| d.min(self.poll)),
                Err(error) => {
                    tracing::warn!(code = ?error.code(), "job claim failed");
                    self.poll
                }
            };
            tokio::select! {
                _ = stop.changed() => break,
                () = self.wake.notified() => (),
                () = tokio::time::sleep(wait) => (),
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
            // IDs and attempt numbers can both repeat after a prune.
            if matches!(self.store.owns(claim).await, Ok(false)) {
                return;
            }
        }
    }

    #[tracing::instrument(
        target = "stonetread_db",
        level = "debug",
        name = "stonetread.db.job",
        skip_all
    )]
    async fn execute(&self, claim: &Claim) -> Result<()> {
        // A slow poll response can arrive after cancellation or takeover.
        // Do not even construct the handler until this lease is confirmed.
        if !self.store.owns(claim).await? {
            return Ok(());
        }
        let outcome = tokio::select! {
            outcome = attempt::run(&self.registry, claim) => outcome,
            () = self.revoked(claim) => return Ok(()),
        };
        let has_children = outcome.as_ref().is_ok_and(|batch| !batch.is_empty());
        let result = match outcome {
            Ok(batch) if batch.iter().any(|r| !r.delay().is_zero()) => {
                if let Some(backend) = &self.registry.delayed {
                    backend.settle_after(claim, &batch).await
                } else {
                    self.store
                        .settle(claim, &Settlement::Fail("delayed_jobs_unsupported"))
                        .await?;
                    return Ok(());
                }
            }
            Ok(batch) => {
                let batch = batch
                    .into_iter()
                    .map(Scheduled::into_request)
                    .collect::<Vec<_>>();
                self.store.settle(claim, &Settlement::Success(&batch)).await
            }
            Err(e) if e.retry => self.store.settle(claim, &Settlement::Retry(e.code())).await,
            Err(e) => self.store.settle(claim, &Settlement::Fail(e.code())).await,
        };
        match result {
            Err(error) if has_children && error.code() == ErrorCode::InvalidArgument => {
                self.store
                    .settle(claim, &Settlement::Fail("conflicting_child_event"))
                    .await?;
            }
            Err(error) => return Err(error),
            Ok(true) if has_children => {
                self.wake.notify_one();
            }
            _ => {}
        }
        Ok(())
    }
}
