//! Stopping, expiry, archiving and deleting: storage.md's rows 중지 and 만료, and "보관과 삭제".

use std::collections::HashSet;
use std::time::Duration;

use stonetread_core::{
    CancelOutcome, CancelTarget, Error, EventPlan, ExecutionScope, ExpiredQuestion, QuestionId,
    QuestionKind, QuestionStatus, Result, RunId, RunStatus, ThreadNews, ToolCallStatus,
};
use time::UtcDateTime;

use super::rules::{cancel_run, pick_carrier, restart_client_tool_clock};
use super::state::{Tx, World};

fn known(world: &World, scope: &ExecutionScope) -> Result<()> {
    if world.scopes.contains_key(scope) {
        Ok(())
    } else {
        Err(Error::thread_not_found(scope))
    }
}

pub(super) fn cancel(
    world: &mut World,
    now: UtcDateTime,
    target: &CancelTarget,
    client_tool_timeout: Duration,
    plan: EventPlan<'_>,
) -> Result<CancelOutcome> {
    let scope = match target {
        CancelTarget::Run(run) => run.scope.clone(),
        CancelTarget::Dispatch(scope, _) | CancelTarget::Thread(scope) => scope.clone(),
    };
    if !world.scopes.contains_key(&scope) {
        return Err(match target {
            CancelTarget::Run(run) if scope.standalone_root().is_some() => {
                Error::run_not_found(&scope, &run.run_id)
            }
            _ => Error::thread_not_found(&scope),
        });
    }
    world.transact(&scope, now, |tx| {
        let interrupts_before = tx.rows.interrupt_count();
        let mut outcome = empty_outcome();
        let mut news = Vec::new();
        match target {
            CancelTarget::Dispatch(_, id) => {
                let record = tx
                    .rows
                    .dispatches
                    .get(id)
                    .ok_or_else(crate::dispatch::missing)?;
                if let Some(active) = record.active() {
                    for run_id in stopped_with(tx, active) {
                        cancel_run(tx, &run_id, &mut outcome, &mut news)?;
                    }
                }
            }
            CancelTarget::Run(run) if !run.is_standalone_root() => {
                if tx.rows.run(&run.run_id).is_none() {
                    return Err(Error::run_not_found(&run.scope, &run.run_id));
                }
                for run_id in stopped_with(tx, &run.run_id) {
                    cancel_run(tx, &run_id, &mut outcome, &mut news)?;
                }
            }
            CancelTarget::Run(_) | CancelTarget::Thread(_) => {
                let runs: Vec<_> = tx
                    .rows
                    .runs
                    .iter()
                    .map(|row| row.run.run_id.clone())
                    .collect();
                for run_id in &runs {
                    cancel_run(tx, run_id, &mut outcome, &mut news)?;
                }
            }
        }
        // X3, F5.
        restart_client_tool_clock(tx, interrupts_before, client_tool_timeout);
        tx.tell(plan, news)?;
        Ok(outcome)
    })
}

/// X1: the runs `cancel(Run(run_id))` applies to. A merged run stands for the run it was
/// merged into, followed to its end; then that run, the run it continues, and every run that
/// continues it (one level each way), so a stop reaches the step a carrier carries on.
fn stopped_with(tx: &Tx<'_>, run_id: &RunId) -> Vec<RunId> {
    let mut target = run_id.clone();
    let mut followed = HashSet::new();
    while let Some(into) = tx
        .rows
        .run(&target)
        .filter(|run| run.status == RunStatus::Merged)
        .and_then(|run| run.merged_into.clone())
    {
        if !followed.insert(target.clone()) {
            break;
        }
        target = into;
    }
    let mut runs = vec![target.clone()];
    runs.extend(tx.rows.run(&target).and_then(|run| run.continues.clone()));
    for row in &tx.rows.runs {
        if row.run.continues.as_ref() == Some(&target) && !runs.contains(&row.run.run_id) {
            runs.push(row.run.run_id.clone());
        }
    }
    // A partial reply may already have queued the carrier of a reached
    // dispatch step. The ordinary one-hop rule would leave that carrier behind.
    if let Some(id) = tx
        .rows
        .run(&target)
        .and_then(|r| r.request.dispatch_id.as_ref())
        && let Some(active) = tx.rows.dispatches.get(id).and_then(|plan| plan.active())
        && *active != target
        && runs.contains(active)
        && let Some(carrier) = tx.rows.runs.iter().map(|row| &row.run).find(|run| {
            run.status == RunStatus::Queued
                && run.request.dispatch_id.as_ref() == Some(id)
                && run.continues.as_ref() == Some(active)
        })
        && !runs.contains(&carrier.run_id)
    {
        runs.push(carrier.run_id.clone());
    }
    runs
}

