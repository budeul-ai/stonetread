//! Plain reads of what is committed (RD1 to RD7, X4).

use std::collections::HashMap;
use std::fmt::Write as _;

use sqlx::{AssertSqlSafe, MySqlConnection, Row};
use stonetread_core::{
    AgentKey, CompactionRecord, Error, ErrorCode, MessageQuery, ModelCallRecord, QuestionQuery,
    QuestionRecord, Role, RunQuery, RunRecord, RunRef, RunSummary, RunSummaryQuery, RunsOn,
    StoredConversation, StoredEvent, StoredMessage, ThreadHead, ThreadId, ThreadRecord, ToolCall,
    ToolCallQuery, ToolCallRecord, split_toolset_tool,
};

use super::rows::{
    self, CALL_COLUMNS, COMPACTION_COLUMNS, EVENT_COLUMNS, HEAD_COLUMNS, MESSAGE_COLUMNS,
    MODEL_CALL_COLUMNS, QUESTION_COLUMNS, RUN_COLUMNS, THREAD_COLUMNS,
};
use super::tx::{marks, padded, padded_len};
use super::{MysqlStore, Res};

/// Binds for a query built from a filter: everything is bound as text or a number.
#[derive(Clone)]
enum Bind {
    Text(String),
    Number(u64),
    Time(chrono::DateTime<chrono::Utc>),
}

fn query_with(
    sql: String,
    binds: &[Bind],
) -> sqlx::query::Query<'_, sqlx::MySql, sqlx::mysql::MySqlArguments> {
    let mut query = sqlx::query(AssertSqlSafe(sql));
    for bind in binds {
        query = match bind {
            Bind::Text(text) => query.bind(text.clone()),
            Bind::Number(number) => query.bind(*number),
            Bind::Time(time) => query.bind(*time),
        };
    }
    query
}

pub(super) async fn thread(store: &MysqlStore, thread_id: &ThreadId) -> Res<Option<ThreadRecord>> {
    let sql = format!("SELECT {THREAD_COLUMNS} FROM st_threads t WHERE t.thread_key = ?");
    let found = sqlx::query(AssertSqlSafe(sql))
        .bind(thread_id.as_str())
        .fetch_optional(&store.pool)
        .await?;
    found.as_ref().map(rows::thread_record).transpose()
}

/// RD8: the thread row, its visible messages and its pending questions and questions that do
/// not wait, read in one read-only transaction whose snapshot is taken when it starts
/// (`WITH CONSISTENT SNAPSHOT`, `REPEATABLE READ`), so all three are one moment. Plain reads
/// only: it takes no lock, so it never waits for a writer nor makes one wait.
pub(super) async fn conversation(
    store: &MysqlStore,
    thread_id: &ThreadId,
) -> Res<StoredConversation> {
    let Some(thread) = store.thread_row_id(thread_id).await? else {
        return Err(Error::thread_not_found(thread_id).into());
    };
    // A task of its own owns the connection until the transaction has ended, which the pool
    // does not know of: a caller dropped mid-read leaves no transaction open (as the write
    // cycle; B-1).
    let pool = store.pool.clone();
    let thread_id = thread_id.clone();
    tokio::spawn(async move {
        let mut conn = pool.acquire().await?;
        // The store's writes run at `READ COMMITTED`; this read needs one snapshot for all its
        // parts, taken before the first of them.
        let opened = sqlx::raw_sql(
            "SET TRANSACTION ISOLATION LEVEL REPEATABLE READ; \
             START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY",
        )
        .execute(&mut *conn)
        .await;
        if let Err(error) = opened {
            // The snapshot may have begun before the error, and sqlx does not know of it: the
            // connection is closed, not given back with it open.
            conn.close_on_drop();
            return Err(error.into());
        }
        let result = conversation_in(&mut conn, thread, &thread_id).await;
        let end = if result.is_ok() { "COMMIT" } else { "ROLLBACK" };
        if let Err(error) = sqlx::raw_sql(end).execute(&mut *conn).await {
            conn.close_on_drop();
            return result.and(Err(error.into()));
        }
        result
    })
    .await
    .map_err(|ended| Error::store(format!("the conversation's task ended: {ended}")))?
}

