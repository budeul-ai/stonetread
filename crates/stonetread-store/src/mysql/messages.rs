//! The transcript: messages and the tool calls they made.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::mysql::MySqlRow;
use sqlx::types::Json;
use sqlx::{MySql, MySqlConnection, QueryBuilder, Row};
use stonetread_core::JsonObject;
use stonetread_core::error::Error;
use stonetread_core::id::{AgentKey, Author, MessageId, RunId, SubagentId, ThreadId, ToolCallId};
use stonetread_core::message::{Activity, Message, Role, ToolCall};
use stonetread_core::store::{StoredMessage, ToolCallStatus, ToolCallUpdate};

use super::fault::{Fault, clip, corrupt};
use super::{CHUNK, TEXT_CHARS, runs, threads};

/// A message row with the key of its run. `$from` chooses the index, and `$filter`
/// continues the `WHERE` after `m.thread_id = `.
macro_rules! select_messages {
    ($from:literal, $filter:literal) => {
        concat!(
            "SELECT m.seq, m.message_key, m.role, m.author, m.content, m.content_parts, \
             m.tool_call_key, m.activity_type, m.subagent_key, m.in_context, m.visible, \
             m.audience, m.metadata, m.created_at, r.run_key \
             FROM ",
            $from,
            " LEFT JOIN st_runs r ON r.id = m.run_id WHERE m.thread_id = ",
            $filter
        )
    };
}

/// A tool call row. `$from` and `$filter` as in [`select_messages`].
macro_rules! select_tool_calls {
    ($from:literal, $filter:literal) => {
        concat!(
            "SELECT message_seq, tool_call_key, name, arguments, metadata FROM ",
            $from,
            " WHERE thread_id = ",
            $filter
        )
    };
}

/// Where a batch of new messages goes.
struct Batch {
    thread_id: u64,
    run_id: Option<u64>,
    first_seq: u64,
    at: DateTime<Utc>,
}

pub(super) async fn append(
    conn: &mut MySqlConnection,
    thread: &ThreadId,
    run: Option<&RunId>,
    messages: &[Message],
) -> Result<Vec<StoredMessage>, Fault> {
    let locked = threads::lock(conn, thread).await?;
    let run_id = match run {
        Some(run) => Some(runs::id_of(conn, run).await?),
        None => None,
    };
    let mut stored = already_stored(conn, locked.id, messages).await?;
    // A message that comes twice in one call is added once, like one that comes twice
    // in two calls.
    let mut taken = HashSet::new();
    let fresh: Vec<&Message> = messages
        .iter()
        .filter(|message| !stored.contains_key(&message.id) && taken.insert(&message.id))
        .collect();
    if !fresh.is_empty() {
        let (last_seq, at) = take_seqs(conn, locked.id, fresh.len()).await?;
        let first_seq = last_seq + 1 - count(fresh.len());
        let batch = Batch { thread_id: locked.id, run_id, first_seq, at };
        insert_messages(conn, &batch, &fresh).await?;
        insert_tool_calls(conn, &batch, &fresh)
            .await
            .map_err(|fault| tool_call_in_use(fault, thread))?;
        for (seq, message) in (first_seq..).zip(fresh) {
            let message = message.clone();
            let row = StoredMessage { seq, run: run.cloned(), created_at: at, message };
            stored.insert(row.message.id.clone(), row);
        }
    }
    Ok(messages.iter().filter_map(|message| stored.get(&message.id).cloned()).collect())
}

