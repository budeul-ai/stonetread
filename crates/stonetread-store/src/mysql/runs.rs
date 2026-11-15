//! Runs: starting them, finishing them, and noticing the ones whose worker is gone.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::mysql::MySqlRow;
use sqlx::types::Json;
use sqlx::{MySql, MySqlConnection, QueryBuilder, Row};
use stonetread_core::JsonObject;
use stonetread_core::error::Error;
use stonetread_core::id::{AgentKey, Author, RunId, ScopeKey, ThreadId};
use stonetread_core::model::Usage;
use stonetread_core::store::{
    FinishedRun, ModelCallRecord, NewRun, RunFinish, RunRecord, RunStatus,
};

use super::fault::{Fault, clip, corrupt};
use super::journal::{self, NewEntry};
use super::threads::{self, LockedThread};
use super::{CHUNK, TEXT_CHARS, interrupts};

/// The unique key that lets an agent have one run in flight in a thread.
const ONE_ACTIVE: &str = "uq_runs_one_active";
/// Where a run keeps the key of a parent that the store does not hold.
const UNKNOWN_PARENT: &str = "parent";
/// The widest `error_code` the schema takes, in characters.
const CODE_CHARS: usize = 64;

/// A run row with the keys of its thread, scope and parent. `$filter` is the `WHERE`.
macro_rules! select_runs {
    ($filter:literal) => {
        concat!(
            "SELECT r.run_key, t.thread_key, s.scope_key, r.agent_key, p.run_key AS parent_key, \
             r.status, r.initiator, r.model, r.input_through_seq, r.journal_seq_read, \
             r.journal_seq_seen, r.steps, r.input_tokens, r.output_tokens, r.reasoning_tokens, \
             r.cached_tokens, r.error_code, r.error_message, r.created_at, r.finished_at, \
             r.metadata \
             FROM st_runs r \
             JOIN st_threads t ON t.id = r.thread_id \
             JOIN st_scopes s ON s.id = r.scope_id \
             LEFT JOIN st_runs p ON p.id = r.parent_run_id \
             WHERE ",
            $filter
        )
    };
}

/// Where a run sits: what finishing it has to touch.
#[derive(Debug)]
pub(super) struct RunPlace {
    pub id: u64,
    pub thread_id: u64,
    pub scope_id: u64,
    pub agent: String,
}

/// What a run that starts now can see, and the run it follows.
struct Start {
    journal_seq_read: u64,
    journal_seq_seen: u64,
    parent_id: Option<u64>,
}

pub(super) async fn find(conn: &mut MySqlConnection, run: &RunId) -> Result<Option<RunRecord>, Fault> {
    let row = sqlx::query(select_runs!("r.run_key = ?"))
        .bind(run.as_str())
        .fetch_optional(conn)
        .await?;
    row.as_ref().map(record).transpose()
}

/// The run's id, for a row that points at it.
pub(super) async fn id_of(conn: &mut MySqlConnection, run: &RunId) -> Result<u64, Fault> {
    sqlx::query_scalar("SELECT id FROM st_runs WHERE run_key = ?")
        .bind(run.as_str())
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| Error::RunNotFound(run.clone()).into())
}

/// [`id_of`], holding the run's row against change until the transaction ends. For a
/// writer that goes on to lock a scope: it must have its run before its scope, as
/// everyone does, or it can deadlock with the run being finished.
pub(super) async fn hold(conn: &mut MySqlConnection, run: &RunId) -> Result<u64, Fault> {
    sqlx::query_scalar("SELECT id FROM st_runs WHERE run_key = ? FOR SHARE")
        .bind(run.as_str())
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| Error::RunNotFound(run.clone()).into())
}

pub(super) async fn create(conn: &mut MySqlConnection, new: &NewRun) -> Result<RunRecord, Fault> {
    let thread = threads::lock(conn, &new.thread).await?;
    let start = start(conn, &thread, new).await?;
    let id = match insert(conn, new, &thread, &start).await {
        Err(fault) if fault.duplicate_key() == Some(ONE_ACTIVE) => {
            if let Some(busy) = in_flight(conn, thread.id, &new.agent).await? {
                return Err(Error::AgentBusy { thread: new.thread.clone(), run: busy }.into());
            }
            // The run that was in the way ended between the two statements.
            insert(conn, new, &thread, &start).await
        }
        outcome => outcome,
    }
    .map_err(|fault| run_id_in_use(fault, &new.id))?;
    let row = sqlx::query(select_runs!("r.id = ?")).bind(id).fetch_one(conn).await?;
    record(&row)
}

