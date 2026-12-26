//! In-process queue. One lock covers receipts and the per-route indexes.
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use stonetread_core::{ClockOffset, Result, RunId};

use super::{Claim, JobPoll, JobState, JobStatus, Pending, Settlement, conflict};

struct Record {
    request: Pending,
    fingerprint: [u8; 32],
    status: JobStatus,
    due: Option<Duration>,
    token: Option<String>,
}

struct Rows {
    start: Instant,
    clock: ClockOffset,
    records: BTreeMap<String, Record>,
    due: BTreeMap<String, BTreeSet<(Duration, String)>>,
    finished: BTreeMap<String, VecDeque<(Duration, String)>>,
}

impl Rows {
    fn now(&self) -> Duration {
        self.start.elapsed() + Duration::from_micros(self.clock.micros().unsigned_abs())
    }

    fn insert(&mut self, requests: &[Pending], now: Duration) -> Result<()> {
        // Validate the entire batch before changing either index.
        let mut new = BTreeMap::new();
        for req in requests {
            let hash = req.fingerprint();
            if let Some(row) = self.records.get(&req.id) {
                if row.fingerprint != hash {
                    return Err(conflict());
                }
            } else if new.entry(&req.id).or_insert((req, hash)).1 != hash {
                return Err(conflict());
            }
        }
        for (id, (req, fingerprint)) in new {
            self.due
                .entry(req.route.clone())
                .or_default()
                .insert((now, id.clone()));
            self.records.insert(
                id.clone(),
                Record {
                    request: req.clone(),
                    fingerprint,
                    status: JobStatus {
                        state: JobState::Queued,
                        attempt: 0,
                        failure: None,
                    },
                    due: Some(now),
                    token: None,
                },
            );
        }
        Ok(())
    }

    // A queued retry and a live lease each have exactly one index entry.
    // Terminal receipts stay available by ID without participating in polls.
    fn reschedule(&mut self, id: &str, next: Option<Duration>) -> &mut Record {
        let row = self.records.get_mut(id).expect("scheduled job");
        let route = &row.request.route;
        let entries = self.due.get_mut(route).expect("scheduled route");
        let key = (row.due.expect("active job"), id.to_owned());
        entries.remove(&key);
        if let Some(due) = next {
            entries.insert((due, key.1));
        } else if entries.is_empty() {
            self.due.remove(route);
        }
        row.due = next;
        row
    }

    fn finish(
        &mut self,
        id: &str,
        now: Duration,
        state: JobState,
        reason: Option<&str>,
        delay: Option<Duration>,
    ) {
        let row = self.reschedule(id, delay.map(|d| now + d));
        row.status.state = state;
        row.status.failure = reason.map(str::to_owned);
        row.token = None;
        if state.is_terminal() {
            row.request.payload = Vec::new();
            // Finish times are monotonic under the lock. Keep the same
            // oldest-first retention order as MySQL, independent of job IDs.
            let route = row.request.route.clone();
            self.finished
                .entry(route)
                .or_default()
                .push_back((now, id.to_owned()));
        }
    }

    fn owns(&self, claim: &Claim, now: Duration) -> bool {
        self.records.get(&claim.request.id).is_some_and(|row| {
            row.token.as_ref() == Some(&claim.token) && row.due.is_some_and(|d| d > now)
        })
    }
}

/// A queue shared by all clones in this process. Use MySQL for crash recovery.
#[derive(Clone)]
pub struct MemoryJobs(Arc<Mutex<Rows>>);

impl Default for MemoryJobs {
    fn default() -> Self {
        Self::with_clock(ClockOffset::new())
    }
}

impl MemoryJobs {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Advance retries, lease deadlines and retention together in tests.
    #[must_use]
    pub fn with_clock(clock: ClockOffset) -> Self {
        Self(Arc::new(Mutex::new(Rows {
            start: Instant::now(),
            clock,
            records: BTreeMap::new(),
            due: BTreeMap::new(),
            finished: BTreeMap::new(),
        })))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Rows> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn enqueue(&self, batch: &[Pending]) -> Result<()> {
        let mut rows = self.lock();
        let now = rows.now();
        rows.insert(batch, now)
    }

    pub(super) fn poll(&self, routes: &[String]) -> JobPoll {
        let mut rows = self.lock();
        let now = rows.now();
        let Some((due, id)) = routes
            .iter()
            .filter_map(|route| rows.due.get(route)?.first())
            .min()
        else {
            return JobPoll::Idle(None);
        };
        if *due > now {
            return JobPoll::Idle(Some(due.saturating_sub(now)));
        }
        let id = id.clone();
        let row = &rows.records[&id];
        if row.status.attempt >= row.request.max_attempts {
            rows.finish(&id, now, JobState::Failed, Some("lease_expired"), None);
            return JobPoll::Expired;
        }
        let deadline = now + row.request.lease_time();
        let row = rows.reschedule(&id, Some(deadline));
        row.status.attempt += 1;
        row.status.state = JobState::Running;
        let token = RunId::generate().to_string();
        row.token = Some(token.clone());
        JobPoll::Claimed(Claim {
            request: row.request.clone(),
            token,
            attempt: row.status.attempt,
        })
    }

    pub(super) fn owns(&self, claim: &Claim) -> bool {
        let rows = self.lock();
        rows.owns(claim, rows.now())
    }

    pub(super) fn settle(&self, claim: &Claim, outcome: &Settlement<'_>) -> Result<bool> {
        let mut rows = self.lock();
        let now = rows.now();
        if !rows.owns(claim, now) {
            return Ok(false);
        }
        if let Settlement::Success(children) = outcome {
            rows.insert(children, now)?;
        }
        let (state, reason, delay) = outcome.decision(claim);
        rows.finish(&claim.request.id, now, state, reason, delay);
        Ok(true)
    }

    pub(super) fn status(&self, route: &str, id: &str) -> Option<JobStatus> {
        self.lock()
            .records
            .get(id)
            .filter(|r| r.request.route == route)
            .map(|r| r.status.clone())
    }

    pub(super) fn cancel(&self, route: &str, id: &str) -> bool {
        let mut rows = self.lock();
        if !rows
            .records
            .get(id)
            .is_some_and(|r| r.request.route == route && !r.status.state.is_terminal())
        {
            return false;
        }
        let now = rows.now();
        rows.finish(id, now, JobState::Cancelled, None, None);
        true
    }

    pub(super) fn prune(&self, route: &str, age: Duration, limit: u32) -> u64 {
        let mut rows = self.lock();
        let now = rows.now();
        let Rows {
            records, finished, ..
        } = &mut *rows;
        let Some(items) = finished.get_mut(route) else {
            return 0;
        };
        let mut removed = 0;
        while removed < limit
            && let Some((_, id)) = items.pop_front_if(|(at, _)| now.saturating_sub(*at) >= age)
        {
            records.remove(&id);
            removed += 1;
        }
        if items.is_empty() {
            finished.remove(route);
        }
        removed.into()
    }
}