pub(super) async fn after(
    conn: &mut MySqlConnection,
    thread: &ThreadId,
    after_seq: u64,
) -> Result<Vec<StoredMessage>, Fault> {
    let thread_id = threads::id_of(conn, thread).await?;
    let rows = sqlx::query(select_messages!(
        "st_messages m FORCE INDEX (PRIMARY)",
        "? AND m.seq > ? ORDER BY m.seq"
    ))
    .bind(thread_id)
    .bind(after_seq)
    .fetch_all(&mut *conn)
    .await?;
    let mut messages = rows.iter().map(stored_message).collect::<Result<Vec<_>, _>>()?;
    let Some(last_seq) = messages.last().map(|message| message.seq) else {
        return Ok(messages);
    };
    // Up to the last message read and no further: a message that arrived between the
    // two reads is not in `messages`, and its calls would have nowhere to go.
    let calls = sqlx::query(select_tool_calls!(
        "st_tool_calls FORCE INDEX (PRIMARY)",
        "? AND message_seq > ? AND message_seq <= ? ORDER BY message_seq, ordinal"
    ))
    .bind(thread_id)
    .bind(after_seq)
    .bind(last_seq)
    .fetch_all(&mut *conn)
    .await?;
    attach(&mut messages, &calls)?;
    Ok(messages)
}

pub(super) async fn update_activity(
    conn: &mut MySqlConnection,
    thread: &ThreadId,
    message: &Message,
) -> Result<(), Fault> {
    let thread_id = threads::id_of(conn, thread).await?;
    let activity = message.activity.as_ref();
    sqlx::query(
        "UPDATE st_messages SET activity_type = ?, content_parts = ? \
         WHERE thread_id = ? AND message_key = ? AND role = 'activity'",
    )
    .bind(activity.map(|activity| activity.kind.as_str()))
    .bind(activity.map(|activity| Json(&activity.content)))
    .bind(thread_id)
    .bind(message.id.as_str())
    .execute(conn)
    .await?;
    Ok(())
}

pub(super) async fn update_tool_call(
    conn: &mut MySqlConnection,
    thread: &ThreadId,
    call: &ToolCallId,
    update: &ToolCallUpdate,
) -> Result<(), Fault> {
    let thread_id = threads::id_of(conn, thread).await?;
    let running = update.status == ToolCallStatus::Running;
    let over = matches!(
        update.status,
        ToolCallStatus::Succeeded
            | ToolCallStatus::Failed
            | ToolCallStatus::Rejected
            | ToolCallStatus::Cancelled
    );
    sqlx::query(
        "UPDATE st_tool_calls SET status = ?, executor = ?, result_seq = ?, error = ?, \
         started_at = IF(?, COALESCE(started_at, UTC_TIMESTAMP(6)), started_at), \
         finished_at = IF(?, UTC_TIMESTAMP(6), NULL) \
         WHERE thread_id = ? AND tool_call_key = ?",
    )
    .bind(update.status.as_str())
    .bind(if update.client { "client" } else { "server" })
    .bind(update.result_seq)
    .bind(update.error.as_deref().map(|error| clip(error, TEXT_CHARS)))
    .bind(running)
    .bind(over)
    .bind(thread_id)
    .bind(call.as_str())
    .execute(conn)
    .await?;
    Ok(())
}

/// The messages of `messages` that the thread already holds, by id, as they are stored.
async fn already_stored(
    conn: &mut MySqlConnection,
    thread_id: u64,
    messages: &[Message],
) -> Result<HashMap<MessageId, StoredMessage>, Fault> {
    let mut found = Vec::new();
    for chunk in messages.chunks(CHUNK) {
        let mut sql = QueryBuilder::<MySql>::new(select_messages!("st_messages m", ""));
        sql.push_bind(thread_id).push(" AND m.message_key IN (");
        let mut keys = sql.separated(", ");
        for message in chunk {
            keys.push_bind(message.id.as_str());
        }
        sql.push(")");
        for row in sql.build().fetch_all(&mut *conn).await? {
            found.push(stored_message(&row)?);
        }
    }
    let seqs: Vec<u64> = found.iter().map(|message| message.seq).collect();
    for chunk in seqs.chunks(CHUNK) {
        let mut sql = QueryBuilder::<MySql>::new(select_tool_calls!("st_tool_calls", ""));
        sql.push_bind(thread_id).push(" AND message_seq IN (");
        let mut list = sql.separated(", ");
        for seq in chunk {
            list.push_bind(*seq);
        }
        sql.push(") ORDER BY message_seq, ordinal");
        let calls = sql.build().fetch_all(&mut *conn).await?;
        attach(&mut found, &calls)?;
    }
    Ok(found.into_iter().map(|message| (message.message.id.clone(), message)).collect())
}

