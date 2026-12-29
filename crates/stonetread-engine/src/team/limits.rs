//! Reuse the task tree and durable step reservations. The caller evaluates the
//! limits inside the same team revision that creates a job or reserves a step.
use super::{Team, invalid, state::Job};
use std::collections::HashMap;
use stonetread_core::Result;

pub(super) struct Capacity {
    pub spawn: bool,
    pub step: bool,
}

pub(crate) enum ChildTools {
    All,
    Existing,
    None,
}

impl ChildTools {
    pub(crate) fn advertise(&self, name: &str) -> bool {
        match name {
            "spawn_agent" | "followup_task" => matches!(self, Self::All),
            "interrupt_agent" | "close_agent" => !matches!(self, Self::None),
            _ => true,
        }
    }
}

impl Team {
    pub(super) fn child_tools(&self, caller: &str, can_spawn: bool) -> ChildTools {
        if can_spawn {
            ChildTools::All
        } else if self
            .jobs
            .values()
            .any(|j| j.view.parent_id.as_deref() == Some(caller))
        {
            ChildTools::Existing
        } else {
            ChildTools::None
        }
    }

    /// Visit the job itself and its ancestors up to, but excluding, the root.
    fn branch<'a>(&'a self, mut job: &'a Job, mut visit: impl FnMut(&'a Job)) -> Result<()> {
        while let Some(parent) = &job.view.parent_id {
            visit(job);
            let next = self.job(parent)?;
            if next.depth.checked_add(1) != Some(job.depth) {
                return Err(invalid("invalid task parent depth"));
            }
            job = next;
        }
        Ok(())
    }

    pub(super) fn capacity(&self, caller: &Job) -> Result<Capacity> {
        let mut available = Capacity {
            spawn: caller.depth < self.policy.max_depth
                && self.jobs.len() < self.policy.max_tasks as usize,
            step: true,
        };
        let limits = &self.options.subtree_limits;
        if limits.is_empty() {
            return Ok(available);
        }
        let mut remaining = HashMap::new();
        self.branch(caller, |lead| {
            if let Some(limit) = limits.get(lead.view.agent.as_str()) {
                available.spawn &= caller.depth - lead.depth < limit.max_depth;
                remaining.insert(
                    &lead.view.id,
                    (limit.max_tasks as usize, limit.max_steps as usize),
                );
            }
        })?;
        if remaining.is_empty() {
            return Ok(available);
        }
        // Completed, interrupted and cancelled jobs still count. An instance
        // may have multiple jobs, each with its own parent and reservations.
        for job in self.jobs.values() {
            self.branch(job, |node| {
                if let Some((tasks, steps)) = remaining.get_mut(&node.view.id) {
                    *tasks = tasks.saturating_sub(1);
                    *steps = steps.saturating_sub(job.step_keys.len());
                    available.spawn &= *tasks > 0;
                    available.step &= *steps > 0;
                }
            })?;
        }
        Ok(available)
    }
}