async fn conversation_in(
    conn: &mut MySqlConnection,
    thread: u64,
    thread_id: &ThreadId,
) -> Res<StoredConversation> {
    let sql = format!("SELECT {THREAD_COLUMNS} FROM st_threads t WHERE t.id = ?");
    let found = sqlx::query(AssertSqlSafe(sql))
        .bind(thread)
        .fetch_one(&mut *conn)
        .await?;
    let record = rows::thread_record(&found)?;
    if record.deleted_at.is_some() {
        return Err(Error::new(
            ErrorCode::ThreadDeleted,
            format!("thread `{thread_id}` is deleted"),
        )
        .into());
    }
    let visible = MessageQuery::new(thread_id.clone()).visible_only();
    let messages = messages_on(conn, thread, &visible).await?;
    let sql = format!(
        "SELECT {QUESTION_COLUMNS} FROM st_questions q FORCE INDEX (ix_questions_thread) \
         JOIN st_threads t ON t.id = q.thread_id \
         WHERE q.thread_id = ? AND (q.status = 'pending' OR q.blocking = 0) ORDER BY q.id"
    );
    let found = sqlx::query(AssertSqlSafe(sql))
        .bind(thread)
        .fetch_all(&mut *conn)
        .await?;
    Ok(StoredConversation {
        thread: record,
        messages,
        questions: found.iter().map(rows::question).collect::<Res<_>>()?,
    })
}

/// RD4: the heads of the known threads asked for, in the order asked.
pub(super) async fn thread_heads(
    store: &MysqlStore,
    thread_ids: &[ThreadId],
) -> Res<Vec<ThreadHead>> {
    if thread_ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT {HEAD_COLUMNS} FROM st_threads t WHERE t.thread_key IN ({})",
        marks(thread_ids.len())
    );
    let binds: Vec<Bind> = padded(
        thread_ids
            .iter()
            .map(|id| Bind::Text(id.to_string()))
            .collect(),
    );
    let found = query_with(sql, &binds).fetch_all(&store.pool).await?;
    let mut by_key = HashMap::new();
    for row in &found {
        let head = rows::thread_head(row)?;
        by_key.insert(head.thread_id.clone(), head);
    }
    Ok(thread_ids
        .iter()
        .filter_map(|thread_id| by_key.remove(thread_id))
        .collect())
}

pub(super) async fn run(store: &MysqlStore, run: &RunRef) -> Res<Option<RunRecord>> {
    let sql = format!(
        "SELECT {RUN_COLUMNS} FROM st_runs r JOIN st_threads t ON t.id = r.thread_id \
         WHERE t.thread_key = ? AND r.run_key = ?"
    );
    let found = sqlx::query(AssertSqlSafe(sql))
        .bind(run.thread_id.as_str())
        .bind(run.run_id.as_str())
        .fetch_optional(&store.pool)
        .await?;
    Ok(found
        .as_ref()
        .map(rows::run_row)
        .transpose()?
        .map(|row| row.run))
}

/// X4: of these runs, the running ones whose stop was asked for.
pub(super) async fn cancel_requests(store: &MysqlStore, runs: &[RunRef]) -> Res<Vec<RunRef>> {
    // M-9: one statement for all the runs, every write cycle.
    if runs.is_empty() {
        return Ok(Vec::new());
    }
    let pairs = vec!["(?, ?)"; padded_len(runs.len())].join(", ");
    let sql = format!(
        "SELECT t.thread_key, r.run_key FROM st_runs r JOIN st_threads t ON t.id = r.thread_id \
         WHERE (t.thread_key, r.run_key) IN ({pairs}) AND r.status = 'running' \
         AND r.cancel_requested_at IS NOT NULL"
    );
    let binds: Vec<Bind> = padded(runs.to_vec())
        .iter()
        .flat_map(|run| {
            [
                Bind::Text(run.thread_id.to_string()),
                Bind::Text(run.run_id.to_string()),
            ]
        })
        .collect();
    let found: Vec<(String, String)> = query_with(sql, &binds)
        .fetch_all(&store.pool)
        .await?
        .iter()
        .map(|row| Ok((row.try_get(0)?, row.try_get(1)?)))
        .collect::<Res<_>>()?;
    Ok(runs
        .iter()
        .filter(|run| {
            found.iter().any(|(thread, key)| {
                *thread == run.thread_id.as_str() && *key == run.run_id.as_str()
            })
        })
        .cloned()
        .collect())
}

