//! Plain reads of what is committed (RD1 to RD7, X4).

use std::collections::HashMap;
use std::fmt::Write as _;

use sqlx::{AssertSqlSafe, MySqlConnection, Row};
use stonetread_core::{
    AgentKey, CompactionRecord, Error, ErrorCode, ExecutionScope, MessageQuery, ModelCallRecord,
    QuestionQuery, QuestionRecord, Role, RunId, RunQuery, RunRecord, RunRef, RunSummary,
    RunSummaryQuery, StoredConversation, StoredEvent, StoredMessage, ThreadHead, ThreadRecord,
    ToolCall, ToolCallQuery, ToolCallRecord,
};

use super::rows::{
    self, CALL_COLUMNS, COMPACTION_COLUMNS, EVENT_COLUMNS, HEAD_COLUMNS, MESSAGE_COLUMNS,
    MODEL_CALL_COLUMNS, QUESTION_COLUMNS, RUN_COLUMNS, SUMMARY_COLUMNS, THREAD_COLUMNS,
};
use super::tx::{SMALL_SET, marks, padded, padded_len};
use super::{MysqlStore, Res};

/// Binds for a query built from a filter: everything is bound as text or a number.
#[derive(Clone)]
enum Bind {
    Text(String),
    Number(u64),
}

// Keep small indexed IN queries fast. Large sets stay a single SQL statement with
// one JSON parameter, so sorting, LIMIT, duplicate handling and snapshot semantics
// also stay global. The threshold leaves room for all the filters of a query.
fn text_set(values: Vec<String>, binds: &mut Vec<Bind>) -> String {
    let members = super::tx::text_members(values.len());
    binds.extend(
        super::tx::text_parameters(values)
            .into_iter()
            .map(Bind::Text),
    );
    members
}

pub(super) fn bind_text_list(sql: &mut sqlx::QueryBuilder<sqlx::MySql>, values: Vec<String>) {
    if values.len() <= SMALL_SET {
        let mut parts = sql.separated(", ");
        for v in padded(values) {
            parts.push_bind(v);
        }
    } else {
        sql.push("SELECT item FROM JSON_TABLE(")
            .push_bind(serde_json::Value::from(values).to_string())
            .push(", '$[*]' COLUMNS (item VARCHAR(129) CHARACTER SET ascii COLLATE ascii_bin PATH '$' ERROR ON ERROR)) AS items");
    }
}

fn number_set(values: Vec<u64>, binds: &mut Vec<Bind>) -> String {
    if values.len() <= SMALL_SET {
        let members = marks(values.len());
        binds.extend(padded(values).into_iter().map(Bind::Number));
        members
    } else {
        binds.push(Bind::Text(serde_json::Value::from(values).to_string()));
        "SELECT item FROM JSON_TABLE(?, '$[*]' COLUMNS (item BIGINT UNSIGNED PATH '$' ERROR ON ERROR)) AS items".into()
    }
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
        };
    }
    query
}

pub(super) async fn thread(
    store: &MysqlStore,
    scope: &ExecutionScope,
) -> Res<Option<ThreadRecord>> {
    if scope.standalone_root().is_some() {
        return Ok(None);
    }
    let sql = format!("SELECT {THREAD_COLUMNS} FROM st_execution_scopes t WHERE t.scope_key = ?");
    let found = sqlx::query(AssertSqlSafe(sql))
        .bind(scope.storage_key())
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
    scope: &ExecutionScope,
) -> Res<StoredConversation> {
    if scope.standalone_root().is_some() {
        return Err(Error::thread_not_found(scope).into());
    }
    let scope = scope.clone();
    consistent_read(store, move |conn| {
        Box::pin(async move { conversation_in(conn, &scope).await })
    })
    .await
}

// Own the entire hand-written read transaction in one task: a caller can drop its
// future without returning a connection to the pool in the middle of a snapshot.
pub(super) async fn consistent_read<T: Send + 'static>(
    store: &MysqlStore,
    read: impl for<'a> FnOnce(&'a mut MySqlConnection) -> super::Work<'a, T> + Send + 'static,
) -> Res<T> {
    let pool = store.pool.clone();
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
        let result = read(&mut conn).await;
        let end = if result.is_ok() { "COMMIT" } else { "ROLLBACK" };
        if let Err(error) = sqlx::raw_sql(end).execute(&mut *conn).await {
            conn.close_on_drop();
            return result.and(Err(error.into()));
        }
        result
    })
    .await
    .map_err(|ended| Error::store(format!("the consistent read ended: {ended}")))?
}

async fn conversation_in(
    conn: &mut MySqlConnection,
    scope: &ExecutionScope,
) -> Res<StoredConversation> {
    let sql = format!("SELECT {THREAD_COLUMNS} FROM st_execution_scopes t WHERE t.scope_key = ?");
    let found = sqlx::query(AssertSqlSafe(sql))
        .bind(scope.storage_key())
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| Error::thread_not_found(scope))?;
    let thread: u64 = found.try_get("id")?;
    let record = rows::thread_record(&found)?;
    if record.deleted_at.is_some() {
        return Err(Error::new(
            ErrorCode::ThreadDeleted,
            format!("thread `{scope}` is deleted"),
        )
        .into());
    }
    let visible = MessageQuery::new(scope.clone()).visible_only();
    let messages = messages_on(conn, &visible).await?;
    let sql = format!(
        "SELECT {QUESTION_COLUMNS} FROM st_questions q FORCE INDEX (ix_questions_scope) \
         JOIN st_execution_scopes t ON t.id = q.scope_id \
         WHERE q.scope_id = ? AND (q.status = 'pending' OR q.blocking = 0) ORDER BY q.id"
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
    thread_ids: &[ExecutionScope],
) -> Res<Vec<ThreadHead>> {
    if thread_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut binds = Vec::new();
    let keys = text_set(
        thread_ids
            .iter()
            .map(|id| id.storage_key().into_owned())
            .collect(),
        &mut binds,
    );
    let sql =
        format!("SELECT {HEAD_COLUMNS} FROM st_execution_scopes t WHERE t.scope_key IN ({keys})");
    let found = query_with(sql, &binds).fetch_all(&store.pool).await?;
    let mut by_key = HashMap::new();
    for row in &found {
        let head = rows::thread_head(row)?;
        by_key.insert(head.scope.clone(), head);
    }
    Ok(thread_ids
        .iter()
        .filter_map(|scope| by_key.remove(scope))
        .collect())
}

