use super::{
    MysqlStore, Res,
    tx::{RunLinks, Tx},
};
use crate::dispatch::{Change, Record, missing};
use sqlx::types::Json;
use stonetread_core::{
    DispatchAdmission, DispatchSnapshot, Error, EventPlan, ExecutionScope, Message, MessageId,
    RunId, RunRecord, ThreadId, ThreadNews,
};

pub(super) async fn read(tx: &mut Tx, key: &MessageId) -> Res<Option<Record>> {
    let row: Option<Json<Record>> =
        sqlx::query_scalar("SELECT data FROM st_dispatches WHERE scope_id=? AND message_key=?")
            .bind(tx.scope.id)
            .bind(key.as_str())
            .fetch_optional(&mut *tx.conn)
            .await?;
    Ok(row.map(|r| r.0))
}

pub(super) async fn snapshot(
    store: &MysqlStore,
    thread: &ThreadId,
    key: &MessageId,
) -> Res<DispatchSnapshot> {
    let row: Option<(Json<Record>,bool,bool)> = sqlx::query_as(
        "SELECT d.data, s.archived_at IS NOT NULL, s.deleted_at IS NOT NULL FROM st_dispatches d JOIN st_execution_scopes s ON s.id = d.scope_id \
         WHERE s.scope_key = ? AND d.message_key = ?",
    )
    .bind(thread.as_str())
    .bind(key.as_str())
    .fetch_optional(&store.pool)
    .await?;
    let (Json(record), archived, deleted) = row.ok_or_else(missing)?;
    Ok(record.view(archived, deleted)?)
}

pub(super) async fn admit(
    store: &MysqlStore,
    mut record: Record,
    message: Message,
    events: EventPlan<'_>,
) -> Res<DispatchAdmission> {
    let scope = ExecutionScope::from(&record.snapshot.thread_id);
    let mut tx = Tx::scope_or_new(store, &scope).await?;
    let result: Res<_> = async {
        tx.refuse_closed()?;
        if let Some(old) = read(&mut tx, &message.id).await? {
            return Ok(old.replay(&record)?);
        }
        let stored = tx.store_messages(vec![message], None).await?;
        record.snapshot.message_seq = stored
            .first()
            .ok_or_else(|| Error::invalid_argument("message already stored without this plan"))?
            .seq;
        let run = insert(&mut tx, &record).await?;
        tx.tell(events, vec![ThreadNews::Messages { messages: stored }])
            .await?;
        Ok(DispatchAdmission {
            snapshot: record.snapshot,
            replayed: false,
            queued: Some(run),
        })
    }
    .await;
    tx.finish(result).await
}

/// Recheck the same reservation as the sweep under the execution scope lock.
pub(super) async fn start(tx: &mut Tx, key: &MessageId, run: &RunId) -> Res<bool> {
    let Some(mut record) = read(tx, key).await?.filter(|plan| plan.ready_for(run)) else {
        return Ok(false);
    };
    record.apply(run, Change::Start, tx.now)?;
    save(tx, key, &record).await?;
    Ok(true)
}

async fn save(tx: &mut Tx, key: &MessageId, record: &Record) -> Res<()> {
    sqlx::query("UPDATE st_dispatches SET data=? WHERE scope_id=? AND message_key=?")
        .bind(Json(record))
        .bind(tx.scope.id)
        .bind(key.as_str())
        .execute(&mut *tx.conn)
        .await?;
    Ok(())
}

pub(super) async fn change(
    tx: &mut Tx,
    key: &MessageId,
    run: &RunId,
    change: Change,
) -> Res<Option<RunRecord>> {
    let mut record = read(tx, key).await?.ok_or_else(missing)?;
    let mut next = record.apply(run, change, tx.now)?;
    if let Some(row) = &next
        && assigned(tx, row).await?
    {
        record.refuse_assigned(&row.run_id, tx.now)?;
        next = None;
    }
    save(tx, key, &record).await?;
    if let Some(row) = &next {
        tx.insert_run(row, RunLinks::default()).await?;
    }
    Ok(next)
}

pub(super) async fn batch(
    store: &MysqlStore,
    input: stonetread_core::ThreadInput,
    routes: &std::collections::BTreeMap<MessageId, stonetread_core::DispatchPlan>,
    events: EventPlan<'_>,
) -> Res<stonetread_core::InputOutcome> {
    let mut tx = Tx::scope_or_new(store, &input.scope).await?;
    let result: Res<_> = async {
        let mut accepted = super::input::record_in(&mut tx, input, events).await?;
        for record in crate::dispatch::routed(&tx.scope.key, &accepted, routes)? {
            let run = insert(&mut tx, &record).await?;
            accepted.continued.push(run);
        }
        Ok(accepted)
    }
    .await;
    tx.finish(result).await
}

async fn assigned(tx: &mut Tx, run: &RunRecord) -> Res<bool> {
    let bound: Option<bool> = sqlx::query_scalar(
        "SELECT request->>'$.agent_instance' IS NOT NULL FROM st_runs FORCE INDEX (ix_runs_agent) \
         WHERE agent_key=? AND scope_id=? ORDER BY id LIMIT 1",
    )
    .bind(run.agent.as_str())
    .bind(tx.scope.id)
    .fetch_optional(&mut *tx.conn)
    .await?;
    Ok(bound.unwrap_or_default())
}

async fn insert(tx: &mut Tx, record: &Record) -> Res<RunRecord> {
    let run = record.reservation(tx.now);
    if assigned(tx, &run).await? {
        return Err(Error::invalid_argument("dispatch requires an unassigned agent key").into());
    }
    tx.insert_run(&run, RunLinks::default()).await?;
    sqlx::query("INSERT INTO st_dispatches (scope_id, message_key, data) VALUES (?, ?, ?)")
        .bind(tx.scope.id)
        .bind(record.snapshot.message_id.as_str())
        .bind(Json(record))
        .execute(&mut *tx.conn)
        .await?;
    Ok(run)
}

/// Stops the plan whose active step is `run`'s (core K6, SP3: the step's parked calls were
/// closed), and with it the run queued for the plan. The runs this cancelled.
pub(super) async fn cancel(tx: &mut Tx, key: &MessageId, run: &RunId) -> Res<Vec<RunId>> {
    change(tx, key, run, Change::Cancel).await?;
    cancel_queued(tx, key).await
}

/// The run queued for a plan that has ended (the carrier an answer or a sub-agent's result
/// reserved, core C4) is cancelled: nothing would start it. The runs this cancelled; by
/// `uq_dispatch_queued` a plan has at most one.
pub(super) async fn cancel_queued(tx: &mut Tx, key: &MessageId) -> Res<Vec<RunId>> {
    if read(tx, key)
        .await?
        .is_none_or(|plan| plan.active().is_some())
    {
        return Ok(Vec::new());
    }
    let queued = tx
        .runs_where("r.queued_dispatch = ?", &[key.as_str()])
        .await?;
    let mut cancelled = Vec::new();
    for row in queued {
        sqlx::query(
            "UPDATE st_runs SET status = 'cancelled', finished_at = ? \
             WHERE id = ? AND status = 'queued'",
        )
        .bind(time::OffsetDateTime::from(tx.now))
        .bind(row.id)
        .execute(&mut *tx.conn)
        .await?;
        cancelled.push(row.run.run_id);
    }
    Ok(cancelled)
}
