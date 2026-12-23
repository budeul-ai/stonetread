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
            // The first run names the team instance's journal. A delayed stop
            // for it must never reach a later assignment in that journal.
            CancelTarget::Run(root)
                if tx
                    .rows
                    .run(&root.run_id)
                    .is_some_and(|r| r.request.team.is_some()) =>
            {
                for id in stopped_with(tx, &root.run_id) {
                    cancel_run(tx, &id, &mut outcome, &mut news)?;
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
    // A parent handle also follows the first carrier of each delegated step (X1).
    let delegated: HashSet<_> = tx
        .rows
        .questions
        .iter()
        .filter(|row| row.question.kind == QuestionKind::Subagent)
        .map(|row| &row.question.run_id)
        .collect();
    let links = tx.rows.runs.iter().filter_map(|row| {
        let asking = row.run.continues.as_ref()?;
        delegated
            .contains(asking)
            .then(|| (asking.clone(), row.run.run_id.clone()))
    });
    for id in stonetread_core::store::delegation_chain(&target, links) {
        if !runs.contains(&id) {
            runs.push(id);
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
    if let Some(journal) = world.scopes.get(scope)
        && let Some(owner) = &journal.rows.parent
        && let Some(question) = journal.rows.question(question_id)
        && question.status == QuestionStatus::Pending
        && question.expires_at.is_some_and(|at| at <= now)
        && let Some(run) = journal.rows.run(&question.run_id)
        && (super::request::refuse_closed(world, owner).is_err()
            || !super::input::still_waiting(world, now, run, crate::checks::WaitCheck::Expire))
    {
        let target = CancelTarget::Run(run.run_ref());
        cancel(world, now, &target, client_tool_timeout, plan)?;
        return Ok(None);
    }
    world.transact(scope, now, |tx| {
        let interrupts_before = tx.rows.interrupt_count();
        let Some(expired) = expire_due(tx, question_id)? else {
            return Ok(None);
        };
        restart_client_tool_clock(tx, interrupts_before, client_tool_timeout);
        tx.tell(
            plan,
            vec![ThreadNews::Closed {
                question: expired.question.clone(),
                status: QuestionStatus::Expired,
            }],
        )?;
        Ok(Some(expired))
    })
}

/// X2: a result arriving after the deadline and the expiry sweep use the same transition.
/// The caller combines its news with the other changes in this transaction.
pub(super) fn expire_due(
    tx: &mut Tx<'_>,
    question_id: &QuestionId,
) -> Result<Option<ExpiredQuestion>> {
    let now = tx.now;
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
    let waits_on = match question.kind {
        QuestionKind::ClientTool => ToolCallStatus::AwaitingClient,
        QuestionKind::Subagent => ToolCallStatus::AwaitingSubagent,
        _ => ToolCallStatus::AwaitingApproval,
    };
    if question.blocking
        && let Some(call_id) = &question.tool_call_id
        && let Some(call) = tx.rows.call_mut(call_id)
        && call.status == waits_on
    {
        call.status = ToolCallStatus::Expired;
        call.finished_at = Some(now);
    }
    // storage.md 만료: a run is queued only when answering would have let a call run, or
    // when the asking run's last sub-agent stops being waited for (A11).
    let last_subagent = question.kind == QuestionKind::Subagent
        && !tx.rows.subagents_wait(&question.run_id)
        && tx
            .rows
            .run(&question.run_id)
            .is_some_and(crate::rules::can_reserve_for_result);
    let continued = if question.gates_call || last_subagent {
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
    {
        let change = match tx.rows.step_waits(&question.run_id) {
            crate::dispatch::Waits::Nothing => tx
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
                        waits: crate::dispatch::Waits::Nothing,
                    }
                }),
            // Others are still waited for: the plan reports what is left (only
            // sub-agents: it works; a person or the client: it waits for input).
            waits => crate::dispatch::Change::Waiting(waits),
        };
        super::dispatch::change(tx, &id, &question.run_id, change)?;
    }
    Ok(Some(ExpiredQuestion {
        question: asked,
        continued: continued.and_then(|run_id| tx.rows.run(&run_id).cloned()),
    }))
}

/// An answer can reserve its carrier just before archive/delete wins the
/// conversation lock. Close both the questions and their already approved
/// calls here, even if the worker crashes before cancelling private tasks.
/// Keep the private journal's notifications out of the conversation.
fn close_with_approvals(
    world: &mut World,
    now: UtcDateTime,
    scope: &ExecutionScope,
    plan: EventPlan<'_>,
    close: impl FnOnce(&mut Tx<'_>) -> Result<CancelOutcome>,
) -> Result<CancelOutcome> {
    let (outcome, parent) = world.stage(scope, now, close)?;
    let mut staged = Vec::new();
    for child in children(world, scope) {
        let rows = &world.scopes[&child].rows;
        if rows.standalone_purged
            || !(rows.interrupt_count() > 0
                || rows
                    .tool_calls
                    .iter()
                    .any(|call| call.status == ToolCallStatus::Approved)
                || rows
                    .runs
                    .iter()
                    .any(|row| row.run.status == RunStatus::Queued && row.run.continues.is_some()))
        {
            continue;
        }
        let ((), changes) = world.stage(&child, now, |tx| {
            let mut stopped = empty_outcome();
            let mut news = Vec::new();
            let runs: Vec<_> = tx
                .rows
                .runs
                .iter()
                .map(|row| row.run.run_id.clone())
                .collect();
            for id in runs {
                cancel_run(tx, &id, &mut stopped, &mut news)?;
            }
            tx.tell(plan, news)
        })?;
        staged.push((child, changes));
    }
    world.commit(scope, parent);
    for (child, changes) in staged {
        world.commit(&child, changes);
    }
    Ok(outcome)
}

pub(super) fn archive_thread(
    world: &mut World,
    now: UtcDateTime,
    scope: &ExecutionScope,
    plan: EventPlan<'_>,
) -> Result<CancelOutcome> {
    if world
        .scopes
        .get(scope)
        .and_then(|scope| scope.rows.conversation.as_ref())
        .is_none()
    {
        return Err(Error::thread_not_found(scope));
    }
    close_with_approvals(world, now, scope, plan, |tx| {
        if let Some(conversation) = tx.rows.conversation.as_mut() {
            conversation.archived_at.get_or_insert(now);
        }
        // K6: the parked `delegate_task` calls close with the thread.
        let mut outcome = empty_outcome();
        let mut news = Vec::new();
        let mut asking = Vec::new();
        for row in &mut tx.rows.questions {
            let question = &mut row.question;
            if question.kind != QuestionKind::Subagent || question.status != QuestionStatus::Pending
            {
                continue;
            }
            if !asking.contains(&question.run_id) {
                asking.push(question.run_id.clone());
            }
            news.push(ThreadNews::Closed {
                question: question.to_pending(),
                status: QuestionStatus::Cancelled,
            });
            question.status = QuestionStatus::Cancelled;
            outcome.closed_questions.push(question.question_id.clone());
            let Some(call_id) = question.tool_call_id.clone() else {
                continue;
            };
            if let Some(call) = tx
                .rows
                .tool_calls
                .iter_mut()
                .find(|call| call.tool_call_id == call_id)
                .filter(|call| call.status == ToolCallStatus::AwaitingSubagent)
            {
                call.status = ToolCallStatus::Cancelled;
                call.finished_at = Some(now);
                outcome.cancelled_calls.push(call_id);
            }
        }
        // K6: nothing will carry such a step on, so its plan ends, with the run queued for it.
        for run_id in asking {
            if let Some(id) = tx
                .rows
                .run(&run_id)
                .and_then(|run| run.request.dispatch_id.clone())
            {
                for cancelled in super::dispatch::cancel(tx, &id, &run_id)? {
                    outcome
                        .cancelled
                        .push(stonetread_core::RunRef::new(tx.scope(), cancelled));
                }
            }
        }
        // A non-dispatch carrier can already be queued by a partial answer (or the
        // last result). Archiving makes it permanently unstartable, so release its waiters.
        let carriers: Vec<_> = tx
            .rows
            .runs
            .iter()
            .map(|row| &row.run)
            .filter(|run| {
                run.status == RunStatus::Queued
                    && run.request.dispatch_id.is_none()
                    && run.continues.as_ref().is_some_and(|parent| {
                        tx.rows.questions.iter().any(|row| {
                            row.question.kind == QuestionKind::Subagent
                                && row.question.run_id == *parent
                        })
                    })
            })
            .map(|run| run.run_id.clone())
            .collect();
        for carrier in carriers {
            cancel_run(tx, &carrier, &mut outcome, &mut news)?;
        }
        tx.tell(plan, news)?;
        Ok(outcome)
    })
}

pub(super) fn delete_thread(
    world: &mut World,
    now: UtcDateTime,
    scope: &ExecutionScope,
    plan: EventPlan<'_>,
) -> Result<CancelOutcome> {
    known(world, scope)?;
    close_with_approvals(world, now, scope, plan, |tx| {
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

/// Removes up to `max_rows` rows of a deleted thread's contents, its sub-agents' first; true
/// while some are left (D1, D2, G6). The thread row stays, with its counters, so its key and its
/// sequence numbers are never used again. An unknown thread has nothing left; a live one is
/// refused.
pub(super) fn purge_thread(
    world: &mut World,
    now: UtcDateTime,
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
    Ok(purge_tree(world, now, scope, max_rows))
}

pub(super) fn purge_standalone(
    world: &mut World,
    now: UtcDateTime,
    root: &RunId,
    cutoff: UtcDateTime,
    max_rows: u32,
) -> bool {
    let scope = ExecutionScope::standalone(root);
    let Some(data) = world.scopes.get(&scope) else {
        return false;
    };
    if !data.rows.standalone_purged {
        // D2: an operation is settled with its sub-agents.
        if held(world, &data.rows, cutoff)
            || children(world, &scope).iter().any(|child| {
                world
                    .scopes
                    .get(child)
                    .is_some_and(|c| held(world, &c.rows, cutoff))
            })
        {
            return false;
        }
        let Some(data) = world.scopes.get_mut(&scope) else {
            return false;
        };
        data.rows.standalone_purged = true;
        data.rows.state = None;
    }
    purge_tree(world, now, &scope, max_rows)
}

/// Whether a standalone operation still has work or a history newer than the cutoff.
/// An active team can resume a waiting task or reuse a finished worker's journal.
fn held(world: &World, rows: &super::state::ScopeRows, cutoff: UtcDateTime) -> bool {
    rows.runs.iter().any(|row| {
        row.run.finished_at.is_none_or(|at| at >= cutoff)
            || row
                .run
                .request
                .team
                .as_ref()
                .and_then(|link| world.teams.get(&link.root))
                .is_some_and(|team| team.active)
    }) || rows
        .questions
        .iter()
        .any(|row| row.question.status == QuestionStatus::Pending)
        || rows
            .tool_calls
            .iter()
            .any(|call| !call.status.is_final() && call.result_seq.is_none())
        || rows.outbox.iter().any(|row| row.abandoned_at.is_none())
}

/// The sub-agents' scopes linked to `scope` (D2).
fn children(world: &World, scope: &ExecutionScope) -> Vec<ExecutionScope> {
    world
        .scopes
        .values()
        .filter(|child| child.rows.parent.as_ref() == Some(scope))
        .map(|child| child.rows.scope.clone())
        .collect()
}

/// D2: the sub-agents' scopes first, each closed as a purged standalone operation (its runs
/// stopped as X1 stops them) and emptied, its link dropped once it is empty; then, when none
/// is left, the scope's own rows. One budget for all of it.
fn purge_tree(world: &mut World, now: UtcDateTime, scope: &ExecutionScope, max_rows: u32) -> bool {
    let mut budget = usize::try_from(max_rows).unwrap_or(usize::MAX);
    let mut children_left = false;
    for child in children(world, scope) {
        close_child(world, now, &child);
        if purge_contents(world, &child, &mut budget) {
            children_left = true;
        } else if let Some(data) = world.scopes.get_mut(&child) {
            data.rows.parent = None;
        }
    }
    if children_left {
        return true;
    }
    purge_contents(world, scope, &mut budget)
}

/// Marks a sub-agent's scope purged and stops its runs, once.
fn close_child(world: &mut World, now: UtcDateTime, child: &ExecutionScope) {
    if world
        .scopes
        .get(child)
        .is_none_or(|data| data.rows.standalone_purged)
    {
        return;
    }
    let _ = world.transact(child, now, |tx| {
        tx.rows.standalone_purged = true;
        tx.rows.state = None;
        let runs: Vec<RunId> = tx
            .rows
            .runs
            .iter()
            .map(|row| row.run.run_id.clone())
            .collect();
        let mut outcome = empty_outcome();
        let mut news = Vec::new();
        for run_id in &runs {
            cancel_run(tx, run_id, &mut outcome, &mut news)?;
        }
        Ok(())
    });
}

fn purge_contents(world: &mut World, scope: &ExecutionScope, budget: &mut usize) -> bool {
    let Some(thread) = world.scopes.get_mut(scope) else {
        return false;
    };
    let mut take = |len: usize| {
        let n = len.min(*budget);
        *budget -= n;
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
        if of_thread && *budget > 0 {
            *budget -= 1;
            false
        } else {
            kept += usize::from(of_thread);
            true
        }
    });
    if let Some(thread) = scope.conversation_id() {
        world.teams.retain(|_, team| {
            if team.thread != *thread {
                return true;
            }
            if *budget == 0 {
                kept += 1;
                return true;
            }
            *budget -= 1;
            false
        });
    }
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
