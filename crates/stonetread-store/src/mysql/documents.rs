//! A scope's memory documents, and every version each has had.

use sqlx::mysql::MySqlRow;
use sqlx::{MySqlConnection, Row};
use stonetread_core::error::StoreError;
use stonetread_core::id::{Author, ScopeKey};
use stonetread_core::store::{MemoryDoc, MemoryWrite};

use super::fault::Fault;
use super::{runs, threads};

pub(super) async fn list(
    conn: &mut MySqlConnection,
    scope: &ScopeKey,
) -> Result<Vec<MemoryDoc>, Fault> {
    let rows = sqlx::query(
        "SELECT path, version, updated_by, updated_at FROM st_memory_docs \
         WHERE scope_id = (SELECT id FROM st_scopes WHERE scope_key = ?) \
         AND deleted_at IS NULL ORDER BY path",
    )
    .bind(scope.as_str())
    .fetch_all(conn)
    .await?;
    rows.iter().map(|row| doc(row, String::new())).collect()
}

pub(super) async fn read(
    conn: &mut MySqlConnection,
    scope: &ScopeKey,
    path: &str,
) -> Result<Option<MemoryDoc>, Fault> {
    let row = sqlx::query(
        "SELECT path, content, version, updated_by, updated_at FROM st_memory_docs \
         WHERE scope_id = (SELECT id FROM st_scopes WHERE scope_key = ?) \
         AND path = ? AND deleted_at IS NULL",
    )
    .bind(scope.as_str())
    .bind(path)
    .fetch_optional(conn)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let content = row.try_get("content")?;
    doc(&row, content).map(Some)
}

fn doc(row: &MySqlRow, content: String) -> Result<MemoryDoc, Fault> {
    Ok(MemoryDoc {
        path: row.try_get("path")?,
        content,
        version: row.try_get("version")?,
        updated_by: row.try_get::<Option<String>, _>("updated_by")?.map(Author::new),
        updated_at: row.try_get("updated_at")?,
    })
}

/// Where a document stands before a write.
struct Current {
    id: u64,
    /// The last version it was given. Versions go on counting through a deletion.
    version: u32,
    deleted: bool,
}

pub(super) async fn write(
    conn: &mut MySqlConnection,
    scope: &ScopeKey,
    write: &MemoryWrite,
) -> Result<u32, Fault> {
    // The run before the scope: the order every writer takes them in.
    let run_id = match &write.run {
        Some(run) => Some(runs::hold(conn, run).await?),
        None => None,
    };
    // This locks the scope's row, so a scope's documents are written one at a time, and
    // the read below, the transaction's first plain one, sees every write before this.
    // A locking read is not used for it: for a document that is not there it would lock
    // a gap that another scope's writer can lock as well, and the two inserts deadlock.
    let scope_id = threads::ensure_scope(conn, scope).await?;
    let current = current(conn, scope_id, &write.path).await?;
    // To a writer, a deleted document is one that does not exist.
    let actual = current.as_ref().map_or(0, |doc| if doc.deleted { 0 } else { doc.version });
    if let Some(expected) = write.expected_version
        && expected != actual
    {
        return Err(StoreError::VersionConflict { path: write.path.clone(), expected, actual }.into());
    }
    let version = current.as_ref().map_or(0, |doc| doc.version) + 1;
    let by = write.by.as_ref().map(Author::as_str);
    let doc_id = match current {
        Some(doc) => {
            sqlx::query(
                "UPDATE st_memory_docs SET content = ?, version = ?, updated_by = ?, \
                 deleted_at = NULL, updated_at = UTC_TIMESTAMP(6) WHERE id = ?",
            )
            .bind(write.content.as_str())
            .bind(version)
            .bind(by)
            .bind(doc.id)
            .execute(&mut *conn)
            .await?;
            doc.id
        }
        None => sqlx::query(
            "INSERT INTO st_memory_docs (scope_id, path, content, version, updated_by, \
             created_at, updated_at) VALUES (?, ?, ?, ?, ?, UTC_TIMESTAMP(6), UTC_TIMESTAMP(6))",
        )
        .bind(scope_id)
        .bind(write.path.as_str())
        .bind(write.content.as_str())
        .bind(version)
        .bind(by)
        .execute(&mut *conn)
        .await?
        .last_insert_id(),
    };
    sqlx::query(
        "INSERT INTO st_memory_revisions (doc_id, version, content, updated_by, run_id, \
         created_at) VALUES (?, ?, ?, ?, ?, UTC_TIMESTAMP(6))",
    )
    .bind(doc_id)
    .bind(version)
    .bind(write.content.as_str())
    .bind(by)
    .bind(run_id)
    .execute(conn)
    .await?;
    Ok(version)
}

async fn current(
    conn: &mut MySqlConnection,
    scope_id: u64,
    path: &str,
) -> Result<Option<Current>, Fault> {
    let row = sqlx::query(
        "SELECT id, version, deleted_at IS NOT NULL AS deleted FROM st_memory_docs \
         WHERE scope_id = ? AND path = ?",
    )
    .bind(scope_id)
    .bind(path)
    .fetch_optional(conn)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(Current {
        id: row.try_get("id")?,
        version: row.try_get("version")?,
        deleted: row.try_get("deleted")?,
    }))
}