/// Hands out the next `count` seqs of the thread, and returns the last of them with the
/// database's time. The thread's row counts them, so they have no gaps and no repeats
/// whoever else is writing; a transaction that rolls back gives its seqs back.
async fn take_seqs(
    conn: &mut MySqlConnection,
    thread_id: u64,
    count: usize,
) -> Result<(u64, DateTime<Utc>), Fault> {
    let done = sqlx::query(
        "UPDATE st_threads SET message_seq = LAST_INSERT_ID(message_seq + ?) WHERE id = ?",
    )
    .bind(self::count(count))
    .bind(thread_id)
    .execute(&mut *conn)
    .await?;
    if done.rows_affected() != 1 {
        // LAST_INSERT_ID() would answer with a number from some earlier statement.
        return Err(corrupt("a thread's row went missing while it was locked"));
    }
    let row = sqlx::query("SELECT LAST_INSERT_ID(), UTC_TIMESTAMP(6)").fetch_one(conn).await?;
    Ok((row.try_get(0)?, row.try_get(1)?))
}

fn count(len: usize) -> u64 {
    u64::try_from(len).unwrap_or(u64::MAX)
}

async fn insert_messages(
    conn: &mut MySqlConnection,
    batch: &Batch,
    messages: &[&Message],
) -> Result<(), Fault> {
    let mut seq = batch.first_seq;
    for chunk in messages.chunks(CHUNK) {
        let mut sql = QueryBuilder::<MySql>::new(
            "INSERT INTO st_messages (thread_id, seq, message_key, run_id, role, author, \
             content, content_parts, tool_call_key, activity_type, subagent_key, in_context, \
             visible, audience, metadata, created_at) ",
        );
        sql.push_values(chunk, |mut row, message| {
            let activity = message.activity.as_ref();
            row.push_bind(batch.thread_id)
                .push_bind(seq)
                .push_bind(message.id.as_str())
                .push_bind(batch.run_id)
                .push_bind(message.role.as_str())
                .push_bind(message.author.as_ref().map(Author::as_str))
                .push_bind(text(&message.content))
                .push_bind(activity.map(|activity| Json(&activity.content)))
                .push_bind(message.tool_call_id.as_ref().map(ToolCallId::as_str))
                .push_bind(activity.map(|activity| activity.kind.as_str()))
                .push_bind(message.subagent.as_ref().map(SubagentId::as_str))
                .push_bind(message.in_context)
                .push_bind(message.visible)
                .push_bind(message.audience.as_ref().map(AgentKey::as_str))
                .push_bind(object(&message.metadata))
                .push_bind(batch.at);
            seq += 1;
        });
        sql.build().execute(&mut *conn).await?;
    }
    Ok(())
}

async fn insert_tool_calls(
    conn: &mut MySqlConnection,
    batch: &Batch,
    messages: &[&Message],
) -> Result<(), Fault> {
    let mut calls = Vec::new();
    for (seq, message) in (batch.first_seq..).zip(messages) {
        for (ordinal, call) in message.tool_calls.iter().enumerate() {
            let ordinal = u16::try_from(ordinal).map_err(|_| {
                Error::Invalid(format!("message `{}` makes too many tool calls", message.id))
            })?;
            calls.push((seq, ordinal, call));
        }
    }
    for chunk in calls.chunks(CHUNK) {
        let mut sql = QueryBuilder::<MySql>::new(
            "INSERT INTO st_tool_calls (thread_id, message_seq, ordinal, tool_call_key, \
             run_id, name, arguments, metadata, created_at) ",
        );
        sql.push_values(chunk, |mut row, (seq, ordinal, call)| {
            let title = call.title.as_ref().map(|title| Json(json!({ "title": title })));
            row.push_bind(batch.thread_id)
                .push_bind(*seq)
                .push_bind(*ordinal)
                .push_bind(call.id.as_str())
                .push_bind(batch.run_id)
                .push_bind(call.name.as_str())
                .push_bind(call.arguments.as_str())
                .push_bind(title)
                .push_bind(batch.at);
        });
        sql.build().execute(&mut *conn).await?;
    }
    Ok(())
}