// One statement snapshot. Neither probe fetches a run snapshot or a message body.
pub(super) async fn run_admission(
    store: &MysqlStore,
    run: &RunRef,
    agent: &AgentKey,
) -> Res<stonetread_core::store::RunAdmission> {
    use stonetread_core::store::RunAdmission;
    let found = sqlx::query(
        "SELECT t.archived_at IS NOT NULL AS archived, t.deleted_at IS NOT NULL AS deleted, \
         r.run_key, r.agent_key, r.requested_by, r.request->>'$.agent_instance' AS assignee \
         FROM st_execution_scopes t LEFT JOIN st_runs r ON r.id = COALESCE(\
           (SELECT x.id FROM st_runs x WHERE x.scope_id = t.id AND x.run_key = ?), \
           (SELECT h.id FROM st_runs h FORCE INDEX (ix_runs_agent) \
            WHERE ? AND h.agent_key = ? AND h.scope_id = t.id ORDER BY h.id LIMIT 1)) \
         WHERE t.scope_key = ?",
    )
    .bind(run.run_id.as_str())
    .bind(run.scope.conversation_id().is_some())
    .bind(agent.as_str())
    .bind(run.scope.storage_key())
    .fetch_optional(&store.pool)
    .await?;
    let Some(row) = found else {
        return Ok(RunAdmission::Vacant);
    };
    crate::rules::refuse_closed(
        &run.scope,
        row.try_get("archived")?,
        row.try_get("deleted")?,
    )?;
    let Some(key) = row.try_get::<Option<String>, _>("run_key")? else {
        return Ok(RunAdmission::Vacant);
    };
    let requested_by = rows::author(row.try_get("requested_by")?);
    if key == run.run_id.as_str() {
        Ok(RunAdmission::Existing {
            agent: row.try_get::<String, _>("agent_key")?.into(),
            requested_by,
        })
    } else {
        Ok(RunAdmission::First {
            requested_by,
            agent_instance: row
                .try_get::<Option<String>, _>("assignee")?
                .map(Into::into),
        })
    }
}

pub(super) async fn run(store: &MysqlStore, run: &RunRef) -> Res<Option<RunRecord>> {
    let sql = format!(
        "SELECT {RUN_COLUMNS} FROM st_runs r JOIN st_execution_scopes t ON t.id = r.scope_id \
         WHERE t.scope_key = ? AND r.run_key = ?"
    );
    let found = sqlx::query(AssertSqlSafe(sql))
        .bind(run.scope.storage_key())
        .bind(run.run_id.as_str())
        .fetch_optional(&store.pool)
        .await?;
    Ok(found
        .as_ref()
        .map(rows::run_row)
        .transpose()?
        .map(|row| row.run))
}

/// Read the exact foreground run and its head in the same statement. Neither the
/// request nor the agent snapshot leaves the server during a subscription refresh.
pub(super) async fn run_event_range(
    store: &MysqlStore,
    run: &RunRef,
    by: &stonetread_core::Author,
) -> Res<Option<stonetread_core::store::RunEventRange>> {
    let sql = format!(
        "SELECT {HEAD_COLUMNS}, r.status, r.first_event_seq, r.last_event_seq AS run_last_seq \
         FROM st_execution_scopes t JOIN st_runs r ON r.scope_id = t.id \
         WHERE t.scope_key = ? AND t.deleted_at IS NULL AND r.run_key = ? AND r.requested_by = ? \
           AND JSON_TYPE(r.request) = 'OBJECT' \
           AND COALESCE(JSON_TYPE(r.request->'$.team'), 'NULL') = 'NULL' \
           AND COALESCE(JSON_TYPE(r.request->'$.subagent_parent'), 'NULL') = 'NULL'"
    );
    let Some(row) = sqlx::query(AssertSqlSafe(sql))
        .bind(run.scope.storage_key())
        .bind(run.run_id.as_str())
        .bind(by.id())
        .fetch_optional(&store.pool)
        .await?
    else {
        return Ok(None);
    };
    Ok(Some(stonetread_core::store::RunEventRange {
        head: rows::thread_head(&row)?,
        status: rows::run_status(&row.try_get::<String, _>("status")?)?,
        first_event_seq: row.try_get("first_event_seq")?,
        last_event_seq: row.try_get("run_last_seq")?,
    }))
}

fn run_keys(runs: &[RunRef]) -> (String, Vec<Bind>) {
    let keys = runs
        .iter()
        .map(|run| (run.scope.storage_key().into_owned(), run.run_id.to_string()))
        .collect::<Vec<_>>();
    if keys.len() <= SMALL_SET {
        let pairs = vec!["(?, ?)"; padded_len(keys.len())].join(", ");
        (
            pairs,
            padded(keys)
                .into_iter()
                .flat_map(|(scope, run)| [Bind::Text(scope), Bind::Text(run)])
                .collect(),
        )
    } else {
        (
            String::from(
                "SELECT sk, rk FROM JSON_TABLE(?, '$[*]' COLUMNS (sk VARCHAR(129) CHARACTER SET ascii COLLATE ascii_bin PATH '$[0]', rk VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin PATH '$[1]')) AS items",
            ),
            vec![Bind::Text(serde_json::json!(keys).to_string())],
        )
    }
}

