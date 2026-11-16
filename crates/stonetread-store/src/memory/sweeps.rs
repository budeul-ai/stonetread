//! What every process looks for every few seconds (storage.md "주기적으로 찾는 것"), the
//! observer outbox, and pruning events.

use std::time::Duration;

use chrono::{DateTime, Utc};
use stonetread_core::{
    Answer, AnswerKind, ObserverRow, PruneOutcome, QuestionId, QuestionKind, QuestionRecord,
    QuestionStatus, Result, RunId, RunRecord, RunRef, RunStatus, ThreadActivity, ThreadId,
    ToolCallRecord, ToolCallStatus,
};

use super::rules::{pick_carrier, pick_reader};
use super::state::{ThreadRows, World, earlier, later};

/// O9: candidates only; `start_run` checks again.
pub(super) fn startable_runs(world: &World, limit: u32) -> Vec<RunRef> {
    let mut found: Vec<(bool, u64, RunRef)> = Vec::new();
    for thread in world.threads.values() {
        for row in &thread.rows.runs {
            if thread.rows.why_not_startable(&row.run).is_none() {
                found.push((row.run.continues.is_none(), row.order, row.run.run_ref()));
            }
        }
    }
    found.sort_by_key(|(plain, order, _)| (*plain, *order));
    found
        .into_iter()
        .take(to_usize(limit))
        .map(|(_, _, run)| run)
        .collect()
}

/// Running runs whose lease passed more than `grace` ago (O6 checks again).
pub(super) fn expired_leases(
    world: &World,
    now: DateTime<Utc>,
    grace: Duration,
    limit: u32,
) -> Vec<RunRef> {
    let mut found: Vec<(DateTime<Utc>, u64, RunRef)> = Vec::new();
    for thread in world.threads.values() {
        for row in &thread.rows.runs {
            if row.run.status != RunStatus::Running {
                continue;
            }
            if let Some(until) = row.run.lease_until
                && later(until, grace) <= now
            {
                found.push((until, row.order, row.run.run_ref()));
            }
        }
    }
    found.sort_by_key(|(until, order, _)| (*until, *order));
    found
        .into_iter()
        .take(to_usize(limit))
        .map(|(_, _, run)| run)
        .collect()
}

/// Pending questions whose time has passed (X2 checks again).
pub(super) fn expired_questions(
    world: &World,
    now: DateTime<Utc>,
    limit: u32,
) -> Vec<(ThreadId, QuestionId)> {
    let mut found: Vec<(DateTime<Utc>, u64, ThreadId, QuestionId)> = Vec::new();
    for (thread_id, thread) in &world.threads {
        for row in &thread.rows.questions {
            let question = &row.question;
            if question.status == QuestionStatus::Pending
                && let Some(at) = question.expires_at
                && at <= now
            {
                found.push((
                    at,
                    row.order,
                    thread_id.clone(),
                    question.question_id.clone(),
                ));
            }
        }
    }
    found.sort_by_key(|(at, order, _, _)| (*at, *order));
    found
        .into_iter()
        .take(to_usize(limit))
        .map(|(_, _, thread, question)| (thread, question))
        .collect()
}

/// E2: threads whose oldest event is older than `older_than` and is not one of the run in
/// progress, so `prune_events` would remove it; oldest first.
pub(super) fn threads_to_prune(
    world: &World,
    now: DateTime<Utc>,
    older_than: Duration,
    limit: u32,
) -> Vec<ThreadId> {
    let cutoff = earlier(now, older_than);
    let mut found: Vec<(DateTime<Utc>, ThreadId)> = world
        .threads
        .iter()
        .filter_map(|(thread_id, thread)| {
            let oldest = thread.log.events.first()?;
            let stop = thread
                .rows
                .thread
                .running_run
                .as_ref()
                .and_then(|running| thread.rows.run(running))
                .and_then(|running| running.first_event_seq)
                .unwrap_or(u64::MAX);
            (oldest.created_at < cutoff && oldest.seq < stop)
                .then(|| (oldest.created_at, thread_id.clone()))
        })
        .collect();
    found.sort();
    found
        .into_iter()
        .take(to_usize(limit))
        .map(|(_, thread)| thread)
        .collect()
}

/// E1: from the oldest event kept upward, the events older than `older_than`, never one of
/// the run in progress or after it, at most `max_rows`.
pub(super) fn prune_events(
    world: &mut World,
    now: DateTime<Utc>,
    thread_id: &ThreadId,
    older_than: Duration,
    max_rows: u32,
) -> PruneOutcome {
    let Some(thread) = world.threads.get_mut(thread_id) else {
        // E1: an unknown thread removes nothing.
        return PruneOutcome {
            pruned_through: 0,
            removed: 0,
            more: false,
        };
    };
    let cutoff = earlier(now, older_than);
    let rows = &mut thread.rows;
    let stop = rows
        .thread
        .running_run
        .as_ref()
        .and_then(|running| rows.run(running))
        .and_then(|running| running.first_event_seq)
        .unwrap_or(u64::MAX);
    let events = &mut thread.log.events;
    let old = events
        .iter()
        .take_while(|event| event.seq < stop && event.created_at < cutoff)
        .count();
    let removed = old.min(to_usize(max_rows));
    if let Some(last) = events.drain(..removed).next_back() {
        rows.thread.last_pruned_event_seq = last.seq;
    }
    rows.thread.oldest_event_at = events.first().map(|event| event.created_at);
    PruneOutcome {
        pruned_through: rows.thread.last_pruned_event_seq,
        removed: u32::try_from(removed).unwrap_or(u32::MAX),
        more: old > removed,
    }
}

