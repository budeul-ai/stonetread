//! Only a task that cannot make progress because a person has not replied
//! earns time back. Ownership leases and tool grants always use store time.
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use super::state::{Job, TaskStatus, Team};

use stonetread_core::store::{TASK_PAUSE_LIMIT_MS, task_pause_ms};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct Pauses {
    /// Time already added to the task deadline, across all turns and questions.
    total: i64,
    /// Start of the union of overlapping waits, in store time.
    since: Option<i64>,
}

impl Pauses {
    pub(super) fn is_empty(&self) -> bool {
        self.total == 0 && self.since.is_none()
    }

    fn left(&self) -> i64 {
        TASK_PAUSE_LIMIT_MS.saturating_sub(self.total).max(0)
    }

    fn current(&self, now: i64) -> i64 {
        task_pause_ms(self.since, self.total, now)
    }
}

impl Job {
    fn capped(&self, deadline: i64) -> i64 {
        deadline.min(self.deadline_cap.unwrap_or(i64::MAX))
    }

    /// The open interval is projected at read time. Sweeps during a long wait
    /// need not rewrite the team's revision just to advance the clock.
    pub(super) fn effective(&self, deadline: i64, now: i64) -> i64 {
        self.capped(deadline.saturating_add(self.pauses.current(now)))
    }

    pub(super) fn latest_deadline(&self) -> i64 {
        self.capped(self.deadline.saturating_add(self.pauses.left()))
    }

    /// Called for an executing turn, after closing any wait of its predecessor.
    pub(super) fn remaining_pause(&self) -> u64 {
        u64::try_from(self.pauses.left()).unwrap_or_default()
    }

    pub(super) fn set_paused(&mut self, pause: bool, now: i64) {
        if pause {
            self.pauses.since.get_or_insert(now);
        } else if self.pauses.since.is_some() {
            let added = self.pauses.current(now);
            self.pauses.since = None;
            self.pauses.total += added;
            self.deadline = self.capped(self.deadline.saturating_add(added));
            if let Some(wait) = &mut self.waiting {
                wait.until = wait.until.saturating_add(added);
            }
        }
    }
}

impl Team {
    /// Re-evaluate from leaves to root whenever a dependency changes. An
    /// empty selection is a message wait, which never gets approval credit.
    pub(super) fn refresh_pauses(&mut self, now: i64) {
        if !self.delegated_approvals
            || !self
                .jobs
                .values()
                .any(|j| j.view.status == TaskStatus::WaitingInput || j.pauses.since.is_some())
        {
            return;
        }
        let mut ordered: Vec<_> = self.jobs.values_mut().collect();
        ordered.sort_unstable_by_key(|job| std::cmp::Reverse(job.depth));
        let mut paused = BTreeSet::new();
        for job in ordered {
            let blocked = match job.view.status {
                TaskStatus::WaitingInput => true,
                TaskStatus::Waiting => job.waiting.as_ref().is_some_and(|w| {
                    if w.all {
                        w.tasks.iter().any(|child| paused.contains(child.as_str()))
                    } else {
                        !w.tasks.is_empty()
                            && w.tasks.iter().all(|child| paused.contains(child.as_str()))
                    }
                }),
                _ => false,
            };
            job.set_paused(blocked, now);
            if blocked {
                paused.insert(job.view.id.as_str());
            }
        }
    }

    /// The ordinary expiry sweep still owns question expiry. When every
    /// live task is blocked on a human, there is no execution to poll.
    pub(super) fn idle_on_questions(&self, now: i64) -> bool {
        self.delegated_approvals
            && self.stops.is_empty()
            && self.jobs.values().all(|job| {
                job.view.status.is_terminal()
                    || (job.pauses.since.is_some()
                        && job
                            .deadline_cap
                            .is_none_or(|end| end.saturating_sub(now) >= 60_000)
                        && job.pauses.left() - job.pauses.current(now) >= 60_000)
            })
    }

    /// A read can project the pause only while the same blocking runs still
    /// have open questions. Another worker may already have closed a sibling's
    /// question without yet recording its continuation in this revision.
    pub(super) fn still_paused(&self, now: i64, pending: impl Fn(&Job) -> bool) -> bool {
        self.delegated_approvals
            && self.jobs.values().all(|job| {
                job.view.status.is_terminal()
                    || (job.pauses.since.is_some()
                        && job.effective(job.deadline, now) > now
                        && match job.view.status {
                            TaskStatus::WaitingInput => pending(job),
                            TaskStatus::Waiting => job
                                .waiting
                                .as_ref()
                                .is_some_and(|w| job.effective(w.until, now) > now),
                            _ => false,
                        })
            })
    }