pub(super) async fn progress_rows(
    store: &MysqlStore,
    runs: &[RunRef],
) -> Res<Vec<(RunRecord, Vec<QuestionRecord>)>> {
    if runs.is_empty() {
        return Ok(Vec::new());
    }
    let (pairs, binds) = run_keys(runs);
    let source = format!(
        "FROM st_runs r JOIN st_execution_scopes t ON t.id=r.scope_id \
         WHERE (t.scope_key, r.run_key) IN ({pairs})"
    );
    let records = query_with(format!("SELECT {RUN_COLUMNS} {source}"), &binds)
        .fetch_all(&store.pool)
        .await?;
    let mut batch = Vec::with_capacity(records.len());
    let mut positions = HashMap::new();
    for row in records {
        let found = rows::run_row(&row)?;
        positions.insert(found.id, batch.len());
        batch.push((found.run, Vec::new()));
    }
    if !positions.is_empty() {
        let sql = format!(
            "SELECT {QUESTION_COLUMNS}, q.run_id AS parent_id FROM st_questions q \
             JOIN st_execution_scopes t ON t.id=q.scope_id \
             WHERE q.blocking=1 AND q.run_id IN ({}) ORDER BY q.id",
            marks(positions.len())
        );
        let mut query = sqlx::query(AssertSqlSafe(sql));
        for id in padded(positions.keys().copied().collect()) {
            query = query.bind(id);
        }
        for row in query.fetch_all(&store.pool).await? {
            let id: u64 = row.try_get("parent_id")?;
            let index = positions[&id];
            batch[index].1.push(rows::question(&row)?);
        }
    }
    Ok(batch)
}

/// X4: of these runs, the running ones whose stop was asked for.
pub(super) async fn cancel_requests(store: &MysqlStore, runs: &[RunRef]) -> Res<Vec<RunRef>> {
    // M-9: one statement for all the runs, every write cycle.
    if runs.is_empty() {
        return Ok(Vec::new());
    }
    let (pairs, binds) = run_keys(runs);
    let sql = format!(
        "SELECT t.scope_key, r.run_key FROM st_runs r JOIN st_execution_scopes t ON t.id = r.scope_id \
         WHERE (t.scope_key, r.run_key) IN ({pairs}) AND r.status = 'running' \
         AND r.cancel_requested_at IS NOT NULL"
    );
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
                *thread == run.scope.storage_key() && *key == run.run_id.as_str()
            })
        })
        .cloned()
        .collect())
}

/// Project the dispatch keys only: a run's agent snapshot can be much larger than its answer.
pub(super) async fn dispatch_links(
    store: &MysqlStore,
    scope: &ExecutionScope,
    inputs: &[stonetread_core::MessageId],
) -> Res<Vec<(RunId, stonetread_core::MessageId)>> {
    if inputs.is_empty() {
        return Ok(Vec::new());
    }
    let mut sql = sqlx::QueryBuilder::<sqlx::MySql>::new(
        "SELECT r.run_key, CAST(r.dispatch_key AS CHAR CHARACTER SET utf8mb4) FROM st_runs r \
         JOIN st_execution_scopes t ON t.id = r.scope_id WHERE t.scope_key = ",
    );
    sql.push_bind(scope.storage_key().into_owned())
        .push(" AND r.dispatch_key IN (");
    bind_text_list(&mut sql, inputs.iter().map(ToString::to_string).collect());
    sql.push(")");
    let rows: Vec<(String, String)> = sql.build_query_as().fetch_all(&store.pool).await?;
    Ok(rows
        .into_iter()
        .map(|(run, id)| (RunId::from(run), stonetread_core::MessageId::from(id)))
        .collect())
}

/// Use the scoped run key and the continuation index without fetching run snapshots.
pub(super) async fn first_continuation(
    store: &MysqlStore,
    scope: &ExecutionScope,
    agent: &AgentKey,
    asking: &RunId,
) -> Res<Option<RunId>> {
    let key: Option<String> = sqlx::query_scalar(
        "SELECT r.run_key FROM st_execution_scopes t \
         JOIN st_runs a ON a.scope_id = t.id \
         JOIN st_runs r ON r.continues_run_id = a.id AND r.scope_id = t.id \
         WHERE t.scope_key = ? AND a.run_key = ? AND r.agent_key = ? \
         ORDER BY r.id LIMIT 1",
    )
    .bind(scope.storage_key())
    .bind(asking.as_str())
    .bind(agent.as_str())
    .fetch_optional(&store.pool)
    .await?;
    Ok(key.map(RunId::from))
}

/// RD3: in the order they were made (the index's order: one statement), or with
/// `highest_input_first` by `input_through_seq` from the highest (ties: the newer made first);
/// `created_before` strictly; `limit` after the order. That order is found on the ids alone,
/// then the rows are read by id: a run row (with its request and snapshot) is too large to
/// sort.
pub(super) async fn runs(store: &MysqlStore, query: &RunQuery) -> Res<Vec<RunRecord>> {
    let pick_ids = query.highest_input_first && query.limit.is_some();
    let select = if pick_ids {
        "WITH picked AS (SELECT r.id".to_owned()
    } else {
        format!("SELECT {RUN_COLUMNS}")
    };
    let mut sql = sqlx::QueryBuilder::<sqlx::MySql>::new(format!(
        "{select} FROM st_runs r FORCE INDEX (ix_runs_scope) JOIN st_execution_scopes t ON t.id = r.scope_id WHERE t.scope_key = "
    ));
    sql.push_bind(query.scope.storage_key().into_owned());
    if let Some(agent) = &query.agent {
        sql.push(" AND r.agent_key = ").push_bind(agent.as_str());
    }
    if !query.statuses.is_empty() {
        sql.push(" AND r.status IN (");
        bind_text_list(
            &mut sql,
            query
                .statuses
                .iter()
                .map(|v| v.as_str().to_owned())
                .collect(),
        );
        sql.push(")");
    }
    if let Some(before) = query.created_before {
        sql.push(" AND r.created_at < ")
            .push_bind(super::tx::strict_cutoff(before));
    }
    if !query.highest_input_first {
        sql.push(" ORDER BY r.id");
    } else if query.limit.is_some() {
        sql.push(" ORDER BY r.input_through_seq DESC, r.id DESC");
    }
    if let Some(limit) = query.limit {
        sql.push(" LIMIT ").push_bind(limit);
    }
    // Keep the filter, top IDs and payloads in a single statement snapshot.
    // The outer join need not preserve the order of the narrow selection.
    if pick_ids {
        sql.push(format!(") SELECT {RUN_COLUMNS} {PICKED_RUNS}"));
    }
    let found = sql.build().fetch_all(&store.pool).await?;
    let mut runs = found.iter().map(rows::run_row).collect::<Res<Vec<_>>>()?;
    if query.highest_input_first {
        runs.sort_unstable_by_key(|r| std::cmp::Reverse((r.run.input_through_seq, r.id)));
    }
    Ok(runs.into_iter().map(|r| r.run).collect())
}