/// Reads what the new run can see. The thread is locked, so no run starts or finishes in
/// it meanwhile, and this is the transaction's first plain read, so it sees every digest
/// that was committed before the run got its turn.
async fn start(
    conn: &mut MySqlConnection,
    thread: &LockedThread,
    new: &NewRun,
) -> Result<Start, Fault> {
    let row = sqlx::query(
        "SELECT s.journal_seq, \
         (SELECT MAX(r.journal_seq_read) FROM st_runs r \
          WHERE r.thread_id = ? AND r.agent_key = ?) AS seen, \
         (SELECT p.id FROM st_runs p WHERE p.run_key = ?) AS parent_id \
         FROM st_scopes s WHERE s.id = ?",
    )
    .bind(thread.id)
    .bind(new.agent.as_str())
    .bind(new.parent.as_ref().map(RunId::as_str))
    .bind(thread.scope_id)
    .fetch_one(conn)
    .await?;
    Ok(Start {
        journal_seq_read: row.try_get("journal_seq")?,
        journal_seq_seen: row.try_get::<Option<u64>, _>("seen")?.unwrap_or(0),
        parent_id: row.try_get("parent_id")?,
    })
}

async fn insert(
    conn: &mut MySqlConnection,
    new: &NewRun,
    thread: &LockedThread,
    start: &Start,
) -> Result<u64, Fault> {
    // A parent the store does not hold cannot be a foreign key. Its key is kept in the
    // metadata, so the run reads back with the parent it was given.
    let unknown_parent = match (&new.parent, start.parent_id) {
        (Some(parent), None) => Some(Json(json!({ UNKNOWN_PARENT: parent }))),
        _ => None,
    };
    let done = sqlx::query(
        "INSERT INTO st_runs (run_key, thread_id, scope_id, agent_key, parent_run_id, status, \
         initiator, model, agent_snapshot, input_through_seq, journal_seq_read, \
         journal_seq_seen, worker, metadata, heartbeat_at, created_at, started_at) \
         VALUES (?, ?, ?, ?, ?, 'running', ?, ?, ?, ?, ?, ?, ?, ?, \
         UTC_TIMESTAMP(6), UTC_TIMESTAMP(6), UTC_TIMESTAMP(6))",
    )
    .bind(new.id.as_str())
    .bind(thread.id)
    .bind(thread.scope_id)
    .bind(new.agent.as_str())
    .bind(start.parent_id)
    .bind(new.initiator.as_ref().map(Author::as_str))
    .bind(new.model.as_str())
    .bind(Json(&new.agent_snapshot))
    .bind(thread.message_seq)
    .bind(start.journal_seq_read)
    .bind(start.journal_seq_seen)
    .bind(new.worker.as_str())
    .bind(unknown_parent)
    .execute(conn)
    .await?;
    Ok(done.last_insert_id())
}

/// The agent's run in flight in the thread. A locking read, so it waits for whoever is
/// changing that run and then sees what they did.
async fn in_flight(
    conn: &mut MySqlConnection,
    thread_id: u64,
    agent: &AgentKey,
) -> Result<Option<RunId>, Fault> {
    let key: Option<String> = sqlx::query_scalar(
        "SELECT run_key FROM st_runs WHERE active_thread_id = ? AND agent_key = ? FOR SHARE",
    )
    .bind(thread_id)
    .bind(agent.as_str())
    .fetch_optional(conn)
    .await?;
    Ok(key.map(RunId::new))
}

fn run_id_in_use(fault: Fault, run: &RunId) -> Fault {
    if fault.duplicate_key() == Some("uq_runs_key") {
        Error::Invalid(format!("run id `{run}` is already in use")).into()
    } else {
        fault
    }
}

pub(super) async fn finish(
    conn: &mut MySqlConnection,
    run: &RunId,
    finish: &RunFinish,
) -> Result<FinishedRun, Fault> {
    let place = place(conn, run).await?;
    // The thread before the run, as everywhere. Nothing below is a plain read, so it
    // does not matter that the read above came before the lock.
    threads::lock_by_id(conn, place.thread_id).await?;
    if !close(conn, place.id, finish).await? {
        return Ok(FinishedRun { applied: false, journal_seq: None });
    }
    if let Some(state) = &finish.state {
        threads::set_state(conn, place.thread_id, state).await?;
    }
    interrupts::open(conn, &place, &finish.interrupts).await?;
    let journal_seq = match &finish.digest {
        Some(digest) => Some(leave_digest(conn, &place, digest).await?),
        None => None,
    };
    Ok(FinishedRun { applied: true, journal_seq })
}

