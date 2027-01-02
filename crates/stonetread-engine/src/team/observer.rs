//! A settled root owns its delivery leases in the same revision as the result.
//! Input waits use the existing durable status, with a local throttle per turn.

use super::{Engine, Inner, TaskSnapshot, TaskStatus, Team, kick, mutate, now_ms};
use crate::settings::OBSERVER_HOLD;
use futures::{FutureExt, future::BoxFuture};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap},
    panic::AssertUnwindSafe,
    sync::{Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};
use stonetread_core::{ObserverError, Result, RunId, TeamRecord, ThreadId};

/// The root of a settled tree. All turns including stopped turns have been
/// accounted for. This host-only view may contain private text.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct FinishedTask {
    /// The owning conversation.
    pub thread: ThreadId,
    /// Root snapshot. Use its ID with the thread to deduplicate host effects.
    pub task: TaskSnapshot,
    /// Verified link to the launching run. No link for an explicit submission
    /// or a launch whose original conversation was deleted.
    pub origin: Option<Box<super::TaskOrigin>>,
    /// Delegating ancestors and reports actually read by the root.
    pub context_agents: Vec<stonetread_core::AgentKey>,
    /// All descendants of this root only. No private instructions or text.
    pub descendants: Vec<TaskMember>,
}

/// One descendant at tree settlement. A follow-up has its own task ID.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct TaskMember {
    /// Task ID, unique within the tree.
    pub id: String,
    /// Agent selected by the scheduler.
    pub agent: String,
    /// Host-bound recipient, if any.
    pub agent_instance: Option<stonetread_core::AgentInstanceId>,
    /// Terminal state.
    pub status: TaskStatus,
}

/// A root or descendant blocked on input when the worker read it. An answer
/// may already have raced the notification. Recheck before acting.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct WaitingTask {
    /// The owning conversation.
    pub thread: ThreadId,
    /// The blocked task, possibly a child or a follow-up.
    pub task: TaskSnapshot,
    /// The interrupted turn in this task's instance.
    pub run_id: RunId,
}

/// Engine-to-host delivery.
pub enum TaskNotice {
    Finished(FinishedTask),
    Waiting(WaitingTask),
}

pub type TaskObserverFn =
    dyn Fn(TaskNotice) -> BoxFuture<'static, Result<(), ObserverError>> + Send + Sync;

/// A lease is also the retry deadline. Only the winning lease can acknowledge.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Attempt {
    next_ms: i64,
    failures: u32,
}

impl Attempt {
    pub(super) fn new() -> Self {
        Self {
            next_ms: i64::MIN,
            failures: 0,
        }
    }
}

