//! What every process looks for every few seconds (storage.md "주기적으로 찾는 것"), the
//! observer outbox, pruning, and making the runs that are owed (C4). The finds are candidates
//! only; the method that acts on one checks again in its own transaction. Each find has the
//! shape the schema's index for it expects.

use std::time::Duration;

use stonetread_core::{
    ExecutionScope, ObserverRow, PruneOutcome, QuestionId, RunRef, ThreadActivity,
};
use time::UtcDateTime;

use sqlx::AssertSqlSafe;

use super::tx::{Tx, micros};
use super::{MysqlStore, Res};
use crate::rules::earlier;

/// O2–O4, K5 on `r` and `t`. Dispatches must also satisfy `Record::ready_for`.
/// Filter before LIMIT so a stale reservation never consumes a sweep slot.
const STARTABLE: &str = "t.archived_at IS NULL AND t.deleted_at IS NULL \
   AND t.running_run_id IS NULL \
   AND (t.parent_scope_id IS NULL OR EXISTS (SELECT 1 FROM st_execution_scopes owner \
       WHERE owner.id = t.parent_scope_id AND owner.archived_at IS NULL AND owner.deleted_at IS NULL \
       AND (r.request->>'$.subagent_parent.question_id' IS NULL OR EXISTS (SELECT 1 FROM st_questions w \
           WHERE w.scope_id = owner.id AND w.question_key = CONVERT(r.request->>'$.subagent_parent.question_id' USING ascii) \
           AND w.status = 'pending' AND w.expires_at > UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND)))) \
   AND NOT EXISTS (SELECT 1 FROM st_questions q WHERE q.scope_id = r.scope_id \
       AND q.status = 'pending' AND q.blocking = 1 AND q.agent_key = r.agent_key) \
   AND NOT EXISTS (SELECT 1 FROM st_runs o WHERE o.id = r.starts_after_run_id \
       AND (o.status IN ('queued', 'running') OR EXISTS (SELECT 1 FROM st_questions p \
            WHERE p.run_id = o.id AND p.status = 'pending' AND p.blocking = 1))) \
   AND (r.dispatch_key IS NULL OR EXISTS (SELECT 1 FROM st_dispatches d \
       WHERE d.scope_id = r.scope_id AND d.message_key = r.dispatch_key \
         AND d.data->>'$.snapshot.status' IN ('queued', 'running') \
         AND JSON_CONTAINS(JSON_EXTRACT(d.data, CONCAT('$.snapshot.steps[', d.data->>'$.position', ']')), \
             JSON_OBJECT('status', 'ready', 'run_id', CONVERT(r.run_key USING utf8mb4)))))";

/// O9: a run that carries a stopped step on first, then the oldest first. Two limited reads,
/// each in the order of `ix_runs_status` (`status`, `lease_until`, `id`: a queued run's
/// `lease_until` is NULL), so a sweep reads queued runs only, oldest first, and stops at the
/// limit instead of sorting them all (M-11).
pub(super) async fn startable_runs(store: &MysqlStore, limit: u32) -> Res<Vec<RunRef>> {
    let sql = format!(
        "(SELECT t.scope_key, r.run_key, 0 AS carries_last, r.id \
           FROM st_runs r FORCE INDEX (ix_runs_status) JOIN st_execution_scopes t ON t.id = r.scope_id \
           WHERE r.status = 'queued' AND r.lease_until IS NULL \
             AND r.continues_run_id IS NOT NULL AND {STARTABLE} \
           ORDER BY r.id LIMIT ?) \
         UNION ALL \
         (SELECT t.scope_key, r.run_key, 1 AS carries_last, r.id \
           FROM st_runs r FORCE INDEX (ix_runs_status) JOIN st_execution_scopes t ON t.id = r.scope_id \
           WHERE r.status = 'queued' AND r.lease_until IS NULL AND r.continues_run_id IS NULL \
             AND {STARTABLE} \
           ORDER BY r.id LIMIT ?) \
         ORDER BY carries_last, id LIMIT ?"
    );
    let found: Vec<(String, String, i64, u64)> = sqlx::query_as(AssertSqlSafe(sql))
        .bind(store.clock.micros())
        .bind(limit)
        .bind(store.clock.micros())
        .bind(limit)
        .bind(limit)
        .fetch_all(&store.pool)
        .await?;
    Ok(found
        .into_iter()
        .map(|(scope, run_id, _, _)| RunRef::new(ExecutionScope::from_storage_key(scope), run_id))
        .collect())
}

