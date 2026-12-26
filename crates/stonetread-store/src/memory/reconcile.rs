//! Resolve a single outstanding retry from a host observation, without a resend.

use std::time::Duration;
use stonetread_core::{
    Error, EventPlan, QuestionStatus, Result, RunRecord, ToolCallStatus,
    store::{RetryTarget, ToolObservation},
};
use time::UtcDateTime;

use super::rules::{pick_carrier, restart_client_tool_clock};
use super::state::World;
use crate::rules::{Reconciliation, reconciliation, reconciliation_news};

pub(super) fn record(
    world: &mut World,
    now: UtcDateTime,
    target: &RetryTarget,
    observation: &ToolObservation,
    client_tool_timeout: Duration,
    plan: EventPlan<'_>,
) -> Result<(bool, Option<RunRecord>)> {
    let Some(scope) = world.scopes.get(&target.run.scope) else {
        return Ok((false, None));
    };
    let rows = &scope.rows;
    if rows.is_closed()
        || rows
            .parent
            .as_ref()
            .is_some_and(|owner| super::request::refuse_closed(world, owner).is_err())
    {
        return Ok((false, None));
    }
    let (Some(original), Some(asking), Some(approval), Some(retry)) = (
        rows.run(&target.run.run_id),
        rows.run(&target.retry.run_id),
        rows.question(&target.approval.id),
        rows.question(&target.retry.id),
    ) else {
        return Ok((false, None));
    };
    let Some(call) = rows
        .tool_calls
        .iter()
        .find(|c| retry.tool_call_id.as_ref() == Some(&c.tool_call_id))
    else {
        return Ok((false, None));
    };
    match reconciliation(target, original, asking, approval, retry, call, now) {
        Reconciliation::Refuse => return Ok((false, None)),
        Reconciliation::Replay(seq) => {
            let same = scope.log.message(seq).is_some_and(|row| {
                Some(row.created_at) == call.finished_at && observation.matches(target, row)
            });
            return Ok((same, None));
        }
        Reconciliation::Apply => {}
    }
    if !super::input::still_waiting(world, now, asking, crate::checks::WaitCheck::Commit) {
        return Ok((false, None));
    }
    let call_id = call.tool_call_id.clone();
    let message = observation.message(target)?;
    crate::checks::message(&message)?;
    world.transact(&target.run.scope, now, |tx| {
        let missing = || Error::store("retry reconciliation lost its original wait");
        let before = tx.rows.interrupt_count();
        let stored = tx.store_server_message(message)?.ok_or_else(missing)?;
        tx.rows
            .question_mut(&target.retry.id)
            .ok_or_else(missing)?
            .status = QuestionStatus::Cancelled;
        let call = tx.rows.call_mut(&call_id).ok_or_else(missing)?;
        call.status = ToolCallStatus::Unknown;
        call.result_seq = Some(stored.seq);
        call.finished_at = Some(now);
        let next = pick_carrier(tx, &target.retry.run_id)?.ok_or_else(missing)?;
        restart_client_tool_clock(tx, before, client_tool_timeout);
        tx.tell(plan, reconciliation_news(&target.retry))?;
        Ok((true, Some(tx.rows.run(&next).ok_or_else(missing)?.clone())))
    })
}
