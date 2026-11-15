//! The questions runs leave for people, and their answers.

use std::collections::HashMap;

use serde_json::Value;
use sqlx::mysql::MySqlRow;
use sqlx::types::Json;
use sqlx::{MySql, MySqlConnection, QueryBuilder, Row};
use stonetread_core::JsonObject;
use stonetread_core::error::Error;
use stonetread_core::event::{Answer, AnswerStatus, Interrupt};
use stonetread_core::id::{AgentKey, Author, InterruptId, RunId, ThreadId, ToolCallId};
use stonetread_core::store::{InterruptRecord, InterruptStatus};

use super::CHUNK;
use super::fault::{Fault, corrupt};
use super::messages::object;
use super::runs::RunPlace;

/// An interrupt row with the keys of its thread and run. `$filter` is the `WHERE`.
macro_rules! select_interrupts {
    ($filter:literal) => {
        concat!(
            "SELECT i.interrupt_key, i.reason, i.tool_call_key, i.message, i.response_schema, \
             i.metadata, i.expires_at, i.agent_key, i.status, i.response, i.resolved_by, \
             t.thread_key, r.run_key \
             FROM st_interrupts i \
             JOIN st_threads t ON t.id = i.thread_id \
             JOIN st_runs r ON r.id = i.run_id \
             WHERE ",
            $filter
        )
    };
}

/// Records the questions a run ends on. Part of finishing the run.
pub(super) async fn open(
    conn: &mut MySqlConnection,
    run: &RunPlace,
    interrupts: &[Interrupt],
) -> Result<(), Fault> {
    for chunk in interrupts.chunks(CHUNK) {
        let mut sql = QueryBuilder::<MySql>::new(
            "INSERT INTO st_interrupts (interrupt_key, thread_id, run_id, agent_key, \
             tool_call_key, reason, message, response_schema, metadata, expires_at, created_at) ",
        );
        sql.push_values(chunk, |mut row, interrupt| {
            row.push_bind(interrupt.id.as_str())
                .push_bind(run.thread_id)
                .push_bind(run.id)
                .push_bind(run.agent.as_str())
                .push_bind(interrupt.tool_call.as_ref().map(ToolCallId::as_str))
                .push_bind(interrupt.reason.as_str())
                .push_bind(interrupt.message.as_deref())
                .push_bind(interrupt.response_schema.as_ref().map(Json))
                .push_bind(object(&interrupt.metadata))
                .push_bind(interrupt.expires_at)
                .push("UTC_TIMESTAMP(6)");
        });
        sql.build().execute(&mut *conn).await.map_err(|error| {
            let fault = Fault::from(error);
            if fault.duplicate_key() == Some("uq_interrupts_key") {
                Error::Invalid("an interrupt id is already in use".into()).into()
            } else {
                fault
            }
        })?;
    }
    Ok(())
}

pub(super) async fn pending(
    conn: &mut MySqlConnection,
    thread: &ThreadId,
) -> Result<Vec<InterruptRecord>, Fault> {
    let rows = sqlx::query(select_interrupts!(
        "t.thread_key = ? AND i.status = 'pending' ORDER BY i.id"
    ))
    .bind(thread.as_str())
    .fetch_all(conn)
    .await?;
    rows.iter().map(record).collect()
}

/// Records the answers, all or none. Each row is claimed by moving it out of `pending`;
/// of two transactions that try, the second waits for the first and then finds nothing
/// to move, which fails the whole of it.
pub(super) async fn answer(
    conn: &mut MySqlConnection,
    thread: &ThreadId,
    answers: &[Answer],
    by: Option<&Author>,
) -> Result<Vec<InterruptRecord>, Fault> {
    let thread_id: Option<u64> = sqlx::query_scalar("SELECT id FROM st_threads WHERE thread_key = ?")
        .bind(thread.as_str())
        .fetch_optional(&mut *conn)
        .await?;
    for answer in answers {
        let status = match answer.status {
            AnswerStatus::Resolved => InterruptStatus::Resolved,
            AnswerStatus::Cancelled => InterruptStatus::Cancelled,
        };
        // A thread that does not exist has no question waiting: NULL matches no row.
        let claimed = sqlx::query(
            "UPDATE st_interrupts SET status = ?, response = ?, resolved_by = ?, \
             resolved_at = UTC_TIMESTAMP(6) \
             WHERE interrupt_key = ? AND thread_id = ? AND status = 'pending'",
        )
        .bind(status.as_str())
        .bind(answer.payload.as_ref().map(Json))
        .bind(by.map(Author::as_str))
        .bind(answer.interrupt.as_str())
        .bind(thread_id)
        .execute(&mut *conn)
        .await?;
        if claimed.rows_affected() == 0 {
            return Err(Error::InterruptNotPending(answer.interrupt.clone()).into());
        }
    }
    answered(conn, answers).await
}

/// The answered questions, in the order of their answers.
async fn answered(
    conn: &mut MySqlConnection,
    answers: &[Answer],
) -> Result<Vec<InterruptRecord>, Fault> {
    let mut records = HashMap::with_capacity(answers.len());
    for chunk in answers.chunks(CHUNK) {
        let mut sql = QueryBuilder::<MySql>::new(select_interrupts!("i.interrupt_key IN ("));
        let mut keys = sql.separated(", ");
        for answer in chunk {
            keys.push_bind(answer.interrupt.as_str());
        }
        sql.push(")");
        for row in sql.build().fetch_all(&mut *conn).await? {
            let record = record(&row)?;
            records.insert(record.interrupt.id.clone(), record);
        }
    }
    answers
        .iter()
        .map(|answer| {
            records.remove(&answer.interrupt).ok_or_else(|| {
                corrupt(format!("interrupt `{}` is missing right after it was answered", answer.interrupt))
            })
        })
        .collect()
}

fn record(row: &MySqlRow) -> Result<InterruptRecord, Fault> {
    let status: &str = row.try_get("status")?;
    let status = InterruptStatus::parse(status)
        .ok_or_else(|| corrupt(format!("interrupt status `{status}`")))?;
    let response_schema: Option<Json<JsonObject>> = row.try_get("response_schema")?;
    let metadata: Option<Json<JsonObject>> = row.try_get("metadata")?;
    let response: Option<Json<Value>> = row.try_get("response")?;
    let interrupt = Interrupt {
        id: InterruptId::new(row.try_get::<String, _>("interrupt_key")?),
        reason: row.try_get("reason")?,
        tool_call: row.try_get::<Option<String>, _>("tool_call_key")?.map(ToolCallId::new),
        message: row.try_get("message")?,
        response_schema: response_schema.map(|Json(schema)| schema),
        metadata: metadata.map(|Json(metadata)| metadata).unwrap_or_default(),
        expires_at: row.try_get("expires_at")?,
    };
    Ok(InterruptRecord {
        interrupt,
        thread: ThreadId::new(row.try_get::<String, _>("thread_key")?),
        run: RunId::new(row.try_get::<String, _>("run_key")?),
        agent: AgentKey::new(row.try_get::<String, _>("agent_key")?),
        status,
        response: response.map(|Json(response)| response),
        resolved_by: row.try_get::<Option<String>, _>("resolved_by")?.map(Author::new),
    })
}