pub(super) fn expire_question(
    world: &mut World,
    now: UtcDateTime,
    scope: &ExecutionScope,
    question_id: &QuestionId,
    client_tool_timeout: Duration,
    plan: EventPlan<'_>,
) -> Result<Option<ExpiredQuestion>> {
    known(world, scope)?;
    world.transact(scope, now, |tx| {
        let interrupts_before = tx.rows.interrupt_count();
        // X2: only a pending question whose time has passed.
        let Some(question) = tx.rows.question_mut(question_id).filter(|question| {
            question.status == QuestionStatus::Pending
                && question.expires_at.is_some_and(|at| at <= now)
        }) else {
            return Ok(None);
        };
        let asked = question.to_pending();
        question.status = QuestionStatus::Expired;
        let question = question.clone();
        // X2: the call expires only when it waits on this question: a blocking question, and
        // the status that waits on its kind.
        let waits_on = if question.kind == QuestionKind::ClientTool {
            ToolCallStatus::AwaitingClient
        } else {
            ToolCallStatus::AwaitingApproval
        };
        if question.blocking
            && let Some(call_id) = &question.tool_call_id
            && let Some(call) = tx.rows.call_mut(call_id)
            && call.status == waits_on
        {
            call.status = ToolCallStatus::Expired;
            call.finished_at = Some(now);
        }
        // storage.md 만료: a run is queued only when answering would have let a call run.
        let continued = if question.gates_call {
            pick_carrier(tx, &question.run_id)?
        } else {
            None
        };
        if question.blocking
            && continued.is_none()
            && let Some(id) = tx
                .rows
                .run(&question.run_id)
                .and_then(|r| r.request.dispatch_id.clone())
            && !tx.rows.run_waits(&question.run_id)
        {
            let change = tx
                .rows
                .runs
                .iter()
                .find(|r| {
                    r.run.status == RunStatus::Queued
                        && r.run.request.dispatch_id.as_ref() == Some(&id)
                })
                .map_or(crate::dispatch::Change::Expire, |r| {
                    crate::dispatch::Change::Continue {
                        next: r.run.run_id.clone(),
                        waiting: false,
                    }
                });
            super::dispatch::change(tx, &id, &question.run_id, change)?;
        }
        restart_client_tool_clock(tx, interrupts_before, client_tool_timeout);
        tx.tell(
            plan,
            vec![ThreadNews::Closed {
                question: asked.clone(),
                status: QuestionStatus::Expired,
            }],
        )?;
        Ok(Some(ExpiredQuestion {
            question: asked,
            continued: continued.and_then(|run_id| tx.rows.run(&run_id).cloned()),
        }))
    })
}

pub(super) fn archive_thread(
    world: &mut World,
    now: UtcDateTime,
    scope: &ExecutionScope,
) -> Result<()> {
    let Some(conversation) = world
        .scopes
        .get_mut(scope)
        .and_then(|scope| scope.rows.conversation.as_mut())
    else {
        return Err(Error::thread_not_found(scope));
    };
    conversation.archived_at.get_or_insert(now);
    Ok(())
}

