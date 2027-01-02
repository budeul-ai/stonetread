//! One method's transaction, and the rules several methods share: storing messages and events
//! with their sequence numbers, telling news through the plan, the client tool clock, picking
//! the run that carries on, stopping a run, changing a call.
//!
//! A transaction locks the execution scope (`FOR UPDATE`) before taking locks on runs in
//! that scope. That order keeps the scope stable through commit and prevents a lock cycle
//! between its writers.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::time::Duration;

use sqlx::mysql::MySqlRow;
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, MySql, Row, Transaction};
use stonetread_core::{
    AgentKey, CancelOutcome, Error, EventDraft, EventPlan, EventRange, ExecutionScope, Interrupt,
    Message, QuestionRecord, QuestionStatus, RunId, RunRecord, RunRef, RunStatus, StoredMessage,
    ThreadMoment, ThreadNews, ToolCallUpdate,
};
use time::UtcDateTime;

use super::rows::{self, LEAN_RUN_COLUMNS, QUESTION_COLUMNS, RUN_COLUMNS, RunRow};
use super::{Failure, MysqlStore, Res};

use crate::rules::later;
pub(super) use crate::rules::micros;

/// Bind a strict upper bound for DATETIME(6). For a stored microsecond
/// timestamp `t`, `t < cutoff` iff `t < ceil_to_microsecond(cutoff)`. The same
/// bound works for its complement `t >= cutoff`.
pub(super) fn strict_cutoff(at: UtcDateTime) -> time::OffsetDateTime {
    let extra = (1_000 - at.nanosecond() % 1_000) % 1_000;
    at.saturating_add(time::Duration::nanoseconds(i64::from(extra)))
        .into()
}

/// The length a list of `n` values is sent as: the next power of two (none stays none), so a
/// list makes a few statement texts and not one per length (F5 of the performance review: the
/// server keeps a prepared statement per text and connection).
pub(super) fn padded_len(n: usize) -> usize {
    if n == 0 { 0 } else { n.next_power_of_two() }
}

/// `?, ?, ?` for a list of `n` values, padded ([`padded_len`]); bind [`padded`] values to it.
pub(super) fn marks(n: usize) -> String {
    vec!["?"; padded_len(n)].join(", ")
}

/// A list's values padded to [`padded_len`] by repeating the last: in an `IN` list the same
/// value twice matches what it matches once.
pub(super) fn padded<T: Clone>(mut values: Vec<T>) -> Vec<T> {
    if let Some(last) = values.last().cloned() {
        values.resize(padded_len(values.len()), last);
    }
    values
}

/// Scalar lists in queries with additional fixed parameters stay well below MySQL's
/// prepared statement limit. Larger lists use one JSON parameter and preserve set semantics.
pub(super) const SMALL_SET: usize = 1024;

pub(super) fn text_members(n: usize) -> String {
    if n <= SMALL_SET {
        marks(n)
    } else {
        "SELECT item FROM JSON_TABLE(?, '$[*]' COLUMNS (item VARCHAR(129) CHARACTER SET ascii COLLATE ascii_bin PATH '$' ERROR ON ERROR)) AS items".into()
    }
}

pub(super) fn text_parameters(values: Vec<String>) -> Vec<String> {
    if values.len() <= SMALL_SET {
        padded(values)
    } else {
        vec![serde_json::Value::from(values).to_string()]
    }
}

/// The thread's questions that match `condition` (on `q`), in the order they were made, by
/// `ix_questions_scope` (a body can be large: no sort).
fn questions_where(condition: &str) -> String {
    format!(
        "SELECT {QUESTION_COLUMNS} FROM st_questions q FORCE INDEX (ix_questions_scope) \
         JOIN st_execution_scopes t ON t.id = q.scope_id WHERE q.scope_id = ? AND ({condition}) \
         ORDER BY q.id"
    )
}

/// One run's questions that match `condition` (on `q`), by `ix_questions_run`: a finish reads
/// them without walking the thread's questions.
fn run_questions_where(condition: &str) -> String {
    format!(
        "SELECT {QUESTION_COLUMNS} FROM st_questions q FORCE INDEX (ix_questions_run) \
         JOIN st_execution_scopes t ON t.id = q.scope_id WHERE q.run_id = ? AND ({condition}) \
         ORDER BY q.id"
    )
}

/// X1: the calls a stop cancels, those that wait (awaiting approval, the client or a
/// sub-agent, or approved), of the run (`c.run_id = ?`) or named by its closed blocking questions
/// (`their` keys): the thread's row id, the run's row id, the keys. It reads by
/// `ix_tool_calls_status` (`status`, `scope`): the few waiting calls of the thread.
fn waiting_calls(their: usize) -> String {
    let mut condition = String::from("c.run_id = ?");
    if their > 0 {
        let _ = write!(
            condition,
            " OR c.tool_call_key IN ({})",
            text_members(their)
        );
    }
    format!(
        "SELECT c.tool_call_key FROM st_tool_calls c WHERE c.scope_id = ? AND c.status IN \
         ('awaiting_approval', 'awaiting_client', 'awaiting_subagent', 'approved') AND ({condition}) \
         ORDER BY c.message_seq, c.ordinal"
    )
}

/// One question by its key (`uq_questions_key`): the thread's row id, the key.
fn question_by_key() -> String {
    format!(
        "SELECT {QUESTION_COLUMNS} FROM st_questions q FORCE INDEX (uq_questions_key) \
         JOIN st_execution_scopes t ON t.id = q.scope_id WHERE q.scope_id = ? AND q.question_key = ?"
    )
}

/// The thread's open interrupts, counted by `ix_questions_pending` (F10).
const INTERRUPT_COUNT: &str = "SELECT COUNT(*) FROM st_questions FORCE INDEX (ix_questions_pending) \
     WHERE scope_id = ? AND status = 'pending' AND blocking = 1 \
     AND kind IN ('approval', 'input', 'retry')";

/// Whether the agent waits on a pending blocking question in the thread, a `subagent` one
/// included, by `ix_questions_pending` (F10, O3).
const AGENT_WAITS: &str = "SELECT EXISTS (SELECT 1 FROM st_questions FORCE INDEX (ix_questions_pending) \
     WHERE scope_id = ? AND status = 'pending' AND agent_key = ? AND blocking = 1)";

/// The agent's pending blocking questions in the thread, and those that are not `subagent`
/// questions: what its dispatch step waits for.
const STEP_WAITS: &str = "SELECT COUNT(*), CAST(COALESCE(SUM(kind <> 'subagent'), 0) AS SIGNED) \
     FROM st_questions FORCE INDEX (ix_questions_pending) \
     WHERE scope_id = ? AND status = 'pending' AND agent_key = ? AND blocking = 1";

/// The same for one run, as its finish reads it.
const RUN_STEP_WAITS: &str = "SELECT COUNT(*), CAST(COALESCE(SUM(kind <> 'subagent'), 0) AS SIGNED) \
     FROM st_questions WHERE run_id = ? AND status = 'pending' AND blocking = 1";

/// Whether the run has a pending `subagent` question (A11, X2).
const SUBAGENTS_WAIT: &str = "SELECT EXISTS (SELECT 1 FROM st_questions \
     WHERE scope_id = ? AND run_id = ? AND status = 'pending' AND kind = 'subagent')";

fn waits_of((pending, for_input): (i64, i64)) -> crate::dispatch::Waits {
    crate::dispatch::Waits::of(
        usize::try_from(pending).unwrap_or_default(),
        usize::try_from(for_input).unwrap_or_default(),
    )
}

/// The execution scope locked by this transaction.
pub(super) struct ScopeRow {
    pub(super) id: u64,
    pub(super) key: ExecutionScope,
    pub(super) parent_id: Option<u64>,
    pub(super) last_message_seq: u64,
    pub(super) last_event_seq: u64,
    pub(super) running_run_id: Option<u64>,
    pub(super) archived: bool,
    pub(super) deleted: bool,
    /// Only true after a negative index probe under this scope's lock.
    /// Inserting a question invalidates it; swapping scopes swaps the proof too.
    pub(super) no_questions: bool,
}

/// One method's transaction in a conversation or a standalone root's scope.
///
/// It must be ended with [`finish`](Self::finish) or [`abandon`](Self::abandon), never dropped:
/// a dropped sqlx `Transaction` only queues its `ROLLBACK` for the connection's next use, so
/// its locks stay held until then, and every other writer of the thread waits (in 2b this made
/// twenty tests time out, and `DROP DATABASE` wait on their metadata locks).
pub(super) struct Tx {
    pub(super) conn: Transaction<'static, MySql>,
    /// The store's clock, read once when the transaction began.
    pub(super) now: UtcDateTime,
    pub(super) scope: ScopeRow,
}

fn scope_row(row: &MySqlRow) -> Res<ScopeRow> {
    Ok(ScopeRow {
        id: row.try_get("id")?,
        no_questions: false,
        key: ExecutionScope::from_storage_key(row.try_get("scope_key")?),
        parent_id: row.try_get("parent_scope_id")?,
        last_message_seq: row.try_get("last_message_seq")?,
        last_event_seq: row.try_get("last_event_seq")?,
        running_run_id: row.try_get("running_run_id")?,
        archived: row
            .try_get::<Option<time::OffsetDateTime>, _>("archived_at")?
            .is_some(),
        deleted: row
            .try_get::<Option<time::OffsetDateTime>, _>("deleted_at")?
            .is_some(),
    })
}

const LOCK_SCOPE: &str = "SELECT id, scope_key, parent_scope_id, last_message_seq, last_event_seq, running_run_id, \
     archived_at, deleted_at FROM st_execution_scopes WHERE scope_key = ? FOR UPDATE";

/// The store's clock read in a transaction: the database's UTC time plus the offset (T1, T2).
pub(super) async fn clock(conn: &mut Transaction<'_, MySql>, offset: i64) -> Res<UtcDateTime> {
    let now: time::OffsetDateTime =
        sqlx::query_scalar("SELECT UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND")
            .bind(offset)
            .fetch_one(&mut **conn)
            .await?;
    Ok(now.into())
}

