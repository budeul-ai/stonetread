//! Who runs a run: storage.md's row 시작, and runtime.md "담당과 인계" (O1 to O8).

use std::time::Duration;

use stonetread_core::{
    Error, LeaseState, Release, Result, RunRecord, RunRef, RunStartWrite, RunStatus, StartOutcome,
};
use time::UtcDateTime;

use super::state::{RunRow, World, later};

pub(super) fn start_run(
    world: &mut World,
    now: UtcDateTime,
    run: &RunRef,
    start: RunStartWrite,
) -> Result<StartOutcome> {
    if !world.scopes.contains_key(&run.scope) {
        return Err(Error::run_not_found(&run.scope, &run.run_id));
    }
    world.transact(&run.scope, now, |tx| {
        let Some(record) = tx.rows.run(&run.run_id) else {
            return Err(Error::run_not_found(&run.scope, &run.run_id));
        };
        if let Some(why) = tx.rows.why_not_startable(record) {
            return Ok(StartOutcome::NotStartable(why));
        }
        if let Some(id) = record.request.dispatch_id.clone() {
            super::dispatch::change(tx, &id, &run.run_id, crate::dispatch::Change::Start)?;
        }
        // O1: where the run's events begin, whether the start writes one or not.
        let first_event_seq = tx.rows.last_event_seq + 1;
        tx.append_events(Some(&run.run_id), start.run_started);
        tx.rows.running_run = Some(run.run_id.clone());
        let Some(row) = tx.rows.run_row_mut(&run.run_id) else {
            return Err(Error::run_not_found(&run.scope, &run.run_id));
        };
        // O1: a fresh start counts no failed attempt and carries no handed-over mark.
        let record = &mut row.run;
        record.lease_handed_over = false;
        record.failed_attempts = 0;
        record.status = RunStatus::Running;
        record.lease_owner = Some(start.lease_owner);
        record.attempt += 1;
        record.lease_until = Some(later(now, start.lease_duration));
        record.started_at = Some(now);
        record.first_event_seq = Some(first_event_seq);
        Ok(StartOutcome::Started(record.clone()))
    })
}

/// The run row, for a method that changes it in place: every one of them is a single change
/// to one row, which cannot fail half-way.
fn run_mut<'w>(world: &'w mut World, run: &RunRef) -> Option<&'w mut RunRow> {
    world
        .scopes
        .get_mut(&run.scope)?
        .rows
        .run_row_mut(&run.run_id)
}

/// O6: only a running run whose lease has passed, by the store's clock.
pub(super) fn take_over(
    world: &mut World,
    now: UtcDateTime,
    run: &RunRef,
    lease_owner: &str,
    lease_duration: Duration,
) -> Result<Option<RunRecord>> {
    let Some(row) = run_mut(world, run) else {
        return Err(Error::run_not_found(&run.scope, &run.run_id));
    };
    let passed = row.run.lease_until.is_none_or(|until| until <= now);
    if row.run.status != RunStatus::Running || !passed {
        return Ok(None);
    }
    // A lease that lapsed, or was let go after a failure, is a failed attempt; one handed over
    // is not. The mark is used up either way.
    if !row.run.lease_handed_over {
        row.run.failed_attempts = row.run.failed_attempts.saturating_add(1);
    }
    row.run.lease_handed_over = false;
    let record = &mut row.run;
    record.attempt += 1;
    record.lease_owner = Some(lease_owner.to_owned());
    record.lease_until = Some(later(now, lease_duration));
    Ok(Some(record.clone()))
}

/// O7.
pub(super) fn renew_leases(
    world: &mut World,
    now: UtcDateTime,
    lease_owner: &str,
    runs: &[(RunRef, u32)],
    lease_duration: Duration,
) -> Vec<LeaseState> {
    runs.iter()
        .map(|(run, attempt)| match run_mut(world, run) {
            Some(row) if holds(&row.run, lease_owner, *attempt) => {
                row.run.lease_until = Some(later(now, lease_duration));
                LeaseState::Renewed {
                    cancel_requested: row.run.cancel_requested_at.is_some(),
                }
            }
            _ => LeaseState::Lost,
        })
        .collect()
}

/// O8: the lease ends now; handed over, the next takeover is not a failed attempt.
pub(super) fn release_run(
    world: &mut World,
    now: UtcDateTime,
    run: &RunRef,
    lease_owner: &str,
    attempt: u32,
    how: Release,
) {
    if let Some(row) = run_mut(world, run)
        && holds(&row.run, lease_owner, attempt)
    {
        row.run.lease_until = Some(now);
        row.run.lease_handed_over = how == Release::HandOver;
    }
}

fn holds(record: &RunRecord, lease_owner: &str, attempt: u32) -> bool {
    record.status == RunStatus::Running
        && record.lease_owner.as_deref() == Some(lease_owner)
        && record.attempt == attempt
}