const PICKED_RUNS: &str = "FROM picked JOIN st_runs r ON r.id = picked.id
    JOIN st_execution_scopes t ON t.id = r.scope_id";

/// Seek one position by primary key per scope. A filtered message must leave
/// the head in place so the caller can resume at the preceding position.
pub(super) async fn message_tails(
    store: &MysqlStore,
    threads: &[stonetread_core::ThreadId],
) -> Res<Vec<stonetread_core::store::MessageTail>> {
    use stonetread_core::store::MessageTail;
    if threads.is_empty() {
        return Ok(Vec::new());
    }
    let mut binds = Vec::new();
    let scopes = threads.iter().map(ExecutionScope::from).collect::<Vec<_>>();
    let keys = text_set(
        scopes
            .iter()
            .map(|scope| scope.storage_key().into_owned())
            .collect(),
        &mut binds,
    );
    // An assistant's calls are stored separately. Probe just the first ordinal
    // and skip the whole turn without loading arguments or duplicating bodies.
    let upper = u64::MAX - 1;
    let sql = format!(
        "SELECT t.scope_key, t.last_message_seq, {MESSAGE_COLUMNS} \
         FROM st_execution_scopes t LEFT JOIN st_messages m \
           ON m.scope_id = t.id AND m.seq = LEAST(t.last_message_seq, {upper}) \
           AND m.visible = 1 AND m.for_agent_key = '' AND m.role IN ('user', 'assistant') \
           AND (m.role <> 'assistant' OR (SELECT c.ordinal FROM st_tool_calls c \
                WHERE c.scope_id = m.scope_id AND c.message_seq = m.seq LIMIT 1) IS NULL) \
         WHERE t.scope_key IN ({keys}) AND t.deleted_at IS NULL"
    );
    let found = query_with(sql, &binds).fetch_all(&store.pool).await?;
    let mut by_key = HashMap::new();
    for row in &found {
        let key = ExecutionScope::from_storage_key(row.try_get("scope_key")?);
        let head: u64 = row.try_get("last_message_seq")?;
        let message = row
            .try_get::<Option<u64>, _>("seq")?
            .map(|_| rows::stored_message(row))
            .transpose()?;
        by_key.insert(key, (head, message));
    }
    Ok(threads
        .iter()
        .zip(scopes)
        .map(|(thread, scope)| {
            let (head, message) = by_key.get(&scope).cloned().unwrap_or_default();
            MessageTail {
                thread: thread.clone(),
                head,
                message,
            }
        })
        .collect())
}

/// The ordinality identifies an exact pair, including duplicates across scopes.
/// Return the body only once per pair, even for parallel assistant calls.
pub(super) async fn public_messages(
    store: &MysqlStore,
    keys: &[(stonetread_core::ThreadId, stonetread_core::MessageId)],
) -> Res<Vec<Option<StoredMessage>>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT CAST(p.pos AS UNSIGNED) AS pos, m.seq, m.created_at, \
         CAST(IF(c.ordinal > 0, NULL, m.body) AS JSON) AS body, \
         (SELECT mr.run_key FROM st_runs mr WHERE mr.id = m.run_id) AS run_key, \
         c.ordinal, {} \
         FROM JSON_TABLE(?, '$[*]' COLUMNS (pos FOR ORDINALITY, \
             sk VARCHAR(129) CHARACTER SET ascii COLLATE ascii_bin PATH '$[0]', \
             mk VARCHAR(128) CHARACTER SET ascii COLLATE ascii_bin PATH '$[1]')) AS p \
         JOIN st_execution_scopes t ON t.scope_key = p.sk AND t.deleted_at IS NULL \
         JOIN st_messages m ON m.scope_id = t.id AND m.for_agent_key = '' \
           AND m.message_key = p.mk AND m.visible = 1 AND m.seq > 0 \
         LEFT JOIN st_tool_calls c ON m.role = 'assistant' AND c.scope_id = m.scope_id \
           AND c.message_seq = m.seq",
        rows::MESSAGE_CALL_COLUMNS,
    );
    let found = sqlx::query(AssertSqlSafe(sql))
        .bind(serde_json::json!(keys).to_string())
        .fetch_all(&store.pool)
        .await?;
    // MySQL filesort can exhaust its buffer on large JSON or tool arguments.
    let mut result = vec![None; keys.len()];
    let mut calls = Vec::new();
    for row in &found {
        let pos: u64 = row.try_get("pos")?;
        let index = usize::try_from(pos)
            .ok()
            .and_then(|n| n.checked_sub(1))
            .filter(|&i| i < keys.len())
            .ok_or_else(|| Error::store("unexpected message position"))?;
        let ordinal: Option<u16> = row.try_get("ordinal")?;
        if ordinal.unwrap_or_default() == 0 {
            result[index] = Some(rows::stored_message(row)?);
        }
        if let Some(ordinal) = ordinal {
            calls.push((index, ordinal, rows::message_call(row)?));
        }
    }
    calls.sort_unstable_by_key(|(i, ordinal, _)| (*i, *ordinal));
    for (index, _, call) in calls {
        let row = result[index]
            .as_mut()
            .ok_or_else(|| Error::store("missing assistant message"))?;
        row.message.tool_calls.push(call);
    }
    Ok(result)
}

/// RD1, RD7: in `seq` order, with an assistant message's tool calls filled back in from their
/// rows in ordinal order (`toolset` from the name, connection identity and destination from the call).
pub(super) async fn messages(store: &MysqlStore, query: &MessageQuery) -> Res<Vec<StoredMessage>> {
    // Without assistant messages the page is one statement, already a single snapshot.
    if !query.roles.is_empty() && !query.roles.contains(&Role::Assistant) {
        let mut conn = store.pool.acquire().await?;
        return messages_on(&mut conn, query).await;
    }
    let query = query.clone();
    consistent_read(store, move |conn| {
        Box::pin(async move { messages_on(conn, &query).await })
    })
    .await
}