/// The scope and (when needed) its owner are locked before reading the clock.
/// Fenced writes also acquire the run row before the first consistent read.
pub(super) struct LockedScope {
    pub(super) conn: Transaction<'static, MySql>,
    pub(super) scope: ScopeRow,
}

impl LockedScope {
    pub(super) async fn lock(store: &MysqlStore, key: &ExecutionScope) -> Res<Option<Self>> {
        let conn = store.pool.begin().await?;
        Self::lock_in(conn, key).await
    }

    /// Starting, answering and expiring all serialize with the owning conversation's
    /// archive/delete. Only lock the parent in this first read. The private journal
    /// itself is locked second, just as in admission and purge. A keyed answer writes
    /// a receipt on the owner, so serialize other keyed submissions there as well.
    pub(super) async fn linked(
        store: &MysqlStore,
        key: &ExecutionScope,
        write_owner: bool,
    ) -> Res<Option<Self>> {
        const OWNER: &str = "SELECT p.id, p.archived_at IS NOT NULL, p.deleted_at IS NOT NULL \
             FROM st_execution_scopes t JOIN st_execution_scopes p ON p.id = t.parent_scope_id \
             WHERE t.scope_key = ?";
        if key.standalone_root().is_none() {
            return Self::lock(store, key).await;
        }
        let mut conn = store.pool.begin().await?;
        let mode = if write_owner {
            "FOR UPDATE OF p"
        } else {
            "FOR SHARE OF p"
        };
        let owner: Option<(u64, bool, bool)> =
            sqlx::query_as(sqlx::AssertSqlSafe(format!("{OWNER} {mode}")))
                .bind(key.storage_key())
                .fetch_optional(&mut *conn)
                .await?;
        let Some(mut locked) = Self::lock_in(conn, key).await? else {
            return Ok(None);
        };
        if locked.scope.parent_id != owner.map(|row| row.0) {
            locked.conn.rollback().await?;
            return Err(Error::store("the private journal owner changed").into());
        }
        if let Some((_, archived, deleted)) = owner {
            locked.scope.archived |= archived;
            locked.scope.deleted |= deleted;
        }
        Ok(Some(locked))
    }

    async fn lock_in(
        mut conn: Transaction<'static, MySql>,
        scope: &ExecutionScope,
    ) -> Res<Option<Self>> {
        let found = sqlx::query(LOCK_SCOPE)
            .bind(scope.storage_key())
            .fetch_optional(&mut *conn)
            .await?;
        let Some(found) = found else {
            // The lookup locked the gap where the row would be.
            conn.rollback().await?;
            return Ok(None);
        };
        Ok(Some(Self {
            conn,
            scope: scope_row(&found)?,
        }))
    }

    async fn timed(mut self, store: &MysqlStore) -> Res<Tx> {
        let now = clock(&mut self.conn, store.clock.micros()).await?;
        Ok(Tx {
            conn: self.conn,
            now,
            scope: self.scope,
        })
    }

    /// Read the run and database time in one statement *after* the scope lock
    /// and any write fence. `UTC_TIMESTAMP` in `LOCK_SCOPE` would predate its wait.
    pub(super) async fn run(
        mut self,
        store: &MysqlStore,
        id: &RunId,
        columns: &'static str,
    ) -> Res<Option<(Tx, RunRow)>> {
        let sql = format!(
            "SELECT {columns}, UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND AS db_now, \
             NOT EXISTS (SELECT 1 FROM st_questions q WHERE q.scope_id = r.scope_id) AS no_questions \
             FROM st_runs r JOIN st_execution_scopes t ON t.id = r.scope_id \
             WHERE r.scope_id = ? AND r.run_key = ?"
        );
        let result: Res<_> = async {
            let row = sqlx::query(AssertSqlSafe(sql))
                .bind(store.clock.micros())
                .bind(self.scope.id)
                .bind(id.as_str())
                .fetch_optional(&mut *self.conn)
                .await?;
            let Some(row) = row else { return Ok(None) };
            self.scope.no_questions = row.try_get("no_questions")?;
            let now: time::OffsetDateTime = row.try_get("db_now")?;
            Ok(Some((now.into(), rows::run_row(&row)?)))
        }
        .await;
        let Ok(Some((now, run))) = result else {
            self.conn.rollback().await?;
            return result.map(|_| None);
        };
        Ok(Some((
            Tx {
                conn: self.conn,
                now,
                scope: self.scope,
            },
            run,
        )))
    }
}

impl Tx {
    /// Begins a transaction holding an existing execution scope, or returns `None`.
    pub(super) async fn scope(store: &MysqlStore, scope: &ExecutionScope) -> Res<Option<Self>> {
        let Some(locked) = LockedScope::lock(store, scope).await? else {
            return Ok(None);
        };
        locked.timed(store).await.map(Some)
    }

    pub(super) async fn linked_scope(
        store: &MysqlStore,
        key: &ExecutionScope,
    ) -> Res<Option<Self>> {
        Self::linked_scope_for_input(store, key, false).await
    }

    pub(super) async fn linked_scope_for_input(
        store: &MysqlStore,
        key: &ExecutionScope,
        write_owner: bool,
    ) -> Res<Option<Self>> {
        let Some(locked) = LockedScope::linked(store, key, write_owner).await? else {
            return Ok(None);
        };
        locked.timed(store).await.map(Some)
    }

    /// Lock a previously admitted private journal in a response transaction
    /// which already owns its conversation. Never create a journal from an answer.
    pub(super) async fn lock_child(&mut self, key: &ExecutionScope) -> Res<ScopeRow> {
        let found = sqlx::query(LOCK_SCOPE)
            .bind(key.storage_key())
            .fetch_optional(&mut *self.conn)
            .await?;
        found
            .as_ref()
            .map(scope_row)
            .transpose()?
            .filter(|scope| scope.parent_id == Some(self.scope.id))
            .ok_or_else(|| Error::invalid_argument("unknown delegated run").into())
    }

    /// Locks or creates the execution scope, adding a conversation row only for named
    /// scopes (K1). Scope creation rolls back together with the requesting write.
    pub(super) async fn scope_or_new(store: &MysqlStore, scope: &ExecutionScope) -> Res<Self> {
        let mut conn = store.pool.begin().await?;
        let mut found = sqlx::query(LOCK_SCOPE)
            .bind(scope.storage_key())
            .fetch_optional(&mut *conn)
            .await?;
        if found.is_none() {
            // Not found, the lookup locked the gap where the row would go, and so would a
            // second maker of the same thread's: each insert would then wait for the other's
            // gap (a deadlock). Let the gap go and insert first: a second insert of the key
            // waits for the first to commit, and then finds the row.
            conn.rollback().await?;
            conn = store.pool.begin().await?;
            sqlx::query(
                "INSERT INTO st_execution_scopes (scope_key, created_at) \
                 VALUES (?, UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND) \
                 ON DUPLICATE KEY UPDATE id = id",
            )
            .bind(scope.storage_key())
            .bind(store.clock.micros())
            .execute(&mut *conn)
            .await?;
            if let Some(thread) = scope.conversation_id() {
                sqlx::query(
                    "INSERT INTO st_threads (id, thread_key) \
                     SELECT id, scope_key FROM st_execution_scopes WHERE scope_key = ? \
                     ON DUPLICATE KEY UPDATE id = st_threads.id",
                )
                .bind(thread.as_str())
                .execute(&mut *conn)
                .await?;
            }
            found = sqlx::query(LOCK_SCOPE)
                .bind(scope.storage_key())
                .fetch_optional(&mut *conn)
                .await?;
        }
        let Some(found) = found else {
            return Err(
                Error::store(format!("execution scope `{scope}` could not be created")).into(),
            );
        };
        let mut scope = scope_row(&found)?;
        // On application pools using repeatable read, avoid opening a snapshot
        // ahead of a live writer's attempt check. A takeover locks only its run.
        if scope.running_run_id.is_some() {
            return LockedScope { conn, scope }.timed(store).await;
        }
        // Appends and requests tell the event plan about open interrupts.
        // No question in this scope rules all of them out in the clock read.
        let (now, empty): (time::OffsetDateTime, bool) = sqlx::query_as(
            "SELECT UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND, \
             NOT EXISTS (SELECT 1 FROM st_questions WHERE scope_id = ?)",
        )
        .bind(store.clock.micros())
        .bind(scope.id)
        .fetch_one(&mut *conn)
        .await?;
        scope.no_questions = empty;
        let now = now.into();
        // A newly inserted row can still roll back. Readers cache its id only once they
        // see a committed row, which may be created by another process after a rollback.
        Ok(Self { conn, now, scope })
    }

    /// D2: makes or locks a sub-agent's scope linked to its parent's scope. The parent's row is
    /// read first, shared, as a purge of the parent takes the two (the parent, then its
    /// children): a child is not made once its parent is deleted, so the parent's purge cannot
    /// miss it.
    pub(super) async fn child_scope(
        store: &MysqlStore,
        scope: &ExecutionScope,
        parent: &ExecutionScope,
    ) -> Res<Self> {
        let mut conn = store.pool.begin().await?;
        let found: Option<(u64, bool, bool)> = sqlx::query_as(
            "SELECT id, deleted_at IS NOT NULL, archived_at IS NOT NULL \
             FROM st_execution_scopes WHERE scope_key = ? FOR SHARE",
        )
        .bind(parent.storage_key())
        .fetch_optional(&mut *conn)
        .await?;
        let parent_id = match found {
            Some((id, false, false)) => id,
            Some((_, false, true)) => {
                conn.rollback().await?;
                return Err(Error::new(
                    stonetread_core::ErrorCode::ThreadArchived,
                    format!("the parent scope `{parent}` of the sub-agent's run is archived"),
                )
                .into());
            }
            Some((_, true, _)) => {
                conn.rollback().await?;
                return Err(Error::new(
                    stonetread_core::ErrorCode::ThreadDeleted,
                    format!("the parent scope `{parent}` of the sub-agent's run is deleted"),
                )
                .into());
            }
            None => {
                conn.rollback().await?;
                return Err(Error::thread_not_found(parent).into());
            }
        };
        // Insert first, as `scope_or_new` does: a second admission of the same child waits for
        // the first to commit, and then finds the row.
        sqlx::query(
            "INSERT INTO st_execution_scopes (scope_key, parent_scope_id, created_at) \
             VALUES (?, ?, UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND) \
             ON DUPLICATE KEY UPDATE id = id",
        )
        .bind(scope.storage_key())
        .bind(parent_id)
        .bind(store.clock.micros())
        .execute(&mut *conn)
        .await?;
        let found = sqlx::query(LOCK_SCOPE)
            .bind(scope.storage_key())
            .fetch_optional(&mut *conn)
            .await?;
        let Some(found) = found else {
            conn.rollback().await?;
            return Err(
                Error::store(format!("execution scope `{scope}` could not be created")).into(),
            );
        };
        let scope = scope_row(&found)?;
        let now = clock(&mut conn, store.clock.micros()).await?;
        Ok(Self { conn, now, scope })
    }

