//! One method's transaction, and the rules several methods share: storing messages and events
//! with their sequence numbers, telling news through the plan, the client tool clock, picking
//! the run that carries on, stopping a run, changing a call.
//!
//! A transaction that writes for a thread takes the thread row (`FOR UPDATE`) before any other
//! lock, as every writer of that thread's rows does, so what it reads of the thread stays as
//! read until it commits (storage.md "순번은 트랜잭션 안에서 DB가 준다", review.md 4 item 1), and
//! no two transactions wait for each other's locks in a cycle: thread row, then run rows.

use std::fmt::Write as _;
use std::time::Duration;

use chrono::{DateTime, Utc};
use sqlx::mysql::MySqlRow;
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, MySql, Row, Transaction};
use stonetread_core::{
    AgentKey, CancelOutcome, Error, EventDraft, EventPlan, EventRange, Interrupt, Message,
    QuestionRecord, QuestionStatus, RunId, RunRecord, RunRef, RunStatus, StoredMessage, ThreadId,
    ThreadMoment, ThreadNews, ToolCallUpdate,
};

use super::rows::{self, QUESTION_COLUMNS, RUN_COLUMNS, RunRow};
use super::{Failure, MysqlStore, Res};

/// `d` in microseconds, for `INTERVAL ? MICROSECOND`.
pub(super) fn micros(d: Duration) -> i64 {
    i64::try_from(d.as_micros()).unwrap_or(i64::MAX)
}

/// `now + d`, or the end of time.
pub(super) fn later(now: DateTime<Utc>, d: Duration) -> DateTime<Utc> {
    chrono::TimeDelta::from_std(d)
        .ok()
        .and_then(|d| now.checked_add_signed(d))
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
}

/// `now - d`, or the start of time.
pub(super) fn earlier(now: DateTime<Utc>, d: Duration) -> DateTime<Utc> {
    chrono::TimeDelta::from_std(d)
        .ok()
        .and_then(|d| now.checked_sub_signed(d))
        .unwrap_or(DateTime::<Utc>::MIN_UTC)
}

/// `?, ?, ?` for `n` values.
pub(super) fn marks(n: usize) -> String {
    let mut out = String::new();
    for i in 0..n {
        if i > 0 {
            out.push_str(", ");
        }
        out.push('?');
    }
    out
}

/// The thread row as a transaction holds it.
pub(super) struct ThreadRow {
    pub(super) id: u64,
    pub(super) key: ThreadId,
    pub(super) last_message_seq: u64,
    pub(super) last_event_seq: u64,
    pub(super) running_run_id: Option<u64>,
    pub(super) archived: bool,
    pub(super) deleted: bool,
}

/// One method's transaction on one thread.
///
/// It must be ended with [`finish`](Self::finish) or [`abandon`](Self::abandon), never dropped:
/// a dropped sqlx `Transaction` only queues its `ROLLBACK` for the connection's next use, so
/// its locks stay held until then, and every other writer of the thread waits (in 2b this made
/// twenty tests time out, and `DROP DATABASE` wait on their metadata locks).
pub(super) struct Tx {
    pub(super) conn: Transaction<'static, MySql>,
    /// The store's clock, read once when the transaction began.
    pub(super) now: DateTime<Utc>,
    pub(super) thread: ThreadRow,
}

fn thread_row(row: &MySqlRow) -> Res<ThreadRow> {
    Ok(ThreadRow {
        id: row.try_get("id")?,
        key: row.try_get::<String, _>("thread_key")?.into(),
        last_message_seq: row.try_get("last_message_seq")?,
        last_event_seq: row.try_get("last_event_seq")?,
        running_run_id: row.try_get("running_run_id")?,
        archived: row
            .try_get::<Option<DateTime<Utc>>, _>("archived_at")?
            .is_some(),
        deleted: row
            .try_get::<Option<DateTime<Utc>>, _>("deleted_at")?
            .is_some(),
    })
}

const LOCK_THREAD: &str = "SELECT id, thread_key, last_message_seq, last_event_seq, running_run_id, \
     archived_at, deleted_at FROM st_threads WHERE thread_key = ? FOR UPDATE";