/// Running runs whose lease passed more than `grace` ago (`ix_runs_status`).
pub(super) async fn expired_leases(
    store: &MysqlStore,
    grace: Duration,
    limit: u32,
) -> Res<Vec<RunRef>> {
    let found: Vec<(String, String)> = sqlx::query_as(
        "SELECT t.scope_key, r.run_key FROM st_runs r JOIN st_execution_scopes t ON t.id = r.scope_id \
         WHERE r.status = 'running' \
           AND r.lease_until <= UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND \
         ORDER BY r.lease_until, r.id LIMIT ?",
    )
    .bind(store.clock.micros().saturating_sub(micros(grace)))
    .bind(limit)
    .fetch_all(&store.pool)
    .await?;
    Ok(found
        .into_iter()
        .map(|(scope, run_id)| RunRef::new(ExecutionScope::from_storage_key(scope), run_id))
        .collect())
}

/// Pending questions whose time has passed (`ix_questions_expiry`).
pub(super) async fn expired_questions(
    store: &MysqlStore,
    limit: u32,
) -> Res<Vec<(ExecutionScope, QuestionId)>> {
    let found: Vec<(String, String)> = sqlx::query_as(
        "SELECT t.scope_key, q.question_key FROM st_questions q \
         JOIN st_execution_scopes t ON t.id = q.scope_id \
         WHERE q.status = 'pending' AND q.expires_at <= UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND \
         ORDER BY q.expires_at, q.id LIMIT ?",
    )
    .bind(store.clock.micros())
    .bind(limit)
    .fetch_all(&store.pool)
    .await?;
    Ok(found
        .into_iter()
        .map(|(scope, question_id)| (ExecutionScope::from_storage_key(scope), question_id.into()))
        .collect())
}

/// E2: by `oldest_event_at` (`ix_scopes_oldest_event`, `schema_checks.sql` group 28).
pub(super) async fn threads_to_prune(
    store: &MysqlStore,
    older_than: Duration,
    limit: u32,
) -> Res<Vec<ExecutionScope>> {
    // S-6: `IS NOT NULL` makes it a range on the index, past the threads with no event left.
    // Question 4: the oldest event left must not be the run in progress's (`prune_events`
    // stops there), or twenty threads with long runs would fill every sweep.
    let found: Vec<String> = sqlx::query_scalar(
        "SELECT t.scope_key FROM st_execution_scopes t \
         WHERE t.oldest_event_at IS NOT NULL \
           AND t.oldest_event_at < UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND \
           AND (t.running_run_id IS NULL OR t.last_pruned_event_seq + 1 < \
             (SELECT r.first_event_seq FROM st_runs r WHERE r.id = t.running_run_id)) \
         ORDER BY t.oldest_event_at LIMIT ?",
    )
    .bind(store.clock.micros().saturating_sub(micros(older_than)))
    .bind(limit)
    .fetch_all(&store.pool)
    .await?;
    Ok(found
        .into_iter()
        .map(ExecutionScope::from_storage_key)
        .collect())
}

/// E1: from the oldest event kept upward, the events older than `older_than`, never one of the
/// run in progress or after it, at most `max_rows`.
pub(super) async fn prune_events(
    store: &MysqlStore,
    scope: &ExecutionScope,
    older_than: Duration,
    max_rows: u32,
) -> Res<PruneOutcome> {
    let Some(mut tx) = Tx::scope(store, scope).await? else {
        // E1: an unknown thread removes nothing.
        return Ok(PruneOutcome {
            pruned_through: 0,
            removed: 0,
            more: false,
        });
    };
    let result = prune_in(&mut tx, older_than, max_rows).await;
    tx.finish(result).await
}