/// RD3: in the order they were made.
/// RD3: in the order they were made (the index's order: one statement), or with
/// `highest_input_first` by `input_through_seq` from the highest (ties: the newer made first);
/// `created_before` strictly; `limit` after the order. That order is found on the ids alone,
/// then the rows are read by id: a run row (with its request and snapshot) is too large to
/// sort.
pub(super) async fn runs(store: &MysqlStore, query: &RunQuery) -> Res<Vec<RunRecord>> {
    let columns = if query.highest_input_first {
        "r.id"
    } else {
        RUN_COLUMNS
    };
    let mut sql = format!(
        "SELECT {columns} FROM st_runs r FORCE INDEX (ix_runs_thread) JOIN st_threads t ON t.id = r.thread_id \
         WHERE t.thread_key = ?"
    );
    let mut binds = vec![Bind::Text(query.thread_id.to_string())];
    if let Some(agent) = &query.agent {
        sql.push_str(" AND r.agent_key = ?");
        binds.push(Bind::Text(agent.to_string()));
    }
    if !query.statuses.is_empty() {
        let _ = write!(sql, " AND r.status IN ({})", marks(query.statuses.len()));
        binds.extend(padded(
            query
                .statuses
                .iter()
                .map(|status| Bind::Text(status.as_str().to_owned()))
                .collect(),
        ));
    }
    if let Some(before) = query.created_before {
        sql.push_str(" AND r.created_at < ?");
        binds.push(Bind::Time(before));
    }
    sql.push_str(if query.highest_input_first {
        " ORDER BY r.input_through_seq DESC, r.id DESC"
    } else {
        " ORDER BY r.id"
    });
    if let Some(limit) = query.limit {
        sql.push_str(" LIMIT ?");
        binds.push(Bind::Number(u64::from(limit)));
    }
    let found = query_with(sql, &binds).fetch_all(&store.pool).await?;
    if !query.highest_input_first {
        return found
            .iter()
            .map(|row| rows::run_row(row).map(|row| row.run))
            .collect();
    }
    let ids: Vec<u64> = found
        .iter()
        .map(|row| row.try_get(0))
        .collect::<Result<_, _>>()?;
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT {RUN_COLUMNS} FROM st_runs r JOIN st_threads t ON t.id = r.thread_id \
         WHERE r.id IN ({})",
        marks(ids.len())
    );
    let binds: Vec<Bind> = padded(ids.iter().map(|id| Bind::Number(*id)).collect());
    let mut by_id = HashMap::new();
    for row in &query_with(sql, &binds).fetch_all(&store.pool).await? {
        let found = rows::run_row(row)?;
        by_id.insert(found.id, found.run);
    }
    Ok(ids.iter().filter_map(|id| by_id.remove(id)).collect())
}

/// RD1, RD7: in `seq` order, with an assistant message's tool calls filled back in from their
/// rows in ordinal order (`toolset` from the name, `account_owner` none).
pub(super) async fn messages(store: &MysqlStore, query: &MessageQuery) -> Res<Vec<StoredMessage>> {
    let Some(thread) = store.thread_row_id(&query.thread_id).await? else {
        return Ok(Vec::new());
    };
    let mut conn = store.pool.acquire().await?;
    messages_on(&mut conn, thread, query).await
}

