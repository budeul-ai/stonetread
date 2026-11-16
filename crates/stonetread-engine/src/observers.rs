//! `ObserverDispatcher`: tells the application's observers of every finished run, at least once
//! (runtime.md "끝난 run 알리기"; storage.md "observer").
//!
//! The finishing process delivers at once, in a task of its own, while the rows are held for
//! it (`OBSERVER_HOLD`). Every process's sweep delivers the rows that are due: a hold that
//! lapsed, or a retry after a failure. A row whose observer this process does not have is left
//! for one that does.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use futures::FutureExt;
use stonetread_core::{ObserverRow, RunFinishedHandler, RunRef, Store};
use tokio::task::{AbortHandle, JoinHandle};
use tokio_util::task::TaskTracker;

use crate::clock::{Freeze, LocalClock};
use crate::handle::finished_run;
use crate::lease::Health;
use crate::limits;
use crate::settings::{OBSERVER_HOLD, OBSERVER_MAX_FAILURES, OBSERVER_MAX_RETRY, SWEEP_LIMIT};

pub(crate) struct ObserverDispatcher {
    store: Arc<dyn Store>,
    handlers: Vec<(String, Arc<dyn RunFinishedHandler>)>,
    health: Arc<Health>,
    freeze: Freeze,
    clock: LocalClock,
    deliveries: TaskTracker,
    /// The rows in delivery on this engine, at most one delivery each (review E8).
    in_flight: Arc<Mutex<HashMap<(RunRef, String), InFlight>>>,
    next: Mutex<u64>,
}

/// One delivery in flight.
struct InFlight {
    id: u64,
    started: Instant,
    failures: u32,
    abort: AbortHandle,
}

/// What a delivery that did not return within its hold is failed with (7A.69).
const HUNG: &str = "the observer did not return within 30 s";

impl ObserverDispatcher {
    pub(crate) fn new(
        store: Arc<dyn Store>,
        handlers: Vec<(String, Arc<dyn RunFinishedHandler>)>,
        health: Arc<Health>,
        freeze: Freeze,
        clock: LocalClock,
    ) -> Self {
        Self {
            store,
            handlers,
            health,
            freeze,
            clock,
            deliveries: TaskTracker::new(),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            next: Mutex::new(0),
        }
    }

    fn in_flight(&self) -> MutexGuard<'_, HashMap<(RunRef, String), InFlight>> {
        self.in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The registered names; `finish_run` writes one row for each.
    pub(crate) fn names(&self) -> Vec<String> {
        self.handlers.iter().map(|(name, _)| name.clone()).collect()
    }

    /// After this process finished a run: one delivery per observer, not awaited (runtime.md
    /// "다음 run은 observer를 기다리지 않는다").
    pub(crate) fn deliver_finished(&self, run: &RunRef) {
        for (name, handler) in &self.handlers {
            let _ = self.spawn(run.clone(), name.clone(), handler.clone(), 0);
        }
    }

    /// One round: the rows that are due, claimed one by one. Returns the deliveries started, so
    /// a manual tick can wait for them.
    pub(crate) async fn round(&self) -> Vec<JoinHandle<()>> {
        self.fail_hung().await;
        self.freeze.pass().await;
        let due = match self
            .health
            .record(self.store.due_observers(SWEEP_LIMIT).await)
        {
            Ok(due) => due,
            Err(error) => {
                tracing::warn!(%error, "due observer rows could not be read");
                return Vec::new();
            }
        };
        let mut started = Vec::new();
        for ObserverRow {
            run,
            observer,
            attempt,
        } in due
        {
            // A row whose observer this process does not have is left alone (runtime.md "자기에게
            // 없는 이름의 observer 행은 집지 않는다").
            let Some(handler) = self.handler(&observer) else {
                continue;
            };
            // At most one delivery of a row at a time here (review E8).
            if self
                .in_flight()
                .contains_key(&(run.clone(), observer.clone()))
            {
                continue;
            }
            self.freeze.pass().await;
            let claimed = self.health.record(
                self.store
                    .claim_observer(&run, &observer, OBSERVER_HOLD)
                    .await,
            );
            match claimed {
                Ok(true) => started.extend(self.spawn(run, observer, handler, attempt)),
                Ok(false) => {}
                Err(error) => tracing::warn!(%error, "an observer row could not be claimed"),
            }
        }
        started
    }

    fn handler(&self, name: &str) -> Option<Arc<dyn RunFinishedHandler>> {
        self.handlers
            .iter()
            .find(|(registered, _)| registered == name)
            .map(|(_, handler)| handler.clone())
    }

    /// A delivery, unless the row is in delivery here already.
    fn spawn(
        &self,
        run: RunRef,
        name: String,
        handler: Arc<dyn RunFinishedHandler>,
        failures: u32,
    ) -> Option<JoinHandle<()>> {
        let key = (run.clone(), name.clone());
        // Held across the spawn, so the delivery forgets its entry only after it is recorded.
        let mut in_flight = self.in_flight();
        if in_flight.contains_key(&key) {
            return None;
        }
        let id = {
            let mut next = self.next.lock().unwrap_or_else(PoisonError::into_inner);
            *next += 1;
            *next
        };
        let store = self.store.clone();
        let entries = self.in_flight.clone();
        let forget = key.clone();
        let handle = self.deliveries.spawn(async move {
            deliver(store, run, name, handler, failures).await;
            let mut entries = entries.lock().unwrap_or_else(PoisonError::into_inner);
            if entries.get(&forget).is_some_and(|entry| entry.id == id) {
                entries.remove(&forget);
            }
        });
        in_flight.insert(
            key,
            InFlight {
                id,
                started: self.clock.now(),
                failures,
                abort: handle.abort_handle(),
            },
        );
        Some(handle)
    }

