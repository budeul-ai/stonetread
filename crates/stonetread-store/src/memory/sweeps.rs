//! What every process looks for every few seconds (storage.md "주기적으로 찾는 것"), the
//! observer outbox, and pruning events.

use std::time::Duration;

use stonetread_core::{
    ExecutionScope, ObserverRow, PruneOutcome, QuestionId, QuestionStatus, RunRef, RunStatus,
    ThreadActivity,
};
use time::UtcDateTime;

use super::state::World;
use crate::rules::{earlier, later};

/// O9: candidates only; `start_run` checks again.
pub(super) fn startable_runs(world: &World, now: UtcDateTime, limit: u32) -> Vec<RunRef> {
    let mut found: Vec<(bool, u64, RunRef)> = Vec::new();
    for thread in world.scopes.values() {
        for row in &thread.rows.runs {
            if thread
                .rows
                .why_not_startable(world, &row.run, now)
                .is_none()
            {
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
    now: UtcDateTime,
    grace: Duration,
    limit: u32,
) -> Vec<RunRef> {
    let mut found: Vec<(UtcDateTime, u64, RunRef)> = Vec::new();
    for thread in world.scopes.values() {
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
    now: UtcDateTime,
    limit: u32,
) -> Vec<(ExecutionScope, QuestionId)> {
    let mut found: Vec<(UtcDateTime, u64, ExecutionScope, QuestionId)> = Vec::new();
    for (scope, thread) in &world.scopes {
        for row in &thread.rows.questions {
            let question = &row.question;
            if question.status == QuestionStatus::Pending
                && let Some(at) = question.expires_at
                && at <= now
            {
                found.push((at, row.order, scope.clone(), question.question_id.clone()));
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
    now: UtcDateTime,
    older_than: Duration,
    limit: u32,
) -> Vec<ExecutionScope> {
    let cutoff = earlier(now, older_than);
    let mut found: Vec<(UtcDateTime, ExecutionScope)> = world
        .scopes
        .iter()
        .filter_map(|(scope, thread)| {
            let oldest = thread.log.events.first()?;
            let stop = thread
                .rows
                .running_run
                .as_ref()
                .and_then(|running| thread.rows.run(running))
                .and_then(|running| running.first_event_seq)
                .unwrap_or(u64::MAX);
            (oldest.created_at < cutoff && oldest.seq < stop)
                .then(|| (oldest.created_at, scope.clone()))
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
    now: UtcDateTime,
    scope: &ExecutionScope,
    older_than: Duration,
    max_rows: u32,
) -> PruneOutcome {
    let Some(thread) = world.scopes.get_mut(scope) else {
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
    thread.remove_events(removed);
    PruneOutcome {
        pruned_through: thread.rows.last_pruned_event_seq,
        removed: u32::try_from(removed).unwrap_or(u32::MAX),
        more: old > removed,
    }
}

/// V1.
pub(super) fn due_observers(
    world: &World,
    now: UtcDateTime,
    names: Option<&[String]>,
    limit: u32,
) -> Vec<(ObserverRow, Option<UtcDateTime>)> {
    let mut found = Vec::new();
    for (scope, thread) in &world.scopes {
        for row in &thread.rows.outbox {
            if row.abandoned_at.is_none()
                && row.next_attempt_at <= now
                && names.is_none_or(|names| names.contains(&row.observer))
            {
                found.push((
                    row.next_attempt_at,
                    (
                        ObserverRow {
                            run: RunRef::new(scope.clone(), row.run_id.clone()),
                            observer: row.observer.clone(),
                            attempt: row.attempt,
                        },
                        Some(row.created_at),
                    ),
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
    now: UtcDateTime,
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
    if let Some(thread) = world.scopes.get_mut(&run.scope) {
        thread
            .rows
            .outbox
            .retain(|row| !(row.run_id == run.run_id && row.observer == observer));
    }
}

pub(super) fn observer_failed(
    world: &mut World,
    now: UtcDateTime,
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
        .scopes
        .values()
        .flat_map(|thread| &thread.rows.outbox)
        .filter(|row| row.abandoned_at.is_none())
        .count();
    let tasks: usize = world
        .teams
        .values()
        .filter(|team| team.active && team.state.get("settled_at_ms").is_some())
        .filter_map(|team| team.state["observers"].as_object())
        .map(serde_json::Map::len)
        .sum();
    u64::try_from(count.saturating_add(tasks)).unwrap_or(u64::MAX)
}

fn outbox_row<'w>(
    world: &'w mut World,
    run: &RunRef,
    observer: &str,
) -> Option<&'w mut super::state::OutboxRow> {
    world
        .scopes
        .get_mut(&run.scope)?
        .rows
        .outbox
        .iter_mut()
        .find(|row| row.run_id == run.run_id && row.observer == observer)
}

/// The conditions of an idle thread (V2 for the third, V4 for the fourth).
pub(super) fn thread_activity(
    world: &World,
    now: UtcDateTime,
    scope: &ExecutionScope,
) -> ThreadActivity {
    let Some(thread) = world.scopes.get(scope) else {
        return ThreadActivity {
            running: false,
            startable: false,
            observers_untried: false,
            subagents_pending: false,
        };
    };
    let rows = &thread.rows;
    ThreadActivity {
        running: rows.running_run.is_some(),
        startable: rows
            .runs
            .iter()
            .any(|row| rows.why_not_startable(world, &row.run, now).is_none()),
        observers_untried: rows
            .outbox
            .iter()
            .any(|row| row.attempt == 0 && row.abandoned_at.is_none()),
        subagents_pending: rows.any_subagent_waits(),
    }
}

fn to_usize(n: u32) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}
