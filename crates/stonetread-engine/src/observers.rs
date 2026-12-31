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
use crate::settings::{OBSERVER_HOLD, OBSERVER_MAX_RETRY, SWEEP_LIMIT};

// A late ack for the interruption must never consume the cancellation.
use stonetread_core::store::STOP_OBSERVER_PREFIX as STOP;
pub(crate) fn stop_key(name: &str) -> String {
    format!("{STOP}{name}")
}

pub(crate) struct Registration {
    pub(crate) name: String,
    pub(crate) stop: Option<String>,
    pub(crate) handler: Arc<dyn RunFinishedHandler>,
}

pub(crate) fn stop_names(observers: &[Registration]) -> Vec<String> {
    observers.iter().filter_map(|o| o.stop.clone()).collect()
}

pub(crate) struct ObserverDispatcher {
    store: Arc<dyn Store>,
    handlers: Vec<Registration>,
    /// The engine's own observer, which delivers a sub-agent's end to its parent. Only a
    /// sub-agent's finish has a row for it.
    subagents: Arc<dyn RunFinishedHandler>,
    health: Arc<Health>,
    freeze: Freeze,
    clock: LocalClock,
    deliveries: TaskTracker,
    /// The rows in delivery on this engine, at most one delivery each.
    in_flight: Arc<Mutex<HashMap<(RunRef, String), InFlight>>>,
    next: Mutex<u64>,
    /// How long a failing observer is tried again, from the run's finish.
    retry_for: Duration,
    retired: Vec<String>,
    closed: std::sync::atomic::AtomicBool,
}

/// One delivery in flight.
struct InFlight {
    id: u64,
    started: Instant,
    failures: u32,
    stopped_at: Option<time::UtcDateTime>,
    abort: AbortHandle,
}

/// What a delivery that did not return within its hold is failed with.
const HUNG: &str = "the observer did not return within 30 s";