/// The statement of a message read and its parameters. A thread's messages are read in `seq`
/// order by the primary key; a run's by `ix_messages_run` (F4 of the performance review),
/// whose entries carry the primary key `(scope, seq)`, so they come in `seq` order too
/// and only the run's rows are read, however long the thread.
fn messages_statement(query: &MessageQuery) -> (String, Vec<Bind>) {
    let index = match (&query.public_id_hint, &query.run) {
        (Some(_), _) => "uq_messages_key",
        (None, Some(_)) => "ix_messages_run",
        (None, None) => "PRIMARY",
    };
    // Keep scope and run lookups uncorrelated. A top-level join makes MySQL
    // sort all messages in the run before LIMIT. Probe only the first call key
    // so parallel calls cannot consume a page or duplicate large bodies.
    let mut sql = format!(
        "SELECT {MESSAGE_COLUMNS}, CASE WHEN m.role = 'assistant' THEN \
         (SELECT c.scope_id FROM st_tool_calls c WHERE c.scope_id = m.scope_id \
          AND c.message_seq = m.seq LIMIT 1) END AS call_scope \
         FROM st_messages m FORCE INDEX ({index}) \
         WHERE m.scope_id = (SELECT id FROM st_execution_scopes WHERE scope_key = ?) AND m.seq > ?"
    );
    let mut binds = vec![
        Bind::Text(query.scope.storage_key().into_owned()),
        Bind::Number(query.after_seq),
    ];
    if let Some(id) = &query.public_id_hint {
        sql.push_str(" AND m.for_agent_key = '' AND m.message_key = ?");
        binds.push(Bind::Text(id.to_string()));
    }
    if let Some(run) = &query.run {
        sql.push_str(
            " AND m.run_id = (SELECT r.id FROM st_runs r JOIN st_execution_scopes t \
             ON t.id = r.scope_id WHERE t.scope_key = ? AND r.run_key = ?)",
        );
        binds.push(Bind::Text(query.scope.storage_key().into_owned()));
        binds.push(Bind::Text(run.to_string()));
    }
    if let Some(through) = query.through_seq {
        sql.push_str(" AND m.seq <= ?");
        binds.push(Bind::Number(through));
    }
    if let Some(agent) = &query.context_for {
        // Keep Message::is_read_by in sync. Older bodies omit incomplete when false.
        sql.push_str(
            " AND m.in_context = 1 AND m.for_agent_key IN ('', ?) \
                       AND COALESCE(m.body->>'$.incomplete', 'false') <> 'true'",
        );
        binds.push(Bind::Text(agent.to_string()));
    }
    if query.visible_only || query.public_id_hint.is_some() {
        sql.push_str(" AND m.visible = 1");
    }
    if !query.roles.is_empty() {
        let members = text_set(
            query
                .roles
                .iter()
                .map(|role| role.as_str().to_owned())
                .collect(),
            &mut binds,
        );
        let _ = write!(sql, " AND m.role IN ({members})");
    }
    sql.push_str(" ORDER BY m.seq");
    if let Some(limit) = query.limit {
        sql.push_str(" LIMIT ?");
        binds.push(Bind::Number(u64::from(limit)));
    }
    (sql, binds)
}

async fn messages_on(conn: &mut MySqlConnection, query: &MessageQuery) -> Res<Vec<StoredMessage>> {
    let (sql, binds) = messages_statement(query);
    let found = query_with(sql, &binds).fetch_all(&mut *conn).await?;
    let mut messages = Vec::with_capacity(found.len());
    let mut call_scope = None;
    let mut with_calls = Vec::new();
    for row in found {
        let message = rows::stored_message(&row)?;
        if let Some(scope) = row.try_get::<Option<u64>, _>("call_scope")? {
            call_scope = Some(scope);
            with_calls.push(message.seq);
        }
        messages.push(message);
    }
    let Some(thread) = call_scope else {
        return Ok(messages);
    };
    let mut binds = vec![Bind::Number(thread)];
    let members = number_set(with_calls, &mut binds);
    let sql = format!(
        "SELECT c.message_seq, {} FROM st_tool_calls c FORCE INDEX (PRIMARY) \
         WHERE c.scope_id = ? AND c.message_seq IN ({members}) ORDER BY c.message_seq, c.ordinal",
        rows::MESSAGE_CALL_COLUMNS,
    );
    let found = query_with(sql, &binds).fetch_all(&mut *conn).await?;
    let mut calls: HashMap<u64, Vec<ToolCall>> = HashMap::new();
    for row in &found {
        calls
            .entry(row.try_get("message_seq")?)
            .or_default()
            .push(rows::message_call(row)?);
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
         JOIN st_execution_scopes t ON t.id = c.scope_id WHERE t.scope_key = ?"
    );
    let mut binds = vec![Bind::Text(query.scope.storage_key().into_owned())];
    if let Some(ids) = &query.ids {
        let members = text_set(ids.iter().map(ToString::to_string).collect(), &mut binds);
        let _ = write!(sql, " AND c.tool_call_key IN ({members})");
    }
    if let Some(run) = &query.run {
        sql.push_str(" AND c.run_id = (SELECT cr.id FROM st_runs cr WHERE cr.scope_id = c.scope_id AND cr.run_key = ?)");
        binds.push(Bind::Text(run.to_string()));
    }
    if let Some(agent) = &query.agent {
        sql.push_str(
            " AND EXISTS (SELECT 1 FROM st_runs ca WHERE ca.id = c.run_id AND ca.agent_key = ?)",
        );
        binds.push(Bind::Text(agent.to_string()));
    }
    if !query.statuses.is_empty() {
        let members = text_set(
            query
                .statuses
                .iter()
                .map(|status| status.as_str().to_owned())
                .collect(),
            &mut binds,
        );
        let _ = write!(sql, " AND c.status IN ({members})");
    }
    if query.without_result {
        sql.push_str(" AND c.result_seq IS NULL");
    }
    if query.ids.is_none() {
        sql.push_str(" ORDER BY c.message_seq, c.ordinal");
    }
    (sql, binds)
}