    /// D2: the sub-agents' scopes linked to this scope, locked after it, oldest first.
    pub(super) async fn lock_children(&mut self) -> Res<Vec<ScopeRow>> {
        let rows = sqlx::query(
            "SELECT id, scope_key, parent_scope_id, last_message_seq, last_event_seq, running_run_id, \
             archived_at, deleted_at FROM st_execution_scopes FORCE INDEX (ix_scopes_parent) \
             WHERE parent_scope_id = ? ORDER BY id FOR UPDATE",
        )
        .bind(self.scope.id)
        .fetch_all(&mut *self.conn)
        .await?;
        rows.iter().map(scope_row).collect()
    }

    /// An archive or delete touches only private scopes with an open
    /// approval, an approved call or a queued continuation. Its exclusive
    /// owner lock excludes competing answers, expiries and child finishes.
    pub(super) async fn lock_approval_children(&mut self) -> Res<Vec<ScopeRow>> {
        let rows = sqlx::query(
            "SELECT s.id, s.scope_key, s.parent_scope_id, s.last_message_seq, s.last_event_seq, \
             s.running_run_id, s.archived_at, s.deleted_at \
             FROM st_execution_scopes s FORCE INDEX (ix_scopes_parent) \
             WHERE s.parent_scope_id = ? AND s.deleted_at IS NULL AND ( \
               EXISTS (SELECT 1 FROM st_questions q WHERE q.scope_id=s.id AND q.status='pending' \
                       AND q.blocking=1 AND q.kind IN ('approval','input','retry')) \
               OR EXISTS (SELECT 1 FROM st_tool_calls c WHERE c.scope_id=s.id AND c.status='approved') \
               OR EXISTS (SELECT 1 FROM st_runs r WHERE r.scope_id=s.id AND r.status='queued' \
                          AND r.continues_run_id IS NOT NULL)) ORDER BY s.id FOR UPDATE OF s",
        )
        .bind(self.scope.id)
        .fetch_all(&mut *self.conn)
        .await?;
        rows.iter().map(scope_row).collect()
    }

    /// Rolls the transaction back: it wrote nothing that should stay, but holds locks.
    pub(super) async fn abandon(self) -> Res<()> {
        self.conn.rollback().await?;
        Ok(())
    }

    /// Ends the transaction: committed when `result` is a success, rolled back otherwise. A
    /// transaction is never left to its drop, which would keep its locks until the pool's
    /// clean-up runs.
    pub(super) async fn finish<T>(self, result: Res<T>) -> Res<T> {
        match result {
            Ok(value) => {
                self.conn.commit().await?;
                Ok(value)
            }
            Err(failure) => {
                let _ = self.conn.rollback().await;
                Err(failure)
            }
        }
    }

    /// K5: an archived thread takes no request and no input; a deleted one neither.
    pub(super) fn refuse_closed(&self) -> Res<()> {
        crate::rules::refuse_closed(&self.scope.key, self.scope.archived, self.scope.deleted)?;
        Ok(())
    }

    // ---- runs ----

    /// A run of this thread by its key, its row held.
    /// The run's row as the write check needs it ([`LEAN_RUN_COLUMNS`]: no request, snapshot,
    /// summary or totals).
    pub(super) async fn run_lean(&mut self, run_id: &RunId) -> Res<Option<RunRow>> {
        let sql = format!(
            "SELECT {LEAN_RUN_COLUMNS} FROM st_runs r JOIN st_execution_scopes t ON t.id = r.scope_id \
             WHERE r.scope_id = ? AND r.run_key = ?"
        );
        let found = sqlx::query(AssertSqlSafe(sql))
            .bind(self.scope.id)
            .bind(run_id.as_str())
            .fetch_optional(&mut *self.conn)
            .await?;
        found.as_ref().map(rows::run_row).transpose()
    }

    pub(super) async fn run(&mut self, run_id: &RunId) -> Res<Option<RunRow>> {
        let sql = format!(
            "SELECT {RUN_COLUMNS} FROM st_runs r JOIN st_execution_scopes t ON t.id = r.scope_id \
             WHERE r.scope_id = ? AND r.run_key = ?"
        );
        let found = sqlx::query(AssertSqlSafe(sql))
            .bind(self.scope.id)
            .bind(run_id.as_str())
            .fetch_optional(&mut *self.conn)
            .await?;
        found.as_ref().map(rows::run_row).transpose()
    }

    /// A run of this thread by its row id.
    pub(super) async fn run_by_id(&mut self, id: u64) -> Res<Option<RunRow>> {
        let sql = format!(
            "SELECT {RUN_COLUMNS} FROM st_runs r JOIN st_execution_scopes t ON t.id = r.scope_id \
             WHERE r.id = ?"
        );
        let found = sqlx::query(AssertSqlSafe(sql))
            .bind(id)
            .fetch_optional(&mut *self.conn)
            .await?;
        found.as_ref().map(rows::run_row).transpose()
    }

    /// The runs of this thread that match `condition` (on `r`), in the order they were made.
    pub(super) async fn runs_where(&mut self, condition: &str, binds: &[&str]) -> Res<Vec<RunRow>> {
        let sql = format!(
            "SELECT {RUN_COLUMNS} FROM st_runs r FORCE INDEX (ix_runs_scope) JOIN st_execution_scopes t ON t.id = r.scope_id \
             WHERE r.scope_id = ? AND ({condition}) ORDER BY r.id"
        );
        let mut query = sqlx::query(AssertSqlSafe(sql)).bind(self.scope.id);
        for bind in binds {
            query = query.bind(*bind);
        }
        let found = query.fetch_all(&mut *self.conn).await?;
        found.iter().map(rows::run_row).collect()
    }

    /// X1 for `cancel(Thread)`: the thread's runs a stop can change, in the order they were
    /// made: running or queued, or with a pending question, or with a call that waits
    /// (awaiting approval, the client or a sub-agent, or approved). [`cancel_run`](Self::cancel_run) writes
    /// nothing for any other run, and stopping one run never makes another stoppable, so this
    /// is the same stop as over every run (F8 of the performance review), as lean rows
    /// (`cancel_run` reads the id, the key and the status).
    pub(super) async fn stoppable_runs(&mut self) -> Res<Vec<RunRow>> {
        let sql = format!(
            "SELECT {LEAN_RUN_COLUMNS} FROM st_runs r FORCE INDEX (ix_runs_scope) \
             JOIN st_execution_scopes t ON t.id = r.scope_id WHERE r.scope_id = ? AND ( \
             r.status IN ('running', 'queued') \
             OR EXISTS (SELECT 1 FROM st_questions q WHERE q.run_id = r.id AND q.status = 'pending') \
             OR EXISTS (SELECT 1 FROM st_tool_calls c WHERE c.run_id = r.id \
               AND c.status IN ('awaiting_approval', 'awaiting_client', 'awaiting_subagent', \
                 'approved'))) \
             ORDER BY r.id"
        );
        let found = sqlx::query(AssertSqlSafe(sql))
            .bind(self.scope.id)
            .fetch_all(&mut *self.conn)
            .await?;
        found.iter().map(rows::run_row).collect()
    }

    /// The queued run of this agent and requester (`uq_runs_one_queued`).
    pub(super) async fn queued_run_of(
        &mut self,
        agent: &AgentKey,
        requested_by: &str,
    ) -> Res<Option<RunRow>> {
        // The generated ordinary_queue key excludes dispatch and non-queued
        // rows. The unique lookup stays bounded as the thread grows.
        let sql = format!(
            "SELECT {RUN_COLUMNS} FROM st_runs r JOIN st_execution_scopes t ON t.id = r.scope_id \
             WHERE r.ordinary_queue = ? AND r.agent_key = ? AND r.requested_by = ?"
        );
        let found = sqlx::query(AssertSqlSafe(sql))
            .bind(self.scope.id)
            .bind(agent.as_str())
            .bind(requested_by)
            .fetch_optional(&mut *self.conn)
            .await?;
        found.as_ref().map(rows::run_row).transpose()
    }

