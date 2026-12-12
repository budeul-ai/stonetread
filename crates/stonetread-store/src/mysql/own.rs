//! Who runs a run: storage.md's row 시작, and runtime.md "담당과 인계" (O1 to O8).

use std::time::Duration;

use sqlx::AssertSqlSafe;
use stonetread_core::{
    Error, LeaseState, NotStartable, Release, RunRecord, RunRef, RunStartWrite, RunStatus,
    StartOutcome,
};

use super::rows::{self, RUN_COLUMNS};
use super::tx::{Tx, clock, later, micros, padded};
use super::{MysqlStore, Res};

pub(super) async fn start_run(
    store: &MysqlStore,
    run: &RunRef,
    start: RunStartWrite,
) -> Res<StartOutcome> {
    let not_found = || Error::run_not_found(&run.scope, &run.run_id);
    // Like admission and purge, lock the parent before the private scope. A worker
    // picking up a reservation after an archive must not start it, even if the worker
    // that archived the thread died before it could cancel the child.
    let mut conn = store.pool.begin().await?;
    let parent_closed: Option<bool> = if run.scope.standalone_root().is_some() {
        sqlx::query_scalar(
            "SELECT p.archived_at IS NOT NULL OR p.deleted_at IS NOT NULL \
             FROM st_execution_scopes t JOIN st_execution_scopes p ON p.id = t.parent_scope_id \
             WHERE t.scope_key = ? FOR SHARE OF p",
        )
        .bind(run.scope.storage_key())
        .fetch_optional(&mut *conn)
        .await?
    } else {
        None
    };
    let Some(mut tx) = Tx::scope_in(store, conn, &run.scope).await? else {
        return Err(not_found().into());
    };
    tx.scope.archived |= parent_closed.unwrap_or(false);
    let result = start_in(&mut tx, run, start).await;
    tx.finish(result).await
}