/// Read the private journals admitted under this parent. Both pending status
/// and exact question keys have indexes starting with the execution scope.
pub(super) async fn delegated_questions(
    store: &MysqlStore,
    thread: &stonetread_core::ThreadId,
    ids: &[stonetread_core::QuestionId],
) -> Res<Vec<QuestionRecord>> {
    let mut sql = sqlx::QueryBuilder::<sqlx::MySql>::new(format!(
        "SELECT {QUESTION_COLUMNS} FROM st_execution_scopes p \
         JOIN st_execution_scopes t ON t.parent_scope_id = p.id \
         JOIN st_questions q ON q.scope_id = t.id \
         WHERE p.deleted_at IS NULL AND t.deleted_at IS NULL \
         AND q.blocking = 1 AND q.gates_call = 1 AND p.scope_key = "
    ));
    sql.push_bind(ExecutionScope::from(thread).storage_key().into_owned());
    if ids.is_empty() {
        sql.push(" AND q.status = 'pending'");
    } else {
        sql.push(" AND q.question_key IN (");
        bind_text_list(&mut sql, ids.iter().map(ToString::to_string).collect());
        sql.push(")");
    }
    let found = sql.build().fetch_all(&store.pool).await?;
    let mut questions = found.iter().map(rows::question).collect::<Res<Vec<_>>>()?;
    questions.retain(|q| crate::checks::delegated_question(q, thread));
    Ok(questions)
}

/// Read candidates directly through the responder index, including
/// standalone runs. A delegated question must still be under its parent.
pub(super) async fn question_candidates(
    store: &MysqlStore,
    query: &stonetread_core::store::QuestionSearch,
    known: &std::collections::BTreeMap<String, (stonetread_core::ThreadId, u64)>,
) -> Res<(stonetread_core::store::QuestionBatch, Vec<String>)> {
    let mut sql = sqlx::QueryBuilder::<sqlx::MySql>::new(format!(
        "SELECT {QUESTION_COLUMNS}, p.scope_key AS parent_key FROM st_questions q \
         JOIN st_execution_scopes t ON t.id=q.scope_id \
         LEFT JOIN st_execution_scopes p ON p.id=t.parent_scope_id \
         WHERE t.deleted_at IS NULL AND t.archived_at IS NULL \
         AND (t.parent_scope_id IS NULL OR (p.id IS NOT NULL AND p.deleted_at IS NULL AND p.archived_at IS NULL)) \
         AND q.status='pending' AND q.blocking=1 AND q.gates_call=1 \
         AND q.kind IN ('approval','input','retry') \
         AND (q.expires_at IS NULL OR q.expires_at>"
    ));
    let now = time::OffsetDateTime::from(query.now);
    sql.push_bind(now).push(")");
    // A cancelled or expired parent cannot keep offering a child decision.
    sql.push(" AND (p.id IS NULL OR q.body->>'$.origin.subagent' IS NULL \
         OR JSON_TYPE(q.body->'$.origin.subagent')='NULL' OR EXISTS (SELECT 1 FROM st_questions parent \
         WHERE parent.scope_id=p.id AND parent.status='pending' AND parent.kind='subagent' \
         AND parent.body->>'$.subagent.run_id'=q.body->>'$.origin.subagent' \
         AND (parent.expires_at IS NULL OR parent.expires_at>").push_bind(now).push(")))");
    if !query.recheck.is_empty() {
        sql.push(" AND q.id IN (");
        let mut ids = sql.separated(",");
        for id in padded(query.recheck.clone()) {
            ids.push_bind(id);
        }
        sql.push(")");
    }
    if let Some(by) = &query.responder {
        sql.push(" AND q.responder_key=").push_bind(by.id());
    }
    if let Some(thread) = &query.thread {
        sql.push(" AND COALESCE(p.scope_key,t.scope_key)=")
            .push_bind(thread.as_str());
    }
    if let Some(run) = &query.run {
        sql.push(" AND t.scope_key=")
            .push_bind(run.scope.storage_key().into_owned())
            .push(" AND q.run_id=(SELECT r.id FROM st_runs r WHERE r.scope_id=t.id AND r.run_key=")
            .push_bind(run.run_id.as_str())
            .push(")");
    }
    if let Some(kind) = query.kind {
        sql.push(" AND q.kind=").push_bind(kind.as_str());
    }
    if let Some(id) = &query.task {
        sql.push(" AND q.body->>'$.origin.task'=")
            .push_bind(id.as_str());
    }
    if let Some(id) = &query.agent_instance {
        sql.push(" AND q.body->>'$.agent_instance'=")
            .push_bind(id.as_str());
    }
    if let Some((at, order)) = query.after {
        let at = time::OffsetDateTime::from(at);
        sql.push(" AND (q.created_at>")
            .push_bind(at)
            .push(" OR (q.created_at=")
            .push_bind(at)
            .push(" AND q.id>")
            .push_bind(order)
            .push("))");
    }
    sql.push(" ORDER BY q.created_at,q.id LIMIT ")
        .push_bind(query.limit);
    let rows = sql.build().fetch_all(&store.pool).await?;
    let items = rows
        .iter()
        .map(|row| {
            let q = rows::question(row)?;
            let parent = row
                .try_get::<Option<String>, _>("parent_key")?
                .map(ExecutionScope::from_storage_key);
            crate::checks::question_parent(&q, parent.as_ref())?;
            Ok((row.try_get("id")?, q))
        })
        .collect::<Res<Vec<_>>>()?;
    let mut batch = stonetread_core::store::QuestionBatch {
        items,
        ..Default::default()
    };
    let unchanged = super::team::active_roots(store, known, &mut batch).await?;
    Ok((batch, unchanged))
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
    // One run's questions are few: they are read by `ix_questions_run` (in `id` order, the
    // primary key the index ends with), not by walking the thread's (a response that waits for
    // sub-agents reads them about once a second).
    let index = if query.run.is_some() {
        "ix_questions_run"
    } else {
        "ix_questions_scope"
    };
    let mut sql = sqlx::QueryBuilder::<sqlx::MySql>::new(format!(
        "SELECT {QUESTION_COLUMNS} FROM st_questions q FORCE INDEX ({index}) JOIN st_execution_scopes t ON t.id = q.scope_id WHERE t.scope_key = "
    ));
    sql.push_bind(query.scope.storage_key().into_owned());
    if let Some(ids) = &query.ids {
        sql.push(" AND q.question_key IN (");
        bind_text_list(&mut sql, ids.iter().map(ToString::to_string).collect());
        sql.push(")");
    }
    if let Some(status) = query.status {
        sql.push(" AND q.status = ").push_bind(status.as_str());
    }
    if let Some(agent) = &query.agent {
        sql.push(" AND q.agent_key = ").push_bind(agent.as_str());
    }
    if let Some(call) = &query.tool_call {
        sql.push(" AND q.tool_call_key = ").push_bind(call.as_str());
    }
    if let Some(blocking) = query.blocking {
        sql.push(" AND q.blocking = ").push_bind(blocking);
    }
    if let Some(kind) = query.kind {
        sql.push(" AND q.kind = ").push_bind(kind.as_str());
    }
    if let Some(run) = &query.run {
        // Not correlated with `q`, so the run's row id is known before `q` is read.
        sql.push(
            " AND q.run_id = (SELECT qr.id FROM st_runs qr JOIN st_execution_scopes qt \
             ON qt.id = qr.scope_id WHERE qt.scope_key = ",
        )
        .push_bind(query.scope.storage_key().into_owned())
        .push(" AND qr.run_key = ")
        .push_bind(run.to_string())
        .push(")");
    }
    sql.push(" ORDER BY q.id");
    let found = sql.build().fetch_all(&store.pool).await?;
    found.iter().map(rows::question).collect()
}

