//! Concurrency limits, deadlines, failure reporting and retries shared by structural
//! writes and event batches. The writer loop never waits for a store operation.
use std::error::Error as _;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use stonetread_core::{Error, ErrorCode, EventTranslator, Result, Store};
use tokio::sync::Semaphore;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::clock::Freeze;
use crate::lease::Health;
use crate::settings::{WRITE_JOBS, WRITE_RETRY_WAITS};

/// What jobs and the cycle call need, shared with the writer task and the shutdown.
#[derive(Clone)]
pub(crate) struct Jobs {
    pub(super) store: Arc<dyn Store>,
    pub(super) reads: crate::body::StoreReads,
    pub(super) translator: Arc<dyn EventTranslator>,
    health: Arc<Health>,
    freeze: Freeze,
    permits: Arc<Semaphore>,
    pub(super) write_timeout: Duration,
    retry_for: Option<Duration>,
    pub(crate) unresponsive: CancellationToken,
    pub(crate) activity: Arc<crate::status::WriteActivity>,
    /// Shutdown's last step: every job and cycle call still running stops.
    pub(super) stop: CancellationToken,
    pub(super) tracker: TaskTracker,
}

impl Jobs {
    pub(crate) fn new(
        store: Arc<dyn Store>,
        translator: Arc<dyn EventTranslator>,
        health: Arc<Health>,
        freeze: Freeze,
        settings: &crate::settings::EngineSettings,
    ) -> Self {
        Self {
            reads: crate::body::StoreReads::new(store.clone()),
            store,
            translator,
            health,
            freeze,
            permits: Arc::new(Semaphore::new(WRITE_JOBS)),
            write_timeout: settings.worker.store_write_timeout,
            retry_for: settings.worker.store_retry_for,
            unresponsive: CancellationToken::new(),
            activity: Arc::default(),
            stop: CancellationToken::new(),
            tracker: TaskTracker::new(),
        }
    }

    /// Waits for the jobs and cycle calls in flight (shutdown), until `deadline`.
    pub(crate) async fn wait(&self, deadline: tokio::time::Instant) -> bool {
        self.tracker.close();
        let done = tokio::time::timeout_at(deadline, self.tracker.wait())
            .await
            .is_ok();
        self.tracker.reopen();
        done
    }

    /// Stops every job and cycle call still running (shutdown, after the margin).
    pub(crate) fn abort(&self) {
        self.stop.cancel();
    }

    /// Acquire capacity before polling the store future; waiting for capacity does not make
    /// the commit uncertain. A retry's deadline includes this wait as well as the I/O.
    pub(super) async fn try_once<T>(
        &self,
        call: impl Future<Output = Result<T>>,
        pooled: bool,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<T> {
        let capacity = async {
            let permit = if pooled {
                self.permits.acquire().await.ok()
            } else {
                None
            };
            self.freeze.pass().await;
            permit
        };
        let _permit = if let Some(end) = deadline {
            tokio::time::timeout_at(end, capacity)
                .await
                .map_err(|_| Error::store("the store retry window expired waiting for capacity"))?
        } else {
            capacity.await
        };
        let timeout = deadline.map_or(self.write_timeout, |end| {
            self.write_timeout
                .min(end.saturating_duration_since(tokio::time::Instant::now()))
        });
        if timeout.is_zero() {
            return Err(Error::store(
                "the store retry window expired before dispatch",
            ));
        }
        self.bounded(timeout, call).await
    }

    pub(super) async fn bounded<T>(
        &self,
        timeout: Duration,
        call: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let _active = self.activity.begin();
        let result =
            match tokio::time::timeout(timeout, AssertUnwindSafe(call).catch_unwind()).await {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => {
                    self.unresponsive.cancel();
                    Err(Error::store(
                        "a store operation panicked; its commit is unknown",
                    ))
                }
                Err(elapsed) => {
                    self.activity
                        .timeouts
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    Err(
                        Error::store("the store operation timed out; its commit is unknown")
                            .with_source(elapsed),
                    )
                }
            };
        self.health.record(result)
    }

    /// Retry a fenced operation with its original input. A failed grouped event write is
    /// already the first attempt for each constituent run.
    pub(super) async fn with_retries<I: Clone, T, F: Future<Output = Result<T>>>(
        &self,
        first_failure: Option<Error>,
        input: I,
        call: impl Fn(I) -> F,
    ) -> Result<T> {
        // Prepare the same payload for each attempt outside its I/O deadline.
        // The store method itself runs inside bounded, including any synchronous work.
        let attempt = || {
            let input = input.clone();
            let call = &call;
            async move { call(input).await }
        };
        let mut error = match first_failure {
            Some(error) => error,
            None => match self.try_once(attempt(), true, None).await {
                Ok(value) => return Ok(value),
                Err(error) => error,
            },
        };
        let deadline = self
            .retry_for
            .map(|duration| tokio::time::Instant::now() + duration);
        let mut waits = WRITE_RETRY_WAITS.into_iter();
        let mut uncertain_timeout = false;
        loop {
            if error.code() != ErrorCode::StoreFailed {
                return Err(error);
            }
            uncertain_timeout |= error
                .source()
                .is_some_and(<dyn std::error::Error>::is::<tokio::time::error::Elapsed>);
            let wait = waits
                .next()
                .or_else(|| self.retry_for.map(|_| WRITE_RETRY_WAITS[2]));
            let Some(wait) = wait.filter(|wait| {
                deadline.is_none_or(|end| tokio::time::Instant::now() + *wait < end)
            }) else {
                if uncertain_timeout {
                    tracing::error!(
                        "a timed out write could not be reconciled within its retries; stopping this worker"
                    );
                    self.unresponsive.cancel();
                }
                return Err(error);
            };
            tracing::warn!(%error, ?wait, "a write failed; making it again");
            tokio::time::sleep(wait).await;
            self.activity
                .retries
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            match self.try_once(attempt(), true, deadline).await {
                Ok(value) => return Ok(value),
                Err(next) => error = next,
            }
        }
    }
}
