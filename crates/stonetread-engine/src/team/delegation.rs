//! Trusted approval provenance follows the task parent links, including for
//! follow-ups that share an older instance's journal.
use super::{Inner, Team, decode, invalid, load, scheduler};
use crate::run_loop::ApprovalContext;
use stonetread_core::{CallOrigin, Result, RunRecord, TeamLink, ThreadId};

impl Team {
    pub(super) fn call_origin(&self, thread: &ThreadId, id: &str) -> Result<CallOrigin> {
        let mut origin = CallOrigin::default();
        origin.thread = Some(thread.clone());
        origin.task = Some(id.to_owned());
        let mut job = self.job(id)?;
        loop {
            origin.path.push(job.view.agent.clone().into());
            let Some(parent) = &job.view.parent_id else {
                break;
            };
            if origin.path.len() >= self.jobs.len() {
                return Err(invalid("cyclic task parent links"));
            }
            job = self.job(parent)?;
        }
        origin.path.extend(self.launched_by.clone());
        origin.path.reverse();
        Ok(origin)
    }
}

pub(crate) struct Configuration {
    pub(crate) policy: stonetread_core::Collaboration,
    pub(crate) depth: u32,
    pub(crate) source: Option<stonetread_core::TaskSource>,
    pub(crate) approval: ApprovalContext,
}

/// The answer can reach a worker before the scheduler has even seen the
/// interrupt. Adopt its continuation before calculating the next question's
/// limits. The ordinary run guard still checks for a concurrent stop.
pub(crate) async fn configuration(
    inner: &Inner,
    link: &TeamLink,
    run: &RunRecord,
) -> Result<Configuration> {
    // Ordinary turns use the same revision read as the task role and source.
    let (row, team) = if run.continues.is_some() {
        let (row, team, _) = scheduler::current(
            inner,
            &link.root,
            Some(scheduler::Observe::Carrying(&link.task, &run.run_id)),
        )
        .await?;
        (row, team)
    } else {
        let row = load(inner, &link.root).await?;
        let team = decode(&row)?;
        (row, team)
    };
    let job = team.job(&link.task)?;
    if !scheduler::owns(&row, job, run) {
        return Err(invalid("task is not assigned to this run"));
    }
    let selected: &[String] = if link.task == link.root {
        &team.options.skills
    } else {
        &[]
    };
    if run.request.skills != selected {
        return Err(invalid("task skill selection changed"));
    }
    // Reuse this authenticated revision on each attempt, including takeover.
    #[cfg(feature = "telemetry")]
    if let Some(trace) = job.trace {
        trace.attach(&tracing::Span::current());
    }
    let origin = team.call_origin(&link.thread, &link.task)?;
    let mut latest = job.latest_deadline();
    let mut parent = &job.view.parent_id;
    while let Some(id) = parent {
        let ancestor = team.job(id)?;
        latest = latest.min(ancestor.latest_deadline());
        parent = &ancestor.view.parent_id;
    }
    let approval = ApprovalContext {
        origin,
        ask: inner.delegated_approvals && team.delegated_approvals && !job.refuse_questions,
        reuse_thread_grants: team.options.reuse_thread_grants,
        resource_thread: (team.options.reuse_resource_grants && link.task == link.root)
            .then(|| link.thread.clone()),
        remaining_ms: Some(job.remaining_pause()),
        deadline_ms: Some(latest),
        limit_hit: job.rejections >= 3,
    };
    let depth = job.depth;
    let source = if link.task == link.root {
        team.source_id
            .zip(team.options.reply_to)
            .map(|(message_id, seq)| stonetread_core::TaskSource { message_id, seq })
    } else {
        None
    };
    Ok(Configuration {
        policy: team.policy,
        depth,
        source,
        approval,
    })
}
