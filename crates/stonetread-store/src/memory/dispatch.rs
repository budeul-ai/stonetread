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
        tx.add_run(row.clone());
    }
    Ok(next)
}