/// The store's clock read in a transaction: the database's UTC time plus the offset (T1, T2).
pub(super) async fn clock(
    conn: &mut Transaction<'static, MySql>,
    offset: i64,
) -> Res<DateTime<Utc>> {
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND")
        .bind(offset)
        .fetch_one(&mut **conn)
        .await?;
    Ok(now)
}

impl Tx {
    /// Begins a transaction that holds the thread's row, or `None` when the thread does not
    /// exist.
    pub(super) async fn thread(store: &MysqlStore, thread_id: &ThreadId) -> Res<Option<Self>> {
        let conn = store.pool.begin().await?;
        Self::thread_in(store, conn, thread_id).await
    }

    /// As [`thread`](Self::thread), in a transaction that has taken no lock yet.
    pub(super) async fn thread_in(
        store: &MysqlStore,
        mut conn: Transaction<'static, MySql>,
        thread_id: &ThreadId,
    ) -> Res<Option<Self>> {
        let found = sqlx::query(LOCK_THREAD)
            .bind(thread_id.as_str())
            .fetch_optional(&mut *conn)
            .await?;
        let Some(found) = found else {
            // The lookup locked the gap where the row would be.
            conn.rollback().await?;
            return Ok(None);
        };
        let thread = thread_row(&found)?;
        // Read after the lock: every later plain read sees what the thread's last writer
        // committed.
        let now = clock(&mut conn, store.clock.micros()).await?;
        store.remember_thread(&thread.key, thread.id);
        Ok(Some(Self { conn, now, thread }))
    }

