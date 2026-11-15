//! What was streamed: the thread's log of AG-UI events.

use std::collections::{BTreeMap, HashMap};

use serde_json::Value;
use sqlx::mysql::MySqlRow;
use sqlx::types::Json;
use sqlx::{MySql, MySqlConnection, QueryBuilder, Row};
use stonetread_core::error::Error;
use stonetread_core::id::{RunId, ThreadId};
use stonetread_core::store::StoredEvent;

use super::fault::Fault;
use super::{CHUNK, threads};

/// An event row with the key of its run. `$from` and `$filter` are the rest.
macro_rules! select_events {
    ($from:literal, $filter:literal) => {
        concat!(
            "SELECT e.seq, e.first_seq, e.event_type, e.payload, r.run_key FROM ",
            $from,
            " WHERE ",
            $filter
        )
    };
}

/// A run's span in a batch of events: the first seq it covers and the last.
#[derive(Debug, Clone, Copy)]
struct Span {
    run_id: u64,
    first: u64,
    last: u64,
}

pub(super) async fn append(
    conn: &mut MySqlConnection,
    thread: &ThreadId,
    events: &[StoredEvent],
) -> Result<(), Fault> {
    let locked = threads::lock(conn, thread).await?;
    let Some(last_seq) = events.iter().map(|event| event.seq).max() else {
        return Ok(());
    };
    let run_ids = run_ids(conn, events).await?;
    // The runs before the events: an event's foreign key takes a shared lock on its
    // run, and going from that to the exclusive one the span needs can deadlock.
    for span in spans(events, &run_ids).values() {
        sqlx::query(
            "UPDATE st_runs SET \
             first_event_seq = LEAST(COALESCE(first_event_seq, ?), ?), \
             last_event_seq = GREATEST(COALESCE(last_event_seq, ?), ?) \
             WHERE id = ?",
        )
        .bind(span.first)
        .bind(span.first)
        .bind(span.last)
        .bind(span.last)
        .bind(span.run_id)
        .execute(&mut *conn)
        .await?;
    }
    insert(conn, locked.id, events, &run_ids).await.map_err(|fault| seq_in_use(fault, thread))?;
    sqlx::query("UPDATE st_threads SET event_seq = GREATEST(event_seq, ?) WHERE id = ?")
        .bind(last_seq)
        .bind(locked.id)
        .execute(conn)
        .await?;
    Ok(())
}

/// The ids of the runs the events name.
async fn run_ids<'a>(
    conn: &mut MySqlConnection,
    events: &'a [StoredEvent],
) -> Result<HashMap<&'a RunId, u64>, Fault> {
    let named: HashMap<&str, &RunId> =
        events.iter().filter_map(|event| event.run.as_ref()).map(|run| (run.as_str(), run)).collect();
    let keys: Vec<&str> = named.keys().copied().collect();
    let mut ids = HashMap::with_capacity(named.len());
    for chunk in keys.chunks(CHUNK) {
        let mut sql =
            QueryBuilder::<MySql>::new("SELECT run_key, id FROM st_runs WHERE run_key IN (");
        let mut list = sql.separated(", ");
        for key in chunk {
            list.push_bind(*key);
        }
        sql.push(")");
        for row in sql.build().fetch_all(&mut *conn).await? {
            let key: &str = row.try_get("run_key")?;
            if let Some(run) = named.get(key) {
                ids.insert(*run, row.try_get::<u64, _>("id")?);
            }
        }
    }
    match named.values().find(|run| !ids.contains_key(*run)) {
        Some(unknown) => Err(Error::RunNotFound((*unknown).clone()).into()),
        None => Ok(ids),
    }
}

/// Each run's span in the batch, by the run's id.
fn spans(events: &[StoredEvent], run_ids: &HashMap<&RunId, u64>) -> BTreeMap<u64, Span> {
    let mut spans = BTreeMap::new();
    for event in events {
        let Some(&run_id) = event.run.as_ref().and_then(|run| run_ids.get(run)) else {
            continue;
        };
        let span =
            spans.entry(run_id).or_insert(Span { run_id, first: event.first_seq, last: event.seq });
        span.first = span.first.min(event.first_seq);
        span.last = span.last.max(event.seq);
    }
    spans
}

async fn insert(
    conn: &mut MySqlConnection,
    thread_id: u64,
    events: &[StoredEvent],
    run_ids: &HashMap<&RunId, u64>,
) -> Result<(), Fault> {
    for chunk in events.chunks(CHUNK) {
        let mut sql = QueryBuilder::<MySql>::new(
            "INSERT INTO st_events (thread_id, seq, first_seq, run_id, event_type, payload, \
             created_at) ",
        );
        sql.push_values(chunk, |mut row, event| {
            let run_id = event.run.as_ref().and_then(|run| run_ids.get(run)).copied();
            row.push_bind(thread_id)
                .push_bind(event.seq)
                .push_bind(event.first_seq)
                .push_bind(run_id)
                .push_bind(event.event_type.as_str())
                .push_bind(Json(&event.payload))
                .push("UTC_TIMESTAMP(6)");
        });
        sql.build().execute(&mut *conn).await?;
    }
    Ok(())
}

/// Seqs are given to events by whoever sends them. Two events with one seq means two
/// senders are numbering the same thread, and the second must be told.
fn seq_in_use(fault: Fault, thread: &ThreadId) -> Fault {
    if fault.duplicate_key() == Some("PRIMARY") {
        Error::Invalid(format!("thread `{thread}` already holds an event with that seq")).into()
    } else {
        fault
    }
}

pub(super) async fn after(
    conn: &mut MySqlConnection,
    thread: &ThreadId,
    after_seq: u64,
    limit: usize,
) -> Result<Vec<StoredEvent>, Fault> {
    let thread_id = threads::id_of(conn, thread).await?;
    let rows = sqlx::query(select_events!(
        "st_events e FORCE INDEX (PRIMARY) LEFT JOIN st_runs r ON r.id = e.run_id",
        "e.thread_id = ? AND e.seq > ? ORDER BY e.seq LIMIT ?"
    ))
    .bind(thread_id)
    .bind(after_seq)
    .bind(u64::try_from(limit).unwrap_or(u64::MAX))
    .fetch_all(conn)
    .await?;
    rows.iter().map(event).collect()
}

/// The events of the runs that had begun by `seq` and are still in flight or went on
/// past it. Read through each such run's own events rather than the thread's log: the
/// runs open at one point are few, and the log between them can be long.
pub(super) async fn of_runs_open_at(
    conn: &mut MySqlConnection,
    thread: &ThreadId,
    seq: u64,
) -> Result<Vec<StoredEvent>, Fault> {
    let thread_id = threads::id_of(conn, thread).await?;
    let rows = sqlx::query(select_events!(
        "st_runs r JOIN st_events e ON e.run_id = r.id",
        "r.thread_id = ? AND r.first_event_seq <= ? \
         AND (r.status IN ('queued', 'running') OR r.last_event_seq > ?) \
         ORDER BY e.seq"
    ))
    .bind(thread_id)
    .bind(seq)
    .bind(seq)
    .fetch_all(conn)
    .await?;
    rows.iter().map(event).collect()
}

fn event(row: &MySqlRow) -> Result<StoredEvent, Fault> {
    let Json(payload): Json<Value> = row.try_get("payload")?;
    Ok(StoredEvent {
        seq: row.try_get("seq")?,
        first_seq: row.try_get("first_seq")?,
        run: row.try_get::<Option<String>, _>("run_key")?.map(RunId::new),
        event_type: row.try_get("event_type")?,
        payload,
    })
}
