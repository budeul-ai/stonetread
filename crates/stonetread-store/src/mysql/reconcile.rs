//! Close a retry and reserve its continuation under the existing scope locks.

use std::time::Duration;
use stonetread_core::{
    Error, EventPlan, RunRecord,
    store::{RetryTarget, ToolObservation},
};

use super::{MysqlStore, Res, rows, tx::Tx};
use crate::rules::{Reconciliation, reconciliation, reconciliation_news};

pub(super) async fn record(
    store: &MysqlStore,
    target: &RetryTarget,
    observation: &ToolObservation,
    client_tool_timeout: Duration,
    plan: EventPlan<'_>,
) -> Res<(bool, Option<RunRecord>)> {
    let Some(mut tx) = Tx::linked_scope(store, &target.run.scope).await? else {
        return Ok((false, None));
    };
    let result = Box::pin(record_in(
        &mut tx,
        target,
        observation,
        client_tool_timeout,
        plan,
    ))
    .await;
    tx.finish(result).await
}

async fn record_in(
    tx: &mut Tx,
    target: &RetryTarget,
    observation: &ToolObservation,
    client_tool_timeout: Duration,
    plan: EventPlan<'_>,
) -> Res<(bool, Option<RunRecord>)> {
    if tx.scope.archived || tx.scope.deleted {
        return Ok((false, None));
    }
    let Some((row, retry)) = tx.question(target.retry.id.as_str()).await? else {
        return Ok((false, None));
    };
    let Some(id) = &retry.tool_call_id else {
        return Ok((false, None));
    };
    let Some(call) = tx.tool_call(id).await? else {
        return Ok((false, None));
    };
    let Some((_, approval)) = tx.question(target.approval.id.as_str()).await? else {
        return Ok((false, None));
    };
    let Some(original) = tx.run(&target.run.run_id).await? else {
        return Ok((false, None));
    };
    let Some(asking) = tx.run(&target.retry.run_id).await? else {
        return Ok((false, None));
    };
    match reconciliation(
        target,
        &original.run,
        &asking.run,
        &approval,
        &retry,
        &call,
        tx.now,
    ) {
        Reconciliation::Refuse => return Ok((false, None)),
        Reconciliation::Replay(seq) => {
            let query = format!(
                "SELECT {} FROM st_messages m WHERE m.scope_id=? AND m.seq=? \
                 AND m.run_id IS NULL AND m.visible=0 AND m.role='tool'",
                rows::MESSAGE_COLUMNS
            );
            let stored = sqlx::query(sqlx::AssertSqlSafe(query))
                .bind(tx.scope.id)
                .bind(seq)
                .fetch_optional(&mut *tx.conn)
                .await?;
            let same = stored
                .as_ref()
                .map(rows::stored_message)
                .transpose()?
                .is_some_and(|message| {
                    Some(message.created_at) == call.finished_at
                        && observation.matches(target, &message)
                });
            return Ok((same, None));
        }
        Reconciliation::Apply => {}
    }
    if !super::input::still_waiting(tx, &asking.run, crate::checks::WaitCheck::Commit).await? {
        return Ok((false, None));
    }
    let message = observation.message(target)?;
    crate::checks::message(&message)?;
    let before = tx.interrupt_count().await?;
    let missing = || Error::store("retry reconciliation lost its original wait");
    let stored = tx
        .store_server_message(message)
        .await?
        .ok_or_else(missing)?;
    let closed = sqlx::query(
        "UPDATE st_questions SET status='cancelled' WHERE id=? AND status='pending' AND kind='retry' \
         AND answer IS NULL AND answered_at IS NULL AND answered_by IS NULL \
         AND (expires_at IS NULL OR expires_at>?)",
    )
    .bind(row)
    .bind(time::OffsetDateTime::from(tx.now))
    .execute(&mut *tx.conn)
    .await?;
    let attached = sqlx::query(
        "UPDATE st_tool_calls SET status='unknown', result_seq=?, finished_at=? \
         WHERE scope_id=? AND tool_call_key=? AND status='awaiting_approval' AND started_at IS NOT NULL \
         AND retries=0 AND result_seq IS NULL AND finished_at IS NULL",
    )
    .bind(stored.seq)
    .bind(time::OffsetDateTime::from(tx.now))
    .bind(tx.scope.id)
    .bind(id.as_str())
    .execute(&mut *tx.conn)
    .await?;
    if closed.rows_affected() != 1 || attached.rows_affected() != 1 {
        return Err(missing().into());
    }
    let next = tx.pick_carrier(asking.id).await?.ok_or_else(missing)?;
    tx.restart_client_tool_clock(before, client_tool_timeout)
        .await?;
    tx.tell(plan, reconciliation_news(&target.retry)).await?;
    Ok((true, Some(tx.run(&next).await?.ok_or_else(missing)?.run)))
}