/// [`messages`] on one connection, for the thread with row id `thread`.
/// The statement of a message read and its parameters. A thread's messages are read in `seq`
/// order by the primary key; a run's by `ix_messages_run` (F4 of the performance review),
/// whose entries carry the primary key `(thread_id, seq)`, so they come in `seq` order too
/// and only the run's rows are read, however long the thread.
fn messages_statement(thread: u64, query: &MessageQuery) -> (String, Vec<Bind>) {
    let (mut sql, mut binds) = match &query.run {
        Some(run) => (
            format!(
                "SELECT {MESSAGE_COLUMNS} FROM st_messages m FORCE INDEX (ix_messages_run) \
                 WHERE m.run_id = (SELECT mr.id FROM st_runs mr WHERE mr.thread_id = ? AND mr.run_key = ?) \
                 AND m.thread_id = ? AND m.seq > ?"
            ),
            vec![
                Bind::Number(thread),
                Bind::Text(run.to_string()),
                Bind::Number(thread),
                Bind::Number(query.after_seq),
            ],
        ),
        None => (
            format!(
                "SELECT {MESSAGE_COLUMNS} FROM st_messages m FORCE INDEX (PRIMARY) \
                 WHERE m.thread_id = ? AND m.seq > ?"
            ),
            vec![Bind::Number(thread), Bind::Number(query.after_seq)],
        ),
    };
    if let Some(through) = query.through_seq {
        sql.push_str(" AND m.seq <= ?");
        binds.push(Bind::Number(through));
    }
    if query.visible_only {
        sql.push_str(" AND m.visible = 1");
    }
    if !query.roles.is_empty() {
        let _ = write!(sql, " AND m.role IN ({})", marks(query.roles.len()));
        binds.extend(padded(
            query
                .roles
                .iter()
                .map(|role| Bind::Text(role.as_str().to_owned()))
                .collect(),
        ));
    }
    sql.push_str(" ORDER BY m.seq");
    if let Some(limit) = query.limit {
        sql.push_str(" LIMIT ?");
        binds.push(Bind::Number(u64::from(limit)));
    }
    (sql, binds)
}

async fn messages_on(
    conn: &mut MySqlConnection,
    thread: u64,
    query: &MessageQuery,
) -> Res<Vec<StoredMessage>> {
    let (sql, binds) = messages_statement(thread, query);
    let found = query_with(sql, &binds).fetch_all(&mut *conn).await?;
    let mut messages: Vec<StoredMessage> =
        found.iter().map(rows::stored_message).collect::<Res<_>>()?;
    let assistant: Vec<u64> = messages
        .iter()
        .filter(|message| message.role == Role::Assistant)
        .map(|message| message.seq)
        .collect();
    if assistant.is_empty() {
        return Ok(messages);
    }
    let sql = format!(
        "SELECT {CALL_COLUMNS} FROM st_tool_calls c FORCE INDEX (PRIMARY) \
         JOIN st_threads t ON t.id = c.thread_id WHERE c.thread_id = ? AND c.message_seq IN ({}) ORDER BY c.message_seq, c.ordinal",
        marks(assistant.len())
    );
    let mut binds = vec![Bind::Number(thread)];
    binds.extend(padded(
        assistant.iter().map(|seq| Bind::Number(*seq)).collect(),
    ));
    let found = query_with(sql, &binds).fetch_all(&mut *conn).await?;
    let mut calls: HashMap<u64, Vec<ToolCall>> = HashMap::new();
    for row in &found {
        let call = rows::tool_call(row)?;
        // A toolset tool is named `toolset__tool`; the row keeps the name only.
        let toolset = (call.runs_on == RunsOn::Toolset)
            .then(|| split_toolset_tool(&call.name).map(|(toolset, _)| toolset.to_owned()))
            .flatten();
        let mut made =
            ToolCall::new(call.tool_call_id, call.name, call.arguments).runs_on(call.runs_on);
        if let Some(toolset) = toolset {
            made = made.toolset(toolset);
        }
        if let Some(account) = call.account {
            made = made.account(account);
        }
        calls.entry(call.message_seq).or_default().push(made);
    }
    for message in &mut messages {
        if let Some(made) = calls.remove(&message.seq) {
            message.message.tool_calls = made;
        }
    }
    Ok(messages)
}