async fn place(conn: &mut MySqlConnection, run: &RunId) -> Result<RunPlace, Fault> {
    let row = sqlx::query("SELECT id, thread_id, scope_id, agent_key FROM st_runs WHERE run_key = ?")
        .bind(run.as_str())
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| Error::RunNotFound(run.clone()))?;
    Ok(RunPlace {
        id: row.try_get("id")?,
        thread_id: row.try_get("thread_id")?,
        scope_id: row.try_get("scope_id")?,
        agent: row.try_get("agent_key")?,
    })
}

/// Moves the run out of flight. False when it was not in flight: someone finished it
/// first, and whoever does that is the only one to write what the run leaves behind.
async fn close(conn: &mut MySqlConnection, run_id: u64, finish: &RunFinish) -> Result<bool, Fault> {
    let (code, message) = match &finish.error {
        Some((code, message)) => (Some(clip(code, CODE_CHARS)), Some(clip(message, TEXT_CHARS))),
        None => (None, None),
    };
    let done = sqlx::query(
        "UPDATE st_runs SET status = ?, steps = ?, input_tokens = ?, output_tokens = ?, \
         reasoning_tokens = ?, cached_tokens = ?, error_code = ?, error_message = ?, \
         finished_at = UTC_TIMESTAMP(6) \
         WHERE id = ? AND status IN ('queued', 'running')",
    )
    .bind(finish.status.as_str())
    .bind(finish.steps)
    .bind(finish.usage.input_tokens)
    .bind(finish.usage.output_tokens)
    .bind(finish.usage.reasoning_tokens)
    .bind(finish.usage.cached_tokens)
    .bind(code)
    .bind(message)
    .bind(run_id)
    .execute(conn)
    .await?;
    Ok(done.rows_affected() == 1)
}

async fn leave_digest(
    conn: &mut MySqlConnection,
    place: &RunPlace,
    digest: &str,
) -> Result<u64, Fault> {
    let entry = NewEntry {
        kind: stonetread_core::store::JournalKind::RunDigest,
        agent: Some(&place.agent),
        thread_id: Some(place.thread_id),
        run_id: Some(place.id),
        content: digest,
    };
    let seq = journal::write(conn, place.scope_id, &entry).await?;
    sqlx::query("UPDATE st_runs SET journal_seq_written = ? WHERE id = ?")
        .bind(seq)
        .bind(place.id)
        .execute(conn)
        .await?;
    Ok(seq)
}

pub(super) async fn heartbeat(
    conn: &mut MySqlConnection,
    worker: &str,
    runs: &[RunId],
) -> Result<(), Fault> {
    for chunk in runs.chunks(CHUNK) {
        let mut sql = QueryBuilder::<MySql>::new(
            "UPDATE st_runs SET heartbeat_at = UTC_TIMESTAMP(6), worker = ",
        );
        sql.push_bind(worker).push(" WHERE status IN ('queued', 'running') AND run_key IN (");
        let mut keys = sql.separated(", ");
        for run in chunk {
            keys.push_bind(run.as_str());
        }
        sql.push(")");
        sql.build().execute(&mut *conn).await?;
    }
    Ok(())
}

/// Fails the runs in flight that have been silent since `silent_since`. The locking read
/// gives each such run to one caller only, when several runtimes start at once.
pub(super) async fn close_abandoned(
    conn: &mut MySqlConnection,
    silent_since: DateTime<Utc>,
) -> Result<Vec<RunRecord>, Fault> {
    let ids: Vec<u64> = sqlx::query_scalar(
        "SELECT id FROM st_runs \
         WHERE status IN ('queued', 'running') AND heartbeat_at < ? FOR UPDATE",
    )
    .bind(silent_since)
    .fetch_all(&mut *conn)
    .await?;
    let mut closed = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(CHUNK) {
        let mut sql = QueryBuilder::<MySql>::new(
            "UPDATE st_runs SET status = 'failed', error_code = 'worker_lost', \
             error_message = 'the process running this stopped', \
             finished_at = UTC_TIMESTAMP(6) WHERE id IN (",
        );
        push_ids(&mut sql, chunk);
        sql.build().execute(&mut *conn).await?;

        let mut sql = QueryBuilder::<MySql>::new(select_runs!("r.id IN ("));
        push_ids(&mut sql, chunk);
        sql.push(" ORDER BY r.id");
        for row in sql.build().fetch_all(&mut *conn).await? {
            closed.push(record(&row)?);
        }
    }
    Ok(closed)
}