pub(super) fn delete_thread(
    world: &mut World,
    now: UtcDateTime,
    scope: &ExecutionScope,
    plan: EventPlan<'_>,
) -> Result<CancelOutcome> {
    known(world, scope)?;
    world.transact(scope, now, |tx| {
        let mut outcome = empty_outcome();
        let Some(conversation) = tx.rows.conversation.as_mut() else {
            return Err(Error::thread_not_found(scope));
        };
        // D1: deleting a deleted thread changes nothing, so the caller can go on purging.
        if conversation.deleted_at.is_some() {
            return Ok(outcome);
        }
        conversation.deleted_at = Some(now);
        tx.rows.state = None;
        let mut news = Vec::new();
        let runs: Vec<_> = tx
            .rows
            .runs
            .iter()
            .map(|row| row.run.run_id.clone())
            .collect();
        for run_id in &runs {
            cancel_run(tx, run_id, &mut outcome, &mut news)?;
        }
        tx.tell(plan, news)?;
        Ok(outcome)
    })
}

/// Removes up to `max_rows` rows of a deleted thread's contents; true while some are left
/// (D1, G6). The thread row stays, with its counters, so its key and its sequence numbers are
/// never used again. An unknown thread has nothing left; a live one is refused.
pub(super) fn purge_thread(
    world: &mut World,
    scope: &ExecutionScope,
    max_rows: u32,
) -> Result<bool> {
    let Some(thread) = world.scopes.get_mut(scope) else {
        return Ok(false);
    };
    let Some(conversation) = &thread.rows.conversation else {
        return Ok(false);
    };
    if conversation.deleted_at.is_none() {
        return Err(Error::invalid_argument(format!(
            "thread `{scope}` is not deleted: its contents are not purged"
        )));
    }
    Ok(purge_contents(world, scope, max_rows))
}

pub(super) fn purge_standalone(
    world: &mut World,
    root: &RunId,
    cutoff: UtcDateTime,
    max_rows: u32,
) -> bool {
    let scope = ExecutionScope::standalone(root);
    let Some(data) = world.scopes.get_mut(&scope) else {
        return false;
    };
    let rows = &mut data.rows;
    if !rows.standalone_purged {
        if rows
            .runs
            .iter()
            .any(|row| row.run.finished_at.is_none_or(|at| at >= cutoff))
            || rows
                .questions
                .iter()
                .any(|row| row.question.status == QuestionStatus::Pending)
            || rows
                .tool_calls
                .iter()
                .any(|call| !call.status.is_final() && call.result_seq.is_none())
            || rows.outbox.iter().any(|row| row.abandoned_at.is_none())
        {
            return false;
        }
        rows.standalone_purged = true;
        rows.state = None;
    }
    purge_contents(world, &scope, max_rows)
}