/// RD2: in `(message_seq, ordinal)` order.
pub(super) async fn tool_calls(
    store: &MysqlStore,
    query: &ToolCallQuery,
) -> Res<Vec<ToolCallRecord>> {
    // A list of ids is a scope: an empty one matches nothing, and nothing is sent.
    if query.ids.as_ref().is_some_and(Vec::is_empty) {
        return Ok(Vec::new());
    }
    let (sql, binds) = calls_statement(query);
    let found = query_with(sql, &binds).fetch_all(&store.pool).await?;
    let mut calls: Vec<ToolCallRecord> = found.iter().map(rows::tool_call).collect::<Res<_>>()?;
    // RD2. Calls asked for by id are read by the unique key, unsorted (a call's arguments can
    // be large; MySQL would sort the rows themselves), and put in order here.
    if query.ids.is_some() {
        calls.sort_by_key(|call| (call.message_seq, call.ordinal));
    }
    Ok(calls)
}

/// The statement of a tool call read and its parameters (F10 of the performance review): the
/// calls of a thread in `(message_seq, ordinal)` order by the primary key; calls asked for by
/// id by `uq_tool_calls_key`, one row each, in no order.
fn calls_statement(query: &ToolCallQuery) -> (String, Vec<Bind>) {
    let index = if query.ids.is_some() {
        "uq_tool_calls_key"
    } else {
        "PRIMARY"
    };
    let mut sql = format!(
        "SELECT {CALL_COLUMNS} FROM st_tool_calls c FORCE INDEX ({index}) \
         JOIN st_threads t ON t.id = c.thread_id WHERE t.thread_key = ?"
    );
    let mut binds = vec![Bind::Text(query.thread_id.to_string())];
    if let Some(ids) = &query.ids {
        let _ = write!(sql, " AND c.tool_call_key IN ({})", marks(ids.len()));
        binds.extend(padded(
            ids.iter().map(|id| Bind::Text(id.to_string())).collect(),
        ));
    }
    if let Some(run) = &query.run {
        sql.push_str(" AND c.run_id = (SELECT cr.id FROM st_runs cr WHERE cr.thread_id = c.thread_id AND cr.run_key = ?)");
        binds.push(Bind::Text(run.to_string()));
    }
    if let Some(agent) = &query.agent {
        sql.push_str(
            " AND EXISTS (SELECT 1 FROM st_runs ca WHERE ca.id = c.run_id AND ca.agent_key = ?)",
        );
        binds.push(Bind::Text(agent.to_string()));
    }
    if !query.statuses.is_empty() {
        let _ = write!(sql, " AND c.status IN ({})", marks(query.statuses.len()));
        binds.extend(padded(
            query
                .statuses
                .iter()
                .map(|status| Bind::Text(status.as_str().to_owned()))
                .collect(),
        ));
    }
    if query.without_result {
        sql.push_str(" AND c.result_seq IS NULL");
    }
    if query.ids.is_none() {
        sql.push_str(" ORDER BY c.message_seq, c.ordinal");
    }
    (sql, binds)
}