impl ObserverDispatcher {
    // One argument per part the dispatcher is made of.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        store: Arc<dyn Store>,
        handlers: Vec<Registration>,
        subagents: Arc<dyn RunFinishedHandler>,
        health: Arc<Health>,
        freeze: Freeze,
        clock: LocalClock,
        retry_for: Duration,
        retired: Vec<String>,
    ) -> Self {
        Self {
            store,
            handlers,
            subagents,
            health,
            freeze,
            clock,
            deliveries: TaskTracker::new(),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            next: Mutex::new(0),
            retry_for,
            retired,
            closed: false.into(),
        }
    }

    fn in_flight(&self) -> MutexGuard<'_, HashMap<(RunRef, String), InFlight>> {
        self.in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The application's names; `finish_run` writes one row for each (and a sub-agent's finish
    /// one more, for the engine's own).
    pub(crate) fn names(&self) -> Vec<String> {
        self.handlers.iter().map(|o| o.name.clone()).collect()
    }

    /// After this process finished a run: one delivery per observer, not awaited (runtime.md
    /// "다음 run은 observer를 기다리지 않는다"); for a sub-agent's run, its delivery to its parent
    /// too.
    pub(crate) fn deliver_finished(&self, run: &RunRef, subagent: bool) {
        for Registration { name, handler, .. } in &self.handlers {
            let _ = self.spawn(run.clone(), name.clone(), handler.clone(), 0, None);
        }
        if subagent {
            let _ = self.spawn(
                run.clone(),
                crate::subagents::OBSERVER.to_owned(),
                self.subagents.clone(),
                0,
                None,
            );
        }
    }

    /// A queued or interrupted sub-agent has an immediately due cancellation delivery (X1).
    /// Claim it just as a sweep would. Application stop rows are picked up by the sweep.
    pub(crate) async fn deliver_cancelled_children(&self, cancelled: &[RunRef]) {
        let name = crate::subagents::OBSERVER;
        for run in cancelled
            .iter()
            .filter(|run| run.scope.standalone_root().is_some())
        {
            match self.store.claim_observer(run, name, OBSERVER_HOLD).await {
                Ok(true) => {
                    let _ = self.spawn(
                        run.clone(),
                        name.to_owned(),
                        self.subagents.clone(),
                        0,
                        None,
                    );
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(%error, run = %run.run_id, "a queued child's cancellation is left for the observer sweep");
                }
            }
        }
    }

    /// One round: the rows that are due, claimed one by one. Returns the deliveries started, so
    /// a manual tick can wait for them.
    pub(crate) async fn round(&self) -> Vec<JoinHandle<()>> {
        self.fail_hung().await;
        self.freeze.pass().await;
        let mut names = self.names();
        names.extend(stop_names(&self.handlers));
        names.extend_from_slice(&self.retired);
        names.extend(
            self.retired
                .iter()
                .map(|name| stop_key(name))
                .filter(|name| name.len() <= stonetread_core::limits::MAX_OBSERVER_NAME_LEN),
        );
        names.push(crate::subagents::OBSERVER.to_owned());
        let due = match self
            .health
            .with_deadline(self.store.due_observer_times(&names, SWEEP_LIMIT))
            .await
        {
            Ok(due) => due,
            Err(error) => {
                tracing::warn!(%error, "due observer rows could not be read");
                return Vec::new();
            }
        };
        let mut started = Vec::new();
        for (
            ObserverRow {
                run,
                observer,
                attempt,
            },
            created_at,
        ) in due
        {
            // A row whose observer this process does not have is left alone (runtime.md "자기에게
            // 없는 이름의 observer 행은 집지 않는다").
            let handler = self.handler(&observer);
            if handler.is_none()
                && !self
                    .retired
                    .iter()
                    .any(|name| name == &observer || observer.strip_prefix(STOP) == Some(name))
            {
                continue;
            }
            // A wrapper that only forwards ordinary rows cannot safely
            // deliver a stop with the interruption's time or its contents.
            if handler.is_some() && observer.starts_with(STOP) && created_at.is_none() {
                continue;
            }
            // At most one delivery of a row at a time here.
            if self
                .in_flight()
                .contains_key(&(run.clone(), observer.clone()))
            {
                continue;
            }
            self.freeze.pass().await;
            let claimed = self
                .health
                .with_deadline(self.store.claim_observer(&run, &observer, OBSERVER_HOLD))
                .await;
            match claimed {
                Ok(true) => {
                    if let Some(handler) = handler {
                        let stopped_at = observer.starts_with(STOP).then_some(created_at).flatten();
                        started.extend(self.spawn(run, observer, handler, attempt, stopped_at));
                    } else if let Err(error) = self
                        .health
                        .with_deadline(self.store.observer_failed(
                            &run,
                            &observer,
                            "the application retired this observer",
                            None,
                        ))
                        .await
                    {
                        tracing::warn!(%error, observer, "an observer row could not be retired");
                    }
                }
                Ok(false) => {}
                Err(error) => tracing::warn!(%error, "an observer row could not be claimed"),
            }
        }
        started
    }

    fn handler(&self, name: &str) -> Option<Arc<dyn RunFinishedHandler>> {
        if name == crate::subagents::OBSERVER {
            return Some(self.subagents.clone());
        }
        self.handlers
            .iter()
            .find(|o| o.name == name || o.stop.as_deref() == Some(name))
            .map(|o| o.handler.clone())
    }

    /// A delivery, unless the row is in delivery here already.
    fn spawn(
        &self,
        run: RunRef,
        name: String,
        handler: Arc<dyn RunFinishedHandler>,
        failures: u32,
        stopped_at: Option<time::UtcDateTime>,
    ) -> Option<JoinHandle<()>> {
        let key = (run.clone(), name.clone());
        // Held across the spawn, so the delivery forgets its entry only after it is recorded.
        let mut in_flight = self.in_flight();
        if self.closed.load(std::sync::atomic::Ordering::Acquire) || in_flight.contains_key(&key) {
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
        let retry_for = self.retry_for;
        let handle = self.deliveries.spawn(async move {
            deliver(store, run, name, handler, (failures, retry_for), stopped_at).await;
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
                stopped_at,
                abort: handle.abort_handle(),
            },
        );
        Some(handle)
    }

    /// The deliveries that have not returned within their hold, by this engine's clock: each is
    /// dropped here and is a failed attempt.
    async fn fail_hung(&self) {
        let now = self.clock.now();
        let hung: Vec<_> = {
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
                    Some((key, entry.failures, entry.stopped_at))
                })
                .collect()
        };
        for ((run, name), failures, stopped_at) in hung {
            let failures = failures + 1;
            tracing::warn!(observer = %name, failures, "an observer did not return within its hold");
            self.freeze.pass().await;
            // A hung delivery is a failed attempt: the time limit applies to it too.
            let finished_at = match self.health.with_deadline(self.store.run(&run)).await {
                Ok(record) => record.and_then(|record| record.finished_at),
                Err(_) => None,
            };
            let retry = next_try(
                self.health.with_deadline(self.store.now()).await.ok(),
                (&run, &name),
                (failures, HUNG),
                stopped_at.or(finished_at),
                self.retry_for,
            );
            if let Err(error) = self
                .health
                .with_deadline(self.store.observer_failed(&run, &name, HUNG, retry))
                .await
            {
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

    /// Stop accepting deliveries before the shutdown drain.
    pub(crate) fn close(&self) {
        let _barrier = self.in_flight();
        self.closed
            .store(true, std::sync::atomic::Ordering::Release);
    }

    /// Every delivery in flight stops (shutdown's deadline, or the process dies); their rows
    /// come back when their hold lapses.
    pub(crate) fn abort_all(&self) {
        self.close();
        for (_, entry) in self.in_flight().drain() {
            entry.abort.abort();
        }
    }
}

/// One delivery: read the run, call the observer, remove the row or schedule the next try.
#[tracing::instrument(
    name = "stonetread.observer",
    skip_all,
    fields(run_id = %run.run_id, observer = %name, failures = failures)
)]
async fn deliver(
    store: Arc<dyn Store>,
    run: RunRef,
    name: String,
    handler: Arc<dyn RunFinishedHandler>,
    (failures, retry_for): (u32, Duration),
    stopped_at: Option<time::UtcDateTime>,
) {
    let mut finished_at = None;
    let read = match store.run(&run).await {
        Ok(Some(mut record)) => {
            record.finished_at = stopped_at.or(record.finished_at);
            finished_at = record.finished_at;
            finished_run(
                &crate::body::StoreReads::new(store.clone()),
                &record,
                stopped_at.is_some(),
            )
            .await
        }
        // The row went with its thread (a purge); nothing is left to tell.
        Ok(None) => return,
        Err(error) => Err(error),
    };
    let finished = match read {
        Ok(finished) => finished,
        Err(error) => {
            // A failed try: the backoff applies, and it is never given up for this.
            // Only if this write fails too does the hold lapse by itself.
            let failures = failures + 1;
            let reason = format!("the finished run could not be read: {error}");
            tracing::warn!(observer = %name, %error, failures, "a finished run could not be read for its observer");
            if let Err(error) = store
                .observer_failed(
                    &run,
                    &name,
                    &limits::error_text(&reason),
                    Some(retry_in(failures)),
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
        AssertUnwindSafe(async { handler.run_finished(&finished).await }).catch_unwind(),
    )
    .await;
    let failed = match called {
        Ok(Ok(Ok(()))) => None,
        Ok(Ok(Err(error))) => Some(error.message().to_owned()),
        Ok(Err(_)) => Some("the observer panicked".to_owned()),
        // A delivery is bounded by its hold.
        Err(_) => Some(HUNG.to_owned()),
    };
    let result = match failed {
        None => store.observer_delivered(&run, &name).await,
        Some(error) => {
            let failures = failures + 1;
            tracing::warn!(observer = %name, %error, failures, "an observer failed");
            let retry = next_try(
                store.now().await.ok(),
                (&run, &name),
                (failures, &error),
                finished_at,
                retry_for,
            );
            store
                .observer_failed(&run, &name, &limits::error_text(&error), retry)
                .await
        }
    };
    if let Err(error) = result {
        tracing::warn!(%error, observer = %name, "an observer's row could not be updated");
    }
}

/// When to try again after `failures` failed deliveries: 1, 2, 4, .. seconds, at most 300
/// (runtime.md "끝난 run 알리기").
pub(crate) fn retry_in(failures: u32) -> Duration {
    let seconds = 1u64 << failures.saturating_sub(1).min(16);
    Duration::from_secs(seconds).min(OBSERVER_MAX_RETRY)
}

/// The next try after a failed attempt, or none when the run finished more than `retry_for`
/// ago by the store's clock: the observer is given up, with one ERROR line. A run whose finish is not known (it could not be read) is tried again.
fn next_try(
    now: Option<time::UtcDateTime>,
    (run, name): (&RunRef, &str),
    (failures, error): (u32, &str),
    finished_at: Option<time::UtcDateTime>,
    retry_for: Duration,
) -> Option<Duration> {
    let (Some(finished_at), Some(now)) = (finished_at, now) else {
        return Some(retry_in(failures));
    };
    let past = Duration::try_from(now - finished_at).unwrap_or(Duration::ZERO);
    if past <= retry_for {
        return Some(retry_in(failures));
    }
    tracing::error!(
        observer = %name,
        thread = %run.scope,
        run = %run.run_id,
        attempts = failures,
        last_error = %error,
        "an observer is given up: it kept failing for longer than observer_retry_for"
    );
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_observer_is_tried_again_after_one_two_four_seconds_at_most_five_minutes_apart() {
        let waits: Vec<_> = (1..=12).map(retry_in).collect();
        assert_eq!(
            waits,
            [1, 2, 4, 8, 16, 32, 64, 128, 256, 300, 300, 300]
                .map(Duration::from_secs)
                .into_iter()
                .collect::<Vec<_>>()
        );
    }
}