/// RD6: the one with the highest `through_seq`.
pub(super) async fn latest_compaction(
    store: &MysqlStore,
    scope: &ExecutionScope,
    agent: &AgentKey,
) -> Res<Option<CompactionRecord>> {
    let sql = format!(
        "SELECT {COMPACTION_COLUMNS} FROM st_compactions k JOIN st_execution_scopes t ON t.id = k.scope_id \
         WHERE t.scope_key = ? AND k.agent_key = ? AND k.context_usable ORDER BY k.through_seq DESC LIMIT 1"
    );
    let found = sqlx::query(AssertSqlSafe(sql))
        .bind(scope.storage_key())
        .bind(agent.as_str())
        .fetch_optional(&store.pool)
        .await?;
    found.as_ref().map(rows::compaction).transpose()
}

pub(super) async fn model_calls(store: &MysqlStore, run: &RunRef) -> Res<Vec<ModelCallRecord>> {
    let sql = format!(
        "SELECT {MODEL_CALL_COLUMNS} FROM st_model_calls mc FORCE INDEX (ix_model_calls_run) \
         JOIN st_runs r ON r.id = mc.run_id \
         JOIN st_execution_scopes t ON t.id = r.scope_id WHERE t.scope_key = ? AND r.run_key = ? \
         ORDER BY mc.id"
    );
    let found = sqlx::query(AssertSqlSafe(sql))
        .bind(run.scope.storage_key())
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
    scope: &ExecutionScope,
    after_seq: u64,
    through_seq: Option<u64>,
    limit: u32,
) -> Res<Vec<StoredEvent>> {
    let sql = format!(
        "SELECT {EVENT_COLUMNS} FROM st_events e FORCE INDEX (PRIMARY) WHERE e.scope_id = (SELECT s.id FROM st_execution_scopes s WHERE s.scope_key = ?) AND e.seq > ? \
         AND e.seq <= ? ORDER BY e.seq LIMIT ?"
    );
    let found = sqlx::query(AssertSqlSafe(sql))
        .bind(scope.storage_key())
        .bind(after_seq)
        .bind(through_seq.unwrap_or(u64::MAX))
        .bind(limit)
        .fetch_all(&store.pool)
        .await?;
    found.iter().map(rows::event).collect()
}

/// Fetch the payloads only after selecting the byte-bounded prefix.
pub(super) async fn event_page(
    store: &MysqlStore,
    scope: &ExecutionScope,
    after: u64,
    through: Option<u64>,
    count: u32,
    bytes: usize,
) -> Res<Vec<StoredEvent>> {
    let sql = format!("WITH sizes AS (
        SELECT seq, OCTET_LENGTH(CAST(payload AS CHAR CHARACTER SET utf8mb4)) AS bytes
        FROM st_events WHERE scope_id = (SELECT id FROM st_execution_scopes WHERE scope_key = ?) AND seq > ? AND seq <= ? ORDER BY seq LIMIT ?
    ), prefix AS (SELECT seq, ROW_NUMBER() OVER (ORDER BY seq) AS pos,
        SUM(bytes) OVER (ORDER BY seq) AS total FROM sizes)
    SELECT {EVENT_COLUMNS} FROM prefix p JOIN st_events e ON e.scope_id = (SELECT id FROM st_execution_scopes WHERE scope_key = ?) AND e.seq = p.seq
    WHERE p.pos = 1 OR p.total <= ? ORDER BY e.seq");
    let rows = sqlx::query(AssertSqlSafe(sql))
        .bind(scope.storage_key())
        .bind(after)
        .bind(through.unwrap_or(u64::MAX))
        .bind(count)
        .bind(scope.storage_key())
        .bind(u64::try_from(bytes).unwrap_or(u64::MAX))
        .fetch_all(&store.pool)
        .await?;
    rows.iter().map(rows::event).collect()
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
    // Select eligible IDs before LIMIT. Deletion keeps the conversation row
    // and can leave summaries in place until the last purge chunk.
    let mut sql = String::from(
        "WITH picked AS (SELECT r.id FROM st_runs r JOIN st_threads t ON t.id = r.scope_id
         JOIN st_execution_scopes owner ON owner.id = r.scope_id
         WHERE owner.deleted_at IS NULL AND r.status = 'succeeded'
           AND r.summary IS NOT NULL AND r.summary_usable",
    );
    let mut binds = Vec::new();
    if let Some(agent) = &query.agent {
        sql.push_str(" AND r.agent_key = ?");
        binds.push(Bind::Text(agent.to_string()));
    }
    if let Some(threads) = &query.threads {
        let members = text_set(
            threads.iter().map(ToString::to_string).collect(),
            &mut binds,
        );
        let _ = write!(sql, " AND t.thread_key IN ({members})");
    }
    if let Some(limit) = query.limit {
        sql.push_str(" ORDER BY r.finished_at DESC, r.id DESC LIMIT ?");
        binds.push(Bind::Number(u64::from(limit)));
    }
    let _ = write!(sql, ") SELECT {SUMMARY_COLUMNS} {PICKED_RUNS}");
    let rows = query_with(sql, &binds).fetch_all(&store.pool).await?;
    let mut summaries = Vec::with_capacity(rows.len());
    for row in &rows {
        if let Some(summary) = rows::summary_row(row)? {
            summaries.push((row.try_get::<u64, _>("id")?, summary));
        }
    }
    summaries.sort_unstable_by_key(|(id, summary)| std::cmp::Reverse((summary.finished_at, *id)));
    Ok(summaries.into_iter().map(|(_, summary)| summary).collect())
}