    pub(super) async fn insert_run(
        &mut self,
        run: &RunRecord,
        ids: RunLinks,
    ) -> Res<(u64, stonetread_core::StoredRunRequest)> {
        let (json, stored) = super::request::request_data(&run.request)?;
        let done = sqlx::query(
            "INSERT INTO st_runs (scope_id, run_key, agent_key, continues_run_id, \
             starts_after_run_id, status, merged_into_run_id, requested_by, request, created_at, \
             finished_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(self.scope.id)
        .bind(run.run_id.as_str())
        .bind(run.agent.as_str())
        .bind(ids.continues)
        .bind(ids.starts_after)
        .bind(run.status.as_str())
        .bind(ids.merged_into)
        .bind(rows::author_column(run.requested_by.as_ref()))
        .bind(json)
        .bind(time::OffsetDateTime::from(self.now))
        .bind(run.finished_at.map(time::OffsetDateTime::from))
        .execute(&mut *self.conn)
        .await?;
        Ok((done.last_insert_id(), stored))
    }

    // ---- messages and events ----

    /// Stores messages with the next sequence numbers, skipping those whose key is already in
    /// the thread (K3, K4). An assistant message's tool calls are rows of their own; they are
    /// filled back in when it is read. Gives what was stored, in order.
    pub(super) async fn store_messages(
        &mut self,
        messages: Vec<Message>,
        run: Option<&RunRow>,
    ) -> Res<Vec<StoredMessage>> {
        Ok(self
            .keep_messages(messages, run)
            .await?
            .into_iter()
            .filter_map(Kept::stored)
            .collect())
    }

    /// One message, unless its key is already in the thread.
    pub(super) async fn store_message(
        &mut self,
        message: Message,
        run: Option<&RunRow>,
    ) -> Res<Option<StoredMessage>> {
        Ok(self
            .keep_messages(vec![message], run)
            .await?
            .pop()
            .and_then(Kept::stored))
    }

    /// K3, K4 for a batch: each message is stored with the next sequence number unless its key
    /// (with `for_agent`) is already in the thread, or earlier in the batch. One lookup for
    /// all the keys, one insert per [`MESSAGE_BUDGET`] of the new ones and one counter update,
    /// whatever the batch's length: the statements' texts do not depend on it (each list is
    /// one JSON parameter).
    pub(super) async fn keep_messages(
        &mut self,
        messages: Vec<Message>,
        run: Option<&RunRow>,
    ) -> Res<Vec<Kept>> {
        self.keep(messages, run, false).await
    }

    /// A message of the engine's own input outside a run (a sub-agent's result, A11): it may
    /// have a server id.
    pub(super) async fn store_server_message(
        &mut self,
        message: Message,
    ) -> Res<Option<StoredMessage>> {
        Ok(self
            .keep(vec![message], None, true)
            .await?
            .pop()
            .and_then(Kept::stored))
    }

    async fn existing_messages(
        &mut self,
        keys: &[(String, String)],
    ) -> Res<HashMap<(String, String), PriorMessage>> {
        // Read only the typed parts for K4, not the full text and metadata
        // of every echoed history message. Earlier rows omit both fields.
        let found = sqlx::query(
            "SELECT STRAIGHT_JOIN m.for_agent_key, m.message_key, m.seq, m.role, m.run_id, m.visible, \
                    m.body->'$.parts' AS parts, m.body->'$.deliverables' AS deliverables \
             FROM JSON_TABLE(?, '$[*]' COLUMNS ( \
               agent VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin PATH '$[0]' ERROR ON ERROR, \
               mkey VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin PATH '$[1]' ERROR ON ERROR \
             )) AS k \
             JOIN st_messages m FORCE INDEX (uq_messages_key) \
               ON m.scope_id = ? AND m.for_agent_key = k.agent AND m.message_key = k.mkey",
        )
        .bind(Json(keys))
        .bind(self.scope.id)
        .fetch_all(&mut *self.conn)
        .await?;
        let mut had = HashMap::with_capacity(found.len());
        for row in found {
            let parts: Option<Json<Vec<stonetread_core::ContentPart>>> = row.try_get("parts")?;
            let files: Option<Json<Vec<stonetread_core::FileRef>>> = row.try_get("deliverables")?;
            had.insert(
                (row.try_get("for_agent_key")?, row.try_get("message_key")?),
                PriorMessage {
                    seq: row.try_get("seq")?,
                    role: row.try_get("role")?,
                    owner: row.try_get("run_id")?,
                    visible: row.try_get("visible")?,
                    parts: parts.map_or_default(|p| p.0),
                    deliverables: files.map_or_default(|d| d.0),
                },
            );
        }
        Ok(had)
    }

    async fn keep(
        &mut self,
        mut messages: Vec<Message>,
        run: Option<&RunRow>,
        server: bool,
    ) -> Res<Vec<Kept>> {
        if messages.is_empty() {
            return Ok(Vec::new());
        }
        // A normal turn writes one new message. Try the unique insert first.
        // On collision InnoDB rolls back just that statement; use the same
        // owner, role and file checks as an echoed batch, under the same lock.
        if let [message] = messages.as_mut_slice()
            && crate::rules::check_message_owner(message, run.is_some() || server, None).is_ok()
            && self.insert_one(message, run.map(|row| row.id)).await?
        {
            return Ok(messages
                .into_iter()
                .map(|message| {
                    Kept::Stored(Box::new(StoredMessage {
                        seq: self.scope.last_message_seq,
                        run_id: run.map(|run| run.run.run_id.clone()),
                        created_at: self.now,
                        message,
                    }))
                })
                .collect());
        }
        let key = |message: &Message| {
            let agent = message
                .for_agent
                .as_ref()
                .map_or("", |agent| agent.as_str());
            (agent.to_owned(), message.id.as_str().to_owned())
        };
        let keys: Vec<(String, String)> = messages.iter().map(key).collect();
        let mut had = self.existing_messages(&keys).await?;
        let mut kept = Vec::with_capacity(messages.len());
        let mut rows = Vec::new();
        let mut seq = self.scope.last_message_seq;
        for (mut message, key) in messages.into_iter().zip(keys) {
            let owner = run.map(|row| row.id);
            let existing = had.get(&key);
            crate::rules::check_message_owner(
                &message,
                owner.is_some() || server,
                existing.map(|prior| (prior.role.as_str(), prior.owner == owner, !prior.visible)),
            )?;
            if let Some(prior) = existing {
                crate::rules::check_message_files(&message, &prior.parts, &prior.deliverables)?;
                kept.push(Kept::Had(prior.seq));
                continue;
            }
            seq += 1;
            had.insert(
                key,
                PriorMessage {
                    seq,
                    role: message.role.as_str().to_owned(),
                    owner,
                    visible: message.visible,
                    parts: message.parts.clone(),
                    deliverables: message.deliverables.clone(),
                },
            );
            message.tool_calls.clear();
            rows.push(serde_json::json!({
                "seq": seq,
                "key": message.id.as_str(),
                "role": message.role.as_str(),
                "author": message.author.as_ref().map(stonetread_core::Author::id),
                "in_context": message.in_context,
                "visible": message.visible,
                "agent": message.for_agent.as_ref().map_or("", |agent| agent.as_str()),
                "body": serde_json::to_string(&message).map_err(|error| Error::invalid_argument(format!("invalid message JSON: {error}")))?,
            }));
            kept.push(Kept::Stored(Box::new(StoredMessage {
                seq,
                run_id: run.map(|run| run.run.run_id.clone()),
                created_at: self.now,
                message,
            })));
        }
        if rows.is_empty() {
            return Ok(kept);
        }
        self.insert_message_rows(rows, run.map(|run| run.id))
            .await?;
        self.advance_messages(seq).await?;
        Ok(kept)
    }

    async fn insert_one(&mut self, message: &mut Message, run_id: Option<u64>) -> Res<bool> {
        message.tool_calls.clear();
        let seq = self.scope.last_message_seq + 1;
        let result = sqlx::query(
            "INSERT INTO st_messages (scope_id, seq, message_key, run_id, role, author, \
                 in_context, visible, for_agent_key, body, created_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(self.scope.id)
        .bind(seq)
        .bind(message.id.as_str())
        .bind(run_id)
        .bind(message.role.as_str())
        .bind(message.author.as_ref().map(stonetread_core::Author::id))
        .bind(message.in_context)
        .bind(message.visible)
        .bind(message.for_agent.as_ref().map_or("", AgentKey::as_str))
        .bind(Json(&*message))
        .bind(time::OffsetDateTime::from(self.now))
        .execute(&mut *self.conn)
        .await;
        match result {
            Ok(_) => {
                self.advance_messages(seq).await?;
                Ok(true)
            }
            Err(error) if super::number(&error) == Some(1062) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    async fn advance_messages(&mut self, seq: u64) -> Res<()> {
        sqlx::query("UPDATE st_execution_scopes SET last_message_seq = ? WHERE id = ?")
            .bind(seq)
            .bind(self.scope.id)
            .execute(&mut *self.conn)
            .await?;
        self.scope.last_message_seq = seq;
        Ok(())
    }

    async fn insert_message_rows(
        &mut self,
        rows: Vec<serde_json::Value>,
        run_id: Option<u64>,
    ) -> Res<()> {
        for chunk in budgeted(rows) {
            sqlx::query(
                "INSERT INTO st_messages (scope_id, seq, message_key, run_id, role, author, \
                 in_context, visible, for_agent_key, body, created_at) \
                 SELECT ?, j.seq, j.mkey, ?, j.role, j.author, j.in_context, j.visible, j.agent, \
                 CAST(j.body AS JSON), ? FROM JSON_TABLE(?, '$[*]' COLUMNS ( \
                   seq BIGINT UNSIGNED PATH '$.seq' ERROR ON ERROR, \
                   mkey VARCHAR(128) CHARACTER SET ascii PATH '$.key' ERROR ON ERROR, \
                   role VARCHAR(16) CHARACTER SET ascii PATH '$.role' ERROR ON ERROR, \
                   author VARCHAR(128) CHARACTER SET ascii PATH '$.author' ERROR ON ERROR, \
                   in_context BOOLEAN PATH '$.in_context' ERROR ON ERROR, \
                   visible BOOLEAN PATH '$.visible' ERROR ON ERROR, \
                   agent VARCHAR(128) CHARACTER SET ascii PATH '$.agent' ERROR ON ERROR, \
                   body LONGTEXT CHARACTER SET utf8mb4 PATH '$.body' ERROR ON ERROR \
                 )) AS j",
            )
            .bind(self.scope.id)
            .bind(run_id)
            .bind(time::OffsetDateTime::from(self.now))
            .bind(Json(&chunk))
            .execute(&mut *self.conn)
            .await?;
        }
        Ok(())
    }

    /// The sequence number of the message with this message's key (`uq_messages_key`).
    pub(super) async fn message_seq(&mut self, message: &Message) -> Res<Option<u64>> {
        let for_agent = message
            .for_agent
            .as_ref()
            .map_or("", |agent| agent.as_str());
        let seq: Option<u64> = sqlx::query_scalar(
            "SELECT seq FROM st_messages WHERE scope_id = ? AND for_agent_key = ? AND message_key = ?",
        )
        .bind(self.scope.id)
        .bind(for_agent)
        .bind(message.id.as_str())
        .fetch_optional(&mut *self.conn)
        .await?;
        Ok(seq)
    }

    /// Appends events with the next sequence numbers (K3); the first event after a prune sets
    /// `oldest_event_at` again.
    pub(super) async fn append_events(
        &mut self,
        run_id: Option<u64>,
        drafts: Vec<EventDraft>,
    ) -> Res<Option<EventRange>> {
        if drafts.is_empty() {
            return Ok(None);
        }
        let first_seq = self.scope.last_event_seq + 1;
        let mut seq = first_seq;
        let mut rows = Vec::with_capacity(drafts.len());
        for draft in &drafts {
            rows.push(serde_json::json!({
                "seq": seq,
                "type": draft.event_type,
                "payload": draft.payload.to_string(),
            }));
            seq += 1;
        }
        // One statement text whatever the number of events (F5): the rows are one JSON
        // parameter. A JSON `null` comes out of `JSON_TABLE` as SQL NULL; it is stored as the
        // JSON `null` it was.
        for chunk in budgeted(rows) {
            sqlx::query(
                "INSERT INTO st_events (scope_id, seq, run_id, event_type, payload, created_at) \
                 SELECT ?, j.seq, ?, j.event_type, CAST(j.payload AS JSON), ? \
                 FROM JSON_TABLE(?, '$[*]' COLUMNS ( \
                   seq BIGINT UNSIGNED PATH '$.seq' ERROR ON ERROR, \
                   event_type VARCHAR(48) CHARACTER SET ascii PATH '$.type' ERROR ON ERROR, \
                   payload LONGTEXT CHARACTER SET utf8mb4 PATH '$.payload' ERROR ON ERROR \
                 )) AS j",
            )
            .bind(self.scope.id)
            .bind(run_id)
            .bind(time::OffsetDateTime::from(self.now))
            .bind(Json(&chunk))
            .execute(&mut *self.conn)
            .await?;
        }
        let last_seq = seq - 1;
        sqlx::query(
            "UPDATE st_execution_scopes SET last_event_seq = ?, \
             oldest_event_at = COALESCE(oldest_event_at, ?) WHERE id = ?",
        )
        .bind(last_seq)
        .bind(time::OffsetDateTime::from(self.now))
        .bind(self.scope.id)
        .execute(&mut *self.conn)
        .await?;
        self.scope.last_event_seq = last_seq;
        Ok(Some(EventRange {
            first_seq,
            last_seq,
        }))
    }

    /// The key of the run in progress.
    pub(super) async fn running_run_key(&mut self) -> Res<Option<RunId>> {
        match self.scope.running_run_id {
            Some(id) => Ok(self.run_by_id(id).await?.map(|row| row.run.run_id)),
            None => Ok(None),
        }
    }

    /// Hands what this transaction did to the caller's plan, under the thread's lock, and
    /// appends its events inside the run in progress or as a wrapping run with no run id
    /// (storage.md "run 밖의 소식"; R6, A10, X3). Nothing to tell: the plan is not called.
    pub(super) async fn tell(&mut self, plan: EventPlan<'_>, news: Vec<ThreadNews>) -> Res<()> {
        if news.is_empty() {
            return Ok(());
        }
        let moment = ThreadMoment {
            scope: self.scope.key.clone(),
            running_run: self.running_run_key().await?,
            open_interrupts: self.open_interrupts().await?,
            news,
            finished_status: None,
        };
        let drafts = crate::checks::planned_events(plan, &moment)?;
        self.append_events(self.scope.running_run_id, drafts)
            .await?;
        Ok(())
    }

    // ---- questions ----

    /// The questions of this thread that match `condition` (on `q`), held, in the order they
    /// were made.
    pub(super) async fn questions_where(
        &mut self,
        condition: &str,
        binds: &[&str],
    ) -> Res<Vec<(u64, QuestionRecord)>> {
        let mut query = sqlx::query(AssertSqlSafe(questions_where(condition))).bind(self.scope.id);
        for bind in binds {
            query = query.bind(*bind);
        }
        let found = query.fetch_all(&mut *self.conn).await?;
        found
            .iter()
            .map(|row| Ok((row.try_get::<u64, _>("id")?, rows::question(row)?)))
            .collect()
    }

    /// The questions of the run (a row id) that match `condition`.
    pub(super) async fn run_questions_where(
        &mut self,
        run: u64,
        condition: &str,
    ) -> Res<Vec<(u64, QuestionRecord)>> {
        let found = sqlx::query(AssertSqlSafe(run_questions_where(condition)))
            .bind(run)
            .fetch_all(&mut *self.conn)
            .await?;
        found
            .iter()
            .map(|row| Ok((row.try_get::<u64, _>("id")?, rows::question(row)?)))
            .collect()
    }

    /// F6: closes the run's pending `subagent` questions and their waiting calls as cancelled.
    pub(super) async fn close_parked(&mut self, run: u64) -> Res<()> {
        sqlx::query(
            "UPDATE st_tool_calls c JOIN st_questions q \
               ON q.scope_id = c.scope_id AND q.tool_call_key = c.tool_call_key \
             SET c.status = 'cancelled', c.finished_at = ? \
             WHERE q.run_id = ? AND q.kind = 'subagent' AND q.status = 'pending' \
               AND c.status = 'awaiting_subagent'",
        )
        .bind(time::OffsetDateTime::from(self.now))
        .bind(run)
        .execute(&mut *self.conn)
        .await?;
        sqlx::query(
            "UPDATE st_questions SET status = 'cancelled' \
             WHERE run_id = ? AND kind = 'subagent' AND status = 'pending'",
        )
        .bind(run)
        .execute(&mut *self.conn)
        .await?;
        Ok(())
    }

    /// The question with this key, by `uq_questions_key` (F10 of the performance review).
    pub(super) async fn question(
        &mut self,
        question_id: &str,
    ) -> Res<Option<(u64, QuestionRecord)>> {
        let found = sqlx::query(AssertSqlSafe(question_by_key()))
            .bind(self.scope.id)
            .bind(question_id)
            .fetch_optional(&mut *self.conn)
            .await?;
        found
            .as_ref()
            .map(|row| Ok((row.try_get::<u64, _>("id")?, rows::question(row)?)))
            .transpose()
    }

    /// Pending blocking approvals, inputs and retries: the thread's open interrupts.
    pub(super) async fn open_interrupts(&mut self) -> Res<Vec<Interrupt>> {
        if self.scope.no_questions {
            return Ok(Vec::new());
        }
        Ok(self
            .questions_where(
                "q.status = 'pending' AND q.blocking = 1 AND q.kind IN ('approval', 'input', 'retry')",
                &[],
            )
            .await?
            .into_iter()
            .map(|(_, question)| question.to_pending())
            .collect())
    }

    pub(super) async fn interrupt_count(&mut self) -> Res<u64> {
        if self.scope.no_questions {
            return Ok(0);
        }
        let count: i64 = sqlx::query_scalar(INTERRUPT_COUNT)
            .bind(self.scope.id)
            .fetch_one(&mut *self.conn)
            .await?;
        Ok(u64::try_from(count).unwrap_or_default())
    }

    /// The agent has a pending blocking question in the thread, a `subagent` one included (O3).
    pub(super) async fn agent_waits(&mut self, agent: &AgentKey) -> Res<bool> {
        if self.scope.no_questions {
            return Ok(false);
        }
        let waits: bool = sqlx::query_scalar(AGENT_WAITS)
            .bind(self.scope.id)
            .bind(agent.as_str())
            .fetch_one(&mut *self.conn)
            .await?;
        Ok(waits)
    }

    /// What the agent's dispatch step still waits for (O3 leaves the agent one asking run).
    pub(super) async fn step_waits(&mut self, agent: &AgentKey) -> Res<crate::dispatch::Waits> {
        let counts: (i64, i64) = sqlx::query_as(STEP_WAITS)
            .bind(self.scope.id)
            .bind(agent.as_str())
            .fetch_one(&mut *self.conn)
            .await?;
        Ok(waits_of(counts))
    }

    /// What the finishing run (a row id) of a dispatch step still waits for.
    pub(super) async fn run_step_waits(&mut self, run: u64) -> Res<crate::dispatch::Waits> {
        let counts: (i64, i64) = sqlx::query_as(RUN_STEP_WAITS)
            .bind(run)
            .fetch_one(&mut *self.conn)
            .await?;
        Ok(waits_of(counts))
    }

    /// The run (a row id) has a pending `subagent` question: a sub-agent still works for it.
    pub(super) async fn subagents_wait(&mut self, run: u64) -> Res<bool> {
        let waits: bool = sqlx::query_scalar(SUBAGENTS_WAIT)
            .bind(self.scope.id)
            .bind(run)
            .fetch_one(&mut *self.conn)
            .await?;
        Ok(waits)
    }

    /// F5: the transaction that closes the thread's last pending interrupt starts the clock of
    /// its pending client tool questions again.
    pub(super) async fn restart_client_tool_clock(
        &mut self,
        interrupts_before: u64,
        timeout: Duration,
    ) -> Res<()> {
        if interrupts_before == 0 || self.interrupt_count().await? > 0 {
            return Ok(());
        }
        sqlx::query(
            "UPDATE st_questions SET expires_at = ? WHERE scope_id = ? AND status = 'pending' \
             AND kind = 'client_tool'",
        )
        .bind(time::OffsetDateTime::from(later(self.now, timeout)))
        .bind(self.scope.id)
        .execute(&mut *self.conn)
        .await?;
        Ok(())
    }

    // ---- choosing the run that carries on ----

    /// C1, C2: picks the run that carries the asking run's stopped step on, and moves to it the
    /// runs that were to start after the asking run. `None` only if the asking run is gone.
    pub(super) async fn pick_carrier(&mut self, asking_id: u64) -> Res<Option<RunId>> {
        let Some(asking) = self.run_by_id(asking_id).await? else {
            return Ok(None);
        };
        // Nothing carries on a step of a plan that has ended.
        if let Some(key) = &asking.run.request.dispatch_id
            && super::dispatch::read(self, key)
                .await?
                .is_some_and(|plan| plan.active().is_none())
        {
            return Ok(None);
        }
        let requester = rows::author_column(asking.run.requested_by.as_ref());
        let queued = if let Some(id) = &asking.run.request.dispatch_id {
            self.runs_where("r.queued_dispatch = ?", &[id.as_str()])
                .await?
                .pop()
        } else {
            self.queued_run_of(&asking.run.agent, &requester).await?
        };
        let picked = if let Some(mut queued) = queued {
            // C1: the picked run continues the asking run; the carrying run waits for nothing
            // (storage.md "다른 run 뒤에 시작하는 run", O5).
            crate::rules::carry_inputs(&mut queued.run, &asking.run)?;
            sqlx::query(
                "UPDATE st_runs SET request = ?, \
                 continues_run_id = ?, starts_after_run_id = NULL WHERE id = ?",
            )
            .bind(Json(&queued.run.request))
            .bind(asking.id)
            .bind(queued.id)
            .execute(&mut *self.conn)
            .await?;
            queued
        } else {
            let id = self.insert_carrying_run(&asking).await?;
            match self.run_by_id(id).await? {
                Some(made) => made,
                None => return Err(Error::store("the carrying run went missing").into()),
            }
        };
        sqlx::query(
            "UPDATE st_runs SET starts_after_run_id = ? WHERE scope_id = ? \
             AND starts_after_run_id = ? AND status = 'queued' AND id <> ?",
        )
        .bind(picked.id)
        .bind(self.scope.id)
        .bind(asking.id)
        .bind(picked.id)
        .execute(&mut *self.conn)
        .await?;
        // C4: while the asking run still runs (a sub-agent's last result came in before its
        // finish), the step stays with it, and its finish moves the plan to the reserved run.
        if let Some(key) = &asking.run.request.dispatch_id
            && asking.run.status != RunStatus::Running
        {
            let waits = self.step_waits(&asking.run.agent).await?;
            let active = &asking.run.run_id;
            super::dispatch::change(
                self,
                key,
                active,
                crate::dispatch::Change::Continue {
                    next: picked.run.run_id.clone(),
                    waits,
                },
            )
            .await?;
        }
        Ok(Some(picked.run.run_id))
    }

    /// A new queued run that carries the asking run on: its agent, requester and request, with
    /// client tools not given (C1: the engine resolves them when the run starts).
    async fn insert_carrying_run(&mut self, asking: &RunRow) -> Res<u64> {
        let run = RunRecord {
            run_id: RunId::generate(),
            status: RunStatus::Queued,
            finished_at: None,
            // A new run carries no handed-over mark (the insert does not write the column).
            lease_handed_over: false,
            request: stonetread_core::StoredRunRequest {
                client_tools: None,
                task_roots: std::collections::BTreeMap::new(),
                ..asking.run.request.clone()
            },
            ..asking.run.clone()
        };
        self.insert_run(
            &run,
            RunLinks {
                continues: Some(asking.id),
                ..RunLinks::default()
            },
        )
        .await
        .map(|(id, _)| id)
    }

    /// C3: a non-blocking reply goes to the asking run while it runs, then to its dispatch
    /// carrier if the step still owes one. Otherwise use a running or queued run of the
    /// same agent and requester, creating an ordinary reader if needed. The run whose
    /// finish is being written reads nothing more.
    pub(super) async fn pick_reader(
        &mut self,
        asking_id: u64,
        finishing: Option<u64>,
    ) -> Res<Option<RunId>> {
        let Some(asking) = self.run_by_id(asking_id).await? else {
            return Ok(None);
        };
        if asking.run.status == RunStatus::Running && Some(asking.id) != finishing {
            return Ok(Some(asking.run.run_id));
        }
        if let Some(key) = &asking.run.request.dispatch_id
            && let Some(plan) = super::dispatch::read(self, key).await?
            && let Some((first, current)) = plan.active_step_runs()
            // The scope lock serializes inserts. For an intermediate run, compare
            // auto-increment IDs within this dispatch, never timestamps or user keys.
            && (first == &asking.run.run_id || current == &asking.run.run_id
                || (first != current && self.run(first).await?.is_some_and(|row| asking.id >= row.id)))
        {
            if plan.ready_for(current) {
                return Ok(Some(current.clone()));
            }
            if self.agent_waits(&asking.run.agent).await? {
                let owner = if current == &asking.run.run_id {
                    asking_id
                } else {
                    self.run(current)
                        .await?
                        .ok_or_else(crate::dispatch::missing)?
                        .id
                };
                return self.pick_carrier(owner).await;
            }
            // C4: the run the step's last sub-agent result reserved while its run still ran.
            let reserved = self
                .runs_where("r.queued_dispatch = ?", &[key.as_str()])
                .await?
                .into_iter()
                .find(|row| row.run.continues.as_ref() == Some(current));
            if let Some(reserved) = reserved {
                return Ok(Some(reserved.run.run_id));
            }
        }
        let requester = rows::author_column(asking.run.requested_by.as_ref());
        let finishing = finishing.unwrap_or_default().to_string();
        let mut running = self
            .runs_where(
                "r.status = 'running' AND r.agent_key = ? AND r.requested_by = ? AND r.id <> ?",
                &[asking.run.agent.as_str(), &requester, &finishing],
            )
            .await?;
        if let Some(reader) = running.pop() {
            return Ok(Some(reader.run.run_id));
        }
        if let Some(queued) = self.queued_run_of(&asking.run.agent, &requester).await? {
            return Ok(Some(queued.run.run_id));
        }
        let mut asking = asking;
        asking.run.request.dispatch_id = None;
        let id = self.insert_carrying_run(&asking).await?;
        Ok(self.run_by_id(id).await?.map(|made| made.run.run_id))
    }

    // ---- stopping ----

    /// A partial answer has already queued a continuation. Only the final
    /// child without a continuation owes a delivery when cancelled.
    async fn waiting_child(&mut self, run: &RunRow) -> Res<bool> {
        if run.run.status != RunStatus::Interrupted || self.scope.parent_id.is_none() {
            return Ok(false);
        }
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM st_runs r WHERE r.id = ? \
               AND JSON_CONTAINS_PATH(r.request, 'one', '$.subagent_parent') \
               AND EXISTS(SELECT 1 FROM st_questions q WHERE q.run_id=r.id \
                          AND q.status='pending' AND q.blocking=1) \
               AND NOT EXISTS(SELECT 1 FROM st_runs c WHERE c.scope_id=r.scope_id \
                              AND c.continues_run_id=r.id))",
        )
        .bind(run.id)
        .fetch_one(&mut *self.conn)
        .await?)
    }

    /// X1 for one run: a running run gets `cancel_requested_at`, a queued run is cancelled, any
    /// other keeps its status; its pending questions are cancelled, and so are its calls and the
    /// calls of the blocking questions it closes that wait for a person, the client or a
    /// sub-agent, or were approved.
    pub(super) async fn cancel_run(
        &mut self,
        run: &RunRow,
        outcome: &mut CancelOutcome,
        news: &mut Vec<ThreadNews>,
    ) -> Res<()> {
        if let Some(id) = &run.run.request.dispatch_id {
            super::dispatch::change(self, id, &run.run.run_id, crate::dispatch::Change::Cancel)
                .await?;
        }
        let run_ref = RunRef::new(self.scope.key.clone(), run.run.run_id.clone());
        match run.run.status {
            RunStatus::Running => {
                sqlx::query(
                    "UPDATE st_runs SET cancel_requested_at = COALESCE(cancel_requested_at, ?) \
                     WHERE id = ?",
                )
                .bind(time::OffsetDateTime::from(self.now))
                .bind(run.id)
                .execute(&mut *self.conn)
                .await?;
                outcome.requested.push(run_ref);
            }
            status if status == RunStatus::Queued || self.waiting_child(run).await? => {
                sqlx::query(
                    "UPDATE st_runs SET status = 'cancelled', finished_at = ? WHERE id = ?",
                )
                .bind(time::OffsetDateTime::from(self.now))
                .bind(run.id)
                .execute(&mut *self.conn)
                .await?;
                // X1: a stopped child has no later finish to write the delivery for its parent.
                // The lean row read for this stop omits the request. Check its sub-agent
                // marker in storage: asynchronous team tasks also have a parent scope.
                if self.scope.parent_id.is_some() {
                    sqlx::query(
                        "INSERT INTO st_observer_outbox (run_id, observer, next_attempt_at, created_at) \
                         SELECT id, ?, ?, ? FROM st_runs WHERE id = ? \
                         AND JSON_CONTAINS_PATH(request, 'one', '$.subagent_parent')",
                    )
                    .bind(stonetread_core::store::SUBAGENT_OBSERVER)
                    .bind(time::OffsetDateTime::from(self.now))
                    .bind(time::OffsetDateTime::from(self.now))
                    .bind(run.id)
                    .execute(&mut *self.conn)
                    .await?;
                }
                outcome.cancelled.push(run_ref);
            }
            _ => {}
        }
        let run_id = run.id.to_string();
        let pending = self
            .questions_where("q.run_id = ? AND q.status = 'pending'", &[&run_id])
            .await?;
        let mut their_calls = Vec::new();
        for (id, question) in pending {
            news.push(ThreadNews::Closed {
                question: question.to_pending(),
                status: QuestionStatus::Cancelled,
            });
            sqlx::query("UPDATE st_questions SET status = 'cancelled' WHERE id = ?")
                .bind(id)
                .execute(&mut *self.conn)
                .await?;
            outcome.closed_questions.push(question.question_id.clone());
            if question.blocking
                && let Some(call) = question.tool_call_id
            {
                their_calls.push(call.to_string());
            }
        }
        let sql = waiting_calls(their_calls.len());
        let mut query = sqlx::query_scalar::<_, String>(AssertSqlSafe(sql))
            .bind(self.scope.id)
            .bind(run.id);
        let their_calls = text_parameters(their_calls);
        for call in &their_calls {
            query = query.bind(call.as_str());
        }
        let calls = query.fetch_all(&mut *self.conn).await?;
        for call in calls {
            sqlx::query(
                "UPDATE st_tool_calls SET status = 'cancelled', finished_at = ? \
                 WHERE scope_id = ? AND tool_call_key = ?",
            )
            .bind(time::OffsetDateTime::from(self.now))
            .bind(self.scope.id)
            .bind(call.as_str())
            .execute(&mut *self.conn)
            .await?;
            outcome.cancelled_calls.push(call.into());
        }
        Ok(())
    }

    // ---- tool calls ----

    /// F1: the calls a stopped finish's dropped questions named, those that wait (`pending`
    /// or `unknown`), become `cancelled`.
    pub(super) async fn cancel_waiting_calls(
        &mut self,
        calls: &[stonetread_core::ToolCallId],
    ) -> Res<()> {
        for call in calls {
            sqlx::query(
                "UPDATE st_tool_calls SET status = 'cancelled', finished_at = ? \
                 WHERE scope_id = ? AND tool_call_key = ? AND status IN ('pending', 'unknown')",
            )
            .bind(time::OffsetDateTime::from(self.now))
            .bind(self.scope.id)
            .bind(call.as_str())
            .execute(&mut *self.conn)
            .await?;
        }
        Ok(())
    }

    /// Read the originating call, which can predate the run asking a retry.
    pub(super) async fn tool_call(
        &mut self,
        id: &stonetread_core::ToolCallId,
    ) -> Res<Option<stonetread_core::ToolCallRecord>> {
        let sql = format!(
            "SELECT {} FROM st_tool_calls c JOIN st_execution_scopes t ON t.id = c.scope_id \
             WHERE c.scope_id = ? AND c.tool_call_key = ?",
            rows::CALL_COLUMNS
        );
        let data = sqlx::query(AssertSqlSafe(sql))
            .bind(self.scope.id)
            .bind(id.as_str())
            .fetch_optional(&mut *self.conn)
            .await?;
        data.as_ref().map(rows::tool_call).transpose()
    }

    /// S5, S6, S7 for one update, written by the run `writer`. Whether the call was changed.
    pub(super) async fn update_call(
        &mut self,
        writer: &RunRow,
        update: ToolCallUpdate,
    ) -> Res<bool> {
        let current: Option<(String, Option<u64>,bool)> = sqlx::query_as(
            "SELECT status, result_seq, account IS NULL AND account_owner IS NULL AND tool_target IS NULL FROM st_tool_calls WHERE scope_id = ? AND tool_call_key = ?",
        )
        .bind(self.scope.id)
        .bind(update.tool_call_id.as_str())
        .fetch_optional(&mut *self.conn)
        .await?;
        let Some((status, result_seq, unbound)) = current else {
            return Ok(false);
        };
        if !update
            .expect
            .iter()
            .any(|expected| expected.as_str() == status)
        {
            return Ok(false);
        }
        let mut new_result = None;
        if result_seq.is_none()
            && let Some(result) = update.result
        {
            // S5: the result of a call without one needs an id the thread does not have yet.
            if self.message_seq(&result).await?.is_some() {
                return Err(Error::invalid_argument(format!(
                    "the result of `{}` has id `{}`, which the thread already has",
                    update.tool_call_id, result.id
                ))
                .into());
            }
            new_result = self
                .store_message(result, Some(writer))
                .await?
                .map(|stored| stored.seq);
        }
        sqlx::query(
            "UPDATE st_tool_calls SET status = ?, error = COALESCE(?, error), \
             account = IF(?, ?, account), account_owner = IF(?, ?, account_owner), tool_target=IF(?, ?, tool_target), allowed_by = COALESCE(allowed_by, ?), \
             result_seq = COALESCE(result_seq, ?), \
             finished_at = IF(?, ?, finished_at) WHERE scope_id = ? AND tool_call_key = ?",
        )
        .bind(update.status.as_str())
        .bind(update.error)
        .bind(unbound).bind(update.account)
        .bind(unbound).bind(update.account_owner.as_ref().map(stonetread_core::Author::id))
        .bind(unbound).bind(update.target.as_ref().map(stonetread_core::ToolTarget::as_str))
        .bind(update.allowed_by.map(stonetread_core::AllowedBy::as_str))
        .bind(new_result)
        .bind(
            update.status.is_final()
                && !(status == "denied"
                    && update.status == stonetread_core::ToolCallStatus::Denied),
        )
        .bind(time::OffsetDateTime::from(self.now))
        .bind(self.scope.id)
        .bind(update.tool_call_id.as_str())
        .execute(&mut *self.conn)
        .await?;
        Ok(true)
    }
}

/// K4 needs the same fields from a previously committed row and one already
/// prepared earlier in the current batch.
struct PriorMessage {
    seq: u64,
    role: String,
    owner: Option<u64>,
    visible: bool,
    parts: Vec<stonetread_core::ContentPart>,
    deliverables: Vec<stonetread_core::FileRef>,
}

/// The BIGINT ids a new run row points at.
#[derive(Default, Clone, Copy)]
pub(super) struct RunLinks {
    pub(super) continues: Option<u64>,
    pub(super) starts_after: Option<u64>,
    pub(super) merged_into: Option<u64>,
}

impl From<sqlx::Error> for Failure {
    fn from(error: sqlx::Error) -> Self {
        Self::Db(error)
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self::Contract(error)
    }
}

/// What became of one message of a batch (K4): stored now, or already in the thread (or earlier
/// in the batch) under this sequence number.
pub(super) enum Kept {
    Stored(Box<StoredMessage>),
    Had(u64),
}

impl Kept {
    pub(super) fn stored(self) -> Option<StoredMessage> {
        match self {
            Self::Stored(stored) => Some(*stored),
            Self::Had(_) => None,
        }
    }

