//! Who runs a run: storage.md's row 시작, and runtime.md "담당과 인계" (O1 to O8).

use std::time::Duration;

use sqlx::AssertSqlSafe;
use stonetread_core::{
    Error, LeaseState, NotStartable, Release, RunRecord, RunRef, RunStartWrite, RunStatus,
    StartOutcome,
};

use super::rows::{self, RUN_COLUMNS};
use super::tx::{Tx, clock, later, micros};
use super::{MysqlStore, Res};

pub(super) async fn start_run(
    store: &MysqlStore,
    run: &RunRef,
    start: RunStartWrite,
) -> Res<StartOutcome> {
    let not_found = || Error::run_not_found(&run.thread_id, &run.run_id);
    // The thread row first: a queued run is written by no writer that holds a run row.
    let Some(mut tx) = Tx::thread(store, &run.thread_id).await? else {
        return Err(not_found().into());
    };
    let result = start_in(&mut tx, run, start).await;
    tx.finish(result).await
}

async fn start_in(tx: &mut Tx, run: &RunRef, start: RunStartWrite) -> Res<StartOutcome> {
    let not_found = || Error::run_not_found(&run.thread_id, &run.run_id);
    let Some(found) = tx.run(&run.run_id).await? else {
        return Err(not_found().into());
    };
    if let Some(why) = why_not_startable(tx, &found.run, found.id).await? {
        return Ok(StartOutcome::NotStartable(why));
    }
    // O1: where the run's events begin, whether the start writes one or not.
    let first_event_seq = tx.thread.last_event_seq + 1;
    tx.append_events(Some(found.id), start.run_started).await?;
    sqlx::query(
        "UPDATE st_runs SET status = 'running', lease_owner = ?, attempt = attempt + 1, \
         failed_attempts = 0, lease_handed_over = 0, \
         lease_until = ?, started_at = ?, first_event_seq = ? WHERE id = ?",
    )
    .bind(&start.lease_owner)
    .bind(later(tx.now, start.lease_duration))
    .bind(tx.now)
    .bind(first_event_seq)
    .bind(found.id)
    .execute(&mut *tx.conn)
    .await?;
    sqlx::query("UPDATE st_threads SET running_run_id = ? WHERE id = ?")
        .bind(found.id)
        .bind(tx.thread.id)
        .execute(&mut *tx.conn)
        .await?;
    let Some(started) = tx.run(&run.run_id).await? else {
        return Err(not_found().into());
    };
    Ok(StartOutcome::Started(started.run))
}

/// Why a run cannot start now, in `start_run`'s order: not queued, K5, O2, O3, O4.
pub(super) async fn why_not_startable(
    tx: &mut Tx,
    run: &RunRecord,
    id: u64,
) -> Res<Option<NotStartable>> {
    if run.status != RunStatus::Queued {
        return Ok(Some(NotStartable::NotQueued));
    }
    if tx.thread.archived || tx.thread.deleted {
        return Ok(Some(NotStartable::ThreadClosed));
    }
    if tx.thread.running_run_id.is_some() {
        return Ok(Some(NotStartable::ThreadBusy));
    }
    if tx.agent_waits(&run.agent).await? {
        return Ok(Some(NotStartable::AgentWaitsForAnswer));
    }
    // O4, as schema_checks.sql group 14 asks it.
    let waits: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM st_runs w JOIN st_runs o ON o.id = w.starts_after_run_id \
         WHERE w.id = ? AND (o.status IN ('queued', 'running') OR EXISTS (SELECT 1 \
         FROM st_questions p WHERE p.run_id = o.id AND p.status = 'pending' AND p.blocking = 1)))",
    )
    .bind(id)
    .fetch_one(&mut *tx.conn)
    .await?;
    Ok(waits.then_some(NotStartable::WaitsForRun))
}

async fn record(
    conn: &mut sqlx::MySqlConnection,
    thread_row: u64,
    run: &RunRef,
) -> Res<Option<RunRecord>> {
    let sql = format!(
        "SELECT {RUN_COLUMNS} FROM st_runs r JOIN st_threads t ON t.id = r.thread_id \
         WHERE r.thread_id = ? AND r.run_key = ?"
    );
    let found = sqlx::query(AssertSqlSafe(sql))
        .bind(thread_row)
        .bind(run.run_id.as_str())
        .fetch_optional(&mut *conn)
        .await?;
    Ok(found
        .as_ref()
        .map(rows::run_row)
        .transpose()?
        .map(|row| row.run))
}

/// O6: one conditional statement, so of two processes one gets the run.
pub(super) async fn take_over(
    store: &MysqlStore,
    run: &RunRef,
    lease_owner: &str,
    lease_duration: Duration,
) -> Res<Option<RunRecord>> {
    let not_found = || Error::run_not_found(&run.thread_id, &run.run_id);
    let Some(thread_row) = store.thread_row_id(&run.thread_id).await? else {
        return Err(not_found().into());
    };
    // M-8: the change and the record it returns are one transaction (touching the run row
    // only), so a purge between them cannot make a takeover that happened look like none.
    let mut tx = store.pool.begin().await?;
    let result = take_over_in(
        &mut tx,
        store.clock.micros(),
        thread_row,
        run,
        lease_owner,
        lease_duration,
    )
    .await;
    match result {
        Ok(found) => {
            tx.commit().await?;
            found.map_or_else(
                || Err(not_found().into()),
                |(found, took)| Ok(took.then_some(found)),
            )
        }
        Err(failure) => {
            let _ = tx.rollback().await;
            Err(failure)
        }
    }
}

