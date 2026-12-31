//! Caller-side observation of durable work. Local notifications reduce
//! latency, while the timer covers commits made on other workers.
use std::time::Duration;

use stonetread_core::{ErrorCode, Result};
use tokio::sync::watch;

use crate::{engine::Inner, lease::within_store_deadline, settings::WAIT_POLL_MAX};

pub(crate) struct Waiter<'a> {
    inner: &'a Inner,
    changes: watch::Receiver<u64>,
    interval: Duration,
    maximum: Duration,
}

impl<'a> Waiter<'a> {
    pub(crate) fn runs(inner: &'a Inner) -> Self {
        Self::new(inner, inner.settings.worker.flush_interval, WAIT_POLL_MAX)
    }

    pub(crate) fn tasks(inner: &'a Inner) -> Self {
        let poll = Duration::from_millis(500);
        Self::new(inner, poll, poll)
    }

    fn new(inner: &'a Inner, interval: Duration, maximum: Duration) -> Self {
        Self {
            inner,
            changes: inner.changed.subscribe(),
            interval: interval.min(maximum),
            maximum,
        }
    }

    /// Mark once before reading, so a commit during any read in this pass
    /// wakes the next pass immediately.
    pub(crate) fn begin(&mut self) {
        self.changes.mark_unchanged();
    }

    /// Only for repeatable reads. A multi-task wait bounds each root
    /// separately so one slow tree cannot starve the others.
    pub(crate) async fn read<T>(&self, read: impl Future<Output = Result<T>>) -> Result<Option<T>> {
        self.retryable(
            within_store_deadline(self.inner.settings.worker.store_write_timeout, read).await,
        )
    }

    /// For a probe with application callbacks, only time out its store reads.
    pub(crate) fn retryable<T>(&self, result: Result<T>) -> Result<Option<T>> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.code() == ErrorCode::StoreFailed => {
                self.inner.open()?;
                tracing::warn!(%error, "a waiting handle will retry a store read");
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// A completed handle remains readable after shutdown. Only require a
    /// live engine if another poll is needed.
    pub(crate) async fn pause(&mut self) -> Result<()> {
        self.inner.open()?;
        let _ = tokio::time::timeout(self.interval, self.changes.changed()).await;
        self.interval = (self.interval * 2).min(self.maximum);
        Ok(())
    }
}
