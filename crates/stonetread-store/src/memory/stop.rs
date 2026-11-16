//! Stopping, expiry, archiving and deleting: storage.md's rows 중지 and 만료, and "보관과 삭제".

use std::collections::HashSet;
use std::time::Duration;

use chrono::{DateTime, Utc};
use stonetread_core::{
    CancelOutcome, CancelTarget, Error, EventPlan, ExpiredQuestion, QuestionId, QuestionKind,
    QuestionStatus, Result, RunId, RunStatus, ThreadId, ThreadNews, ToolCallStatus,
};

use super::rules::{cancel_run, pick_carrier, restart_client_tool_clock};
use super::state::{Tx, World};

fn known(world: &World, thread_id: &ThreadId) -> Result<()> {
    if world.threads.contains_key(thread_id) {
        Ok(())
    } else {
        Err(Error::thread_not_found(thread_id))
    }
}

pub(super) fn cancel(
    world: &mut World,
    now: DateTime<Utc>,
    target: &CancelTarget,
    client_tool_timeout: Duration,
    plan: EventPlan<'_>,
) -> Result<CancelOutcome> {
    let thread_id = match target {
        CancelTarget::Run(run) => run.thread_id.clone(),
        CancelTarget::Thread(thread_id) => thread_id.clone(),
    };
    known(world, &thread_id)?;
    world.transact(&thread_id, now, |tx| {
        let interrupts_before = tx.rows.interrupt_count();
        let mut outcome = empty_outcome();
        let mut news = Vec::new();
        match target {
            CancelTarget::Run(run) => {
                if tx.rows.run(&run.run_id).is_none() {
                    return Err(Error::run_not_found(&run.thread_id, &run.run_id));
                }
                for run_id in stopped_with(tx, &run.run_id) {
                    cancel_run(tx, &run_id, &mut outcome, &mut news);
                }
            }
            CancelTarget::Thread(_) => {
                let runs: Vec<_> = tx
                    .rows
                    .runs
                    .iter()
                    .map(|row| row.run.run_id.clone())
                    .collect();
                for run_id in &runs {
                    cancel_run(tx, run_id, &mut outcome, &mut news);
                }
            }
        }
        // X3, F5.
        restart_client_tool_clock(tx, interrupts_before, client_tool_timeout);
        tx.tell(plan, news);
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
    runs
}

pub(super) fn expire_question(
    world: &mut World,
    now: DateTime<Utc>,
    thread_id: &ThreadId,
    question_id: &QuestionId,
    client_tool_timeout: Duration,
    plan: EventPlan<'_>,
) -> Result<Option<ExpiredQuestion>> {
    known(world, thread_id)?;
    world.transact(thread_id, now, |tx| {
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
            pick_carrier(tx, &question.run_id)
        } else {
            None
        };
        restart_client_tool_clock(tx, interrupts_before, client_tool_timeout);
        tx.tell(
            plan,
            vec![ThreadNews::Closed {
                question: asked.clone(),
                status: QuestionStatus::Expired,
            }],
        );
        Ok(Some(ExpiredQuestion {
            question: asked,
            continued: continued.and_then(|run_id| tx.rows.run(&run_id).cloned()),
        }))
    })
}

pub(super) fn archive_thread(
    world: &mut World,
    now: DateTime<Utc>,
    thread_id: &ThreadId,
) -> Result<()> {
    let Some(thread) = world.threads.get_mut(thread_id) else {
        return Err(Error::thread_not_found(thread_id));
    };
    if thread.rows.thread.archived_at.is_none() {
        thread.rows.thread.archived_at = Some(now);
    }
    Ok(())
}

pub(super) fn delete_thread(
    world: &mut World,
    now: DateTime<Utc>,
    thread_id: &ThreadId,
    plan: EventPlan<'_>,
) -> Result<CancelOutcome> {
    known(world, thread_id)?;
    world.transact(thread_id, now, |tx| {
        let mut outcome = empty_outcome();
        // D1: deleting a deleted thread changes nothing, so the caller can go on purging.
        if tx.rows.thread.deleted_at.is_some() {
            return Ok(outcome);
        }
        tx.rows.thread.deleted_at = Some(now);
        tx.rows.thread.state = None;
        let mut news = Vec::new();
        let runs: Vec<_> = tx
            .rows
            .runs
            .iter()
            .map(|row| row.run.run_id.clone())
            .collect();
        for run_id in &runs {
            cancel_run(tx, run_id, &mut outcome, &mut news);
        }
        tx.tell(plan, news);
        Ok(outcome)
    })
}

/// Removes up to `max_rows` rows of a deleted thread's contents; true while some are left
/// (D1, G6). The thread row stays, with its counters, so its key and its sequence numbers are
/// never used again. An unknown thread has nothing left; a live one is refused.
pub(super) fn purge_thread(world: &mut World, thread_id: &ThreadId, max_rows: u32) -> Result<bool> {
    let Some(thread) = world.threads.get_mut(thread_id) else {
        return Ok(false);
    };
    if thread.rows.thread.deleted_at.is_none() {
        return Err(Error::invalid_argument(format!(
            "thread `{thread_id}` is not deleted: its contents are not purged"
        )));
    }
    let mut budget = usize::try_from(max_rows).unwrap_or(usize::MAX);
    let mut take = |len: usize| {
        let n = len.min(budget);
        budget -= n;
        n
    };
    let rows = &mut thread.rows;
    let log = &mut thread.log;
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
        if rows.thread.running_run.as_ref() == Some(&row.run.run_id) {
            rows.thread.running_run = None;
        }
    }
    // G6: a grant for every thread stays and no longer names a question that is gone.
    for row in &mut world.grants {
        if row.question_thread.as_ref() == Some(thread_id)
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
        let of_thread = row.grant.thread.as_ref() == Some(thread_id);
        if of_thread && budget > 0 {
            budget -= 1;
            false
        } else {
            kept += usize::from(of_thread);
            true
        }
    });
    let Some(thread) = world.threads.get(thread_id) else {
        return Ok(false);
    };
    let rows = &thread.rows;
    let left = thread.log.events.len()
        + thread.log.messages.len()
        + rows.runs.len()
        + rows.tool_calls.len()
        + rows.questions.len()
        + rows.compactions.len()
        + thread.log.model_calls.len()
        + rows.outbox.len()
        + kept;
    Ok(left > 0)
}

fn empty_outcome() -> CancelOutcome {
    CancelOutcome {
        requested: Vec::new(),
        cancelled: Vec::new(),
        closed_questions: Vec::new(),
        cancelled_calls: Vec::new(),
    }
}
