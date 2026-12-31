//! Retention queries for whole journals and individual history rows.
use super::{
    MysqlStore, Res,
    tx::{self, Tx},
};
use time::UtcDateTime;

/// Whether a standalone operation still has work or a history newer than the cutoff.
/// An active team can resume a waiting task or reuse a finished worker's journal.
const HELD: &str = "SELECT EXISTS(SELECT 1 FROM st_runs r WHERE r.scope_id=?
          AND (r.finished_at IS NULL OR r.finished_at >= ?
               OR EXISTS(SELECT 1 FROM JSON_TABLE(r.request, '$.task_roots.*'
                         COLUMNS(root_id VARCHAR(128) PATH '$')) launches
                         JOIN st_agent_teams t ON t.root_key=CAST(launches.root_id AS BINARY)
                         WHERE t.active=1)
               OR EXISTS(SELECT 1 FROM st_agent_teams t
                         WHERE t.root_key = CAST(r.request->>'$.team.root' AS BINARY) AND t.active = 1)))
     OR EXISTS(SELECT 1 FROM st_questions WHERE scope_id=? AND status='pending')
     OR EXISTS(SELECT 1 FROM st_tool_calls WHERE scope_id=? AND result_seq IS NULL
            AND status NOT IN ('succeeded','failed','rejected','denied','cancelled','expired'))
     OR EXISTS(SELECT 1 FROM st_runs r JOIN st_observer_outbox o ON o.run_id=r.id WHERE r.scope_id=? AND o.abandoned_at IS NULL)";

pub(super) async fn held(tx: &mut Tx, scope: u64, cutoff: UtcDateTime) -> Res<bool> {
    Ok(sqlx::query_scalar(HELD)
        .bind(scope)
        .bind(tx::strict_cutoff(cutoff))
        .bind(scope)
        .bind(scope)
        .bind(scope)
        .fetch_one(&mut *tx.conn)
        .await?)
}

pub(super) async fn prune_history(
    store: &MysqlStore,
    grants: Option<UtcDateTime>,
    models: Option<UtcDateTime>,
    max_rows: u32,
) -> Res<u32> {
    let mut tx = store.pool.begin().await?;
    let mut remaining = u64::from(max_rows);
    if let Some(cutoff) = grants {
        let now = tx::clock(&mut tx, store.clock.micros()).await?;
        let removed = sqlx::query(
            "DELETE FROM st_grants g WHERE
            ((g.expires_at < ? AND g.expires_at <= ?) OR (g.revoked_at < ? AND g.revoked_at <= ?))
            AND g.question_id IS NULL
            AND NOT EXISTS (SELECT 1 FROM st_tool_calls c WHERE c.grant_id=g.id)
            ORDER BY g.id LIMIT ?",
        )
        .bind(tx::strict_cutoff(cutoff))
        .bind(time::OffsetDateTime::from(now))
        .bind(tx::strict_cutoff(cutoff))
        .bind(time::OffsetDateTime::from(now))
        .bind(remaining)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        remaining -= removed;
    }
    if let Some(cutoff) = models
        && remaining > 0
    {
        let cutoff = tx::strict_cutoff(cutoff);
        let removed = sqlx::query(
            "DELETE FROM st_model_calls m WHERE m.finished_at < ? AND EXISTS (
            SELECT 1 FROM st_runs r WHERE r.id=m.run_id AND r.finished_at < ?
            AND NOT EXISTS (SELECT 1 FROM st_agent_teams t
                 WHERE t.root_key=CAST(r.request->>'$.team.root' AS BINARY) AND t.active=1)
            AND NOT EXISTS (SELECT 1 FROM st_runs a WHERE a.scope_id=r.scope_id AND a.finished_at IS NULL)
            AND NOT EXISTS (SELECT 1 FROM st_questions q WHERE q.scope_id=r.scope_id AND q.status='pending')
            AND NOT EXISTS (SELECT 1 FROM st_tool_calls c WHERE c.scope_id=r.scope_id AND c.result_seq IS NULL
                  AND c.status NOT IN ('succeeded','failed','rejected','denied','cancelled','expired'))
            AND NOT EXISTS (SELECT 1 FROM st_runs a JOIN st_observer_outbox o ON o.run_id=a.id
                 WHERE a.scope_id=r.scope_id AND o.abandoned_at IS NULL))
            ORDER BY m.finished_at, m.id LIMIT ?",
        )
        .bind(cutoff)
        .bind(cutoff)
        .bind(remaining)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        remaining -= removed;
    }
    tx.commit().await?;
    Ok(max_rows - u32::try_from(remaining).unwrap_or(max_rows))
}
