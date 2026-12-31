//! Rules several methods share: the write check, choosing the run that carries on, the client
//! tool clock, stopping a run, and changing a tool call.

use std::time::Duration;

use stonetread_core::{
    CancelOutcome, Error, QuestionStatus, Result, RunId, RunRecord, RunRef, RunStatus,
    StoredRunRequest, ThreadNews, ToolCallStatus, ToolCallUpdate,
};

use super::state::{Tx, message_key};
use crate::rules::later;

/// A new queued run that carries the asking run on: its agent, requester and request, with
/// `continues` (C1, C3).
fn carrying_run(tx: &Tx<'_>, asking: &RunRecord) -> RunRecord {
    RunRecord {
        continues: Some(asking.run_id.clone()),
        ..crate::rules::queued_run(
            tx.scope(),
            RunId::generate(),
            asking.agent.clone(),
            asking.requested_by.clone(),
            StoredRunRequest {
                // C1: not given, so the engine resolves them when the run starts (those of
                // the run it continues).
                client_tools: None,
                task_roots: std::collections::BTreeMap::new(),
                ..asking.request.clone()
            },
            tx.now,
        )
    }
}

/// Picks the run that carries the asking run's stopped step on (C1) and moves to it the runs
/// that were to start after the asking run (C2). `None` only if the asking run is gone.
pub(super) fn pick_carrier(tx: &mut Tx<'_>, asking: &RunId) -> Result<Option<RunId>> {
    let Some(asking) = tx.rows.run(asking).cloned() else {
        return Ok(None);
    };
    // Nothing carries on a step of a plan that has ended.
    if let Some(id) = &asking.request.dispatch_id
        && tx
            .rows
            .dispatches
            .get(id)
            .is_some_and(|plan| plan.active().is_none())
    {
        return Ok(None);
    }
    let queued = if let Some(id) = &asking.request.dispatch_id {
        tx.rows
            .runs
            .iter()
            .find(|r| {
                r.run.status == RunStatus::Queued && r.run.request.dispatch_id.as_ref() == Some(id)
            })
            .map(|r| r.run.run_id.clone())
    } else {
        tx.rows
            .queued_run_of(&asking.agent, asking.requested_by.as_ref())
            .map(|run| run.run_id.clone())
    };
    let picked = if let Some(queued) = queued {
        // C1: the picked run continues the asking run.
        let run = tx
            .rows
            .run_mut(&queued)
            .ok_or_else(crate::dispatch::missing)?;
        if run.continues.as_ref() != Some(&asking.run_id) {
            run.request.source = None;
        }
        run.continues = Some(asking.run_id.clone());
        // storage.md "다른 run 뒤에 시작하는 run": the carrying run waits for nothing (O5).
        run.starts_after = None;
        queued
    } else {
        let run = carrying_run(tx, &asking);
        let run_id = run.run_id.clone();
        tx.add_run(run);
        run_id
    };
    for row in &mut tx.rows.runs {
        let run = &mut row.run;
        if run.status == RunStatus::Queued
            && run.starts_after.as_ref() == Some(&asking.run_id)
            && run.run_id != picked
        {
            run.starts_after = Some(picked.clone());
        }
    }
    // C4: while the asking run still runs (a sub-agent's last result came in before its
    // finish), the step stays with it, and its finish moves the plan to the reserved run.
    if let Some(id) = &asking.request.dispatch_id
        && asking.status != RunStatus::Running
    {
        let waits = tx.rows.step_waits(&asking.run_id);
        let active = &asking.run_id;
        super::dispatch::change(
            tx,
            id,
            active,
            crate::dispatch::Change::Continue {
                next: picked.clone(),
                waits,
            },
        )?;
    }
    Ok(Some(picked))
}

