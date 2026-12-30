//! One requester-scoped view while the world's lock is held.
use super::state::World;
use crate::usage::{Report, Run, Task};
use serde::Deserialize;
use std::ops::Bound::{Included, Unbounded};
use stonetread_core::{
    Author, Error, ExecutionScope, QuestionKind, QuestionStatus, Result, TeamLink, ThreadId,
    ThreadUsage,
};

pub(super) fn thread_usage(
    world: &World,
    thread: &ThreadId,
    by: &Author,
    task_id: Option<&str>,
) -> Result<ThreadUsage> {
    let scope = ExecutionScope::from(thread);
    let Some(owner) = world
        .scopes
        .get(&scope)
        .filter(|data| data.rows.conversation.is_some() && data.rows.deleted_at.is_none())
    else {
        return Ok(Report::new(thread, false).finish());
    };
    let mine = |run: &stonetread_core::RunRecord| {
        run.requested_by
            .as_ref()
            .is_some_and(|author| author.id() == by.id())
    };
    let pending = task_id.is_none()
        && owner.rows.questions.iter().any(|row| {
            row.question.kind == QuestionKind::Subagent
                && row.question.status == QuestionStatus::Pending
                && owner.rows.run(&row.question.run_id).is_some_and(mine)
        });
    let mut report = Report::new(thread, pending);
    let root = task_id.map_or(Unbounded, |id| Included(TeamLink::root_of(id)));
    for (_, team) in world
        .teams
        .range::<str, _>((root, root))
        .filter(|(_, team)| team.thread == *thread && team.state["by"]["id"] == by.id())
    {
        let Some(jobs) = team.state["jobs"].as_object() else {
            continue;
        };
        for job in jobs.values() {
            let view = &job["view"];
            if view["root_id"] != team.root
                || view["requested_by"] != by.id()
                || task_id.is_some_and(|id| view["id"] != id)
            {
                continue;
            }
            let task = Task::deserialize(view)
                .map_err(|_| Error::store("invalid stored task metadata"))?;
            report.task(
                task,
                team.active && team.state.get("settled_at_ms").is_none(),
            );
        }
    }
    let scopes = if let Some(id) = task_id {
        let Some(journal) = report.task_scope(id) else {
            return Ok(report.finish());
        };
        world.scopes.range(journal.clone()..=journal)
    } else {
        world.scopes.range(..)
    };
    let mut runs: Vec<_> = scopes
        .map(|(_, data)| data)
        .filter(|data| {
            data.rows.deleted_at.is_none()
                && (data.rows.scope == scope || data.rows.parent.as_ref() == Some(&scope))
        })
        .flat_map(|data| &data.rows.runs)
        .filter(|row| mine(&row.run))
        .collect();
    runs.sort_unstable_by_key(|row| row.order);
    for row in runs {
        let run = &row.run;
        report.run(Run {
            scope: run.scope.clone(),
            id: run.run_id.clone(),
            agent: run.agent.clone(),
            status: run.status,
            totals: run.totals,
            parent: run
                .request
                .subagent_parent
                .as_ref()
                .map(|p| p.run_id().clone()),
            team: run.request.team.clone(),
        });
    }
    Ok(report.finish())
}