/// A tool call is known by its id within its thread, so the id can be used once there.
fn tool_call_in_use(fault: Fault, thread: &ThreadId) -> Fault {
    if fault.duplicate_key() == Some("uq_tool_calls_key") {
        Error::Invalid(format!("a tool call id is already in use in thread `{thread}`")).into()
    } else {
        fault
    }
}

/// Text as it is stored: no text is NULL.
fn text(content: &str) -> Option<&str> {
    (!content.is_empty()).then_some(content)
}

/// A JSON object as it is stored: an empty one is NULL.
pub(super) fn object(object: &JsonObject) -> Option<Json<&JsonObject>> {
    (!object.is_empty()).then_some(Json(object))
}

fn stored_message(row: &MySqlRow) -> Result<StoredMessage, Fault> {
    let role: &str = row.try_get("role")?;
    let role = Role::parse(role).ok_or_else(|| corrupt(format!("message role `{role}`")))?;
    let activity = match row.try_get::<Option<String>, _>("activity_type")? {
        Some(kind) => {
            let content: Option<Json<JsonObject>> = row.try_get("content_parts")?;
            Some(Activity { kind, content: content.map(|Json(content)| content).unwrap_or_default() })
        }
        None => None,
    };
    let metadata: Option<Json<JsonObject>> = row.try_get("metadata")?;
    let message = Message {
        id: MessageId::new(row.try_get::<String, _>("message_key")?),
        role,
        author: row.try_get::<Option<String>, _>("author")?.map(Author::new),
        content: row.try_get::<Option<String>, _>("content")?.unwrap_or_default(),
        tool_calls: Vec::new(),
        tool_call_id: row.try_get::<Option<String>, _>("tool_call_key")?.map(ToolCallId::new),
        activity,
        subagent: row.try_get::<Option<String>, _>("subagent_key")?.map(SubagentId::new),
        in_context: row.try_get("in_context")?,
        visible: row.try_get("visible")?,
        audience: row.try_get::<Option<String>, _>("audience")?.map(AgentKey::new),
        metadata: metadata.map(|Json(metadata)| metadata).unwrap_or_default(),
    };
    Ok(StoredMessage {
        seq: row.try_get("seq")?,
        run: row.try_get::<Option<String>, _>("run_key")?.map(RunId::new),
        created_at: row.try_get("created_at")?,
        message,
    })
}

/// Puts each tool call on the message that made it. `calls` come in call order.
fn attach(messages: &mut [StoredMessage], calls: &[MySqlRow]) -> Result<(), Fault> {
    let places: HashMap<u64, usize> =
        messages.iter().enumerate().map(|(place, message)| (message.seq, place)).collect();
    for row in calls {
        let seq: u64 = row.try_get("message_seq")?;
        if let Some(&place) = places.get(&seq) {
            messages[place].message.tool_calls.push(tool_call(row)?);
        }
    }
    Ok(())
}

fn tool_call(row: &MySqlRow) -> Result<ToolCall, Fault> {
    let metadata: Option<Json<JsonObject>> = row.try_get("metadata")?;
    let title = metadata.and_then(|Json(metadata)| match metadata.get("title") {
        Some(Value::String(title)) => Some(title.clone()),
        _ => None,
    });
    Ok(ToolCall {
        id: ToolCallId::new(row.try_get::<String, _>("tool_call_key")?),
        name: row.try_get("name")?,
        arguments: row.try_get("arguments")?,
        title,
    })
}
