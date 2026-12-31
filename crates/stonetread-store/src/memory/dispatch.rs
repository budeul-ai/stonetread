use super::state::Tx;
use crate::dispatch::{Change, Record, missing};
use std::sync::Arc;
use stonetread_core::{
    DispatchAdmission, Error, EventPlan, Message, MessageId, Result, RunId, RunRecord, ThreadNews,
};

pub(super) fn admit(
    tx: &mut Tx<'_>,
    mut record: Record,
    message: Message,
    events: EventPlan<'_>,
) -> Result<DispatchAdmission> {
    if let Some(old) = tx.rows.dispatches.get(&message.id) {
        return old.replay(&record);
    }
    let stored = tx
        .store_message(message, None)?
        .ok_or_else(|| Error::invalid_argument("message already stored without this plan"))?;
    record.snapshot.message_seq = stored.seq;
    let run = record.reservation(tx.now);
    tx.rows.check_assignee(&run.agent, &run.request)?;
    tx.add_run(run.clone());
    tx.tell(
        events,
        vec![ThreadNews::Messages {
            messages: vec![stored],
        }],
    )?;
    let snapshot = record.snapshot.clone();
    Arc::make_mut(&mut tx.rows.dispatches).insert(snapshot.message_id.clone(), Arc::new(record));
    Ok(DispatchAdmission {
        snapshot,
        replayed: false,
        queued: Some(run),
    })
}

pub(super) fn change(
    tx: &mut Tx<'_>,
    id: &MessageId,
    run: &RunId,
    change: Change,
) -> Result<Option<RunRecord>> {
    let record = Arc::make_mut(&mut tx.rows.dispatches)
        .get_mut(id)
        .ok_or_else(missing)?;
    let next = Arc::make_mut(record).apply(run, change, tx.now)?;
    if let Some(row) = &next {
        if tx.rows.check_assignee(&row.agent, &row.request).is_err() {
            let record = Arc::make_mut(&mut tx.rows.dispatches)
                .get_mut(id)
                .ok_or_else(missing)?;
            Arc::make_mut(record).refuse_assigned(&row.run_id, tx.now)?;
            return Ok(None);
        }
        tx.add_run(row.clone());
    }
    Ok(next)
}

/// Stops the plan whose active step is `run`'s (core K6, SP3: the step's parked calls were
/// closed), and with it the run queued for the plan. The runs this cancelled.
pub(super) fn cancel(tx: &mut Tx<'_>, id: &MessageId, run: &RunId) -> Result<Vec<RunId>> {
    change(tx, id, run, Change::Cancel)?;
    Ok(cancel_queued(tx, id))
}

/// The run queued for a plan that has ended (the carrier an answer or a sub-agent's result
/// reserved, core C4) is cancelled: nothing would start it. The runs this cancelled.
pub(super) fn cancel_queued(tx: &mut Tx<'_>, id: &MessageId) -> Vec<RunId> {
    if tx
        .rows
        .dispatches
        .get(id)
        .is_none_or(|plan| plan.active().is_some())
    {
        return Vec::new();
    }
    let now = tx.now;
    let mut cancelled = Vec::new();
    for row in &mut tx.rows.runs {
        let run = &mut row.run;
        if run.status == stonetread_core::RunStatus::Queued
            && run.request.dispatch_id.as_ref() == Some(id)
        {
            run.status = stonetread_core::RunStatus::Cancelled;
            run.finished_at = Some(now);
            cancelled.push(run.run_id.clone());
        }
    }
    cancelled
}