/// V1.
pub(super) fn due_observers(world: &World, now: DateTime<Utc>, limit: u32) -> Vec<ObserverRow> {
    let mut found: Vec<(DateTime<Utc>, ObserverRow)> = Vec::new();
    for (thread_id, thread) in &world.threads {
        for row in &thread.rows.outbox {
            if row.abandoned_at.is_none() && row.next_attempt_at <= now {
                found.push((
                    row.next_attempt_at,
                    ObserverRow {
                        run: RunRef {
                            thread_id: thread_id.clone(),
                            run_id: row.run_id.clone(),
                        },
                        observer: row.observer.clone(),
                        attempt: row.attempt,
                    },
                ));
            }
        }
    }
    found.sort_by_key(|(at, _)| *at);
    found
        .into_iter()
        .take(to_usize(limit))
        .map(|(_, row)| row)
        .collect()
}

/// V3: the first of two processes moves the row on; the second finds it not due.
pub(super) fn claim_observer(
    world: &mut World,
    now: DateTime<Utc>,
    run: &RunRef,
    observer: &str,
    hold_for: Duration,
) -> bool {
    let Some(row) = outbox_row(world, run, observer) else {
        return false;
    };
    if row.abandoned_at.is_some() || row.next_attempt_at > now {
        return false;
    }
    row.next_attempt_at = later(now, hold_for);
    true
}

pub(super) fn observer_delivered(world: &mut World, run: &RunRef, observer: &str) {
    if let Some(thread) = world.threads.get_mut(&run.thread_id) {
        thread
            .rows
            .outbox
            .retain(|row| !(row.run_id == run.run_id && row.observer == observer));
    }
}

pub(super) fn observer_failed(
    world: &mut World,
    now: DateTime<Utc>,
    run: &RunRef,
    observer: &str,
    error: &str,
    retry_in: Option<Duration>,
) {
    let Some(row) = outbox_row(world, run, observer) else {
        return;
    };
    row.attempt += 1;
    row.last_error = Some(error.to_owned());
    match retry_in {
        Some(retry_in) => row.next_attempt_at = later(now, retry_in),
        None => row.abandoned_at = Some(now),
    }
}

pub(super) fn undelivered_observers(world: &World) -> u64 {
    let count = world
        .threads
        .values()
        .flat_map(|thread| &thread.rows.outbox)
        .filter(|row| row.abandoned_at.is_none())
        .count();
    u64::try_from(count).unwrap_or(u64::MAX)
}

fn outbox_row<'w>(
    world: &'w mut World,
    run: &RunRef,
    observer: &str,
) -> Option<&'w mut super::state::OutboxRow> {
    world
        .threads
        .get_mut(&run.thread_id)?
        .rows
        .outbox
        .iter_mut()
        .find(|row| row.run_id == run.run_id && row.observer == observer)
}

/// The three conditions of an idle thread (V2 for the third).
pub(super) fn thread_activity(world: &World, thread_id: &ThreadId) -> ThreadActivity {
    let Some(thread) = world.threads.get(thread_id) else {
        return ThreadActivity {
            running: false,
            startable: false,
            observers_untried: false,
        };
    };
    let rows = &thread.rows;
    ThreadActivity {
        running: rows.thread.running_run.is_some(),
        startable: rows
            .runs
            .iter()
            .any(|row| rows.why_not_startable(&row.run).is_none()),
        observers_untried: rows
            .outbox
            .iter()
            .any(|row| row.attempt == 0 && row.abandoned_at.is_none()),
    }
}

/// C4: makes or picks the runs that carry on, one write each, at most `limit`.
pub(super) fn queue_continuations(
    world: &mut World,
    now: DateTime<Utc>,
    limit: u32,
) -> Result<Vec<RunRecord>> {
    let thread_ids: Vec<ThreadId> = world
        .threads
        .iter()
        .filter(|(_, thread)| !thread.rows.is_closed())
        .map(|(thread_id, _)| thread_id.clone())
        .collect();
    let mut made = Vec::new();
    for thread_id in thread_ids {
        while made.len() < to_usize(limit) {
            let Some(owed) = world
                .threads
                .get(&thread_id)
                .and_then(|thread| owed(&thread.rows))
            else {
                break;
            };
            let run = world.transact(&thread_id, now, |tx| {
                let picked = match &owed {
                    Owed::Carrier(asking) => pick_carrier(tx, asking),
                    Owed::Reader(asking) => pick_reader(tx, asking, None),
                };
                Ok(picked.and_then(|run_id| tx.rows.run(&run_id).cloned()))
            })?;
            let Some(run) = run else {
                break;
            };
            made.push(run);
        }
    }
    Ok(made)
}