/// C3: a non-blocking reply goes to the asking run while it runs, then to its dispatch
/// carrier if the step still owes one. Otherwise use a running or queued run of the
/// same agent and requester, creating an ordinary reader if needed. The run whose
/// finish is being written reads nothing more.
pub(super) fn pick_reader(
    tx: &mut Tx<'_>,
    asking: &RunId,
    finishing: Option<&RunId>,
) -> Result<Option<RunId>> {
    let Some(asking) = tx.rows.run(asking).cloned() else {
        return Ok(None);
    };
    let runs_on =
        |run: &RunRecord| run.status == RunStatus::Running && Some(&run.run_id) != finishing;
    if runs_on(&asking) {
        return Ok(Some(asking.run_id));
    }
    if let Some(key) = &asking.request.dispatch_id
        && let Some(plan) = tx.rows.dispatches.get(key)
        && let Some((first, current)) = plan.active_step_runs()
        // The scope lock serializes appends. An intermediate run of this
        // dispatch must have been inserted since the step's first run.
        && (first == &asking.run_id || current == &asking.run_id
            || (first != current && tx.rows.runs.iter().skip_while(|row| &row.run.run_id != first)
                .any(|row| row.run.run_id == asking.run_id)))
    {
        if plan.ready_for(current) {
            return Ok(Some(current.clone()));
        }
        if tx.rows.run_waits(current) {
            let owner = current.clone();
            return pick_carrier(tx, &owner);
        }
        // C4: the run the step's last sub-agent result reserved while its run still ran.
        let reserved = tx.rows.runs.iter().map(|row| &row.run).find(|run| {
            run.status == RunStatus::Queued
                && run.request.dispatch_id.as_ref() == Some(key)
                && run.continues.as_ref() == Some(current)
        });
        if let Some(reserved) = reserved {
            return Ok(Some(reserved.run_id.clone()));
        }
    }
    let reader = tx
        .rows
        .runs
        .iter()
        .map(|row| &row.run)
        .find(|run| {
            runs_on(run) && run.agent == asking.agent && run.requested_by == asking.requested_by
        })
        .or_else(|| {
            tx.rows
                .queued_run_of(&asking.agent, asking.requested_by.as_ref())
        })
        .map(|run| run.run_id.clone());
    if reader.is_some() {
        return Ok(reader);
    }
    let mut run = carrying_run(tx, &asking);
    run.request.dispatch_id = None;
    let run_id = run.run_id.clone();
    tx.add_run(run);
    Ok(Some(run_id))
}

/// F5: the transaction that closes the thread's last pending interrupt starts the clock of its
/// pending client tool questions again.
pub(super) fn restart_client_tool_clock(
    tx: &mut Tx<'_>,
    interrupts_before: usize,
    client_tool_timeout: Duration,
) {
    if interrupts_before == 0 || tx.rows.interrupt_count() > 0 {
        return;
    }
    let expires_at = later(tx.now, client_tool_timeout);
    for question in tx.rows.pending_client_tools_mut() {
        question.expires_at = Some(expires_at);
    }
}