async fn prune_in(tx: &mut Tx, older_than: Duration, max_rows: u32) -> Res<PruneOutcome> {
    let cutoff = earlier(tx.now, older_than);
    let stop: Option<u64> = match tx.scope.running_run_id {
        Some(id) => sqlx::query_scalar("SELECT first_event_seq FROM st_runs WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx.conn)
            .await?
            .flatten(),
        None => None,
    };
    let pruned: u64 =
        sqlx::query_scalar("SELECT last_pruned_event_seq FROM st_execution_scopes WHERE id = ?")
            .bind(tx.scope.id)
            .fetch_one(&mut *tx.conn)
            .await?;
    let candidates: Vec<(u64, time::OffsetDateTime)> = sqlx::query_as(
        "SELECT seq, created_at FROM st_events WHERE scope_id = ? AND seq > ? AND seq < ? \
         ORDER BY seq LIMIT ?",
    )
    .bind(tx.scope.id)
    .bind(pruned)
    .bind(stop.unwrap_or(u64::MAX))
    .bind(u64::from(max_rows) + 1)
    .fetch_all(&mut *tx.conn)
    .await?;
    let old: Vec<u64> = candidates
        .iter()
        .take_while(|(_, at)| UtcDateTime::from(*at) < cutoff)
        .map(|(seq, _)| *seq)
        .collect();
    let removed = old
        .len()
        .min(usize::try_from(max_rows).unwrap_or(usize::MAX));
    let more = old.len() > removed;
    let mut pruned_through = pruned;
    if removed > 0 {
        pruned_through = old[removed - 1];
        sqlx::query("DELETE FROM st_events WHERE scope_id = ? AND seq > ? AND seq <= ?")
            .bind(tx.scope.id)
            .bind(pruned)
            .bind(pruned_through)
            .execute(&mut *tx.conn)
            .await?;
    }
    // The oldest event left, or NULL; the next event written sets it again.
    sqlx::query(
        "UPDATE st_execution_scopes SET last_pruned_event_seq = ?, oldest_event_at = (SELECT e.created_at \
         FROM st_events e WHERE e.scope_id = ? ORDER BY e.seq LIMIT 1) WHERE id = ?",
    )
    .bind(pruned_through)
    .bind(tx.scope.id)
    .bind(tx.scope.id)
    .execute(&mut *tx.conn)
    .await?;
    Ok(PruneOutcome {
        pruned_through,
        removed: u32::try_from(removed).unwrap_or(u32::MAX),
        more,
    })
}

/// V1 (`ix_observer_outbox_due`).
pub(super) async fn due_observers(
    store: &MysqlStore,
    names: Option<&[String]>,
    limit: u32,
) -> Res<Vec<(ObserverRow, Option<UtcDateTime>)>> {
    let filter = names.map_or_else(String::new, |names| {
        format!(
            " AND o.observer IN ({})",
            super::tx::text_members(names.len())
        )
    });
    let sql = format!(
        "SELECT t.scope_key, r.run_key, o.observer, o.attempt, o.created_at FROM st_observer_outbox o \
         JOIN st_runs r ON r.id = o.run_id JOIN st_execution_scopes t ON t.id = r.scope_id \
         WHERE o.abandoned_at IS NULL AND o.next_attempt_at <= UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND \
         {filter} ORDER BY o.next_attempt_at LIMIT ?"
    );
    let mut query = sqlx::query_as(AssertSqlSafe(sql)).bind(store.clock.micros());
    if let Some(names) = names {
        for name in super::tx::text_parameters(names.to_vec()) {
            query = query.bind(name);
        }
    }
    let found: Vec<(String, String, String, u32, time::OffsetDateTime)> =
        query.bind(limit).fetch_all(&store.pool).await?;
    Ok(found
        .into_iter()
        .map(|(scope, run_id, observer, attempt, created_at)| {
            (
                ObserverRow {
                    run: RunRef::new(ExecutionScope::from_storage_key(scope), run_id),
                    observer,
                    attempt,
                },
                Some(created_at.into()),
            )
        })
        .collect())
}

/// V3: one conditional statement, so of two processes one claims the row.
pub(super) async fn claim_observer(
    store: &MysqlStore,
    run: &RunRef,
    observer: &str,
    hold_for: Duration,
) -> Res<bool> {
    let offset = store.clock.micros();
    let done = sqlx::query(
        "UPDATE st_observer_outbox SET next_attempt_at = UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND \
         WHERE run_id = (SELECT r.id FROM st_runs r JOIN st_execution_scopes s ON s.id=r.scope_id WHERE s.scope_key=? AND r.run_key=?) AND observer = ? AND abandoned_at IS NULL \
           AND next_attempt_at <= UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND",
    )
    .bind(offset.saturating_add(micros(hold_for)))
    .bind(run.scope.storage_key()).bind(run.run_id.as_str())
    .bind(observer)
    .bind(offset)
    .execute(&store.pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

pub(super) async fn observer_delivered(
    store: &MysqlStore,
    run: &RunRef,
    observer: &str,
) -> Res<()> {
    sqlx::query("DELETE FROM st_observer_outbox WHERE run_id = (SELECT r.id FROM st_runs r JOIN st_execution_scopes s ON s.id=r.scope_id WHERE s.scope_key=? AND r.run_key=?) AND observer = ?")
            .bind(run.scope.storage_key()).bind(run.run_id.as_str())
            .bind(observer)
            .execute(&store.pool)
            .await?;
    Ok(())
}

pub(super) async fn observer_failed(
    store: &MysqlStore,
    run: &RunRef,
    observer: &str,
    error: &str,
    retry_in: Option<Duration>,
) -> Res<()> {
    let offset = store.clock.micros();
    sqlx::query(
        "UPDATE st_observer_outbox SET attempt = attempt + 1, last_error = ?, \
         next_attempt_at = IF(?, UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND, next_attempt_at), \
         abandoned_at = IF(?, abandoned_at, UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND) \
         WHERE run_id = (SELECT r.id FROM st_runs r JOIN st_execution_scopes s ON s.id=r.scope_id WHERE s.scope_key=? AND r.run_key=?) AND observer = ?",
    )
    .bind(error)
    .bind(retry_in.is_some())
    .bind(offset.saturating_add(retry_in.map_or(0, micros)))
    .bind(retry_in.is_some())
    .bind(offset)
    .bind(run.scope.storage_key()).bind(run.run_id.as_str())
    .bind(observer)
    .execute(&store.pool)
    .await?;
    Ok(())
}

pub(super) async fn undelivered_observers(store: &MysqlStore) -> Res<u64> {
    Ok(sqlx::query_scalar(
        "SELECT CAST((SELECT COUNT(*) FROM st_observer_outbox WHERE abandoned_at IS NULL) + \
         COALESCE((SELECT SUM(JSON_LENGTH(state, '$.observers')) FROM st_agent_teams \
         WHERE active=1 AND state->'$.settled_at_ms' IS NOT NULL),0) AS UNSIGNED)",
    )
    .fetch_one(&store.pool)
    .await?)
}

/// The conditions of an idle thread, in one read (V2 for the third, V4 for the fourth).
pub(super) async fn thread_activity(
    store: &MysqlStore,
    scope: &ExecutionScope,
) -> Res<ThreadActivity> {
    let sql = format!(
        "SELECT t.running_run_id IS NOT NULL, \
           EXISTS (SELECT 1 FROM st_runs r WHERE r.scope_id = t.id AND r.status = 'queued' \
             AND {STARTABLE}), \
           EXISTS (SELECT 1 FROM st_observer_outbox o JOIN st_runs r ON r.id = o.run_id \
             WHERE r.scope_id = t.id AND o.attempt = 0 AND o.abandoned_at IS NULL), \
           EXISTS (SELECT 1 FROM st_questions s WHERE s.scope_id = t.id \
             AND s.status = 'pending' AND s.kind = 'subagent') \
         FROM st_execution_scopes t WHERE t.scope_key = ?"
    );
    let found: Option<(bool, bool, bool, bool)> = sqlx::query_as(AssertSqlSafe(sql))
        .bind(store.clock.micros())
        .bind(scope.storage_key())
        .fetch_optional(&store.pool)
        .await?;
    let (running, startable, observers_untried, subagents_pending) = found.unwrap_or_default();
    Ok(ThreadActivity {
        running,
        startable,
        observers_untried,
        subagents_pending,
    })
}

// ---- C4 ----