    /// As [`thread`](Self::thread), making the thread when it does not exist (K1). The new row
    /// is part of the transaction: if the method fails, there is no thread.
    pub(super) async fn thread_or_new(store: &MysqlStore, thread_id: &ThreadId) -> Res<Self> {
        let mut conn = store.pool.begin().await?;
        let mut found = sqlx::query(LOCK_THREAD)
            .bind(thread_id.as_str())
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
                "INSERT INTO st_threads (thread_key, created_at) \
                 VALUES (?, UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND) \
                 ON DUPLICATE KEY UPDATE id = id",
            )
            .bind(thread_id.as_str())
            .bind(store.clock.micros())
            .execute(&mut *conn)
            .await?;
            found = sqlx::query(LOCK_THREAD)
                .bind(thread_id.as_str())
                .fetch_optional(&mut *conn)
                .await?;
        }
        let Some(found) = found else {
            return Err(Error::store(format!("thread `{thread_id}` could not be made")).into());
        };
        let thread = thread_row(&found)?;
        let now = clock(&mut conn, store.clock.micros()).await?;
        store.remember_thread(&thread.key, thread.id);
        Ok(Self { conn, now, thread })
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
        if self.thread.deleted {
            return Err(Error::new(
                stonetread_core::ErrorCode::ThreadDeleted,
                format!("thread `{}` is deleted", self.thread.key),
            )
            .into());
        }
        if self.thread.archived {
            return Err(Error::new(
                stonetread_core::ErrorCode::ThreadArchived,
                format!(
                    "thread `{}` is archived: no run starts in it",
                    self.thread.key
                ),
            )
            .into());
        }
        Ok(())
    }

    // ---- runs ----

    /// A run of this thread by its key, its row held.
    pub(super) async fn run(&mut self, run_id: &RunId) -> Res<Option<RunRow>> {
        let sql = format!(
            "SELECT {RUN_COLUMNS} FROM st_runs r JOIN st_threads t ON t.id = r.thread_id \
             WHERE r.thread_id = ? AND r.run_key = ?"
        );
        let found = sqlx::query(AssertSqlSafe(sql))
            .bind(self.thread.id)
            .bind(run_id.as_str())
            .fetch_optional(&mut *self.conn)
            .await?;
        found.as_ref().map(rows::run_row).transpose()
    }

    /// A run of this thread by its row id.
    pub(super) async fn run_by_id(&mut self, id: u64) -> Res<Option<RunRow>> {
        let sql = format!(
            "SELECT {RUN_COLUMNS} FROM st_runs r JOIN st_threads t ON t.id = r.thread_id \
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
            "SELECT {RUN_COLUMNS} FROM st_runs r FORCE INDEX (ix_runs_thread) JOIN st_threads t ON t.id = r.thread_id \
             WHERE r.thread_id = ? AND ({condition}) ORDER BY r.id"
        );
        let mut query = sqlx::query(AssertSqlSafe(sql)).bind(self.thread.id);
        for bind in binds {
            query = query.bind(*bind);
        }
        let found = query.fetch_all(&mut *self.conn).await?;
        found.iter().map(rows::run_row).collect()
    }

    /// The queued run of this agent and requester (`uq_runs_one_queued`).
    pub(super) async fn queued_run_of(
        &mut self,
        agent: &AgentKey,
        requested_by: &str,
    ) -> Res<Option<RunRow>> {
        let mut found = self
            .runs_where(
                "r.status = 'queued' AND r.agent_key = ? AND r.requested_by = ?",
                &[agent.as_str(), requested_by],
            )
            .await?;
        Ok(found.pop())
    }

    pub(super) async fn insert_run(&mut self, run: &RunRecord, ids: RunLinks) -> Res<u64> {
        let done = sqlx::query(
            "INSERT INTO st_runs (thread_id, run_key, agent_key, continues_run_id, \
             starts_after_run_id, status, merged_into_run_id, requested_by, request, created_at, \
             finished_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(self.thread.id)
        .bind(run.run_id.as_str())
        .bind(run.agent.as_str())
        .bind(ids.continues)
        .bind(ids.starts_after)
        .bind(run.status.as_str())
        .bind(ids.merged_into)
        .bind(rows::author_column(run.requested_by.as_ref()))
        .bind(Json(&run.request))
        .bind(self.now)
        .bind(run.finished_at)
        .execute(&mut *self.conn)
        .await?;
        Ok(done.last_insert_id())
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
        let mut stored = Vec::new();
        for message in messages {
            if let Some(kept) = self.store_message(message, run).await? {
                stored.push(kept);
            }
        }
        Ok(stored)
    }

    /// One message, unless its key is already in the thread.
    pub(super) async fn store_message(
        &mut self,
        mut message: Message,
        run: Option<&RunRow>,
    ) -> Res<Option<StoredMessage>> {
        if self.message_seq(&message).await?.is_some() {
            return Ok(None);
        }
        message.tool_calls.clear();
        let seq = self.thread.last_message_seq + 1;
        let for_agent = message
            .for_agent
            .as_ref()
            .map_or("", |agent| agent.as_str())
            .to_owned();
        sqlx::query(
            "INSERT INTO st_messages (thread_id, seq, message_key, run_id, role, author, \
             in_context, visible, for_agent_key, body, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(self.thread.id)
        .bind(seq)
        .bind(message.id.as_str())
        .bind(run.map(|run| run.id))
        .bind(message.role.as_str())
        .bind(message.author.as_ref().map(|author| author.id().to_owned()))
        .bind(message.in_context)
        .bind(message.visible)
        .bind(for_agent)
        .bind(Json(&message))
        .bind(self.now)
        .execute(&mut *self.conn)
        .await?;
        sqlx::query("UPDATE st_threads SET last_message_seq = ? WHERE id = ?")
            .bind(seq)
            .bind(self.thread.id)
            .execute(&mut *self.conn)
            .await?;
        self.thread.last_message_seq = seq;
        Ok(Some(StoredMessage {
            seq,
            run_id: run.map(|run| run.run.run_id.clone()),
            created_at: self.now,
            message,
        }))
    }

    /// The sequence number of the message with this message's key (`uq_messages_key`).
    pub(super) async fn message_seq(&mut self, message: &Message) -> Res<Option<u64>> {
        let for_agent = message
            .for_agent
            .as_ref()
            .map_or("", |agent| agent.as_str());
        let seq: Option<u64> = sqlx::query_scalar(
            "SELECT seq FROM st_messages WHERE thread_id = ? AND for_agent_key = ? AND message_key = ?",
        )
        .bind(self.thread.id)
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
        let first_seq = self.thread.last_event_seq + 1;
        let mut sql = String::from(
            "INSERT INTO st_events (thread_id, seq, run_id, event_type, payload, created_at) VALUES ",
        );
        for i in 0..drafts.len() {
            if i > 0 {
                sql.push_str(", ");
            }
            sql.push_str("(?, ?, ?, ?, ?, ?)");
        }
        let mut query = sqlx::query(AssertSqlSafe(sql));
        let mut seq = first_seq;
        for draft in &drafts {
            query = query
                .bind(self.thread.id)
                .bind(seq)
                .bind(run_id)
                .bind(draft.event_type.as_str())
                .bind(Json(&draft.payload))
                .bind(self.now);
            seq += 1;
        }
        query.execute(&mut *self.conn).await?;
        let last_seq = seq - 1;
        sqlx::query(
            "UPDATE st_threads SET last_event_seq = ?, \
             oldest_event_at = COALESCE(oldest_event_at, ?) WHERE id = ?",
        )
        .bind(last_seq)
        .bind(self.now)
        .bind(self.thread.id)
        .execute(&mut *self.conn)
        .await?;
        self.thread.last_event_seq = last_seq;
        Ok(Some(EventRange {
            first_seq,
            last_seq,
        }))
    }

    /// The key of the run in progress.
    pub(super) async fn running_run_key(&mut self) -> Res<Option<RunId>> {
        match self.thread.running_run_id {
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
            thread_id: self.thread.key.clone(),
            running_run: self.running_run_key().await?,
            open_interrupts: self.open_interrupts().await?,
            news,
            finished_status: None,
        };
        let drafts = plan(&moment);
        self.append_events(self.thread.running_run_id, drafts)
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
        let sql = format!(
            "SELECT {QUESTION_COLUMNS} FROM st_questions q FORCE INDEX (ix_questions_thread) JOIN st_threads t ON t.id = q.thread_id \
             WHERE q.thread_id = ? AND ({condition}) ORDER BY q.id"
        );
        let mut query = sqlx::query(AssertSqlSafe(sql)).bind(self.thread.id);
        for bind in binds {
            query = query.bind(*bind);
        }
        let found = query.fetch_all(&mut *self.conn).await?;
        found
            .iter()
            .map(|row| Ok((row.try_get::<u64, _>("id")?, rows::question(row)?)))
            .collect()
    }

    pub(super) async fn question(
        &mut self,
        question_id: &str,
    ) -> Res<Option<(u64, QuestionRecord)>> {
        Ok(self
            .questions_where("q.question_key = ?", &[question_id])
            .await?
            .pop())
    }

    /// Pending blocking approvals, inputs and retries: the thread's open interrupts.
    pub(super) async fn open_interrupts(&mut self) -> Res<Vec<Interrupt>> {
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
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM st_questions WHERE thread_id = ? AND status = 'pending' \
             AND blocking = 1 AND kind IN ('approval', 'input', 'retry')",
        )
        .bind(self.thread.id)
        .fetch_one(&mut *self.conn)
        .await?;
        Ok(u64::try_from(count).unwrap_or_default())
    }

    /// The agent has a pending blocking question in the thread (O3).
    pub(super) async fn agent_waits(&mut self, agent: &AgentKey) -> Res<bool> {
        let waits: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM st_questions WHERE thread_id = ? AND status = 'pending' \
             AND blocking = 1 AND agent_key = ?)",
        )
        .bind(self.thread.id)
        .bind(agent.as_str())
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
            "UPDATE st_questions SET expires_at = ? WHERE thread_id = ? AND status = 'pending' \
             AND kind = 'client_tool'",
        )
        .bind(later(self.now, timeout))
        .bind(self.thread.id)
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
        let requester = rows::author_column(asking.run.requested_by.as_ref());
        let picked = if let Some(queued) = self.queued_run_of(&asking.run.agent, &requester).await?
        {
            // C1: the picked run continues the asking run, unless it already continues a run
            // whose own step is still owed (O3 keeps two such steps of one agent from arising).
            let keeps = match &queued.run.continues {
                Some(continued) => super::sweeps::has_owed_step(self, continued).await?,
                None => false,
            };
            // storage.md "다른 run 뒤에 시작하는 run": the carrying run waits for nothing (O5).
            sqlx::query(
                "UPDATE st_runs SET continues_run_id = IF(?, continues_run_id, ?), \
                 starts_after_run_id = NULL WHERE id = ?",
            )
            .bind(keeps)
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
            "UPDATE st_runs SET starts_after_run_id = ? WHERE thread_id = ? \
             AND starts_after_run_id = ? AND status = 'queued' AND id <> ?",
        )
        .bind(picked.id)
        .bind(self.thread.id)
        .bind(asking.id)
        .bind(picked.id)
        .execute(&mut *self.conn)
        .await?;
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
    }

    /// C3: the run that reads an answer to a question that did not wait: the asking run if it
    /// still runs; else the agent's running run of the asking run's requester; else its queued
    /// run for that requester; else a new queued run that carries the asking run on.
    /// `finishing`: a run whose finish is being written reads nothing more.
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
        let id = self.insert_carrying_run(&asking).await?;
        Ok(self.run_by_id(id).await?.map(|made| made.run.run_id))
    }

    // ---- stopping ----

    /// X1 for one run: a running run gets `cancel_requested_at`, a queued run is cancelled, any
    /// other keeps its status; its pending questions are cancelled, and so are its calls and the
    /// calls of the blocking questions it closes that wait for a person or the client, or were
    /// approved.
    pub(super) async fn cancel_run(
        &mut self,
        run: &RunRow,
        outcome: &mut CancelOutcome,
        news: &mut Vec<ThreadNews>,
    ) -> Res<()> {
        let run_ref = RunRef::new(self.thread.key.clone(), run.run.run_id.clone());
        match run.run.status {
            RunStatus::Running => {
                sqlx::query(
                    "UPDATE st_runs SET cancel_requested_at = COALESCE(cancel_requested_at, ?) \
                     WHERE id = ?",
                )
                .bind(self.now)
                .bind(run.id)
                .execute(&mut *self.conn)
                .await?;
                outcome.requested.push(run_ref);
            }
            RunStatus::Queued => {
                sqlx::query(
                    "UPDATE st_runs SET status = 'cancelled', finished_at = ? WHERE id = ?",
                )
                .bind(self.now)
                .bind(run.id)
                .execute(&mut *self.conn)
                .await?;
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
        let mut condition = String::from("c.run_id = ?");
        if !their_calls.is_empty() {
            let _ = write!(
                condition,
                " OR c.tool_call_key IN ({})",
                marks(their_calls.len())
            );
        }
        let sql = format!(
            "SELECT c.tool_call_key FROM st_tool_calls c WHERE c.thread_id = ? AND c.status IN \
             ('awaiting_approval', 'awaiting_client', 'approved') AND ({condition}) \
             ORDER BY c.message_seq, c.ordinal"
        );
        let mut query = sqlx::query_scalar::<_, String>(AssertSqlSafe(sql))
            .bind(self.thread.id)
            .bind(run.id);
        for call in &their_calls {
            query = query.bind(call.as_str());
        }
        let calls = query.fetch_all(&mut *self.conn).await?;
        for call in calls {
            sqlx::query(
                "UPDATE st_tool_calls SET status = 'cancelled', finished_at = ? \
                 WHERE thread_id = ? AND tool_call_key = ?",
            )
            .bind(self.now)
            .bind(self.thread.id)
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
                 WHERE thread_id = ? AND tool_call_key = ? AND status IN ('pending', 'unknown')",
            )
            .bind(self.now)
            .bind(self.thread.id)
            .bind(call.as_str())
            .execute(&mut *self.conn)
            .await?;
        }
        Ok(())
    }

    /// S5, S6, S7 for one update, written by the run `writer`. Whether the call was changed.
    pub(super) async fn update_call(
        &mut self,
        writer: &RunRow,
        update: ToolCallUpdate,
    ) -> Res<bool> {
        let current: Option<(String, Option<u64>)> = sqlx::query_as(
            "SELECT status, result_seq FROM st_tool_calls WHERE thread_id = ? AND tool_call_key = ?",
        )
        .bind(self.thread.id)
        .bind(update.tool_call_id.as_str())
        .fetch_optional(&mut *self.conn)
        .await?;
        let Some((status, result_seq)) = current else {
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
             account = COALESCE(account, ?), allowed_by = COALESCE(allowed_by, ?), \
             result_seq = COALESCE(result_seq, ?), \
             finished_at = IF(?, ?, finished_at) WHERE thread_id = ? AND tool_call_key = ?",
        )
        .bind(update.status.as_str())
        .bind(update.error)
        .bind(update.account)
        .bind(update.allowed_by.map(stonetread_core::AllowedBy::as_str))
        .bind(new_result)
        .bind(update.status.is_final())
        .bind(self.now)
        .bind(self.thread.id)
        .bind(update.tool_call_id.as_str())
        .execute(&mut *self.conn)
        .await?;
        Ok(true)
    }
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

#[cfg(test)]
mod tests {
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
        sqlx::query("SELECT id FROM st_threads WHERE id = ? FOR UPDATE")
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
            "INSERT INTO st_threads (thread_key, created_at) VALUES \
             ('t-1', UTC_TIMESTAMP(6)), ('t-2', UTC_TIMESTAMP(6)), ('t-3', UTC_TIMESTAMP(6)), \
             ('t-4', UTC_TIMESTAMP(6)), ('t-5', UTC_TIMESTAMP(6))",
        )
        .await;
        run(
            &mut setup,
            "INSERT INTO st_runs (thread_id, run_key, agent_key, requested_by, status, request, \
             created_at) SELECT id, 'r-1', 'agent', 'user:1', 'succeeded', '{}', \
             UTC_TIMESTAMP(6) FROM st_threads",
        )
        .await;
        run(
            &mut setup,
            "INSERT INTO st_questions (question_key, thread_id, run_id, agent_key, kind, \
             blocking, status, body, created_at) VALUES \
             ('k-1', 1, 1, 'agent', 'approval', 1, 'pending', '{}', UTC_TIMESTAMP(6)), \
             ('nb-4', 4, 4, 'agent', 'input', 0, 'answered', '{}', UTC_TIMESTAMP(6)), \
             ('nb-5', 5, 5, 'agent', 'input', 0, 'answered', '{}', UTC_TIMESTAMP(6))",
        )
        .await;
        run(
            &mut setup,
            "INSERT INTO st_events (thread_id, seq, event_type, payload, created_at) \
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 10) \
             SELECT t, i, 'CUSTOM', '{}', UTC_TIMESTAMP(6) FROM n \
             JOIN (SELECT 2 AS t UNION SELECT 3) threads",
        )
        .await;

        // 1. Two threads each add a question whose key falls past their last one.
        let mut first = holding(&database, 1).await;
        run(
            &mut first,
            "SELECT q.id FROM st_questions q WHERE q.thread_id = 1 AND q.question_key = 'k-9'",
        )
        .await;
        let mut second = holding(&database, 2).await;
        run(
            &mut second,
            "SELECT q.id FROM st_questions q WHERE q.thread_id = 2 AND q.question_key = 'k-5'",
        )
        .await;
        run(
            &mut second,
            "INSERT INTO st_questions (question_key, thread_id, run_id, agent_key, kind, body, \
             created_at) VALUES ('k-5', 2, 2, 'agent', 'approval', '{}', UTC_TIMESTAMP(6))",
        )
        .await;
        run(
            &mut first,
            "INSERT INTO st_questions (question_key, thread_id, run_id, agent_key, kind, body, \
             created_at) VALUES ('k-9', 1, 1, 'agent', 'approval', '{}', UTC_TIMESTAMP(6))",
        )
        .await;
        run(&mut second, "ROLLBACK").await;
        run(&mut first, "ROLLBACK").await;

        // 2. A step's read of unread answers in thread 4 against the same in thread 5.
        let unread = |thread: u64| {
            format!(
                "SELECT q.id FROM st_questions q WHERE q.thread_id = {thread} \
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
            "UPDATE st_questions SET read_by_run_id = 5 WHERE thread_id = 5 \
             AND question_key = 'nb-5'",
        )
        .await;
        run(&mut second, "ROLLBACK").await;
        run(&mut first, "ROLLBACK").await;

        // 3. A prune of thread 3 against an append of thread 2, the thread below it.
        let mut first = holding(&database, 3).await;
        run(
            &mut first,
            "DELETE FROM st_events WHERE thread_id = 3 AND seq > 0 AND seq <= 10",
        )
        .await;
        let mut second = holding(&database, 2).await;
        run(
            &mut second,
            "INSERT INTO st_events (thread_id, seq, event_type, payload, created_at) \
             VALUES (2, 11, 'CUSTOM', '{}', UTC_TIMESTAMP(6))",
        )
        .await;
        run(&mut second, "ROLLBACK").await;
        run(&mut first, "ROLLBACK").await;
    }
}