async fn start_in(tx: &mut Tx, run: &RunRef, start: RunStartWrite) -> Res<StartOutcome> {
    let not_found = || Error::run_not_found(&run.scope, &run.run_id);
    let Some(found) = tx.run(&run.run_id).await? else {
        return Err(not_found().into());
    };
    if let Some(why) = why_not_startable(tx, &found.run, found.id).await? {
        return Ok(StartOutcome::NotStartable(why));
    }
    if let Some(id) = &found.run.request.dispatch_id
        && !super::dispatch::start(tx, id, &found.run.run_id).await?
    {
        return Ok(StartOutcome::NotStartable(NotStartable::NotQueued));
    }
    // O1: where the run's events begin, whether the start writes one or not.
    let first_event_seq = tx.scope.last_event_seq + 1;
    tx.append_events(Some(found.id), start.run_started).await?;
    sqlx::query(
        "UPDATE st_runs SET status = 'running', lease_owner = ?, attempt = attempt + 1, \
         failed_attempts = 0, lease_handed_over = 0, \
         lease_until = ?, started_at = ?, first_event_seq = ? WHERE id = ?",
    )
    .bind(&start.lease_owner)
    .bind(time::OffsetDateTime::from(later(
        tx.now,
        start.lease_duration,
    )))
    .bind(time::OffsetDateTime::from(tx.now))
    .bind(first_event_seq)
    .bind(found.id)
    .execute(&mut *tx.conn)
    .await?;
    sqlx::query("UPDATE st_execution_scopes SET running_run_id = ? WHERE id = ?")
        .bind(found.id)
        .bind(tx.scope.id)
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
    if tx.scope.archived || tx.scope.deleted {
        return Ok(Some(NotStartable::ThreadClosed));
    }
    if let Some(parent) = &run.request.subagent_parent
        && !super::request::waits_for_child(tx, parent).await?
    {
        return Ok(Some(NotStartable::NotQueued));
    }
    if tx.scope.running_run_id.is_some() {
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
    scope_row: u64,
    run: &RunRef,
) -> Res<Option<RunRecord>> {
    let sql = format!(
        "SELECT {RUN_COLUMNS} FROM st_runs r JOIN st_execution_scopes t ON t.id = r.scope_id \
         WHERE r.scope_id = ? AND r.run_key = ?"
    );
    let found = sqlx::query(AssertSqlSafe(sql))
        .bind(scope_row)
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
    let not_found = || Error::run_not_found(&run.scope, &run.run_id);
    // M-8: the change and the record it returns are one transaction (touching the run row
    // only), so a purge between them cannot make a takeover that happened look like none.
    let mut tx = store.pool.begin().await?;
    let Some(scope_row) = MysqlStore::scope_row_id(&mut tx, &run.scope).await? else {
        return Err(not_found().into());
    };
    let result = take_over_in(
        &mut tx,
        store.clock.micros(),
        scope_row,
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
    scope_row: u64,
    run: &RunRef,
    lease_owner: &str,
    lease_duration: Duration,
) -> Res<Option<(RunRecord, bool)>> {
    let done = sqlx::query(
        "UPDATE st_runs SET attempt = attempt + 1, \
         failed_attempts = failed_attempts + 1 - lease_handed_over, lease_handed_over = 0, \
         lease_owner = ?, \
         lease_until = UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND \
         WHERE scope_id = ? AND run_key = ? AND status = 'running' \
         AND (lease_until IS NULL OR lease_until <= UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND)",
    )
    .bind(lease_owner)
    .bind(offset.saturating_add(micros(lease_duration)))
    .bind(scope_row)
    .bind(run.run_id.as_str())
    .bind(offset)
    .execute(&mut *conn)
    .await?;
    let took = done.rows_affected() == 1;
    Ok(record(conn, scope_row, run)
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
    let mut conn = store.pool.begin().await?;
    let keys = runs
        .iter()
        .map(|(run, _)| run.scope.storage_key())
        .collect::<Vec<_>>();
    let scopes: Vec<(String,u64)> = sqlx::query_as(
        "SELECT s.scope_key, s.id FROM st_execution_scopes s WHERE scope_key IN (
         SELECT sk FROM JSON_TABLE(?, '$[*]' COLUMNS (sk VARCHAR(129) CHARACTER SET ascii COLLATE ascii_bin PATH '$')) AS keys_)"
    ).bind(sqlx::types::Json(&keys)).fetch_all(&mut *conn).await?;
    let scopes: std::collections::HashMap<_, _> = scopes.into_iter().collect();
    let threads = keys
        .iter()
        .map(|key| scopes.get(key.as_ref()).copied())
        .collect::<Vec<_>>();
    let result = async {
        let mut states = Vec::with_capacity(runs.len());
        for (part, ids) in runs.chunks(4096).zip(threads.chunks(4096)) {
            states
                .extend(renew_in(store, &mut conn, lease_owner, part, ids, lease_duration).await?);
        }
        Ok(states)
    }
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
    // F9 of the performance review: one UPDATE and one SELECT for all the runs. The UPDATE
    // locks its rows in the order of `uq_runs_key` (thread, then key) whoever renews, so two
    // renewals of the same runs never wait for each other in a cycle; the SELECT reads, under
    // the same condition, the rows it renewed. The answers keep the order asked.
    let held: Vec<(u64, &str, u32)> = runs
        .iter()
        .zip(threads)
        .filter_map(|((run, attempt), thread)| Some(((*thread)?, run.run_id.as_str(), *attempt)))
        .collect();
    let mut states = vec![LeaseState::Lost; runs.len()];
    if held.is_empty() {
        return Ok(states);
    }
    let held = padded(held);
    let condition = renewal_condition(held.len());
    let mut update = sqlx::query(AssertSqlSafe(format!(
        "UPDATE st_runs SET lease_until = ? WHERE {condition}"
    )))
    .bind(time::OffsetDateTime::from(later(now, lease_duration)))
    .bind(lease_owner);
    for (thread, run_key, attempt) in &held {
        update = update.bind(thread).bind(*run_key).bind(attempt);
    }
    update.execute(&mut **conn).await?;
    let mut renewed = sqlx::query_as::<_, (u64, String, u32, bool)>(AssertSqlSafe(format!(
        "SELECT scope_id, run_key, attempt, cancel_requested_at IS NOT NULL FROM st_runs \
         WHERE {condition}"
    )))
    .bind(lease_owner);
    for (thread, run_key, attempt) in &held {
        renewed = renewed.bind(thread).bind(*run_key).bind(attempt);
    }
    let renewed: std::collections::HashMap<(u64, String, u32), bool> = renewed
        .fetch_all(&mut **conn)
        .await?
        .into_iter()
        .map(|(thread, run_key, attempt, cancel)| ((thread, run_key, attempt), cancel))
        .collect();
    for (i, (run, attempt)) in runs.iter().enumerate() {
        let Some(thread) = threads[i] else {
            continue;
        };
        if let Some(cancel_requested) = renewed.get(&(thread, run.run_id.to_string(), *attempt)) {
            states[i] = LeaseState::Renewed {
                cancel_requested: *cancel_requested,
            };
        }
    }
    Ok(states)
}

/// The runs a renewal holds: running, by this owner, and one of `n` (thread row, key, attempt)
/// triples (bound after the owner).
fn renewal_condition(n: usize) -> String {
    let triples = vec!["(?, ?, ?)"; n].join(", ");
    format!(
        "status = 'running' AND lease_owner = ? AND (scope_id, run_key, attempt) IN ({triples})"
    )
}

/// O8.
pub(super) async fn release_run(
    store: &MysqlStore,
    run: &RunRef,
    lease_owner: &str,
    attempt: u32,
    how: Release,
) -> Res<()> {
    // Handed over, the next takeover is not a failed attempt (O6).
    sqlx::query(
        "UPDATE st_runs SET lease_until = UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND, \
         lease_handed_over = ? \
         WHERE scope_id = (SELECT id FROM st_execution_scopes WHERE scope_key = ?) AND run_key = ? AND status = 'running' AND lease_owner = ? \
         AND attempt = ?",
    )
    .bind(store.clock.micros())
    .bind(how == Release::HandOver)
    .bind(run.scope.storage_key())
    .bind(run.run_id.as_str())
    .bind(lease_owner)
    .bind(attempt)
    .execute(&store.pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::renewal_condition;
    use crate::testing::TestDatabase;
    use sqlx::{Executor, Row};

    /// F9: a renewal's one UPDATE reads (and locks) its runs by `uq_runs_key`, in that index's
    /// order, never by a scan of the table.
    #[cfg_attr(
        not(stonetread_test_mysql),
        ignore = "requires STONETREAD_TEST_MYSQL_URL"
    )]
    #[tokio::test]
    async fn a_renewal_reads_its_runs_by_the_run_key() {
        let Some(database) = TestDatabase::create("st_unit").await else {
            return;
        };
        let pool = sqlx::MySqlPool::connect(&database.url()).await.unwrap();
        pool.execute(
            "SET SESSION cte_max_recursion_depth = 1000; \
             INSERT INTO st_execution_scopes (scope_key, created_at) \
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 200) \
             SELECT CONCAT('t-', LPAD(i, 3, '0')), UTC_TIMESTAMP(6) FROM n; \
             INSERT INTO st_runs (scope_id, run_key, agent_key, requested_by, status, request, \
             lease_owner, attempt, created_at) SELECT t.id, 'r-1', 'a', 'user:kim', 'running', \
             '{}', 'pod-1', 1, UTC_TIMESTAMP(6) FROM st_execution_scopes t; \
             ANALYZE TABLE st_execution_scopes, st_runs",
        )
        .await
        .unwrap();
        let condition = renewal_condition(4);
        let mut plan = sqlx::query(sqlx::AssertSqlSafe(format!(
            "EXPLAIN FORMAT=TRADITIONAL UPDATE st_runs SET lease_until = ? WHERE {condition}"
        )))
        .bind(time::OffsetDateTime::from(time::UtcDateTime::now()))
        .bind("pod-1");
        for thread in [3_u64, 5, 7, 9] {
            plan = plan.bind(thread).bind("r-1").bind(1_u32);
        }
        let plan = plan.fetch_one(&pool).await.unwrap();
        let access: String = plan.try_get("type").unwrap();
        let key: Option<String> = plan.try_get("key").unwrap();
        assert_eq!(
            (access.as_str(), key.as_deref()),
            ("range", Some("uq_runs_key"))
        );
        pool.close().await;
    }
}
