//! Reconstruct only the response that the caller needs after an already committed
//! write (core W2). The writer bounds each recovery once and never replays it as a write.

use crate::body::StoreReads;
use stonetread_core::{
    Error, EventRange, Fence, MessageId, MessageQuery, ModelCallPurpose, Prepared, QuestionQuery,
    Result, RunFinished, RunQuery, RunRecord, RunRef, RunStatus, StepInput, StoredMessage,
    ToolCallId, ToolCallQuery, ToolCallRecord, ToolCallStarted, ToolCallStatus,
};

async fn record(store: &StoreReads, run: &RunRef) -> Result<RunRecord> {
    store
        .run(run)
        .await?
        .ok_or_else(|| Error::run_not_found(&run.scope, &run.run_id))
}

async fn messages(store: &StoreReads, run: &RunRef) -> Result<Vec<StoredMessage>> {
    store
        .messages(&MessageQuery::new(&run.scope).run(run.run_id.clone()))
        .await
}

async fn calls(
    store: &StoreReads,
    run: &RunRef,
    ids: Vec<ToolCallId>,
) -> Result<Vec<ToolCallRecord>> {
    store
        .tool_calls(&ToolCallQuery::new(&run.scope).ids(ids))
        .await
}

/// The original hidden message IDs, filtered by what was actually stored.
pub(super) async fn prepared(
    store: &StoreReads,
    run: &RunRef,
    hidden: Vec<MessageId>,
) -> Result<Prepared> {
    let record = record(store, run).await?;
    let stored = messages(store, run).await?;
    let answers_read = store
        .questions(&QuestionQuery::new(&run.scope).agent(record.agent.clone()))
        .await?
        .into_iter()
        .filter(|question| question.read_by.as_ref() == Some(&run.run_id))
        .map(|question| question.question_id)
        .collect();
    Ok(Prepared {
        input_through_seq: record.input_through_seq,
        hidden_stored: hidden
            .into_iter()
            .filter(|id| stored.iter().any(|message| &message.id == id))
            .collect(),
        answers_read,
    })
}

/// Only the input boundary and the reserved row can be reconstructed.
pub(super) async fn step_input(
    store: &StoreReads,
    run: &RunRef,
    fence: Fence,
    step: u32,
) -> Result<StepInput> {
    let record = record(store, run).await?;
    let model_call_id = model_call(store, run, fence, ModelCallPurpose::Step, step).await?;
    Ok(StepInput {
        input_through_seq: record.input_through_seq,
        answers_read: Vec::new(),
        merged: Vec::new(),
        model_call_id,
    })
}

#[cfg(feature = "testing")]
pub(super) async fn step_written(
    store: &StoreReads,
    run: &RunRef,
    ids: Vec<MessageId>,
) -> Result<stonetread_core::StepWritten> {
    let stored = messages(store, run).await?;
    let message_seqs = ids
        .iter()
        .filter_map(|id| stored.iter().find(|m| &m.id == id).map(|m| m.seq))
        .collect();
    Ok(stonetread_core::StepWritten {
        message_seqs,
        events: None,
    })
}

/// Report current statuses in request order. The rows cannot tell which earlier
/// state changed in this particular write (core S2–S6).
pub(super) async fn started(
    store: &StoreReads,
    run: &RunRef,
    ids: Vec<ToolCallId>,
) -> Result<Vec<ToolCallStarted>> {
    let calls = calls(store, run, ids.clone()).await?;
    Ok(ids
        .iter()
        .map(
            |id| match calls.iter().find(|call| &call.tool_call_id == id) {
                Some(call) if call.status == ToolCallStatus::Running => ToolCallStarted::Started,
                Some(call) => ToolCallStarted::WrongStatus(call.status),
                None => ToolCallStarted::WrongStatus(ToolCallStatus::Cancelled),
            },
        )
        .collect())
}

pub(super) async fn updated(
    store: &StoreReads,
    run: &RunRef,
    wanted: Vec<(ToolCallId, ToolCallStatus)>,
) -> Result<Vec<bool>> {
    let ids = wanted.iter().map(|(id, _)| id.clone()).collect();
    let calls = calls(store, run, ids).await?;
    Ok(wanted
        .iter()
        .map(|(id, status)| {
            calls
                .iter()
                .any(|call| &call.tool_call_id == id && call.status == *status)
        })
        .collect())
}

/// An open call in the same attempt, for the same purpose and step.
pub(super) async fn model_call(
    store: &StoreReads,
    run: &RunRef,
    fence: Fence,
    purpose: ModelCallPurpose,
    step: u32,
) -> Result<u64> {
    store
        .model_calls(run)
        .await?
        .into_iter()
        .rev()
        .find(|call| {
            call.attempt == fence.attempt
                && call.step == step
                && call.purpose == purpose
                && call.finished_at.is_none()
        })
        .map(|call| call.id)
        .ok_or_else(|| Error::store("the model call row just written is not there"))
}

pub(super) async fn finished(store: &StoreReads, run: &RunRef) -> Result<RunFinished> {
    let record = record(store, run).await?;
    let queued = store
        .runs(
            &RunQuery::new(&run.scope)
                .agent(record.agent.clone())
                .statuses([RunStatus::Queued]),
        )
        .await?;
    let events = EventRange {
        first_seq: record.first_event_seq.unwrap_or_default(),
        last_seq: record.last_event_seq.unwrap_or_default(),
    };
    Ok(RunFinished {
        run: record,
        events,
        queued,
    })
}