fn purge_contents(world: &mut World, scope: &ExecutionScope, max_rows: u32) -> bool {
    let Some(thread) = world.scopes.get_mut(scope) else {
        return false;
    };
    let mut budget = usize::try_from(max_rows).unwrap_or(usize::MAX);
    let mut take = |len: usize| {
        let n = len.min(budget);
        budget -= n;
        n
    };
    let rows = &mut thread.rows;
    let log = &mut thread.log;
    for _ in 0..take(rows.receipts.len()) {
        std::sync::Arc::make_mut(&mut rows.receipts).pop_first();
    }
    let n = take(log.events.len());
    log.events.drain(..n);
    let n = take(rows.tool_calls.len());
    rows.tool_calls.drain(..n);
    let n = take(rows.outbox.len());
    rows.outbox.drain(..n);
    let n = take(log.model_calls.len());
    log.model_calls.drain(..n);
    let n = take(rows.compactions.len());
    rows.compactions.drain(..n);
    let n = take(rows.questions.len());
    let gone: Vec<_> = rows
        .questions
        .drain(..n)
        .map(|row| row.question.question_id)
        .collect();
    let n = take(log.messages.len());
    let removed: HashSet<u64> = log.messages.drain(..n).map(|message| message.seq).collect();
    log.message_keys.retain(|_, seq| !removed.contains(seq));
    let n = take(rows.runs.len());
    for row in rows.runs.drain(..n) {
        if rows.running_run.as_ref() == Some(&row.run.run_id) {
            rows.running_run = None;
        }
    }
    // A still-fenced writer can finish between chunks and needs the plan.
    for _ in 0..take(rows.dispatches.len()) {
        std::sync::Arc::make_mut(&mut rows.dispatches).pop_first();
    }
    // G6: a grant for every thread stays and no longer names a question that is gone.
    for row in &mut world.grants {
        if row.question_thread.as_ref() == Some(scope)
            && row
                .grant
                .question_id
                .as_ref()
                .is_some_and(|id| gone.contains(id))
        {
            row.grant.question_id = None;
            row.question_thread = None;
        }
    }
    let mut kept = 0;
    world.grants.retain(|row| {
        let of_thread = row.grant.thread.as_ref() == Some(scope);
        if of_thread && budget > 0 {
            budget -= 1;
            false
        } else {
            kept += usize::from(of_thread);
            true
        }
    });
    let Some(thread) = world.scopes.get(scope) else {
        return false;
    };
    let rows = &thread.rows;
    let left = rows.dispatches.len()
        + rows.receipts.len()
        + thread.log.events.len()
        + thread.log.messages.len()
        + rows.runs.len()
        + rows.tool_calls.len()
        + rows.questions.len()
        + rows.compactions.len()
        + thread.log.model_calls.len()
        + rows.outbox.len()
        + kept;
    left > 0
}

fn empty_outcome() -> CancelOutcome {
    CancelOutcome {
        requested: Vec::new(),
        cancelled: Vec::new(),
        closed_questions: Vec::new(),
        cancelled_calls: Vec::new(),
    }
}

pub(super) fn prune_history(
    world: &mut World,
    now: UtcDateTime,
    grants: Option<UtcDateTime>,
    models: Option<UtcDateTime>,
    max_rows: u32,
) -> u32 {
    let mut remaining = max_rows;
    if let Some(cutoff) = grants {
        let referenced: HashSet<_> = world
            .scopes
            .values()
            .flat_map(|scope| {
                scope
                    .rows
                    .tool_calls
                    .iter()
                    .filter_map(|call| call.grant_id)
            })
            .collect();
        world.grants.retain(|row| {
            let old = [row.grant.revoked_at, row.grant.expires_at]
                .into_iter()
                .flatten()
                .any(|at| at < cutoff && at <= now);
            if remaining > 0
                && old
                && row.grant.question_id.is_none()
                && !referenced.contains(&row.grant.id)
            {
                remaining -= 1;
                false
            } else {
                true
            }
        });
    }
    if let Some(cutoff) = models {
        for scope in world.scopes.values_mut() {
            if remaining == 0 {
                break;
            }
            let rows = &scope.rows;
            if rows.runs.iter().any(|row| row.run.finished_at.is_none())
                || rows
                    .questions
                    .iter()
                    .any(|q| q.question.status == QuestionStatus::Pending)
                || rows
                    .tool_calls
                    .iter()
                    .any(|c| !c.status.is_final() && c.result_seq.is_none())
                || rows.outbox.iter().any(|o| o.abandoned_at.is_none())
            {
                continue;
            }
            let old_runs: HashSet<_> = rows
                .runs
                .iter()
                .filter(|row| row.run.finished_at.is_some_and(|at| at < cutoff))
                .map(|row| &row.run.run_id)
                .collect();
            scope.log.model_calls.retain(|call| {
                if remaining > 0
                    && call.finished_at.is_some_and(|at| at < cutoff)
                    && old_runs.contains(&call.run_id)
                {
                    remaining -= 1;
                    false
                } else {
                    true
                }
            });
        }
    }
    max_rows - remaining
}
