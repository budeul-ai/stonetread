//! `request_run`: storage.md's row 요청.

use chrono::{DateTime, Utc};
use stonetread_core::{
    Error, EventPlan, NewRun, RequestOutcome, Result, RunId, RunRequested, RunStatus, ThreadId,
    ThreadNews,
};

use super::state::{Tx, World, id_only};
use crate::rules::queued_run;

/// K5: an archived thread takes no request and no input; a deleted one neither.
pub(super) fn refuse_closed(world: &World, thread_id: &ThreadId) -> Result<()> {
    let Some(thread) = world.threads.get(thread_id) else {
        return Ok(());
    };
    if thread.rows.thread.deleted_at.is_some() {
        return Err(Error::new(
            stonetread_core::ErrorCode::ThreadDeleted,
            format!("thread `{thread_id}` is deleted"),
        ));
    }
    if thread.rows.thread.archived_at.is_some() {
        return Err(Error::new(
            stonetread_core::ErrorCode::ThreadArchived,
            format!("thread `{thread_id}` is archived: no run starts in it"),
        ));
    }
    Ok(())
}

pub(super) fn request_run(
    world: &mut World,
    now: DateTime<Utc>,
    request: NewRun,
    plan: EventPlan<'_>,
) -> Result<RunRequested> {
    refuse_closed(world, &request.thread_id)?;
    world.transact(&request.thread_id, now, |tx| {
        // R2: asking again with a run id the thread has attaches to that run.
        if let Some(existing) = tx.rows.run(&request.run_id) {
            return Ok(RunRequested {
                how: RequestOutcome::Existing,
                run: existing.clone(),
                stored: Vec::new(),
                last_message_seq: tx.rows.thread.last_message_seq,
            });
        }
        // R5.
        let starts_after = match &request.starts_after {
            Some(after) => Some(waited_for(tx, after)?),
            None => None,
        };
        let stored: Vec<_> = request
            .messages
            .into_iter()
            .filter_map(|message| tx.store_message(message, None))
            .collect();
        let requested_by = request.requested_by.as_ref().map(id_only);
        let queued = tx
            .rows
            .queued_run_of(&request.agent, requested_by.as_ref())
            .map(|run| run.run_id.clone());
        let (how, run_id) = if let Some(queued) = queued {
            // R3: the queued run of the same agent and requester takes the request.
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
                    tx.thread_id(),
                    request.run_id,
                    request.agent,
                    requested_by,
                    request.request,
                    now,
                );
                merged.status = RunStatus::Merged;
                merged.merged_into = Some(queued.clone());
                merged.finished_at = Some(now);
                tx.add_run(merged);
            }
            (RequestOutcome::Absorbed, queued)
        } else {
            let mut run = queued_run(
                tx.thread_id(),
                request.run_id,
                request.agent,
                requested_by,
                request.request,
                now,
            );
            run.starts_after = starts_after;
            let run_id = run.run_id.clone();
            tx.add_run(run);
            (RequestOutcome::Queued, run_id)
        };
        // R6.
        let shown: Vec<_> = stored.iter().filter(|m| m.visible).cloned().collect();
        if !shown.is_empty() {
            tx.tell(plan, vec![ThreadNews::Messages { messages: shown }]);
        }
        let Some(run) = tx.rows.run(&run_id).cloned() else {
            return Err(crate::rules::requested_run_missing());
        };
        Ok(RunRequested {
            how,
            run,
            stored,
            last_message_seq: tx.rows.thread.last_message_seq,
        })
    })
}

/// R5: the run a request may wait for: the run it names, or, for a `merged` run, the run that
/// absorbed it, followed to its end.
fn waited_for(tx: &Tx<'_>, named: &RunId) -> Result<RunId> {
    let Some(mut run) = tx.rows.run(named) else {
        return Err(Error::run_not_found(&tx.thread_id(), named));
    };
    // A merged run points at a run made before it, so the chain ends; the bound only guards
    // against a cycle that no write makes.
    for _ in 0..tx.rows.runs.len() {
        match (&run.status, &run.merged_into) {
            (RunStatus::Merged, Some(into)) => match tx.rows.run(into) {
                Some(next) => run = next,
                None => break,
            },
            _ => break,
        }
    }
    Ok(run.run_id.clone())
}
