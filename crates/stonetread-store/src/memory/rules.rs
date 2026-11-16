//! Rules several methods share: the write check, choosing the run that carries on, the client
//! tool clock, stopping a run, and changing a tool call.

use std::time::Duration;

use stonetread_core::{
    AgentKey, Author, CancelOutcome, Error, Fence, Fenced, Message, QuestionStatus, Result, RunId,
    RunRecord, RunRef, RunStatus, StoredRunRequest, ThreadNews, ToolCallStatus, ToolCallUpdate,
};

use super::state::{Tx, later, message_key};
use super::sweeps::has_owed_step;

/// Why a fenced write did not happen (storage.md "쓰기 확인"; W1 to W4, W7), or `None` when it
/// matches. `finishing`: the write is `finish_run`, whose reply may be lost after the run is no
/// longer running (W2).
pub(super) fn judge<T>(
    run: Option<&RunRecord>,
    fence: Fence,
    finishing: bool,
) -> Option<Fenced<T>> {
    let Some(run) = run else {
        return Some(Fenced::Lost);
    };
    if run.attempt != fence.attempt {
        return Some(Fenced::Lost);
    }
    let written_before = fence.write_seq.checked_add(1) == Some(run.write_seq);
    if run.status != RunStatus::Running {
        let finished_by_this = finishing && run.status.is_finished() && written_before;
        return Some(if finished_by_this {
            Fenced::AlreadyApplied
        } else {
            Fenced::Lost
        });
    }
    if run.write_seq == fence.write_seq {
        None
    } else if written_before {
        Some(Fenced::AlreadyApplied)
    } else {
        Some(Fenced::OutOfStep)
    }
}

/// A queued run that nobody has started.
pub(super) fn queued_run(
    tx: &Tx<'_>,
    run_id: RunId,
    agent: AgentKey,
    requested_by: Option<Author>,
    request: StoredRunRequest,
) -> RunRecord {
    RunRecord {
        thread_id: tx.thread_id(),
        run_id,
        agent,
        status: RunStatus::Queued,
        requested_by,
        continues: None,
        starts_after: None,
        merged_into: None,
        model: None,
        request,
        agent_snapshot: None,
        input_through_seq: 0,
        summary: None,
        first_event_seq: None,
        last_event_seq: None,
        totals: None,
        error: None,
        lease_owner: None,
        attempt: 0,
        failed_attempts: 0,
        lease_handed_over: false,
        lease_until: None,
        write_seq: 0,
        cancel_requested_at: None,
        created_at: tx.now,
        started_at: None,
        finished_at: None,
    }
}

/// A new queued run that carries the asking run on: its agent, requester and request, with
/// `continues` (C1, C3).
fn carrying_run(tx: &Tx<'_>, asking: &RunRecord) -> RunRecord {
    RunRecord {
        continues: Some(asking.run_id.clone()),
        ..queued_run(
            tx,
            RunId::generate(),
            asking.agent.clone(),
            asking.requested_by.clone(),
            StoredRunRequest {
                // C1: not given, so the engine resolves them when the run starts (those of
                // the run it continues).
                client_tools: None,
                ..asking.request.clone()
            },
        )
    }
}

/// Picks the run that carries the asking run's stopped step on (C1) and moves to it the runs
/// that were to start after the asking run (C2). `None` only if the asking run is gone.
pub(super) fn pick_carrier(tx: &mut Tx<'_>, asking: &RunId) -> Option<RunId> {
    let asking = tx.rows.run(asking)?.clone();
    let queued = tx
        .rows
        .queued_run_of(&asking.agent, asking.requested_by.as_ref())
        .map(|run| run.run_id.clone());
    let picked = if let Some(queued) = queued {
        // C1: the picked run continues the asking run, unless it already continues a run whose
        // own step is still owed (O3 keeps two such steps of one agent from arising).
        let keeps = tx
            .rows
            .run(&queued)?
            .continues
            .as_ref()
            .is_some_and(|continued| has_owed_step(&tx.rows, continued));
        let run = tx.rows.run_mut(&queued)?;
        if !keeps {
            run.continues = Some(asking.run_id.clone());
        }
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
    Some(picked)
}

/// Picks the run that reads an answer to a question that did not wait (C3): the asking run if
/// it still runs; else the agent's running run if it has the asking run's requester; else the
/// agent's queued run for that requester; else a new queued run that carries the asking run
/// on. `finishing` is a run whose finish is being written: it reads nothing more. `None` only
/// if the asking run is gone.
pub(super) fn pick_reader(
    tx: &mut Tx<'_>,
    asking: &RunId,
    finishing: Option<&RunId>,
) -> Option<RunId> {
    let asking = tx.rows.run(asking)?.clone();
    let runs_on =
        |run: &RunRecord| run.status == RunStatus::Running && Some(&run.run_id) != finishing;
    if runs_on(&asking) {
        return Some(asking.run_id);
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
        return reader;
    }
    let run = carrying_run(tx, &asking);
    let run_id = run.run_id.clone();
    tx.add_run(run);
    Some(run_id)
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
/// calls of those questions) that wait for a person or the client, or were approved.
pub(super) fn cancel_run(
    tx: &mut Tx<'_>,
    run_id: &RunId,
    outcome: &mut CancelOutcome,
    news: &mut Vec<ThreadNews>,
) {
    let now = tx.now;
    let thread_id = tx.thread_id();
    let Some(run) = tx.rows.run_mut(run_id) else {
        return;
    };
    let run_ref = RunRef::new(thread_id, run_id.clone());
    match run.status {
        RunStatus::Running => {
            if run.cancel_requested_at.is_none() {
                run.cancel_requested_at = Some(now);
            }
            outcome.requested.push(run_ref);
        }
        RunStatus::Queued => {
            run.status = RunStatus::Cancelled;
            run.finished_at = Some(now);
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
                | ToolCallStatus::Approved
        );
        if waits && (call.run_id == *run_id || their_calls.contains(&call.tool_call_id)) {
            call.status = ToolCallStatus::Cancelled;
            call.finished_at = Some(now);
            outcome.cancelled_calls.push(call.tool_call_id.clone());
        }
    }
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
    if call.account.is_none() {
        call.account = update.account;
    }
    if call.allowed_by.is_none() {
        call.allowed_by = update.allowed_by;
    }
    if update.status.is_final() {
        call.finished_at = Some(now);
    }
    let needs_result = call.result_seq.is_none();
    if let (Some(result), true) = (update.result, needs_result)
        && let Some(stored) = tx.store_message(result, Some(writer))
        && let Some(call) = tx.rows.call_mut(&update.tool_call_id)
    {
        call.result_seq = Some(stored.seq);
    }
    Ok(true)
}

/// A tool message holding a client tool's result.
pub(super) fn tool_message(call: &stonetread_core::ToolCallId, content: String) -> Message {
    Message::tool(call.clone(), content)
}