    /// The deliveries that have not returned within their hold, by this engine's clock: each is
    /// dropped here and is a failed attempt (review E8, 7A.69).
    async fn fail_hung(&self) {
        let now = self.clock.now();
        let hung: Vec<((RunRef, String), u32)> = {
            let mut in_flight = self.in_flight();
            let keys: Vec<_> = in_flight
                .iter()
                .filter(|(_, entry)| now.saturating_duration_since(entry.started) >= OBSERVER_HOLD)
                .map(|(key, _)| key.clone())
                .collect();
            keys.into_iter()
                .filter_map(|key| {
                    let entry = in_flight.remove(&key)?;
                    entry.abort.abort();
                    Some((key, entry.failures))
                })
                .collect()
        };
        for ((run, name), failures) in hung {
            let failures = failures + 1;
            tracing::warn!(observer = %name, failures, "an observer did not return within its hold");
            self.freeze.pass().await;
            if let Err(error) = self.health.record(
                self.store
                    .observer_failed(&run, &name, HUNG, retry_in(failures))
                    .await,
            ) {
                tracing::warn!(%error, observer = %name, "an observer's row could not be updated");
            }
        }
    }

    /// Waits for the deliveries in flight, until `deadline`.
    pub(crate) async fn wait(&self, deadline: tokio::time::Instant) {
        self.deliveries.close();
        let _ = tokio::time::timeout_at(deadline, self.deliveries.wait()).await;
        self.deliveries.reopen();
    }

    /// Every delivery in flight stops (shutdown's deadline, or the process dies); their rows
    /// come back when their hold lapses.
    pub(crate) fn abort_all(&self) {
        for (_, entry) in self.in_flight().drain() {
            entry.abort.abort();
        }
    }
}

/// One delivery: read the run, call the observer, remove the row or schedule the next try.
async fn deliver(
    store: Arc<dyn Store>,
    run: RunRef,
    name: String,
    handler: Arc<dyn RunFinishedHandler>,
    failures: u32,
) {
    let read = match store.run(&run).await {
        Ok(Some(record)) => finished_run(&*store, &record).await,
        // The row went with its thread (a purge); nothing is left to tell.
        Ok(None) => return,
        Err(error) => Err(error),
    };
    let finished = match read {
        Ok(finished) => finished,
        Err(error) => {
            // A failed try like any other: the backoff and the abandon rule apply. Only if this
            // write fails too does the hold lapse by itself (the lead's ruling on the phase 3
            // report).
            let failures = failures + 1;
            let reason = format!("the finished run could not be read: {error}");
            tracing::warn!(observer = %name, %error, failures, "a finished run could not be read for its observer");
            if let Err(error) = store
                .observer_failed(
                    &run,
                    &name,
                    &limits::error_text(&reason),
                    retry_in(failures),
                )
                .await
            {
                tracing::warn!(%error, observer = %name, "an observer's row could not be updated");
            }
            return;
        }
    };
    let called = tokio::time::timeout(
        OBSERVER_HOLD,
        AssertUnwindSafe(handler.run_finished(&finished)).catch_unwind(),
    )
    .await;
    let failed = match called {
        Ok(Ok(Ok(()))) => None,
        Ok(Ok(Err(error))) => Some(error.message().to_owned()),
        Ok(Err(_)) => Some("the observer panicked".to_owned()),
        // A delivery is bounded by its hold (review E8, 7A.69).
        Err(_) => Some(HUNG.to_owned()),
    };
    let result = match failed {
        None => store.observer_delivered(&run, &name).await,
        Some(error) => {
            let failures = failures + 1;
            tracing::warn!(observer = %name, %error, failures, "an observer failed");
            store
                .observer_failed(&run, &name, &limits::error_text(&error), retry_in(failures))
                .await
        }
    };
    if let Err(error) = result {
        tracing::warn!(%error, observer = %name, "an observer's row could not be updated");
    }
}

/// When to try again after `failures` failed deliveries: 1, 2, 4, .. seconds, at most 300; none
/// after the eighth, and the row is abandoned (runtime.md "끝난 run 알리기").
fn retry_in(failures: u32) -> Option<Duration> {
    if failures >= OBSERVER_MAX_FAILURES {
        return None;
    }
    let seconds = 1u64 << failures.saturating_sub(1).min(16);
    Some(Duration::from_secs(seconds).min(OBSERVER_MAX_RETRY))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_observer_is_tried_again_after_one_two_four_seconds_and_abandoned_after_eight_failures() {
        let waits: Vec<_> = (1..=8).map(retry_in).collect();
        assert_eq!(
            waits,
            [1, 2, 4, 8, 16, 32, 64]
                .map(|s| Some(Duration::from_secs(s)))
                .into_iter()
                .chain([None])
                .collect::<Vec<_>>()
        );
    }
}
