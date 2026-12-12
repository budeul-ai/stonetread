//! `request_run`: storage.md's row 요청.

use stonetread_core::{
    Error, EventPlan, ExecutionScope, NewRun, RequestOutcome, Result, RunId, RunRequested,
    RunStatus, ThreadNews,
};
use time::UtcDateTime;

use super::state::{Tx, World, id_only};
use crate::rules::{check_standalone_replay, queued_run, standalone_admission};

/// K5: an archived thread takes no request and no input; a deleted one neither.
pub(super) fn refuse_closed(world: &World, scope: &ExecutionScope) -> Result<()> {
    if world
        .scopes
        .get(scope)
        .is_some_and(|item| item.rows.standalone_purged)
    {
        return Err(Error::new(
            stonetread_core::ErrorCode::ThreadDeleted,
            format!("standalone operation `{scope}` is purged"),
        ));
    }
    let Some(conversation) = world
        .scopes
        .get(scope)
        .and_then(|scope| scope.rows.conversation.as_ref())
    else {
        return Ok(());
    };
    if conversation.deleted_at.is_some() {
        return Err(Error::new(
            stonetread_core::ErrorCode::ThreadDeleted,
            format!("thread `{scope}` is deleted"),
        ));
    }
    if conversation.archived_at.is_some() {
        return Err(Error::new(
            stonetread_core::ErrorCode::ThreadArchived,
            format!("thread `{scope}` is archived: no run starts in it"),
        ));
    }
    Ok(())
}

pub(super) fn request_run(
    world: &mut World,
    now: UtcDateTime,
    request: NewRun,
    plan: EventPlan<'_>,
) -> Result<RunRequested> {
    refuse_closed(world, &request.scope)?;
    let parent = match &request.request.subagent_parent {
        Some(parent) => {
            let scope = parent.scope();
            let Some(found) = world.scopes.get(scope) else {
                return Err(Error::thread_not_found(scope));
            };
            refuse_closed(world, scope)?;
            // D2: under the same lock as admission, check the exact wait. An R2 replay
            // attaches to the existing child even when its result has already arrived.
            let replay = world
                .scopes
                .get(&request.scope)
                .is_some_and(|child| child.rows.run(&request.run_id).is_some());
            if !replay && !found.rows.waits_for_child(parent, now) {
                return Err(Error::question_not_pending(parent.question_id()));
            }
            Some(scope.clone())
        }
        None => None,
    };
    let thread = request.scope.clone();
    world.transact(&thread, now, |tx| {
        // D2: the link the parent's purge follows, made with the scope.
        if tx.rows.parent.is_none() {
            tx.rows.parent = parent;
        }
        request_in(tx, request, plan)
    })
}

pub(super) fn request_in(
    tx: &mut Tx<'_>,
    request: NewRun,
    plan: EventPlan<'_>,
) -> Result<RunRequested> {
    let admission = request
        .scope
        .standalone_root()
        .filter(|root| **root == request.run_id)
        .map(|_| standalone_admission(&request))
        .transpose()?;
    // R2: asking again with a run id the thread has attaches to that run.
    if let Some(existing) = tx.rows.run(&request.run_id) {
        if let Some(admission) = admission {
            check_standalone_replay(&request, admission, tx.rows.admission)?;
        }
        return Ok(RunRequested {
            how: RequestOutcome::Existing,
            run: existing.clone(),
            stored: Vec::new(),
            last_message_seq: tx.rows.last_message_seq,
        });
    }
    // Later runs of a team instance retain the root's immutable replay proof.
    if admission.is_some() {
        tx.rows.admission = admission;
    }
    // R5.
    let starts_after = match &request.starts_after {
        Some(after) => Some(waited_for(tx, after)?),
        None => None,
    };
    let mut stored = Vec::new();
    for message in request.messages {
        stored.extend(tx.store_message(message, None)?);
    }
    let requested_by = request.requested_by.as_ref().map(id_only);
    let queued = if admission.is_none() {
        tx.rows
            .queued_run_of(&request.agent, requested_by.as_ref())
            .map(|run| run.run_id.clone())
    } else {
        None
    };
    let (how, run_id) = if let Some(queued) = queued {
        // R3: the queued run of the same agent and requester takes the request.
        validate_dependency(tx, &queued, starts_after.as_ref())?;
        let Some(run) = tx.rows.run_mut(&queued) else {
            return Err(Error::store("the queued run went missing"));
        };
        for skill in &request.request.skills {
            if !run.request.skills.contains(skill) {
                run.request.skills.push(skill.clone());
            }
        }
        // The latest screen's offer wins, an empty one included; not given leaves them.
        if let Some(tools) = &request.request.client_tools {
            run.request.client_tools = Some(tools.clone());
        }
        // A carrying run waits for nothing, so a later order is dropped (O5); and a run
        // never waits for itself.
        if let Some(after) = starts_after
            && run.continues.is_none()
            && after != queued
        {
            run.starts_after = Some(after);
        }
        if request.run_id_given {
            // R4: the application's run id stays, pointing at the run that took it.
            let mut merged = queued_run(
                tx.scope(),
                request.run_id,
                request.agent,
                requested_by,
                request.request,
                tx.now,
            );
            merged.status = RunStatus::Merged;
            merged.merged_into = Some(queued.clone());
            merged.finished_at = Some(tx.now);
            tx.add_run(merged);
        }
        (RequestOutcome::Absorbed, queued)
    } else {
        let mut run = queued_run(
            tx.scope(),
            request.run_id,
            request.agent,
            requested_by,
            request.request,
            tx.now,
        );
        run.starts_after = starts_after;
        let run_id = run.run_id.clone();
        tx.add_run(run);
        (RequestOutcome::Queued, run_id)
    };
    // R6.
    let shown: Vec<_> = stored.iter().filter(|m| m.visible).cloned().collect();
    if !shown.is_empty() {
        tx.tell(plan, vec![ThreadNews::Messages { messages: shown }])?;
    }
    let Some(run) = tx.rows.run(&run_id).cloned() else {
        return Err(crate::rules::requested_run_missing());
    };
    Ok(RunRequested {
        how,
        run,
        stored,
        last_message_seq: tx.rows.last_message_seq,
    })
}

fn validate_dependency(tx: &Tx<'_>, queued: &RunId, starts_after: Option<&RunId>) -> Result<()> {
    if let Some(after) = starts_after
        && after != queued
        && tx
            .rows
            .run(queued)
            .is_some_and(|run| run.continues.is_none())
    {
        let mut seen = std::collections::HashSet::from([queued.clone()]);
        let mut next = Some(after);
        while let Some(id) = next {
            crate::rules::check_dependency(&mut seen, id)?;
            next = tx
                .rows
                .run(id)
                .filter(|run| run.status == RunStatus::Queued)
                .and_then(|run| run.starts_after.as_ref());
        }
    }
    Ok(())
}

/// R5: the run a request may wait for: the run it names, or, for a `merged` run, the run that
/// absorbed it, followed to its end.
fn waited_for(tx: &Tx<'_>, named: &RunId) -> Result<RunId> {
    let Some(mut run) = tx.rows.run(named) else {
        return Err(Error::run_not_found(&tx.scope(), named));
    };
    let mut seen = std::collections::HashSet::new();
    while let (RunStatus::Merged, Some(into)) = (&run.status, &run.merged_into) {
        crate::rules::check_dependency(&mut seen, &run.run_id)?;
        run = tx
            .rows
            .run(into)
            .ok_or_else(|| Error::run_not_found(&tx.scope(), into))?;
    }
    Ok(run.run_id.clone())
}