/// A run owed and not there.
enum Owed {
    /// C1 for this asking run.
    Carrier(RunId),
    /// C3 for this asking run.
    Reader(RunId),
}

/// The first run a thread is owed (C4), if any.
fn owed(rows: &ThreadRows) -> Option<Owed> {
    owed_carrier(rows)
        .map(Owed::Carrier)
        .or_else(|| owed_reader(rows).map(Owed::Reader))
}

/// The latest blocking question about `call`: the one its stopped step waited on.
fn latest_blocking<'r>(rows: &'r ThreadRows, call: &ToolCallRecord) -> Option<&'r QuestionRecord> {
    rows.questions
        .iter()
        .rev()
        .map(|row| &row.question)
        .find(|question| {
            question.blocking && question.tool_call_id.as_ref() == Some(&call.tool_call_id)
        })
}

/// C4: whether a call without a result, with this latest blocking question, leaves its step
/// owed a run: approved or rejected after an answer, expired when the question gates the call
/// (storage.md 만료), or unknown after a declined retry.
pub(super) fn step_owed(status: ToolCallStatus, question: &QuestionRecord) -> bool {
    match status {
        ToolCallStatus::Approved | ToolCallStatus::Rejected => {
            question.status == QuestionStatus::Answered
        }
        ToolCallStatus::Expired => {
            question.status == QuestionStatus::Expired && question.gates_call
        }
        // A retry that was declined: its stored answer is a `Reject`.
        ToolCallStatus::Unknown => {
            question.kind == QuestionKind::Retry
                && question.status == QuestionStatus::Answered
                && declined(question)
        }
        _ => false,
    }
}

/// Whether `asking` has a stopped step of its own that is owed (C1: a queued run that only
/// continues a run without one takes the asking run as its `continues`).
pub(super) fn has_owed_step(rows: &ThreadRows, asking: &RunId) -> bool {
    rows.tool_calls
        .iter()
        .filter(|call| call.result_seq.is_none())
        .any(|call| {
            latest_blocking(rows, call).is_some_and(|question| {
                question.run_id == *asking && step_owed(call.status, question)
            })
        })
}

/// A stopped step whose question was answered (or expired, for one that gates its call), whose
/// agent has no pending blocking question, and that no run carries on: no run in any status
/// continues the asking run, and the agent's queued run for that requester carries nothing on
/// yet. Every way to owe a step makes or picks its carrier at once, and C1 points the picked
/// run at the step, so through the trait this finds nothing: it is the safety net of
/// storage.md "주기적으로 찾는 것".
fn owed_carrier(rows: &ThreadRows) -> Option<RunId> {
    rows.tool_calls
        .iter()
        .filter(|call| call.result_seq.is_none())
        .find_map(|call| {
            let question = latest_blocking(rows, call)?;
            if !step_owed(call.status, question) || rows.agent_waits(&question.agent) {
                return None;
            }
            let asking = rows.run(&question.run_id)?;
            // At most one carrier from the sweep: a carrier that was cancelled, failed or
            // finished without the results is not replaced.
            let carried = rows
                .runs
                .iter()
                .any(|row| row.run.continues.as_ref() == Some(&asking.run_id));
            let queued_carries = rows
                .queued_run_of(&asking.agent, asking.requested_by.as_ref())
                .is_some_and(|queued| queued.continues.is_some());
            (!carried && !queued_carries).then(|| asking.run_id.clone())
        })
}

/// An answer to a question that did not wait, that nobody read, whose asking run is over, and
/// whose agent has had no run for that requester since the answer was given: none queued or
/// running, and none that finished at or after `answered_at` (C3, C4).
fn owed_reader(rows: &ThreadRows) -> Option<RunId> {
    rows.questions
        .iter()
        .map(|row| &row.question)
        .filter(|question| {
            !question.blocking
                && question.status == QuestionStatus::Answered
                && question.read_by.is_none()
        })
        .find_map(|question| {
            let asking = rows.run(&question.run_id)?;
            if asking.status == RunStatus::Running {
                return None;
            }
            let has_reader = rows.runs.iter().map(|row| &row.run).any(|run| {
                let since_answered = matches!(run.status, RunStatus::Queued | RunStatus::Running)
                    || matches!(
                        (run.finished_at, question.answered_at),
                        (Some(finished), Some(answered)) if finished >= answered
                    );
                since_answered
                    && run.agent == asking.agent
                    && run.requested_by == asking.requested_by
            });
            (!has_reader).then(|| asking.run_id.clone())
        })
}

/// Whether a question's stored answer is a `Reject` (C4's declined retry).
fn declined(question: &QuestionRecord) -> bool {
    question.answer.clone().is_some_and(|stored| {
        Answer::from_stored(question.question_id.clone(), stored)
            .is_ok_and(|answer| matches!(answer.kind, AnswerKind::Reject { .. }))
    })
}

fn to_usize(n: u32) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}