fn push_ids(sql: &mut QueryBuilder<MySql>, ids: &[u64]) {
    let mut list = sql.separated(", ");
    for id in ids {
        list.push_bind(*id);
    }
    sql.push(")");
}

pub(super) async fn record_model_call(
    conn: &mut MySqlConnection,
    call: &ModelCallRecord,
) -> Result<(), Fault> {
    let done = sqlx::query(
        "INSERT INTO st_model_calls (run_id, step, purpose, provider, model, input_tokens, \
         output_tokens, reasoning_tokens, cached_tokens, first_token_ms, duration_ms, \
         finish_reason, error_code, created_at) \
         SELECT id, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, UTC_TIMESTAMP(6) \
         FROM st_runs WHERE run_key = ?",
    )
    .bind(call.step)
    .bind(call.purpose.as_str())
    .bind(call.provider.as_str())
    .bind(call.model.as_str())
    .bind(tokens(call.usage.input_tokens))
    .bind(tokens(call.usage.output_tokens))
    .bind(tokens(call.usage.reasoning_tokens))
    .bind(tokens(call.usage.cached_tokens))
    .bind(call.first_token_ms)
    .bind(call.duration_ms)
    .bind(call.finish_reason.as_deref())
    .bind(call.error_code.as_deref().map(|code| clip(code, CODE_CHARS)))
    .bind(call.run.as_str())
    .execute(conn)
    .await?;
    if done.rows_affected() == 0 {
        return Err(Error::RunNotFound(call.run.clone()).into());
    }
    Ok(())
}

/// One request's token count, as its column holds it. No request comes near the limit;
/// one that claims to is recorded at the limit rather than refused.
fn tokens(count: u64) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

fn record(row: &MySqlRow) -> Result<RunRecord, Fault> {
    let status: &str = row.try_get("status")?;
    let status = RunStatus::parse(status).ok_or_else(|| corrupt(format!("run status `{status}`")))?;
    let usage = Usage {
        input_tokens: row.try_get("input_tokens")?,
        output_tokens: row.try_get("output_tokens")?,
        reasoning_tokens: row.try_get("reasoning_tokens")?,
        cached_tokens: row.try_get("cached_tokens")?,
    };
    Ok(RunRecord {
        id: RunId::new(row.try_get::<String, _>("run_key")?),
        thread: ThreadId::new(row.try_get::<String, _>("thread_key")?),
        scope: ScopeKey::new(row.try_get::<String, _>("scope_key")?),
        agent: AgentKey::new(row.try_get::<String, _>("agent_key")?),
        parent: parent(row)?,
        status,
        initiator: row.try_get::<Option<String>, _>("initiator")?.map(Author::new),
        model: row.try_get::<Option<String>, _>("model")?.unwrap_or_default(),
        input_through_seq: row.try_get("input_through_seq")?,
        journal_seq_read: row.try_get("journal_seq_read")?,
        journal_seq_seen: row.try_get("journal_seq_seen")?,
        steps: row.try_get("steps")?,
        usage,
        error_code: row.try_get("error_code")?,
        error_message: row.try_get("error_message")?,
        created_at: row.try_get("created_at")?,
        finished_at: row.try_get("finished_at")?,
    })
}

/// The run's parent: the run its row points at, or the key that was kept because the
/// store holds no such run.
fn parent(row: &MySqlRow) -> Result<Option<RunId>, Fault> {
    if let Some(key) = row.try_get::<Option<String>, _>("parent_key")? {
        return Ok(Some(RunId::new(key)));
    }
    let metadata: Option<Json<JsonObject>> = row.try_get("metadata")?;
    Ok(metadata.and_then(|Json(metadata)| match metadata.get(UNKNOWN_PARENT) {
        Some(Value::String(key)) => Some(RunId::new(key.clone())),
        _ => None,
    }))
}