/// RD3: in the order they were made.
pub(super) async fn questions(
    store: &MysqlStore,
    query: &QuestionQuery,
) -> Res<Vec<QuestionRecord>> {
    // A list of ids is a scope: an empty one matches nothing, and nothing is sent.
    if query.ids.as_ref().is_some_and(Vec::is_empty) {
        return Ok(Vec::new());
    }
    let mut sql = format!(
        "SELECT {QUESTION_COLUMNS} FROM st_questions q FORCE INDEX (ix_questions_thread) JOIN st_threads t ON t.id = q.thread_id \
         WHERE t.thread_key = ?"
    );
    let mut binds = vec![Bind::Text(query.thread_id.to_string())];
    if let Some(ids) = &query.ids {
        let _ = write!(sql, " AND q.question_key IN ({})", marks(ids.len()));
        binds.extend(padded(
            ids.iter().map(|id| Bind::Text(id.to_string())).collect(),
        ));
    }
    if let Some(status) = query.status {
        sql.push_str(" AND q.status = ?");
        binds.push(Bind::Text(status.as_str().to_owned()));
    }
    if let Some(agent) = &query.agent {
        sql.push_str(" AND q.agent_key = ?");
        binds.push(Bind::Text(agent.to_string()));
    }
    if let Some(call) = &query.tool_call {
        sql.push_str(" AND q.tool_call_key = ?");
        binds.push(Bind::Text(call.to_string()));
    }
    if let Some(blocking) = query.blocking {
        sql.push_str(" AND q.blocking = ?");
        binds.push(Bind::Number(u64::from(blocking)));
    }
    sql.push_str(" ORDER BY q.id");
    let found = query_with(sql, &binds).fetch_all(&store.pool).await?;
    found.iter().map(rows::question).collect()
}

/// RD6: the one with the highest `through_seq`.
pub(super) async fn latest_compaction(
    store: &MysqlStore,
    thread_id: &ThreadId,
    agent: &AgentKey,
) -> Res<Option<CompactionRecord>> {
    let sql = format!(
        "SELECT {COMPACTION_COLUMNS} FROM st_compactions k JOIN st_threads t ON t.id = k.thread_id \
         WHERE t.thread_key = ? AND k.agent_key = ? ORDER BY k.through_seq DESC LIMIT 1"
    );
    let found = sqlx::query(AssertSqlSafe(sql))
        .bind(thread_id.as_str())
        .bind(agent.as_str())
        .fetch_optional(&store.pool)
        .await?;
    found.as_ref().map(rows::compaction).transpose()
}

pub(super) async fn model_calls(store: &MysqlStore, run: &RunRef) -> Res<Vec<ModelCallRecord>> {
    let sql = format!(
        "SELECT {MODEL_CALL_COLUMNS} FROM st_model_calls mc FORCE INDEX (ix_model_calls_run) \
         JOIN st_runs r ON r.id = mc.run_id \
         JOIN st_threads t ON t.id = r.thread_id WHERE t.thread_key = ? AND r.run_key = ? \
         ORDER BY mc.id"
    );
    let found = sqlx::query(AssertSqlSafe(sql))
        .bind(run.thread_id.as_str())
        .bind(run.run_id.as_str())
        .fetch_all(&store.pool)
        .await?;
    found
        .iter()
        .map(|row| rows::model_call(row, &run.run_id))
        .collect()
}

/// A range of the thread's events, in order (`st_events`'s primary key).
pub(super) async fn events(
    store: &MysqlStore,
    thread_id: &ThreadId,
    after_seq: u64,
    through_seq: Option<u64>,
    limit: u32,
) -> Res<Vec<StoredEvent>> {
    let Some(thread) = store.thread_row_id(thread_id).await? else {
        return Ok(Vec::new());
    };
    let sql = format!(
        "SELECT {EVENT_COLUMNS} FROM st_events e FORCE INDEX (PRIMARY) WHERE e.thread_id = ? AND e.seq > ? \
         AND e.seq <= ? ORDER BY e.seq LIMIT ?"
    );
    let found = sqlx::query(AssertSqlSafe(sql))
        .bind(thread)
        .bind(after_seq)
        .bind(through_seq.unwrap_or(u64::MAX))
        .bind(limit)
        .fetch_all(&store.pool)
        .await?;
    found.iter().map(rows::event).collect()
}

