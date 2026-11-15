//! Summaries that stand in for the start of a thread when a model reads it.

use sqlx::{MySqlConnection, Row};
use stonetread_core::id::ThreadId;
use stonetread_core::store::{Compaction, NewCompaction};

use super::fault::Fault;
use super::{runs, threads};

/// What `strategy` says for a compaction made through the store: the trait knows one
/// way to compact, a summary.
const STRATEGY: &str = "summary";

pub(super) async fn latest(
    conn: &mut MySqlConnection,
    thread: &ThreadId,
) -> Result<Option<Compaction>, Fault> {
    let thread_id = threads::id_of(conn, thread).await?;
    let row = sqlx::query(
        "SELECT through_seq, summary FROM st_compactions \
         WHERE thread_id = ? ORDER BY through_seq DESC LIMIT 1",
    )
    .bind(thread_id)
    .fetch_optional(conn)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(Compaction { through_seq: row.try_get("through_seq")?, summary: row.try_get("summary")? }))
}

pub(super) async fn save(
    conn: &mut MySqlConnection,
    thread: &ThreadId,
    new: &NewCompaction,
) -> Result<(), Fault> {
    let thread_id = threads::id_of(conn, thread).await?;
    let run_id = match &new.run {
        Some(run) => Some(runs::id_of(conn, run).await?),
        None => None,
    };
    // A range that already has a summary keeps it: the update changes nothing.
    sqlx::query(
        "INSERT INTO st_compactions (thread_id, through_seq, summary, strategy, model, run_id, \
         tokens_before, tokens_after, created_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, UTC_TIMESTAMP(6)) \
         ON DUPLICATE KEY UPDATE id = id",
    )
    .bind(thread_id)
    .bind(new.through_seq)
    .bind(new.summary.as_str())
    .bind(STRATEGY)
    .bind(new.model.as_deref())
    .bind(run_id)
    .bind(new.tokens_before)
    .bind(new.tokens_after)
    .execute(conn)
    .await?;
    Ok(())
}
