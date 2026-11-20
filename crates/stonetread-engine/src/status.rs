//! Worker-local counters and the shared observer backlog exposed to application health probes.
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::Serialize;

/// A local worker's readiness and activity, plus the outstanding observer rows in its store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkerStatus {
    /// This worker can accept run ownership.
    pub ready: bool,
    /// Running attempts whose leases this worker maintains.
    pub held_runs: usize,
    /// Time from queueing to the latest start here, measured by the store clock.
    pub last_queue_wait_ms: u64,
    /// Successful takeover claims since startup.
    pub takeovers: u64,
    /// Time spent on the longest currently outstanding fenced operation or its commit reconciliation.
    pub oldest_write_ms: u64,
    /// Fenced write retries since startup.
    pub write_retries: u64,
    /// Fenced writes or commit reconciliations that timed out since startup.
    pub write_timeouts: u64,
    /// Failed event-log reads scheduled for another attempt by this process.
    pub tail_read_retries: u64,
    /// Undelivered, unabandoned observer rows across this worker's store.
    pub undelivered_observers: u64,
}

pub(crate) fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[derive(Default)]
pub(crate) struct WriteActivity {
    next: AtomicU64,
    active: Mutex<BTreeSet<(Instant, u64)>>,
    pub(crate) retries: AtomicU64,
    pub(crate) timeouts: AtomicU64,
}

impl WriteActivity {
    pub(crate) fn begin(&self) -> ActiveWrite<'_> {
        let key = (Instant::now(), self.next.fetch_add(1, Ordering::Relaxed));
        self.active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key);
        ActiveWrite {
            activity: self,
            key,
        }
    }

    pub(crate) fn oldest_ms(&self) -> u64 {
        self.active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .first()
            .map_or(0, |(start, _)| millis(start.elapsed()))
    }
}

pub(crate) struct ActiveWrite<'a> {
    activity: &'a WriteActivity,
    key: (Instant, u64),
}

impl Drop for ActiveWrite<'_> {
    fn drop(&mut self) {
        self.activity
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.key);
    }
}