/// Newest first (`ix_runs_agent`).
pub(super) async fn run_summaries(
    store: &MysqlStore,
    query: &RunSummaryQuery,
) -> Res<Vec<RunSummary>> {
    // A list of threads is a scope: an empty one matches nothing, and nothing is sent.
    if query.threads.as_ref().is_some_and(Vec::is_empty) {
        return Ok(Vec::new());
    }
    // The order is found on the ids alone, then the rows are read by id: a run row (with its
    // request and snapshot) is too large to sort (`ix_runs_summaries` gives the order when an
    // agent is named).
    let mut sql = String::from(
        "SELECT r.id FROM st_runs r JOIN st_threads t ON t.id = r.thread_id \
         WHERE r.status = 'succeeded' AND r.summary IS NOT NULL",
    );
    let mut binds = Vec::new();
    if let Some(agent) = &query.agent {
        sql.push_str(" AND r.agent_key = ?");
        binds.push(Bind::Text(agent.to_string()));
    }
    if let Some(threads) = &query.threads {
        let _ = write!(sql, " AND t.thread_key IN ({})", marks(threads.len()));
        binds.extend(padded(
            threads
                .iter()
                .map(|id| Bind::Text(id.to_string()))
                .collect(),
        ));
    }
    sql.push_str(" ORDER BY r.finished_at DESC, r.id DESC");
    if let Some(limit) = query.limit {
        sql.push_str(" LIMIT ?");
        binds.push(Bind::Number(u64::from(limit)));
    }
    let ids: Vec<u64> = query_with(sql, &binds)
        .fetch_all(&store.pool)
        .await?
        .iter()
        .map(|row| row.try_get(0))
        .collect::<Result<_, _>>()?;
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT {RUN_COLUMNS} FROM st_runs r JOIN st_threads t ON t.id = r.thread_id \
         WHERE r.id IN ({})",
        marks(ids.len())
    );
    let binds: Vec<Bind> = padded(ids.iter().map(|id| Bind::Number(*id)).collect());
    let mut by_id = HashMap::new();
    for row in &query_with(sql, &binds).fetch_all(&store.pool).await? {
        let found = rows::run_row(row)?;
        by_id.insert(found.id, found.run);
    }
    Ok(ids
        .iter()
        .filter_map(|id| by_id.remove(id).and_then(|run| run.summary))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::{calls_statement, messages_statement, query_with};
    use crate::testing::TestDatabase;
    use sqlx::{Executor, Row};
    use stonetread_core::{MessageQuery, ToolCallQuery};

    /// F4: a run's messages are read by `ix_messages_run`, in its order (no sort), whatever the
    /// thread's length; a thread's by the primary key.
    #[tokio::test]
    async fn a_runs_messages_are_read_by_the_run_index() {
        let Some(database) = TestDatabase::create("st_unit").await else {
            return;
        };
        let pool = sqlx::MySqlPool::connect(&database.url()).await.unwrap();
        pool.execute(
            "SET SESSION cte_max_recursion_depth = 5000; \
             INSERT INTO st_threads (thread_key, created_at) VALUES ('t-1', UTC_TIMESTAMP(6)); \
             INSERT INTO st_runs (thread_id, run_key, agent_key, requested_by, status, request, \
             created_at) WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 100) \
             SELECT 1, CONCAT('r-', i), 'a', 'user:kim', 'succeeded', '{}', UTC_TIMESTAMP(6) FROM n; \
             INSERT INTO st_messages (thread_id, seq, message_key, run_id, role, body, created_at) \
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 3000) \
             SELECT 1, i, CONCAT('m-', i), 1 + (i % 100), 'assistant', '{}', UTC_TIMESTAMP(6) FROM n; \
             ANALYZE TABLE st_threads, st_runs, st_messages",
        )
        .await
        .unwrap();
        let explain = async |query: MessageQuery| {
            let (sql, binds) = messages_statement(1, &query);
            let plans = query_with(format!("EXPLAIN FORMAT=TRADITIONAL {sql}"), &binds)
                .fetch_all(&pool)
                .await
                .unwrap();
            let main = plans
                .iter()
                .find(|plan| plan.try_get::<String, _>("table").ok().as_deref() == Some("m"))
                .unwrap();
            (
                main.try_get::<Option<String>, _>("key").unwrap(),
                main.try_get::<Option<String>, _>("Extra")
                    .unwrap()
                    .unwrap_or_default(),
            )
        };
        let (key, extra) = explain(MessageQuery::new("t-1").run("r-7")).await;
        assert_eq!(key.as_deref(), Some("ix_messages_run"), "{extra}");
        assert!(!extra.contains("filesort"), "{extra}");
        let (key, extra) =
            explain(MessageQuery::new("t-1").run("r-7").after_seq(10).limit(5)).await;
        assert_eq!(key.as_deref(), Some("ix_messages_run"), "{extra}");
        assert!(!extra.contains("filesort"), "{extra}");
        let (key, extra) = explain(MessageQuery::new("t-1")).await;
        assert_eq!(key.as_deref(), Some("PRIMARY"), "{extra}");
        assert!(!extra.contains("filesort"), "{extra}");
        pool.close().await;
    }

    /// F10: tool calls asked for by id are read by `uq_tool_calls_key`, one row each, and not
    /// sorted; a thread's calls by the primary key, in its order.
    #[tokio::test]
    async fn calls_by_id_are_read_by_the_unique_key() {
        let Some(database) = TestDatabase::create("st_unit").await else {
            return;
        };
        let pool = sqlx::MySqlPool::connect(&database.url()).await.unwrap();
        pool.execute(
            "SET SESSION cte_max_recursion_depth = 5000; \
             INSERT INTO st_threads (thread_key, created_at) VALUES ('t-1', UTC_TIMESTAMP(6)); \
             INSERT INTO st_runs (thread_id, run_key, agent_key, requested_by, status, request, \
             created_at) VALUES (1, 'r-1', 'a', 'user:kim', 'succeeded', '{}', UTC_TIMESTAMP(6)); \
             INSERT INTO st_messages (thread_id, seq, message_key, run_id, role, body, created_at) \
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 600) \
             SELECT 1, i, CONCAT('m-', i), 1, 'assistant', '{}', UTC_TIMESTAMP(6) FROM n; \
             INSERT INTO st_tool_calls (thread_id, message_seq, ordinal, tool_call_key, run_id, \
             name, arguments) WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n \
             WHERE i < 600) SELECT 1, i, 0, CONCAT('call-', i), 1, 'files_read', '{}' FROM n; \
             ANALYZE TABLE st_threads, st_runs, st_messages, st_tool_calls",
        )
        .await
        .unwrap();
        let explain = async |query: ToolCallQuery| {
            let (sql, binds) = calls_statement(&query);
            let plan = query_with(format!("EXPLAIN FORMAT=TRADITIONAL {sql}"), &binds)
                .fetch_all(&pool)
                .await
                .unwrap()
                .into_iter()
                .find(|plan| plan.try_get::<String, _>("table").ok().as_deref() == Some("c"))
                .unwrap();
            (
                plan.try_get::<Option<String>, _>("key").unwrap(),
                plan.try_get::<Option<u64>, _>("rows")
                    .unwrap()
                    .unwrap_or(u64::MAX),
                plan.try_get::<Option<String>, _>("Extra")
                    .unwrap()
                    .unwrap_or_default(),
            )
        };
        let (key, rows, extra) =
            explain(ToolCallQuery::new("t-1").ids(["call-7", "call-300"])).await;
        assert_eq!(key.as_deref(), Some("uq_tool_calls_key"), "{extra}");
        assert!(rows <= 4, "{rows} rows: {extra}");
        assert!(!extra.contains("filesort"), "{extra}");
        let (key, _, extra) = explain(ToolCallQuery::new("t-1")).await;
        assert_eq!(key.as_deref(), Some("PRIMARY"), "{extra}");
        assert!(!extra.contains("filesort"), "{extra}");
        pool.close().await;
    }
}