/// X1 for one run: a running run gets `cancel_requested_at`, a queued run is cancelled, any
/// other keeps its status; its pending questions are cancelled, and so are its calls (and the
/// calls of those questions) that wait for a person, the client or a sub-agent, or were
/// approved.
pub(super) fn cancel_run(
    tx: &mut Tx<'_>,
    run_id: &RunId,
    outcome: &mut CancelOutcome,
    news: &mut Vec<ThreadNews>,
) -> Result<()> {
    let now = tx.now;
    let scope = tx.scope();
    let Some(run) = tx.rows.run(run_id) else {
        return Ok(());
    };
    // A partial answer can already have reserved the continuation. In that
    // case the queued child is the one which owes its parent a cancellation.
    let waiting_child = run.status == RunStatus::Interrupted
        && run.request.subagent_parent.is_some()
        && tx.rows.run_waits(run_id)
        && !tx
            .rows
            .runs
            .iter()
            .any(|r| r.run.continues.as_ref() == Some(run_id));
    if let Some(id) = run.request.dispatch_id.clone() {
        super::dispatch::change(tx, &id, run_id, crate::dispatch::Change::Cancel)?;
    }
    let run = tx
        .rows
        .run_mut(run_id)
        .ok_or_else(crate::dispatch::missing)?;
    let run_ref = RunRef::new(scope, run_id.clone());
    match run.status {
        RunStatus::Running => {
            if run.cancel_requested_at.is_none() {
                run.cancel_requested_at = Some(now);
            }
            outcome.requested.push(run_ref);
        }
        status if status == RunStatus::Queued || waiting_child => {
            run.status = RunStatus::Cancelled;
            run.finished_at = Some(now);
            // X1: a stopped child has no later finish to write the delivery for its parent.
            if run.request.subagent_parent.is_some() {
                super::writes::add_outbox_rows(
                    tx,
                    run_id,
                    vec![stonetread_core::store::SUBAGENT_OBSERVER.to_owned()],
                    Duration::ZERO,
                )?;
            }
            outcome.cancelled.push(run_ref);
        }
        _ => {}
    }
    let mut their_calls = Vec::new();
    for row in &mut tx.rows.questions {
        let question = &mut row.question;
        if question.run_id == *run_id && question.status == QuestionStatus::Pending {
            news.push(ThreadNews::Closed {
                question: question.to_pending(),
                status: QuestionStatus::Cancelled,
            });
            question.status = QuestionStatus::Cancelled;
            outcome.closed_questions.push(question.question_id.clone());
            if question.blocking {
                their_calls.extend(question.tool_call_id.clone());
            }
        }
    }
    for call in &mut tx.rows.tool_calls {
        let waits = matches!(
            call.status,
            ToolCallStatus::AwaitingApproval
                | ToolCallStatus::AwaitingClient
                | ToolCallStatus::AwaitingSubagent
                | ToolCallStatus::Approved
        );
        if waits && (call.run_id == *run_id || their_calls.contains(&call.tool_call_id)) {
            call.status = ToolCallStatus::Cancelled;
            call.finished_at = Some(now);
            outcome.cancelled_calls.push(call.tool_call_id.clone());
        }
    }
    Ok(())
}

/// S5, S6 and S7 for one update, written by `writer`. Whether the call was changed.
pub(super) fn update_call(tx: &mut Tx<'_>, writer: &RunId, update: ToolCallUpdate) -> Result<bool> {
    let now = tx.now;
    let Some((status, result_seq)) = tx
        .rows
        .tool_calls
        .iter()
        .find(|call| call.tool_call_id == update.tool_call_id)
        .map(|call| (call.status, call.result_seq))
    else {
        return Ok(false);
    };
    if !update.expect.contains(&status) {
        return Ok(false);
    }
    // S5: the result of a call without one needs an id the thread does not have yet.
    if result_seq.is_none()
        && let Some(result) = &update.result
        && tx.seq_of(&message_key(result)).is_some()
    {
        return Err(Error::invalid_argument(format!(
            "the result of `{}` has id `{}`, which the thread already has",
            update.tool_call_id, result.id
        )));
    }
    let Some(call) = tx.rows.call_mut(&update.tool_call_id) else {
        return Ok(false);
    };
    call.status = update.status;
    if update.error.is_some() {
        call.error = update.error;
    }
    if !call.has_destination() {
        call.account = update.account;
        call.account_owner = update.account_owner.as_ref().map(super::state::id_only);
        call.target = update.target;
    }
    if call.allowed_by.is_none() {
        call.allowed_by = update.allowed_by;
    }
    if update.status.is_final() && !(status == ToolCallStatus::Denied && update.status == status) {
        call.finished_at = Some(now);
    }
    let needs_result = call.result_seq.is_none();
    if let (Some(result), true) = (update.result, needs_result)
        && let Some(stored) = tx.store_message(result, Some(writer))?
        && let Some(call) = tx.rows.call_mut(&update.tool_call_id)
    {
        call.result_seq = Some(stored.seq);
    }
    Ok(true)
}