    pub(super) fn seq(&self) -> u64 {
        match self {
            Self::Stored(stored) => stored.seq,
            Self::Had(seq) => *seq,
        }
    }
}

/// The most JSON one insert of messages carries: far under the server's 64 MB packet (a
/// message is at most 16 MiB, so an insert holds at least one).
const MESSAGE_BUDGET: usize = 16 * 1024 * 1024;

/// Rows cut into inserts of at most [`MESSAGE_BUDGET`] of JSON each; a row larger than the
/// budget is an insert of its own.
fn budgeted(rows: Vec<serde_json::Value>) -> Vec<Vec<serde_json::Value>> {
    let mut chunks = Vec::new();
    let mut chunk = Vec::new();
    let mut size = 0;
    for row in rows {
        let len = row.to_string().len();
        if !chunk.is_empty() && size + len > MESSAGE_BUDGET {
            chunks.push(std::mem::take(&mut chunk));
            size = 0;
        }
        size += len;
        chunk.push(row);
    }
    chunks.push(chunk);
    chunks
}

#[cfg(test)]
mod tests {
    /// A stop's read of waiting calls uses `ix_tool_calls_status`. The
    /// nonblocking answer reader still relies on `ix_questions_unread`.
    #[cfg_attr(
        not(stonetread_test_mysql),
        ignore = "requires STONETREAD_TEST_MYSQL_URL"
    )]
    #[tokio::test]
    async fn the_status_reads_use_the_indexes_that_serve_them() {
        use sqlx::{Executor, Row};
        let Some(database) = crate::testing::TestDatabase::create("st_unit").await else {
            return;
        };
        let pool = sqlx::MySqlPool::connect(&database.url()).await.unwrap();
        pool.execute(
            "SET SESSION cte_max_recursion_depth = 100000; \
             INSERT INTO st_execution_scopes (scope_key, created_at) WITH RECURSIVE n(i) AS \
             (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 100) \
             SELECT CONCAT('t-', i), UTC_TIMESTAMP(6) FROM n; \
             INSERT INTO st_runs (scope_id, run_key, agent_key, requested_by, status, request, \
             created_at) SELECT t.id, CONCAT('r-', k.k), 'a', 'user:kim', 'succeeded', '{}', \
             UTC_TIMESTAMP(6) FROM st_execution_scopes t JOIN (SELECT 1 k UNION SELECT 2 UNION SELECT 3 \
             UNION SELECT 4) k; \
             INSERT INTO st_messages (scope_id, seq, message_key, run_id, role, body, created_at) \
             SELECT r.scope_id, (r.id - 1) % 4 * 20 + m.m, CONCAT('m-', r.id, '-', m.m), r.id, \
             'assistant', '{}', UTC_TIMESTAMP(6) FROM st_runs r JOIN (WITH RECURSIVE n(m) AS \
             (SELECT 1 UNION ALL SELECT m + 1 FROM n WHERE m < 20) SELECT m FROM n) m; \
             INSERT INTO st_tool_calls (scope_id, message_seq, ordinal, tool_call_key, run_id, \
             name, arguments, status) SELECT scope_id, seq, 0, CONCAT('call-', seq), run_id, \
             'x', '{}', IF(seq % 37 = 0, 'awaiting_approval', 'succeeded') FROM st_messages; \
             INSERT INTO st_questions (question_key, scope_id, run_id, agent_key, kind, status, \
             blocking, body) SELECT CONCAT('q-', seq), scope_id, run_id, 'a', 'approval', \
             IF(seq % 41 = 0, 'pending', 'answered'), seq % 2, '{}' FROM st_messages; \
             ANALYZE TABLE st_execution_scopes, st_runs, st_messages, st_tool_calls, st_questions",
        )
        .await
        .unwrap();
        let key_of = async |sql: String, binds: &[&str], table: &str| {
            let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
                "EXPLAIN FORMAT=TRADITIONAL {sql}"
            )));
            for bind in binds {
                query = query.bind(*bind);
            }
            query
                .fetch_all(&pool)
                .await
                .unwrap()
                .into_iter()
                .find(|plan| plan.try_get::<String, _>("table").ok().as_deref() == Some(table))
                .and_then(|plan| plan.try_get::<Option<String>, _>("key").unwrap())
        };
        assert_eq!(
            key_of(
                super::waiting_calls(2),
                &["7", "25", "call-3", "call-4"],
                "c"
            )
            .await
            .as_deref(),
            Some("ix_tool_calls_status")
        );
        let unread = "q.agent_key = ? AND q.blocking = 0 AND q.status = 'answered' \
             AND q.read_by_run_id IS NULL";
        let open = "q.status = 'pending' AND q.blocking = 1 \
             AND q.kind IN ('approval', 'input', 'retry')";
        for condition in [unread, open] {
            let binds: &[&str] = if condition == unread {
                &["7", "a"]
            } else {
                &["7"]
            };
            assert_eq!(
                key_of(super::questions_where(condition), binds, "q")
                    .await
                    .as_deref(),
                Some("ix_questions_scope"),
                "{condition}"
            );
        }
        pool.close().await;
    }

    /// F10: a question by its key is read by `uq_questions_key`, one row; the pending counts
    /// by `ix_questions_pending`, not by the thread's whole list.
    #[cfg_attr(
        not(stonetread_test_mysql),
        ignore = "requires STONETREAD_TEST_MYSQL_URL"
    )]
    #[tokio::test]
    async fn question_lookups_read_by_their_keys() {
        use sqlx::{Executor, Row};
        let Some(database) = crate::testing::TestDatabase::create("st_unit").await else {
            return;
        };
        let pool = sqlx::MySqlPool::connect(&database.url()).await.unwrap();
        pool.execute(
            "SET SESSION cte_max_recursion_depth = 5000; \
             INSERT INTO st_execution_scopes (scope_key, created_at) VALUES ('t-1', UTC_TIMESTAMP(6)); \
             INSERT INTO st_runs (scope_id, run_key, agent_key, requested_by, status, request, \
             created_at) VALUES (1, 'r-1', 'a', 'user:kim', 'succeeded', '{}', UTC_TIMESTAMP(6)); \
             INSERT INTO st_questions (question_key, scope_id, run_id, agent_key, kind, status, \
             blocking, body) WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n \
             WHERE i < 400) SELECT CONCAT('q-', i), 1, 1, 'a', 'approval', \
             IF(i % 50 = 0, 'pending', 'answered'), 1, '{}' FROM n; \
             ANALYZE TABLE st_execution_scopes, st_runs, st_questions",
        )
        .await
        .unwrap();
        let explain = async |sql: &str, binds: &[&str]| {
            let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
                "EXPLAIN FORMAT=TRADITIONAL {sql}"
            )));
            for bind in binds {
                query = query.bind(*bind);
            }
            query
                .fetch_all(&pool)
                .await
                .unwrap()
                .into_iter()
                .filter(|plan| {
                    plan.try_get::<Option<String>, _>("table")
                        .ok()
                        .flatten()
                        .is_some_and(|table| table == "q" || table == "st_questions")
                })
                .map(|plan| plan.try_get::<Option<String>, _>("key").unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            explain(&super::question_by_key(), &["1", "q-7"]).await,
            [Some("uq_questions_key".to_owned())]
        );
        assert_eq!(
            explain(super::INTERRUPT_COUNT, &["1"]).await,
            [Some("ix_questions_pending".to_owned())]
        );
        assert_eq!(
            explain(super::AGENT_WAITS, &["1", "a"]).await,
            [Some("ix_questions_pending".to_owned())]
        );
        pool.close().await;
    }

    /// F5: a list of any length is sent at a power-of-two length, its last value repeated,
    /// so lists make a few statement texts; an empty list stays empty.
    #[test]
    fn lists_are_sent_padded_to_powers_of_two() {
        use super::{marks, padded};
        assert_eq!(marks(0), "");
        assert_eq!(marks(1), "?");
        assert_eq!(marks(3), "?, ?, ?, ?");
        assert_eq!(marks(3), marks(4));
        assert_eq!(marks(5), marks(8));
        assert_ne!(marks(8), marks(9));
        assert_eq!(padded(vec![1, 2, 3]), [1, 2, 3, 3]);
        assert_eq!(padded(vec![1, 2, 3, 4, 5]), [1, 2, 3, 4, 5, 5, 5, 5]);
        assert_eq!(padded(Vec::<u8>::new()), Vec::<u8>::new());
        let texts: std::collections::HashSet<String> = (1..=1000).map(marks).collect();
        assert_eq!(texts.len(), 11);
    }

    use sqlx::{Executor, MySqlConnection};

    use crate::testing::TestDatabase;

    /// A connection with the store's session, its lock wait cut to 1 s, in a transaction that
    /// holds `thread`'s row, as every write of the store begins.
    async fn holding(database: &TestDatabase, thread: u64) -> MySqlConnection {
        use sqlx::Connection;
        let mut conn = MySqlConnection::connect(&database.url()).await.unwrap();
        conn.execute(super::super::SESSION).await.unwrap();
        conn.execute("SET SESSION innodb_lock_wait_timeout = 1")
            .await
            .unwrap();
        conn.execute("START TRANSACTION").await.unwrap();
        sqlx::query("SELECT id FROM st_execution_scopes WHERE id = ? FOR UPDATE")
            .bind(thread)
            .fetch_one(&mut conn)
            .await
            .unwrap();
        conn
    }

    async fn run(conn: &mut MySqlConnection, statement: &str) {
        conn.execute(sqlx::AssertSqlSafe(statement.to_owned()))
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }

    /// S-1: the review's three sequences, with the store's statements and session
    /// (`READ COMMITTED`, reads of child rows not locking): what one thread's open write holds
    /// never makes another thread's write wait, and two threads never deadlock.
    #[cfg_attr(
        not(stonetread_test_mysql),
        ignore = "requires STONETREAD_TEST_MYSQL_URL"
    )]
    #[tokio::test]
    async fn one_threads_write_never_waits_for_another_threads() {
        let Some(database) = TestDatabase::create("st_unit").await else {
            return;
        };
        let mut setup = {
            use sqlx::Connection;
            MySqlConnection::connect(&database.url()).await.unwrap()
        };
        run(
            &mut setup,
            "INSERT INTO st_execution_scopes (scope_key, created_at) VALUES \
             ('t-1', UTC_TIMESTAMP(6)), ('t-2', UTC_TIMESTAMP(6)), ('t-3', UTC_TIMESTAMP(6)), \
             ('t-4', UTC_TIMESTAMP(6)), ('t-5', UTC_TIMESTAMP(6))",
        )
        .await;
        run(
            &mut setup,
            "INSERT INTO st_runs (scope_id, run_key, agent_key, requested_by, status, request, \
             created_at) SELECT id, 'r-1', 'agent', 'user:1', 'succeeded', '{}', \
             UTC_TIMESTAMP(6) FROM st_execution_scopes",
        )
        .await;
        run(
            &mut setup,
            "INSERT INTO st_questions (question_key, scope_id, run_id, agent_key, kind, \
             blocking, status, body, created_at) VALUES \
             ('k-1', 1, 1, 'agent', 'approval', 1, 'pending', '{}', UTC_TIMESTAMP(6)), \
             ('nb-4', 4, 4, 'agent', 'input', 0, 'answered', '{}', UTC_TIMESTAMP(6)), \
             ('nb-5', 5, 5, 'agent', 'input', 0, 'answered', '{}', UTC_TIMESTAMP(6))",
        )
        .await;
        run(
            &mut setup,
            "INSERT INTO st_events (scope_id, seq, event_type, payload, created_at) \
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 10) \
             SELECT t, i, 'CUSTOM', '{}', UTC_TIMESTAMP(6) FROM n \
             JOIN (SELECT 2 AS t UNION SELECT 3) threads",
        )
        .await;

        // 1. Two threads each add a question whose key falls past their last one.
        let mut first = holding(&database, 1).await;
        run(
            &mut first,
            "SELECT q.id FROM st_questions q WHERE q.scope_id = 1 AND q.question_key = 'k-9'",
        )
        .await;
        let mut second = holding(&database, 2).await;
        run(
            &mut second,
            "SELECT q.id FROM st_questions q WHERE q.scope_id = 2 AND q.question_key = 'k-5'",
        )
        .await;
        run(
            &mut second,
            "INSERT INTO st_questions (question_key, scope_id, run_id, agent_key, kind, body, \
             created_at) VALUES ('k-5', 2, 2, 'agent', 'approval', '{}', UTC_TIMESTAMP(6))",
        )
        .await;
        run(
            &mut first,
            "INSERT INTO st_questions (question_key, scope_id, run_id, agent_key, kind, body, \
             created_at) VALUES ('k-9', 1, 1, 'agent', 'approval', '{}', UTC_TIMESTAMP(6))",
        )
        .await;
        run(&mut second, "ROLLBACK").await;
        run(&mut first, "ROLLBACK").await;

        // 2. A step's read of unread answers in thread 4 against the same in thread 5.
        let unread = |thread: u64| {
            format!(
                "SELECT q.id FROM st_questions q WHERE q.scope_id = {thread} \
                 AND q.agent_key = 'agent' AND q.blocking = 0 AND q.status = 'answered' \
                 AND q.read_by_run_id IS NULL AND EXISTS (SELECT 1 FROM st_runs a \
                 WHERE a.id = q.run_id AND a.requested_by = 'user:1') ORDER BY q.id"
            )
        };
        let mut first = holding(&database, 4).await;
        run(&mut first, &unread(4)).await;
        let mut second = holding(&database, 5).await;
        run(&mut second, &unread(5)).await;
        run(
            &mut second,
            "UPDATE st_questions SET read_by_run_id = 5 WHERE scope_id = 5 \
             AND question_key = 'nb-5'",
        )
        .await;
        run(&mut second, "ROLLBACK").await;
        run(&mut first, "ROLLBACK").await;

        // 3. A prune of thread 3 against an append of thread 2, the thread below it.
        let mut first = holding(&database, 3).await;
        run(
            &mut first,
            "DELETE FROM st_events WHERE scope_id = 3 AND seq > 0 AND seq <= 10",
        )
        .await;
        let mut second = holding(&database, 2).await;
        run(
            &mut second,
            "INSERT INTO st_events (scope_id, seq, event_type, payload, created_at) \
             VALUES (2, 11, 'CUSTOM', '{}', UTC_TIMESTAMP(6))",
        )
        .await;
        run(&mut second, "ROLLBACK").await;
        run(&mut first, "ROLLBACK").await;
    }
}
