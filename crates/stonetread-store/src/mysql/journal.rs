//! A scope's journal: what its runs leave for the runs after them.

use sqlx::mysql::MySqlRow;
use sqlx::{MySqlConnection, Row};
use stonetread_core::id::{AgentKey, RunId, ScopeKey, ThreadId};
use stonetread_core::store::{JournalEntry, JournalKind, JournalQuery, NewNote};

use super::fault::{Fault, corrupt};
use super::{runs, threads};

/// The latest journal entries of a scope in a range of seqs, newest first, with each
/// one's thread as it is now. `$index` is the index that holds them in seq order, and
/// `$agent` narrows them to one agent's.
macro_rules! select_journal {
    ($index:literal, $agent:literal) => {
        concat!(
            "SELECT j.seq, j.kind, j.agent_key, j.content, j.created_at, t.thread_key, \
             t.title, r.run_key \
             FROM st_journal j FORCE INDEX (",
            $index,
            ") \
             LEFT JOIN st_threads t ON t.id = j.thread_id \
             LEFT JOIN st_runs r ON r.id = j.run_id \
             WHERE j.scope_id = (SELECT id FROM st_scopes WHERE scope_key = ?) ",
            $agent,
            "AND j.seq > ? AND j.seq <= ? \
             AND COALESCE(j.thread_id <> (SELECT id FROM st_threads WHERE thread_key = ?), TRUE) \
             ORDER BY j.seq DESC LIMIT ?"
        )
    };
}

/// An entry to add to a journal, by the ids of what it points at.
pub(super) struct NewEntry<'a> {
    pub kind: JournalKind,
    pub agent: Option<&'a str>,
    pub thread_id: Option<u64>,
    pub run_id: Option<u64>,
    pub content: &'a str,
}

/// Adds an entry to the scope's journal and returns its seq. The scope's row counts the
/// entries and is locked from here to the end of the transaction, so seqs have no gaps
/// and no repeats, and an entry is committed before any later one is numbered.
pub(super) async fn write(
    conn: &mut MySqlConnection,
    scope_id: u64,
    entry: &NewEntry<'_>,
) -> Result<u64, Fault> {
    let done = sqlx::query(
        "UPDATE st_scopes SET journal_seq = LAST_INSERT_ID(journal_seq + 1) WHERE id = ?",
    )
    .bind(scope_id)
    .execute(&mut *conn)
    .await?;
    if done.rows_affected() != 1 {
        // LAST_INSERT_ID() would answer with a number from some earlier statement.
        return Err(corrupt("a scope's row is missing while something in it is written"));
    }
    let seq: u64 = sqlx::query_scalar("SELECT LAST_INSERT_ID()").fetch_one(&mut *conn).await?;
    sqlx::query(
        "INSERT INTO st_journal (scope_id, seq, kind, agent_key, thread_id, run_id, content, \
         created_at) VALUES (?, ?, ?, ?, ?, ?, ?, UTC_TIMESTAMP(6))",
    )
    .bind(scope_id)
    .bind(seq)
    .bind(entry.kind.as_str())
    .bind(entry.agent)
    .bind(entry.thread_id)
    .bind(entry.run_id)
    .bind(entry.content)
    .execute(conn)
    .await?;
    Ok(seq)
}

pub(super) async fn add_note(
    conn: &mut MySqlConnection,
    scope: &ScopeKey,
    note: &NewNote,
) -> Result<u64, Fault> {
    // The thread, then the run, then the scope: the order every writer takes them in.
    let thread_id = match &note.thread {
        Some(thread) => Some(threads::lock(conn, thread).await?.id),
        None => None,
    };
    let run_id = match &note.run {
        Some(run) => Some(runs::hold(conn, run).await?),
        None => None,
    };
    let scope_id = threads::ensure_scope(conn, scope).await?;
    let entry = NewEntry {
        kind: JournalKind::Note,
        agent: note.agent.as_ref().map(AgentKey::as_str),
        thread_id,
        run_id,
        content: &note.content,
    };
    write(conn, scope_id, &entry).await
}

pub(super) async fn read(
    conn: &mut MySqlConnection,
    scope: &ScopeKey,
    query: &JournalQuery,
) -> Result<Vec<JournalEntry>, Fault> {
    let limit = u64::try_from(query.limit).unwrap_or(u64::MAX);
    let exclude = query.exclude_thread.as_ref().map(ThreadId::as_str);
    let rows = match &query.agent {
        // One agent's entries are read through the index that holds them together.
        // Through the primary key the read would walk past everyone else's.
        Some(agent) => sqlx::query(select_journal!("ix_journal_agent", "AND j.agent_key = ? "))
            .bind(scope.as_str())
            .bind(agent.as_str()),
        None => sqlx::query(select_journal!("PRIMARY", "")).bind(scope.as_str()),
    }
    .bind(query.after_seq)
    .bind(query.through_seq)
    .bind(exclude)
    .bind(limit)
    .fetch_all(conn)
    .await?;
    // The latest ones were read from the end; they are returned oldest first.
    rows.iter().rev().map(entry).collect()
}

fn entry(row: &MySqlRow) -> Result<JournalEntry, Fault> {
    let kind: &str = row.try_get("kind")?;
    let kind = JournalKind::parse(kind).ok_or_else(|| corrupt(format!("journal kind `{kind}`")))?;
    Ok(JournalEntry {
        seq: row.try_get("seq")?,
        kind,
        agent: row.try_get::<Option<String>, _>("agent_key")?.map(AgentKey::new),
        thread: row.try_get::<Option<String>, _>("thread_key")?.map(ThreadId::new),
        thread_title: row.try_get("title")?,
        run: row.try_get::<Option<String>, _>("run_key")?.map(RunId::new),
        content: row.try_get("content")?,
        created_at: row.try_get("created_at")?,
    })
}