    /// A command which could time out a job must first account for any
    /// already-committed run that the background scheduler has not observed.
    pub(super) fn due(&self, now: i64) -> bool {
        self.jobs.values().any(|j| {
            !j.view.status.is_terminal()
                && (j.deadline <= now || j.waiting.as_ref().is_some_and(|w| w.until <= now))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::team::state::Wait;
    use stonetread_core::{Author, Collaboration};

    fn team(all: bool) -> Team {
        let mut team = Team::new(
            "r",
            "lead",
            &Author::user("sam"),
            "digest",
            Collaboration::new(),
            100,
        );
        team.delegated_approvals = true;
        for id in ["a", "b"] {
            let mut child = team.jobs["r"].clone();
            child.depth = 1;
            child.view.id = id.to_owned();
            child.view.parent_id = Some("r".into());
            child.view.status = TaskStatus::Running;
            team.jobs.insert(id.to_owned(), child);
        }
        let root = team.job_mut("r").unwrap();
        root.view.status = TaskStatus::Waiting;
        root.waiting = Some(Wait {
            tasks: vec!["a".into(), "b".into()],
            all,
            until: 50,
        });
        team
    }

    fn set_status(team: &mut Team, id: &str, status: TaskStatus, now: i64) {
        team.job_mut(id).unwrap().view.status = status;
        team.resume_ready(now);
    }

    #[test]
    fn projecting_a_long_pause_needs_current_questions_and_both_clocks() {
        let mut t = team(false);
        set_status(&mut t, "a", TaskStatus::WaitingInput, 10);
        set_status(&mut t, "b", TaskStatus::WaitingInput, 30);
        let now = 600_000;
        // Writes still have to reconcile missed answers even if a page can
        // prove that both children remain blocked as of that read.
        assert!(t.due(now));
        assert!(t.still_paused(now, |_| true));
        assert!(!t.still_paused(now, |j| j.view.id == "a"));
        assert!(t.still_paused(TASK_PAUSE_LIMIT_MS + 49, |_| true));
        assert!(!t.still_paused(TASK_PAUSE_LIMIT_MS + 50, |_| true));
        t.job_mut("a").unwrap().deadline_cap = Some(now);
        assert!(!t.still_paused(now, |_| true));
        t.job_mut("a").unwrap().deadline_cap = None;
        set_status(&mut t, "a", TaskStatus::Running, 60);
        assert!(!t.still_paused(now, |_| true));
    }

    #[test]
    fn waiting_for_all_counts_the_union_and_preserves_the_siblings_deadline() {
        let mut t = team(true);
        set_status(&mut t, "a", TaskStatus::WaitingInput, 10);
        set_status(&mut t, "b", TaskStatus::WaitingInput, 30);
        t.expire(200);
        assert_eq!(t.jobs["r"].view.status, TaskStatus::Waiting);
        let mut t: Team = serde_json::from_value(serde_json::to_value(t).unwrap()).unwrap();
        set_status(&mut t, "a", TaskStatus::Running, 210);
        set_status(&mut t, "b", TaskStatus::Running, 230);
        assert_eq!(t.jobs["r"].deadline, 320);
        assert_eq!(t.jobs["r"].waiting.as_ref().unwrap().until, 270);
        t.expire(270);
        assert_eq!(t.jobs["r"].view.status, TaskStatus::Queued);
        t.expire(300);
        assert_eq!(t.jobs["a"].view.status, TaskStatus::Expired);
        assert_eq!(t.jobs["b"].view.status, TaskStatus::Expired);
        assert_eq!(t.jobs["r"].view.status, TaskStatus::Queued);
    }

    #[test]
    fn waiting_for_any_pauses_only_during_the_intersection() {
        let mut t = team(false);
        set_status(&mut t, "a", TaskStatus::WaitingInput, 10);
        set_status(&mut t, "b", TaskStatus::WaitingInput, 30);
        set_status(&mut t, "a", TaskStatus::Running, 200);
        assert_eq!(t.jobs["r"].deadline, 270);
        assert_eq!(t.jobs["r"].waiting.as_ref().unwrap().until, 220);
        t.expire(220);
        assert_eq!(t.jobs["r"].view.status, TaskStatus::Queued);
        assert_eq!(t.jobs["a"].deadline, 290);
    }

    #[test]
    fn running_sibling_expires_and_steering_only_closes_the_parent_pause() {
        let mut t = team(true);
        set_status(&mut t, "a", TaskStatus::WaitingInput, 10);
        t.expire(120);
        assert_eq!(t.jobs["b"].view.status, TaskStatus::Expired);
        assert_eq!(t.jobs["r"].view.status, TaskStatus::Waiting);
        t.job_mut("r").unwrap().rejections = 3;
        t.send("sam", "r", "next", true).unwrap();
        t.resume_ready(130);
        assert_eq!(t.jobs["r"].view.status, TaskStatus::Queued);
        assert_eq!(t.jobs["r"].deadline, 220);
        assert_eq!(t.jobs["r"].rejections, 0);
        assert_eq!(t.jobs["a"].view.status, TaskStatus::WaitingInput);
        // A child's effective deadline is bounded by cancellation of its parent.
        t.expire(220);
        assert_eq!(t.jobs["r"].view.status, TaskStatus::Expired);
        assert_eq!(t.jobs["a"].view.status, TaskStatus::Cancelled);
    }

    #[test]
    fn the_cap_is_cumulative_even_when_a_worker_never_returns() {
        let mut t = team(true);
        set_status(&mut t, "a", TaskStatus::WaitingInput, 10);
        set_status(&mut t, "a", TaskStatus::Running, 80);
        set_status(&mut t, "a", TaskStatus::WaitingInput, 90);
        assert_eq!(t.jobs["a"].latest_deadline(), 100 + TASK_PAUSE_LIMIT_MS);
        set_status(&mut t, "a", TaskStatus::Running, TASK_PAUSE_LIMIT_MS + 20);
        assert_eq!(t.jobs["a"].remaining_pause(), 0);
        t.expire(TASK_PAUSE_LIMIT_MS + 100);
        assert!(t.jobs["a"].view.status.is_terminal());
        assert!(t.jobs["r"].view.status.is_terminal());
    }
}
