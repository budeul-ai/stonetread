//! Writes for a run. Every one starts with the write check (storage.md "쓰기 확인"; W1 to W4,
//! W7): it happens only for the run's current writer, and raises `write_seq` by one.

use stonetread_core::{
    AllowedBy, CompactionRecord, Error, EventBatch, EventPlan, EventRange, Fence, Fenced,
    ModelCallFinish, ModelCallRecord, ModelCallStart, NewCompaction, PostQuestion, PostedQuestion,
    Prepared, QuestionKind, QuestionRecord, QuestionStatus, Result, Role, RunFinish, RunFinished,
    RunPreparation, RunRecord, RunRef, RunStatus, RunSummary, StepInput, StepStart, StepWrite,
    StepWritten, SubagentPark, ToolCallRecord, ToolCallStart, ToolCallStarted, ToolCallStatus,
    ToolCallUpdate,
};
use time::UtcDateTime;

use super::rules::{pick_reader, update_call};
use super::state::{OutboxRow, Tx, World, message_key};
use crate::rules::later;

/// Runs `write` in one transaction if the fence matches, after raising `write_seq`.
fn fenced<T>(
    world: &mut World,
    now: UtcDateTime,
    run: &RunRef,
    fence: Fence,
    write: impl FnOnce(&mut Tx<'_>, RunRecord) -> Result<T>,
) -> Result<Fenced<T>> {
    fenced_as(world, now, run, fence, false, write)
}

/// `fenced`, saying whether the write is `finish_run` (W2).
fn fenced_as<T>(
    world: &mut World,
    now: UtcDateTime,
    run: &RunRef,
    fence: Fence,
    finishing: bool,
    write: impl FnOnce(&mut Tx<'_>, RunRecord) -> Result<T>,
) -> Result<Fenced<T>> {
    // W7: a run whose thread was purged is gone.
    let found = world
        .scopes
        .get(&run.scope)
        .and_then(|thread| thread.rows.run(&run.run_id));
    let found = found.map(|run| (run.attempt, run.write_seq, run.status));
    if let Some(miss) = crate::rules::judge(found, fence, finishing) {
        return Ok(miss.fenced());
    }
    world.transact(&run.scope, now, |tx| {
        let Some(record) = tx.rows.run_mut(&run.run_id) else {
            return Ok(Fenced::Lost);
        };
        record.write_seq += 1;
        let record = record.clone();
        write(tx, record).map(Fenced::Applied)
    })
}

/// The answered questions that did not wait, of this run's agent, that no run has read and
/// whose asking run had this run's requester: the input P1 and B2 read.
fn unread_answers(tx: &Tx<'_>, run: &RunRecord) -> Vec<stonetread_core::QuestionId> {
    tx.rows
        .questions
        .iter()
        .map(|row| &row.question)
        .filter(|question| {
            !question.blocking
                && question.status == QuestionStatus::Answered
                && question.read_by.is_none()
                && question.agent == run.agent
                && tx
                    .rows
                    .run(&question.run_id)
                    .is_some_and(|asking| asking.requested_by == run.requested_by)
        })
        .map(|question| question.question_id.clone())
        .collect()
}

fn mark_read(tx: &mut Tx<'_>, answers: &[stonetread_core::QuestionId], reader: &RunRecord) {
    for question_id in answers {
        if let Some(question) = tx.rows.question_mut(question_id) {
            question.read_by = Some(reader.run_id.clone());
        }
    }
}

pub(super) fn prepare_run(
    world: &mut World,
    now: UtcDateTime,
    run: &RunRef,
    fence: Fence,
    preparation: RunPreparation,
) -> Result<Fenced<Prepared>> {
    fenced(world, now, run, fence, |tx, record| {
        // P1: hidden messages are not shown and are read by this run's agent only.
        let mut hidden_stored = Vec::new();
        for mut message in preparation.hidden_messages {
            message.visible = false;
            message.for_agent = Some(record.agent.clone());
            if let Some(stored) = tx.store_message(message, Some(&record.run_id))? {
                hidden_stored.push(stored.message.id);
            }
        }
        let answers_read = unread_answers(tx, &record);
        mark_read(tx, &answers_read, &record);
        let input_through_seq = tx.rows.last_message_seq;
        if let Some(stored) = tx.rows.run_mut(&record.run_id) {
            stored.model = Some(preparation.model);
            stored.agent_snapshot = Some(preparation.agent_snapshot);
            stored.input_through_seq = input_through_seq;
        }
        Ok(Prepared {
            input_through_seq,
            hidden_stored,
            answers_read,
        })
    })
}

pub(super) fn begin_step(
    world: &mut World,
    now: UtcDateTime,
    run: &RunRef,
    fence: Fence,
    step: &StepStart,
) -> Result<Fenced<StepInput>> {
    fenced(world, now, run, fence, |tx, record| {
        let answers_read = unread_answers(tx, &record);
        // B2, B3: a queued run of the same agent and requester, unless it has an order, picked
        // skills, or carries a stopped step on.
        let merge = (step.merge_queued && record.request.dispatch_id.is_none())
            .then(|| {
                tx.rows
                    .queued_run_of(&record.agent, record.requested_by.as_ref())
            })
            .flatten()
            // B2. A queued run with `continues` never sits beside a running run of its agent
            // and requester through the trait (C1, C3 pick the running run first); the check
            // stays as a safety net.
            .filter(|queued| {
                queued.starts_after.is_none()
                    && queued.request.skills.is_empty()
                    && queued.continues.is_none()
            })
            .map(|queued| queued.run_id.clone());
        let mut input_through_seq = record.input_through_seq;
        if !answers_read.is_empty() || merge.is_some() {
            input_through_seq = tx.rows.last_message_seq;
            mark_read(tx, &answers_read, &record);
            if let Some(merged) = &merge {
                for row in &mut tx.rows.runs {
                    let other = &mut row.run;
                    if other.run_id == *merged {
                        other.status = RunStatus::Merged;
                        other.merged_into = Some(record.run_id.clone());
                        other.finished_at = Some(now);
                    } else if other.status == RunStatus::Queued
                        && other.starts_after.as_ref() == Some(merged)
                    {
                        other.starts_after = Some(record.run_id.clone());
                    }
                }
            }
            if let Some(stored) = tx.rows.run_mut(&record.run_id) {
                stored.input_through_seq = input_through_seq;
                if merge.is_some() {
                    stored.request.source = None;
                }
            }
        }
        // B1: always, with the boundary as it is after this call.
        let model_call_id = add_model_call(tx, &record, &step.model_call, Some(input_through_seq));
        Ok(StepInput {
            input_through_seq,
            answers_read,
            merged: merge.into_iter().collect(),
            model_call_id,
        })
    })
}

fn add_model_call(
    tx: &mut Tx<'_>,
    run: &RunRecord,
    start: &ModelCallStart,
    input_through_seq: Option<u64>,
) -> u64 {
    let id = tx.next_model_call();
    tx.add_model_call(ModelCallRecord {
        id,
        run_id: run.run_id.clone(),
        attempt: run.attempt,
        step: start.step,
        purpose: start.purpose,
        input_through_seq,
        provider: start.provider.clone(),
        model: start.model.clone(),
        usage: stonetread_core::Usage::default(),
        usage_estimated: false,
        detail: None,
        created_at: tx.now,
        finished_at: None,
    });
    id
}

/// M3: a model call's usage, on a row of this run. Another run's row, or none, is left alone.
fn finish_model_call(tx: &mut Tx<'_>, run: &RunRecord, finish: ModelCallFinish) {
    tx.finish_model_call(&run.run_id, finish);
}

pub(super) fn write_step(
    world: &mut World,
    now: UtcDateTime,
    run: &RunRef,
    fence: Fence,
    step: StepWrite,
) -> Result<Fenced<StepWritten>> {
    fenced(world, now, run, fence, |tx, record| {
        let assistant = step
            .messages
            .iter()
            .rev()
            .find(|message| message.role == Role::Assistant)
            .map(message_key);
        // S1: calls belong to a new assistant message; one already stored (K4) takes none.
        if !step.tool_calls.is_empty()
            && let Some(key) = &assistant
            && tx.seq_of(key).is_some()
        {
            return Err(Error::invalid_argument(
                "tool calls need a new assistant message: this one is already stored",
            ));
        }
        let mut message_seqs = Vec::new();
        for message in step.messages {
            let key = message_key(&message);
            match tx.store_message(message, Some(&record.run_id))? {
                Some(stored) => message_seqs.push(stored.seq),
                None => message_seqs.extend(tx.seq_of(&key)),
            }
        }
        if !step.tool_calls.is_empty() {
            let Some(message_seq) = assistant.and_then(|key| tx.seq_of(&key)) else {
                // S1: the calls have no message to belong to.
                return Err(Error::invalid_argument(
                    "tool calls need the assistant message that made them",
                ));
            };
            for (at, call) in step.tool_calls.into_iter().enumerate() {
                if tx
                    .rows
                    .tool_calls
                    .iter()
                    .any(|other| other.tool_call_id == call.tool_call_id)
                {
                    // `uq_tool_calls_key`.
                    return Err(Error::invalid_argument(format!(
                        "tool call `{}` is already in the thread",
                        call.tool_call_id
                    )));
                }
                let ordinal = u16::try_from(at).map_err(|_| {
                    Error::invalid_argument("an assistant message made too many tool calls")
                })?;
                tx.rows.tool_calls.push(ToolCallRecord {
                    scope: tx.scope(),
                    tool_call_id: call.tool_call_id,
                    run_id: record.run_id.clone(),
                    message_seq,
                    ordinal,
                    name: call.name,
                    arguments: call.arguments,
                    runs_on: call.runs_on,
                    account: None,
                    account_owner: None,
                    target: None,
                    status: ToolCallStatus::Pending,
                    retries: 0,
                    allowed_by: None,
                    grant_id: None,
                    result_seq: None,
                    error: None,
                    created_at: now,
                    started_at: None,
                    finished_at: None,
                });
            }
        }
        let events = tx.append_events(Some(&record.run_id), step.events);
        if let Some(finish) = step.model_call {
            finish_model_call(tx, &record, finish);
        }
        Ok(StepWritten {
            message_seqs,
            events,
        })
    })
}

pub(super) fn start_tool_calls(
    world: &mut World,
    now: UtcDateTime,
    run: &RunRef,
    fence: Fence,
    calls: Vec<ToolCallStart>,
) -> Result<Fenced<Vec<ToolCallStarted>>> {
    let stopped = crate::checks::needs_owner_check(run, &calls)
        && world.scopes.get(&run.scope).is_some_and(|journal| {
            journal.rows.parent.as_ref().is_some_and(|owner| {
                super::request::refuse_closed(world, owner).is_err()
                    || journal.rows.run(&run.run_id).is_none_or(|record| {
                        record.cancel_requested_at.is_some()
                            || !super::input::still_waiting(
                                world,
                                now,
                                record,
                                crate::checks::WaitCheck::Commit,
                            )
                    })
            })
        });
    fenced(world, now, run, fence, |tx, _| {
        let deadline =
            crate::invocation::deadline(&run.scope, tx.rows.receipts.get(crate::invocation::KEY))?;
        let stopped = stopped
            || deadline.is_some_and(|end| end <= now)
            || run
                .scope
                .standalone_root()
                .is_some_and(stonetread_core::ToolInvocation::is_root)
                && tx
                    .rows
                    .run(&run.run_id)
                    .is_none_or(|r| r.cancel_requested_at.is_some());
        let mut started = Vec::new();
        for start in calls {
            let grant_live = start.grant_id.is_some() && tx.grant_is_live(&start);
            let Some(call) = tx.rows.call_mut(&start.tool_call_id) else {
                return Err(Error::new(
                    stonetread_core::ErrorCode::ToolCallNotFound,
                    format!("tool call `{}` is not in the thread", start.tool_call_id),
                ));
            };
            started.push(start_call(call, start, grant_live, now, stopped));
        }
        Ok(started)
    })
}

/// S2, S3, S4, S6 for one call: one conditional change, as one SQL statement would make it.
fn start_call(
    call: &mut ToolCallRecord,
    start: ToolCallStart,
    grant_live: bool,
    now: UtcDateTime,
    stopped: bool,
) -> ToolCallStarted {
    if stopped {
        if matches!(
            call.status,
            ToolCallStatus::Pending | ToolCallStatus::Approved
        ) {
            call.status = ToolCallStatus::Cancelled;
            call.finished_at = Some(now);
        }
        return ToolCallStarted::WrongStatus(call.status);
    }
    let from_status = if start.retry {
        call.status == ToolCallStatus::Approved
            || call.status == ToolCallStatus::Unknown && call.result_seq.is_none()
    } else {
        match start.allowed_by {
            AllowedBy::Gate | AllowedBy::Grant => call.status == ToolCallStatus::Pending,
            AllowedBy::Approval => call.status == ToolCallStatus::Approved,
        }
    };
    if !from_status {
        return ToolCallStarted::WrongStatus(call.status);
    }
    if start.retry && call.retries > 0 {
        return ToolCallStarted::RetryUsed;
    }
    if start.allowed_by == AllowedBy::Grant
        && (!grant_live
            || call.has_destination()
                && (call.account != start.account
                    || call.target != start.target
                    || call.account_owner != start.account_owner))
    {
        return ToolCallStarted::GrantGone;
    }
    call.status = ToolCallStatus::Running;
    call.allowed_by = Some(start.allowed_by);
    call.grant_id = start.grant_id;
    call.started_at = Some(now);
    if start.retry {
        call.retries = 1;
        // S4: a retry starts with no error: this attempt gives its own.
        call.error = None;
    }
    if !call.has_destination() {
        call.account = start.account;
        call.account_owner = start.account_owner.as_ref().map(super::state::id_only);
        call.target = start.target;
    }
    ToolCallStarted::Started
}

pub(super) fn update_tool_calls(
    world: &mut World,
    now: UtcDateTime,
    run: &RunRef,
    fence: Fence,
    updates: Vec<ToolCallUpdate>,
    events: Vec<stonetread_core::EventDraft>,
) -> Result<Fenced<Vec<bool>>> {
    fenced(world, now, run, fence, |tx, record| {
        let changed = updates
            .into_iter()
            .map(|update| update_call(tx, &record.run_id, update))
            .collect::<Result<_>>()?;
        tx.append_events(Some(&record.run_id), events);
        Ok(changed)
    })
}

pub(super) fn post_question(
    world: &mut World,
    now: UtcDateTime,
    run: &RunRef,
    fence: Fence,
    post: PostQuestion,
) -> Result<Fenced<PostedQuestion>> {
    fenced(world, now, run, fence, |tx, record| {
        let new = post.question;
        // Q1: a question id once per thread; asking again in the same order writes nothing.
        if tx.rows.question(&new.question_id).is_none() {
            tx.add_question(QuestionRecord {
                scope: tx.scope(),
                question_id: new.question_id.clone(),
                run_id: record.run_id.clone(),
                agent: record.agent.clone(),
                kind: new.kind,
                blocking: false,
                gates_call: new.gates_call,
                tool_call_id: new.tool_call_id,
                body: new.body,
                status: QuestionStatus::Pending,
                answer: None,
                answered_by: None,
                answered_at: None,
                answer_message_seq: None,
                read_by: None,
                expires_at: new.expires_in.map(|expires_in| later(now, expires_in)),
                created_at: now,
            });
            tx.store_message(post.card, Some(&record.run_id))?;
        }
        if let Some(result) = post.result {
            update_call(tx, &record.run_id, result)?;
        }
        tx.append_events(Some(&record.run_id), post.events);
        Ok(PostedQuestion {
            id: new.question_id,
        })
    })
}

/// SP1: the step's `delegate_task` calls wait for their sub-agents, with their questions.
pub(super) fn park_subagents(
    world: &mut World,
    now: UtcDateTime,
    run: &RunRef,
    fence: Fence,
    park: SubagentPark,
) -> Result<Fenced<()>> {
    fenced(world, now, run, fence, |tx, record| {
        // SP3: in an archived thread, or for a run that was asked to stop, the calls are
        // parked closed, as K6 or X1 would close them. Their plan ends with them.
        let archived = record.cancel_requested_at.is_some()
            || tx
                .rows
                .conversation
                .as_ref()
                .is_some_and(|conversation| conversation.archived_at.is_some());
        if archived
            && !park.questions.is_empty()
            && let Some(id) = &record.request.dispatch_id
        {
            super::dispatch::cancel(tx, id, &record.run_id)?;
        }
        for new in park.questions {
            // SP1: the call's own `subagent` question, there already (a lost reply), is not
            // written again and its call stays as it is; any other question of that id is not
            // this call's.
            if let Some(had) = tx.rows.question(&new.question_id) {
                if had.kind == QuestionKind::Subagent && had.tool_call_id == new.tool_call_id {
                    continue;
                }
                return Err(Error::invalid_argument(format!(
                    "question `{}` is already in the thread for another wait",
                    new.question_id
                )));
            }
            let Some(call) = new
                .tool_call_id
                .as_ref()
                .and_then(|call_id| tx.rows.call_mut(call_id))
            else {
                // SP2.
                return Err(Error::invalid_argument(format!(
                    "question `{}` names a call that is not in the thread",
                    new.question_id
                )));
            };
            // SP2: only a call that has not begun waits for a sub-agent.
            if call.status != ToolCallStatus::Pending {
                return Err(Error::invalid_argument(format!(
                    "call `{}` is {}, not pending: it cannot wait for a sub-agent",
                    call.tool_call_id,
                    call.status.as_str()
                )));
            }
            if archived {
                call.status = ToolCallStatus::Cancelled;
                call.finished_at = Some(now);
            } else {
                call.status = ToolCallStatus::AwaitingSubagent;
            }
            let status = if archived {
                QuestionStatus::Cancelled
            } else {
                QuestionStatus::Pending
            };
            tx.add_question(QuestionRecord {
                scope: tx.scope(),
                question_id: new.question_id,
                run_id: record.run_id.clone(),
                agent: record.agent.clone(),
                kind: new.kind,
                blocking: true,
                gates_call: false,
                tool_call_id: new.tool_call_id,
                body: new.body,
                status,
                answer: None,
                answered_by: None,
                answered_at: None,
                answer_message_seq: None,
                read_by: None,
                expires_at: new.expires_in.map(|expires_in| later(now, expires_in)),
                created_at: now,
            });
        }
        tx.append_events(Some(&record.run_id), park.events);
        Ok(())
    })
}

/// W6: each batch is judged on its own. A batch that matches cannot fail once it starts, so
/// each is written in place as it is judged; the whole call holds the store's lock.
pub(super) fn flush_events(
    world: &mut World,
    now: UtcDateTime,
    batches: Vec<EventBatch>,
) -> Result<Vec<Fenced<EventRange>>> {
    // W6: the writer never sends a batch without events; one refuses the whole call.
    if let Some(empty) = batches.iter().find(|batch| batch.events.is_empty()) {
        return Err(Error::invalid_argument(format!(
            "a batch for run `{}` has no events",
            empty.run.run_id
        )));
    }
    let results = batches
        .into_iter()
        .map(|batch| {
            let Some(thread) = world.scopes.get_mut(&batch.run.scope) else {
                return Fenced::Lost;
            };
            let found = thread
                .rows
                .run(&batch.run.run_id)
                .map(|run| (run.attempt, run.write_seq, run.status));
            if let Some(miss) = crate::rules::judge(found, batch.fence, false) {
                return miss.fenced();
            }
            // Always a range: batches without events were refused above.
            let Some(range) = thread.append_events(now, Some(&batch.run.run_id), batch.events)
            else {
                return Fenced::OutOfStep;
            };
            if let Some(record) = thread.rows.run_mut(&batch.run.run_id) {
                record.write_seq += 1;
            }
            Fenced::Applied(range)
        })
        .collect();
    Ok(results)
}

pub(super) fn save_compaction(
    world: &mut World,
    now: UtcDateTime,
    run: &RunRef,
    fence: Fence,
    compaction: NewCompaction,
) -> Result<Fenced<()>> {
    fenced(world, now, run, fence, |tx, record| {
        // M1, `uq_compactions_through`: the same thread, agent and range again does not write
        // the summary again; its model call row is still finished (M3).
        let exists = tx.rows.compactions.iter().any(|kept| {
            kept.agent == compaction.agent && kept.through_seq == compaction.through_seq
        });
        if !exists {
            tx.rows.compactions.push(CompactionRecord {
                agent: compaction.agent,
                through_seq: compaction.through_seq,
                summary: compaction.summary,
                detail: compaction.detail,
                run_id: Some(record.run_id.clone()),
                created_at: now,
            });
        }
        if let Some(finish) = compaction.model_call {
            finish_model_call(tx, &record, finish);
        }
        Ok(())
    })
}

/// M2: a model call row for a request that is not a step's.
pub(super) fn start_model_call(
    world: &mut World,
    now: UtcDateTime,
    run: &RunRef,
    fence: Fence,
    call: &ModelCallStart,
) -> Result<Fenced<u64>> {
    fenced(world, now, run, fence, |tx, record| {
        Ok(add_model_call(tx, &record, call, None))
    })
}

/// M3.
pub(super) fn finish_model_call_of(
    world: &mut World,
    now: UtcDateTime,
    run: &RunRef,
    fence: Fence,
    finish: ModelCallFinish,
) -> Result<Fenced<()>> {
    fenced(world, now, run, fence, |tx, record| {
        finish_model_call(tx, &record, finish);
        Ok(())
    })
}

/// F6: closes the run's pending `subagent` questions and their waiting calls as cancelled.
fn close_parked(tx: &mut Tx<'_>, run_id: &stonetread_core::RunId) {
    let now = tx.now;
    let mut calls = Vec::new();
    for row in &mut tx.rows.questions {
        let question = &mut row.question;
        if &question.run_id == run_id
            && question.kind == QuestionKind::Subagent
            && question.status == QuestionStatus::Pending
        {
            question.status = QuestionStatus::Cancelled;
            calls.extend(question.tool_call_id.clone());
        }
    }
    for call in &mut tx.rows.tool_calls {
        if call.status == ToolCallStatus::AwaitingSubagent && calls.contains(&call.tool_call_id) {
            call.status = ToolCallStatus::Cancelled;
            call.finished_at = Some(now);
        }
    }
}

/// F6: close outstanding calls on failure, report cancellations and reserve the run
/// that reads early results, if the parent can still continue.
fn finish_subagents(
    tx: &mut Tx<'_>,
    record: &RunRecord,
    status: RunStatus,
    queued: &mut Vec<stonetread_core::RunId>,
) -> Result<Vec<stonetread_core::ThreadNews>> {
    // F6: a run that failed or was stopped leaves no call parked.
    if matches!(status, RunStatus::Failed | RunStatus::Cancelled) {
        close_parked(tx, &record.run_id);
    }
    // F1: the plan sees this run still in progress, and this run's new interrupts. F6: and
    // its parked calls closed while it ran or by this finish, which nothing has told.
    let closed = tx.rows.is_closed();
    let parked = tx
        .rows
        .questions
        .iter()
        .map(|row| &row.question)
        .filter(|question| {
            question.run_id == record.run_id && question.kind == QuestionKind::Subagent
        });
    let (news, resume) = crate::rules::subagent_finish(record, status, closed, parked);
    if resume
        && let Some(carrier) = super::rules::pick_carrier(tx, &record.run_id)?
        && !queued.contains(&carrier)
    {
        queued.push(carrier);
    }
    Ok(news)
}

/// F1: cancel only those calls still waiting on an interrupt dropped by a stop.
fn cancel_waiting_calls(tx: &mut Tx<'_>, dropped: &[stonetread_core::ToolCallId]) {
    for call in &mut tx.rows.tool_calls {
        if dropped.contains(&call.tool_call_id)
            && matches!(
                call.status,
                ToolCallStatus::Pending | ToolCallStatus::Unknown
            )
        {
            call.status = ToolCallStatus::Cancelled;
            call.finished_at = Some(tx.now);
        }
    }
}

pub(super) fn finish_run(
    world: &mut World,
    now: UtcDateTime,
    run: &RunRef,
    fence: Fence,
    finish: RunFinish,
    plan: EventPlan<'_>,
) -> Result<Fenced<RunFinished>> {
    let parent_closed = world
        .scopes
        .get(&run.scope)
        .and_then(|journal| journal.rows.parent.as_ref())
        .is_some_and(|owner| super::request::refuse_closed(world, owner).is_err());
    fenced_as(world, now, run, fence, true, |tx, record| {
        let mut finish = finish;
        let dropped = crate::finish::stopped(&mut finish, &record, parent_closed);
        let run_id = record.run_id.clone();
        let first_written = tx.append_events(Some(&run_id), finish.events);
        for message in finish.messages {
            tx.store_message(message, Some(&run_id))?;
        }
        for update in finish.tool_call_updates {
            update_call(tx, &run_id, update)?;
        }
        let now = tx.now;
        cancel_waiting_calls(tx, &dropped);
        add_questions(tx, &record, finish.questions, finish.client_tool_timeout)?;
        if tx.rows.deleted_at.is_none() {
            tx.rows.state = finish.state.or_else(|| tx.rows.state.take());
        }
        for (message_id, content) in finish.activities {
            tx.update_activity(&message_id, content);
        }
        add_outbox_rows(tx, &run_id, finish.observers, finish.observer_hold)?;
        if let Some(model_call) = finish.model_call {
            finish_model_call(tx, &record, model_call);
        }
        // F3: only a run that succeeded queues the reading run.
        let mut queued = if finish.status == RunStatus::Succeeded {
            queue_readers(tx, &record)?
        } else {
            Vec::new()
        };
        let news = finish_subagents(tx, &record, finish.status, &mut queued)?;
        let moment = stonetread_core::ThreadMoment {
            scope: tx.scope(),
            running_run: tx.rows.running_run.clone(),
            open_interrupts: tx.rows.open_interrupts(),
            news,
            finished_status: Some(finish.status),
        };
        let drafts = crate::checks::planned_events(plan, &moment)?;
        let terminal = tx.append_events(Some(&run_id), drafts);
        let last_event_seq = tx.rows.last_event_seq;
        if tx.rows.running_run.as_ref() == Some(&run_id) {
            tx.rows.running_run = None;
        }
        let Some(stored) = tx.rows.run_mut(&run_id) else {
            return Err(Error::store("the finishing run went missing"));
        };
        stored.status = finish.status;
        stored.error = finish
            .error
            .map(|error| Error::new(error.code(), error.message()));
        stored.summary = finish.summary.map(|(request, response)| RunSummary {
            scope: record.scope.clone(),
            run_id: run_id.clone(),
            agent: record.agent.clone(),
            request,
            response,
            finished_at: now,
        });
        stored.totals = Some(finish.totals);
        stored.finished_at = Some(now);
        stored.lease_owner = None;
        stored.lease_until = None;
        stored.last_event_seq = Some(last_event_seq);
        if stored.first_event_seq.is_none() {
            stored.first_event_seq = first_written.or(terminal).map(|range| range.first_seq);
        }
        let finished = stored.clone();
        advance_dispatch(tx, &finished, &mut queued)?;
        let events = EventRange {
            first_seq: finished.first_event_seq.unwrap_or(last_event_seq),
            last_seq: last_event_seq,
        };
        Ok(RunFinished {
            run: finished,
            events,
            queued: queued
                .iter()
                .filter_map(|run_id| tx.rows.run(run_id).cloned())
                .collect(),
        })
    })
}

/// F1: one outbox row per observer, due once `observer_hold` has passed.
pub(super) fn add_outbox_rows(
    tx: &mut Tx<'_>,
    run_id: &stonetread_core::RunId,
    observers: Vec<String>,
    observer_hold: std::time::Duration,
) -> Result<()> {
    let next_attempt_at = later(tx.now, observer_hold);
    for observer in observers {
        // `st_observer_outbox`'s primary key.
        if tx
            .rows
            .outbox
            .iter()
            .any(|row| row.run_id == *run_id && row.observer == observer)
        {
            return Err(Error::store(format!(
                "observer `{observer}` is named twice for run `{run_id}`"
            )));
        }
        tx.rows.outbox.push(OutboxRow {
            run_id: run_id.clone(),
            observer,
            created_at: tx.now,
            next_attempt_at,
            attempt: 0,
            last_error: None,
            abandoned_at: None,
        });
    }
    Ok(())
}

/// F3: the answers of the finishing run's agent that no run has read get the run that reads
/// them (C3). The runs picked or made, once each.
fn queue_readers(tx: &mut Tx<'_>, finishing: &RunRecord) -> Result<Vec<stonetread_core::RunId>> {
    let unread: Vec<_> = tx
        .rows
        .questions
        .iter()
        .map(|row| &row.question)
        .filter(|question| {
            !question.blocking
                && question.status == QuestionStatus::Answered
                && question.read_by.is_none()
                && question.agent == finishing.agent
        })
        .map(|question| question.run_id.clone())
        .collect();
    let mut queued = Vec::new();
    for asking in &unread {
        if let Some(reader) = pick_reader(tx, asking, Some(&finishing.run_id))?
            && !queued.contains(&reader)
        {
            queued.push(reader);
        }
    }
    Ok(queued)
}

/// F2 and F5 for the blocking questions a run ends on.
fn add_questions(
    tx: &mut Tx<'_>,
    run: &RunRecord,
    questions: Vec<stonetread_core::NewQuestion>,
    client_tool_timeout: std::time::Duration,
) -> Result<()> {
    let now = tx.now;
    let deadline =
        crate::invocation::deadline(&run.scope, tx.rows.receipts.get(crate::invocation::KEY))?;
    let mut new_client_tools = Vec::new();
    for new in questions {
        if tx.rows.question(&new.question_id).is_some() {
            // `uq_questions_key`: the whole finish fails.
            return Err(Error::invalid_argument(format!(
                "question `{}` is already in the thread",
                new.question_id
            )));
        }
        if new.blocking
            && let Some(call) = new
                .tool_call_id
                .as_ref()
                .and_then(|call_id| tx.rows.call_mut(call_id))
            && matches!(
                call.status,
                ToolCallStatus::Pending | ToolCallStatus::Unknown
            )
        {
            call.status = match new.kind {
                QuestionKind::ClientTool => ToolCallStatus::AwaitingClient,
                _ => ToolCallStatus::AwaitingApproval,
            };
        }
        if new.kind == QuestionKind::ClientTool {
            new_client_tools.push(new.question_id.clone());
        }
        tx.add_question(QuestionRecord {
            scope: tx.scope(),
            question_id: new.question_id,
            run_id: run.run_id.clone(),
            agent: run.agent.clone(),
            kind: new.kind,
            blocking: new.blocking,
            gates_call: new.gates_call,
            tool_call_id: new.tool_call_id,
            body: new.body,
            status: QuestionStatus::Pending,
            answer: None,
            answered_by: None,
            answered_at: None,
            answer_message_seq: None,
            read_by: None,
            expires_at: crate::invocation::clip(
                new.expires_in.map(|expires_in| later(now, expires_in)),
                deadline,
            ),
            created_at: now,
        });
    }
    // F5: the client tool clock runs only while the thread has no pending interrupt.
    if tx.rows.interrupt_count() > 0 {
        for question in tx.rows.pending_client_tools_mut() {
            question.expires_at = None;
        }
    } else {
        let expires_at = later(now, client_tool_timeout);
        for question in tx.rows.pending_client_tools_mut() {
            if new_client_tools.contains(&question.question_id) {
                question.expires_at = Some(expires_at);
            }
        }
    }
    Ok(())
}

fn advance_dispatch(
    tx: &mut Tx<'_>,
    finished: &RunRecord,
    queued: &mut Vec<stonetread_core::RunId>,
) -> Result<()> {
    if let Some(id) = &finished.request.dispatch_id {
        // C4: the run a sub-agent's last result reserved while this run still ran.
        let carrier = tx
            .rows
            .runs
            .iter()
            .map(|row| &row.run)
            .find(|run| {
                run.status == RunStatus::Queued
                    && run.request.dispatch_id.as_ref() == Some(id)
                    && run.continues.as_ref() == Some(&finished.run_id)
            })
            .map(|run| run.run_id.clone());
        let change = crate::dispatch::Change::Finish {
            status: finished.status,
            waits: tx.rows.step_waits(&finished.run_id),
            carrier: carrier.clone(),
            reason: finished
                .error
                .as_ref()
                .map(|e| e.code().as_str().to_owned()),
        };
        let next = super::dispatch::change(tx, id, &finished.run_id, change)?;
        // The run this readies, once: F3 may have picked the same carrier as a reader.
        let readied = next.map(|next| next.run_id).or_else(|| {
            carrier.filter(|carrier| {
                tx.rows
                    .dispatches
                    .get(id)
                    .is_some_and(|plan| plan.ready_for(carrier))
            })
        });
        if let Some(readied) = readied
            && !queued.contains(&readied)
        {
            queued.push(readied);
        }
        // A plan that ended with this run: nothing will start its reserved run.
        super::dispatch::cancel_queued(tx, id);
    }
    Ok(())
}