/// The takeover's statements: the conditional change, then the row. `None` when the run is
/// gone; else the record and whether this call took the run.
async fn take_over_in(
    conn: &mut sqlx::MySqlConnection,
    offset: i64,
    thread_row: u64,
    run: &RunRef,
    lease_owner: &str,
    lease_duration: Duration,
) -> Res<Option<(RunRecord, bool)>> {
    let done = sqlx::query(
        "UPDATE st_runs SET attempt = attempt + 1, \
         failed_attempts = failed_attempts + 1 - lease_handed_over, lease_handed_over = 0, \
         lease_owner = ?, \
         lease_until = UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND \
         WHERE thread_id = ? AND run_key = ? AND status = 'running' \
         AND (lease_until IS NULL OR lease_until <= UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND)",
    )
    .bind(lease_owner)
    .bind(offset.saturating_add(micros(lease_duration)))
    .bind(thread_row)
    .bind(run.run_id.as_str())
    .bind(offset)
    .execute(&mut *conn)
    .await?;
    let took = done.rows_affected() == 1;
    Ok(record(conn, thread_row, run)
        .await?
        .map(|found| (found, took)))
}

/// O7: one transaction; each run's lease moves only where owner and attempt match.
pub(super) async fn renew_leases(
    store: &MysqlStore,
    lease_owner: &str,
    runs: &[(RunRef, u32)],
    lease_duration: Duration,
) -> Res<Vec<LeaseState>> {
    // M-8: the thread ids first, outside the transaction: a cold cache's lookup takes a
    // connection of its own, which a transaction must not wait for while it holds one.
    let mut threads = Vec::with_capacity(runs.len());
    for (run, _) in runs {
        threads.push(store.thread_row_id(&run.thread_id).await?);
    }
    let mut conn = store.pool.begin().await?;
    let result = renew_in(
        store,
        &mut conn,
        lease_owner,
        runs,
        &threads,
        lease_duration,
    )
    .await;
    match result {
        Ok(states) => {
            conn.commit().await?;
            Ok(states)
        }
        Err(failure) => {
            let _ = conn.rollback().await;
            Err(failure)
        }
    }
}

async fn renew_in(
    store: &MysqlStore,
    conn: &mut sqlx::Transaction<'static, sqlx::MySql>,
    lease_owner: &str,
    runs: &[(RunRef, u32)],
    threads: &[Option<u64>],
    lease_duration: Duration,
) -> Res<Vec<LeaseState>> {
    let now = clock(conn, store.clock.micros()).await?;
    // Run rows in one order (thread, then key) whoever renews: two renewals of the same runs
    // never wait for each other in a cycle. The answers keep the order asked.
    let mut order: Vec<usize> = (0..runs.len()).collect();
    order.sort_by(|&a, &b| {
        (threads[a], runs[a].0.run_id.as_str()).cmp(&(threads[b], runs[b].0.run_id.as_str()))
    });
    let mut states = vec![LeaseState::Lost; runs.len()];
    for i in order {
        let (run, attempt) = &runs[i];
        let Some(thread_row) = threads[i] else {
            continue;
        };
        let done = sqlx::query(
            "UPDATE st_runs SET lease_until = ? WHERE thread_id = ? AND run_key = ? \
             AND status = 'running' AND lease_owner = ? AND attempt = ?",
        )
        .bind(later(now, lease_duration))
        .bind(thread_row)
        .bind(run.run_id.as_str())
        .bind(lease_owner)
        .bind(attempt)
        .execute(&mut **conn)
        .await?;
        if done.rows_affected() == 0 {
            continue;
        }
        let cancel_requested: bool = sqlx::query_scalar(
            "SELECT cancel_requested_at IS NOT NULL FROM st_runs WHERE thread_id = ? AND run_key = ?",
        )
        .bind(thread_row)
        .bind(run.run_id.as_str())
        .fetch_one(&mut **conn)
        .await?;
        states[i] = LeaseState::Renewed { cancel_requested };
    }
    Ok(states)
}

/// O8.
pub(super) async fn release_run(
    store: &MysqlStore,
    run: &RunRef,
    lease_owner: &str,
    attempt: u32,
    how: Release,
) -> Res<()> {
    let Some(thread_row) = store.thread_row_id(&run.thread_id).await? else {
        return Ok(());
    };
    // Handed over, the next takeover is not a failed attempt (O6).
    sqlx::query(
        "UPDATE st_runs SET lease_until = UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND, \
         lease_handed_over = ? \
         WHERE thread_id = ? AND run_key = ? AND status = 'running' AND lease_owner = ? \
         AND attempt = ?",
    )
    .bind(store.clock.micros())
    .bind(how == Release::HandOver)
    .bind(thread_row)
    .bind(run.run_id.as_str())
    .bind(lease_owner)
    .bind(attempt)
    .execute(&store.pool)
    .await?;
    Ok(())
}