#[cfg(test)]
mod tests {
    use super::{calls_statement, messages_statement, query_with};
    use crate::testing::TestDatabase;
    use sqlx::{Executor, Row};
    use stonetread_core::{MessageQuery, ToolCallQuery};

    /// F4: a run's messages are read by `ix_messages_run`, in its order (no sort), whatever the
    /// thread's length; a thread's by the primary key.
    #[cfg_attr(
        not(stonetread_test_mysql),
        ignore = "requires STONETREAD_TEST_MYSQL_URL"
    )]
    #[tokio::test]
    async fn a_runs_messages_are_read_by_the_run_index() {
        let Some(database) = TestDatabase::create("st_unit").await else {
            return;
        };
        let pool = sqlx::MySqlPool::connect(&database.url()).await.unwrap();
        pool.execute(
            "SET SESSION cte_max_recursion_depth = 5000; \
             INSERT INTO st_execution_scopes (scope_key, created_at) VALUES ('t-1', UTC_TIMESTAMP(6)); \
             INSERT INTO st_runs (scope_id, run_key, agent_key, requested_by, status, request, \
             created_at) WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 100) \
             SELECT 1, CONCAT('r-', i), 'a', 'user:kim', 'succeeded', '{}', UTC_TIMESTAMP(6) FROM n; \
             INSERT INTO st_messages (scope_id, seq, message_key, run_id, role, body, created_at) \
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 3000) \
             SELECT 1, i, CONCAT('m-', i), 1 + (i % 100), 'assistant', '{}', UTC_TIMESTAMP(6) FROM n; \
             INSERT INTO st_tool_calls (scope_id, message_seq, ordinal, tool_call_key, run_id, name, arguments) \
             SELECT scope_id, seq, 0, CONCAT('call-', seq), run_id, 'files_read', '{}' \
             FROM st_messages WHERE MOD(seq, 10) = 6; \
             ANALYZE TABLE st_execution_scopes, st_runs, st_messages, st_tool_calls",
        )
        .await
        .unwrap();
        let explain = async |query: MessageQuery| {
            let (sql, binds) = messages_statement(&query);
            let plans = query_with(format!("EXPLAIN FORMAT=TRADITIONAL {sql}"), &binds)
                .fetch_all(&pool)
                .await
                .unwrap();
            // The first table can carry a filesort on another table's rows.
            for plan in &plans {
                if let Some(extra) = plan.try_get::<Option<String>, _>("Extra").unwrap() {
                    assert!(!extra.contains("filesort"), "{extra}");
                }
            }
            let probe = plans
                .iter()
                .find(|plan| plan.try_get::<String, _>("table").ok().as_deref() == Some("c"))
                .unwrap();
            assert_eq!(probe.try_get::<String, _>("key").unwrap(), "PRIMARY");
            let main = plans
                .iter()
                .find(|plan| plan.try_get::<String, _>("table").ok().as_deref() == Some("m"))
                .unwrap();
            main.try_get::<String, _>("key").unwrap()
        };
        let run = MessageQuery::new("t-1").run("r-7");
        assert_eq!(explain(run.clone()).await, "ix_messages_run");
        assert_eq!(explain(run.after_seq(10).limit(5)).await, "ix_messages_run");
        assert_eq!(explain(MessageQuery::new("t-1")).await, "PRIMARY");
        let mut lookup = MessageQuery::new("t-1").visible_only().limit(100);
        lookup.public_id_hint = Some("m-2999".into());
        assert_eq!(explain(lookup).await, "uq_messages_key");
        pool.close().await;
    }

    /// F10: tool calls asked for by id are read by `uq_tool_calls_key`, one row each, and not
    /// sorted; a thread's calls by the primary key, in its order.
    #[cfg_attr(
        not(stonetread_test_mysql),
        ignore = "requires STONETREAD_TEST_MYSQL_URL"
    )]
    #[tokio::test]
    async fn calls_by_id_are_read_by_the_unique_key() {
        let Some(database) = TestDatabase::create("st_unit").await else {
            return;
        };
        let pool = sqlx::MySqlPool::connect(&database.url()).await.unwrap();
        pool.execute(
            "SET SESSION cte_max_recursion_depth = 5000; \
             INSERT INTO st_execution_scopes (scope_key, created_at) VALUES ('t-1', UTC_TIMESTAMP(6)); \
             INSERT INTO st_runs (scope_id, run_key, agent_key, requested_by, status, request, \
             created_at) VALUES (1, 'r-1', 'a', 'user:kim', 'succeeded', '{}', UTC_TIMESTAMP(6)); \
             INSERT INTO st_messages (scope_id, seq, message_key, run_id, role, body, created_at) \
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 600) \
             SELECT 1, i, CONCAT('m-', i), 1, 'assistant', '{}', UTC_TIMESTAMP(6) FROM n; \
             INSERT INTO st_tool_calls (scope_id, message_seq, ordinal, tool_call_key, run_id, \
             name, arguments) WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n \
             WHERE i < 600) SELECT 1, i, 0, CONCAT('call-', i), 1, 'files_read', '{}' FROM n; \
             ANALYZE TABLE st_execution_scopes, st_runs, st_messages, st_tool_calls",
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
