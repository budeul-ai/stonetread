//! Threads and the scopes they belong to.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::mysql::MySqlRow;
use sqlx::types::Json;
use sqlx::{MySqlConnection, Row};
use stonetread_core::error::Error;
use stonetread_core::id::{ScopeKey, ThreadId};
use stonetread_core::store::{NewThread, ThreadRecord};

use super::fault::{Fault, corrupt};

/// A thread's row, as far as the writers that lock it need it.
#[derive(Debug, Clone, Copy)]
pub(super) struct LockedThread {
    pub id: u64,
    pub scope_id: u64,
    pub message_seq: u64,
}

pub(super) async fn find(
    conn: &mut MySqlConnection,
    thread: &ThreadId,
) -> Result<Option<ThreadRecord>, Fault> {
    let row = sqlx::query(
        "SELECT t.thread_key, s.scope_key, t.title, t.state, t.message_seq, t.event_seq, \
         t.created_at \
         FROM st_threads t JOIN st_scopes s ON s.id = t.scope_id \
         WHERE t.thread_key = ?",
    )
    .bind(thread.as_str())
    .fetch_optional(conn)
    .await?;
    row.as_ref().map(record).transpose()
}

fn record(row: &MySqlRow) -> Result<ThreadRecord, Fault> {
    let state: Option<Json<Value>> = row.try_get("state")?;
    Ok(ThreadRecord {
        id: ThreadId::new(row.try_get::<String, _>("thread_key")?),
        scope: ScopeKey::new(row.try_get::<String, _>("scope_key")?),
        title: row.try_get("title")?,
        state: state.map_or(Value::Null, |Json(state)| state),
        message_seq: row.try_get("message_seq")?,
        event_seq: row.try_get("event_seq")?,
        created_at: row.try_get::<DateTime<Utc>, _>("created_at")?,
    })
}

/// Gives an existing thread the title a caller brought, when it brought one.
pub(super) async fn retitle(
    conn: &mut MySqlConnection,
    mut thread: ThreadRecord,
    title: Option<String>,
) -> Result<ThreadRecord, Fault> {
    let Some(title) = title else {
        return Ok(thread);
    };
    if thread.title.as_deref() != Some(title.as_str()) {
        sqlx::query("UPDATE st_threads SET title = ? WHERE thread_key = ?")
            .bind(&title)
            .bind(thread.id.as_str())
            .execute(conn)
            .await?;
        thread.title = Some(title);
    }
    Ok(thread)
}

/// Creates the thread and, if need be, its scope. Run in a transaction of its own.
pub(super) async fn create(
    conn: &mut MySqlConnection,
    new: &NewThread,
) -> Result<ThreadRecord, Fault> {
    let scope_id = ensure_scope(conn, &new.scope).await?;
    // Someone else may have created the thread since the caller looked. Then it keeps
    // the scope it has, and takes the title if this call brings one.
    sqlx::query(
        "INSERT INTO st_threads (thread_key, scope_id, title, created_at) \
         VALUES (?, ?, ?, UTC_TIMESTAMP(6)) AS new \
         ON DUPLICATE KEY UPDATE title = COALESCE(new.title, st_threads.title)",
    )
    .bind(new.id.as_str())
    .bind(scope_id)
    .bind(new.title.as_deref())
    .execute(&mut *conn)
    .await?;
    // This is the transaction's first plain read, so it sees the row whoever wrote it.
    find(conn, &new.id)
        .await?
        .ok_or_else(|| corrupt(format!("thread `{}` is missing right after it was written", new.id)))
}

/// The scope's id, creating the scope if it does not exist. Either way its row is locked
/// until the transaction ends.
///
/// One statement rather than a look followed by an insert: under `REPEATABLE READ` a
/// locking look at a row that is not there takes a gap lock, and two transactions that
/// both hold it and both go on to insert deadlock. The price is that each call on an
/// existing scope uses up one auto-increment value.
pub(super) async fn ensure_scope(
    conn: &mut MySqlConnection,
    scope: &ScopeKey,
) -> Result<u64, Fault> {
    let done = sqlx::query(
        "INSERT INTO st_scopes (scope_key, created_at) VALUES (?, UTC_TIMESTAMP(6)) \
         ON DUPLICATE KEY UPDATE id = LAST_INSERT_ID(id)",
    )
    .bind(scope.as_str())
    .execute(conn)
    .await?;
    Ok(done.last_insert_id())
}

/// The thread's id, for a read.
pub(super) async fn id_of(conn: &mut MySqlConnection, thread: &ThreadId) -> Result<u64, Fault> {
    sqlx::query_scalar("SELECT id FROM st_threads WHERE thread_key = ?")
        .bind(thread.as_str())
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| Error::ThreadNotFound(thread.clone()).into())
}

/// Locks the thread's row until the transaction ends.
///
/// Everything that adds to a thread, or starts or finishes a run in it, begins here. That
/// puts those transactions one after another, and because the lock is taken by the
/// transaction's first statement, what it reads afterwards is what the ones before it
/// committed.
pub(super) async fn lock(
    conn: &mut MySqlConnection,
    thread: &ThreadId,
) -> Result<LockedThread, Fault> {
    let row = sqlx::query(
        "SELECT id, scope_id, message_seq FROM st_threads WHERE thread_key = ? FOR UPDATE",
    )
    .bind(thread.as_str())
    .fetch_optional(conn)
    .await?
    .ok_or_else(|| Error::ThreadNotFound(thread.clone()))?;
    Ok(LockedThread {
        id: row.try_get("id")?,
        scope_id: row.try_get("scope_id")?,
        message_seq: row.try_get("message_seq")?,
    })
}

/// [`lock`], for a caller that holds the thread's id.
pub(super) async fn lock_by_id(conn: &mut MySqlConnection, thread_id: u64) -> Result<(), Fault> {
    sqlx::query("SELECT id FROM st_threads WHERE id = ? FOR UPDATE")
        .bind(thread_id)
        .fetch_optional(conn)
        .await?;
    Ok(())
}

pub(super) async fn set_state(
    conn: &mut MySqlConnection,
    thread_id: u64,
    state: &Value,
) -> Result<(), Fault> {
    sqlx::query("UPDATE st_threads SET state = ? WHERE id = ?")
        .bind(Json(state))
        .bind(thread_id)
        .execute(conn)
        .await?;
    Ok(())
}