fn after(now: i64, duration: Duration) -> i64 {
    now.saturating_add(i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
}

async fn notify(handler: &TaskObserverFn, notice: TaskNotice) -> bool {
    matches!(
        tokio::time::timeout(
            OBSERVER_HOLD,
            AssertUnwindSafe(async { handler(notice).await }).catch_unwind(),
        )
        .await,
        Ok(Ok(Ok(())))
    )
}

/// Run only on a committed revision with no remaining turn or stop. Claim
/// and acknowledgement use the ordinary team CAS. Publishing an answer
/// inside the callback cannot be overwritten by a stale acknowledgement.
pub(super) async fn finished(inner: &Inner, row: &TeamRecord, team: &Team) -> Result<()> {
    let Some(settled_at) = team.settled_at_ms else {
        return Ok(());
    };
    let retry_until = after(settled_at, inner.settings.worker.observer_retry_for);
    let now = now_ms(inner).await?;
    for (name, attempt) in &team.observers {
        if attempt.next_ms > now || inner.queue.is_closed() {
            continue;
        }
        let handler = inner.task_observers.iter().find(|(n, _)| n == name);
        if handler.is_none() && !inner.settings.retired_observers.contains(name) {
            continue;
        }
        let lease = mutate(inner, &row.root, None, None, |_, team, now| {
            let Some(entry) = team.observers.get_mut(name) else {
                return Ok(None);
            };
            if entry.next_ms > now || team.settled_at_ms != Some(settled_at) {
                return Ok(None);
            }
            if handler.is_none() {
                team.observers.remove(name);
                return Ok(None);
            }
            entry.next_ms = after(now, OBSERVER_HOLD);
            Ok(Some(entry.next_ms))
        })
        .await?;
        let (Some(lease), Some((_, handler))) = (lease, handler) else {
            continue;
        };
        let mut origin = team.origin.clone();
        if let Some(link) = &origin
            && let Err(e) = link.check_link(inner, &team.by, &row.root).await
        {
            match e.code() {
                stonetread_core::ErrorCode::ThreadDeleted
                | stonetread_core::ErrorCode::RunNotFound => origin = None,
                _ => return Err(e),
            }
        }
        let notice = FinishedTask {
            thread: row.thread.clone(),
            task: team.job(&row.root)?.view.clone(),
            origin: origin.map(Box::new),
            context_agents: team.context_agents(&row.root)?,
            descendants: team
                .jobs
                .values()
                .map(|j| &j.view)
                .filter(|v| v.id != row.root)
                .map(|v| TaskMember {
                    id: v.id.clone(),
                    agent: v.agent.clone(),
                    agent_instance: v.agent_instance.clone(),
                    status: v.status,
                })
                .collect(),
        };
        let success = notify(handler.as_ref(), TaskNotice::Finished(notice)).await;
        let gave_up = mutate(inner, &row.root, None, None, |_, team, now| {
            let Some(entry) = team.observers.get_mut(name) else {
                return Ok(false);
            };
            if entry.next_ms != lease {
                return Ok(false);
            }
            if success || now > retry_until {
                team.observers.remove(name);
                return Ok(!success);
            }
            entry.failures = entry.failures.saturating_add(1);
            entry.next_ms = after(now, crate::observers::retry_in(entry.failures));
            Ok(false)
        })
        .await?;
        if gave_up {
            tracing::error!(
                observer = name,
                root = row.root,
                "task observer exceeded its retry period"
            );
        } else if !success {
            tracing::warn!(observer = name, root = row.root, "task observer failed");
        }
    }
    Ok(())
}

type Turns = HashMap<String, (BTreeSet<RunId>, Instant)>;

#[derive(Default)]
pub(super) struct Waiting(Mutex<Turns>);

impl Waiting {
    fn lock(&self) -> MutexGuard<'_, Turns> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // A different worker may finish a task and remove it from the active scan.
    pub(super) fn expire(&self, now: Instant) {
        self.lock().retain(|_, (_, until)| *until > now);
    }

    pub(super) fn forget(&self, root: &str) {
        self.lock().remove(root);
    }
}

impl Engine {
    /// Wake the roots with waiting-input notifications on this process.
    pub fn recheck_waiting_tasks(&self) {
        let roots = std::mem::take(&mut *self.inner.team_scheduler.waiting.lock());
        for root in roots.keys() {
            kick(&self.inner, root);
        }
    }
}

/// Recover a wait from state, not from a run's finish (which can precede the
/// task transition). No outstanding work is created once the wait is over.
pub(super) async fn waiting(inner: &Inner, row: &TeamRecord, team: &Team) -> bool {
    let now = inner.clock.now();
    let waiting = &inner.team_scheduler.waiting;
    let turns = {
        let mut seen = waiting.lock();
        let previous = seen.remove(&row.root);
        let mut next = BTreeSet::new();
        let mut turns = Vec::new();
        for job in team
            .jobs
            .values()
            .filter(|j| j.view.status == TaskStatus::WaitingInput)
        {
            if previous
                .as_ref()
                .is_none_or(|(seen, _)| !seen.contains(&job.run))
            {
                turns.push(job);
            }
            next.insert(job.run.clone());
        }
        if !next.is_empty() {
            seen.insert(row.root.clone(), (next, now + Duration::from_secs(180)));
        }
        turns
    };
    let mut succeeded = true;
    for job in turns {
        for (name, handler) in &inner.task_observers {
            if !team.observers.contains_key(name) || inner.queue.is_closed() {
                continue;
            }
            let warning = WaitingTask {
                thread: row.thread.clone(),
                task: job.view.clone(),
                run_id: job.run.clone(),
            };
            if !notify(handler.as_ref(), TaskNotice::Waiting(warning)).await {
                succeeded = false;
                // Keep no negative cache after a transient failure.
                waiting.forget(&row.root);
                tracing::warn!(
                    observer = name,
                    root = row.root,
                    "waiting task observer failed"
                );
            }
        }
    }
    succeeded
}
