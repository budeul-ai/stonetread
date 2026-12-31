//! `record_input`: storage.md's row 답, with the client tool results and people's messages of
//! `receive`, all in one transaction (A1 to A10, C1 to C3).

use serde_json::Value;
use stonetread_core::{
    Answer, Author, ClientToolResult, ClosedQuestions, Error, EventPlan, InputOutcome, QuestionId,
    QuestionKind, QuestionMessage, QuestionRecord, QuestionStatus, Remember, Result, RunStatus,
    SubagentResult, ThreadInput, ThreadNews, ToolCallStatus,
};
use time::UtcDateTime;

use super::request::refuse_closed;
use super::rules::{pick_carrier, pick_reader, restart_client_tool_clock};
use super::state::{GrantPut, Tx, World, id_only, message_key};
use crate::checks::WaitCheck;
use crate::rules::later;
use crate::rules::{
    Answering, Taken, answered_call, check_subagent_result, judge_answer, no_subagent_call,
    question_message, refuse_client_result, remembered, result_answer, result_id_taken,
    result_message, takes_result, unknown_call,
};

/// The private journal and the owning conversation share the world lock.
pub(super) fn still_waiting(
    world: &World,
    now: UtcDateTime,
    run: &stonetread_core::RunRecord,
    check: WaitCheck,
) -> bool {
    if let Some(parent) = &run.request.subagent_parent {
        return world
            .scopes
            .get(parent.scope())
            .is_some_and(|state| state.rows.waits_for_child(parent, now));
    }
    if let Some(link) = &run.request.team {
        let Some(team) = world
            .teams
            .get(&link.root)
            .filter(|team| team.active && team.thread == link.thread)
        else {
            return false;
        };
        let mut id = link.task.as_str();
        for _ in 0..=16 {
            let job = &team.state["jobs"][id];
            if !crate::checks::task_waits(job, id, link, run, check, now) {
                return false;
            }
            if id == link.root {
                return true;
            }
            let Some(parent) = job["view"]["parent_id"].as_str() else {
                return false;
            };
            id = parent;
        }
        return false;
    }
    true
}

fn check_answers(world: &World, now: UtcDateTime, input: &ThreadInput) -> Result<()> {
    if input.delegated.is_none() && input.scope.standalone_root().is_none() {
        return Ok(());
    }
    let journal = world.scopes.get(&input.scope);
    let owner = journal.and_then(|s| s.rows.parent.as_ref());
    crate::checks::private_answers(input, owner.is_some())?;
    let (Some(journal), Some(owner)) = (journal, owner) else {
        return Ok(());
    };
    refuse_closed(world, owner)?;
    let mut asking = None;
    for answer in &input.answers {
        let id = &answer.question_id;
        let question = journal
            .rows
            .question(id)
            .filter(|q| q.status == QuestionStatus::Pending && q.gates_call)
            .ok_or_else(|| Error::question_not_pending(id))?;
        if !crate::checks::first_private_answer(input, question, &mut asking)? {
            continue;
        }
        let active = journal
            .rows
            .run(&question.run_id)
            .is_some_and(|run| still_waiting(world, now, run, WaitCheck::Commit));
        if !active {
            return Err(Error::question_not_pending(id));
        }
    }
    Ok(())
}

pub(super) fn record_input(
    world: &mut World,
    now: UtcDateTime,
    input: ThreadInput,
    plan: EventPlan<'_>,
) -> Result<InputOutcome> {
    refuse_closed(world, &input.scope)?;
    let thread = input.scope.clone();
    if let Some(root) = thread.standalone_root()
        && !world.scopes.contains_key(&thread)
    {
        return Err(Error::run_not_found(&thread, root));
    }
    check_answers(world, now, &input)?;
    world.transact(&thread, now, |tx| record_in(tx, input, plan))
}

pub(super) fn record_in(
    tx: &mut Tx<'_>,
    input: ThreadInput,
    plan: EventPlan<'_>,
) -> Result<InputOutcome> {
    let interrupts_before = tx.rows.interrupt_count();
    let mut taken = Taken::default();
    let by = input.by.as_ref();
    for answer in &input.answers {
        take_answer(tx, answer, by, input.closed, &mut taken)?;
    }
    for result in input.tool_results {
        take_tool_result(tx, result, by, &mut taken)?;
    }
    for result in input.subagent_results {
        take_subagent_result(tx, result, by, &mut taken)?;
    }
    let mut shown = Vec::new();
    for message in input.messages {
        // A7: a message that names a pending question that did not wait answers it.
        let intent = question_message(&input.question_messages, &message);
        let answers = message.question_id.clone().filter(|question_id| {
            intent != Some(QuestionMessage::Ordinary)
                && tx.rows.question(question_id).is_some_and(|question| {
                    !question.blocking && question.status == QuestionStatus::Pending
                })
        });
        if intent == Some(QuestionMessage::Reply) && answers.is_none() {
            taken.closed_reply(&message, input.closed)?;
            continue;
        }
        let Some(stored) = tx.store_message(message, None)? else {
            continue;
        };
        let Some(question_id) = answers else {
            if stored.visible {
                shown.push(stored.clone());
            }
            taken.outcome.messages.push(stored);
            continue;
        };
        let Some(question) = tx.rows.question_mut(&question_id) else {
            continue;
        };
        let asked = question.to_pending();
        question.status = QuestionStatus::Answered;
        question.answer = Some(
            Answer::reply(question_id.clone(), Value::String(stored.content.clone())).to_stored(),
        );
        question.answered_by = stored.author.as_ref().or(by).map(id_only);
        question.answered_at = Some(tx.now);
        question.answer_message_seq = Some(stored.seq);
        let asking = question.run_id.clone();
        taken.outcome.answered.push(question_id);
        taken.outcome.answer_messages.push(stored.clone());
        taken.answer_news.push(ThreadNews::Answered {
            question: asked,
            answer_message: Some(stored),
        });
        let reader = pick_reader(tx, &asking, None)?;
        taken.continue_with(reader);
    }
    if !shown.is_empty() {
        taken.news.push(ThreadNews::Messages { messages: shown });
    }
    let Taken {
        mut outcome,
        mut news,
        answer_news,
        continued,
    } = taken;
    news.extend(answer_news);
    // C1, C3: the client tools the sender's screen offers now, when given, are those of
    // each queued run this call picked or made (an empty list included); a running run is
    // not changed.
    if let Some(tools) = &input.client_tools {
        for run_id in &continued {
            if let Some(run) = tx.rows.run_mut(run_id)
                && run.status == RunStatus::Queued
            {
                run.request.client_tools = Some(tools.clone());
            }
        }
    }
    // A9, F5.
    restart_client_tool_clock(tx, interrupts_before, input.client_tool_timeout);
    // A10: once, after everything else.
    tx.tell(plan, news)?;
    outcome.continued = continued
        .iter()
        .filter_map(|run_id| tx.rows.run(run_id).cloned())
        .collect();
    outcome.last_message_seq = tx.rows.last_message_seq;
    Ok(outcome)
}

/// A2 to A5 and C1 for one answer to a blocking question.
fn take_answer(
    tx: &mut Tx<'_>,
    answer: &Answer,
    by: Option<&Author>,
    closed: ClosedQuestions,
    taken: &mut Taken,
) -> Result<()> {
    let now = tx.now;
    let found = tx
        .rows
        .question(&answer.question_id)
        .cloned()
        .map(|question| ((), question));
    let Some(Answering {
        row: (),
        question,
        approves,
        reason,
        remembers,
    }) = judge_answer(found, answer, closed, now)?
    else {
        taken.outcome.skipped.push(answer.question_id.clone());
        return Ok(());
    };
    if let Some(stored) = tx.rows.question_mut(&answer.question_id) {
        stored.status = QuestionStatus::Answered;
        stored.answer = Some(answer.to_stored());
        stored.answered_by = by.map(id_only);
        stored.answered_at = Some(now);
    }
    // A3: an answer only moves the call; the run that carries on writes its result.
    let mut account = None;
    if let Some(call_id) = &question.tool_call_id
        && let Some(call) = tx.rows.call_mut(call_id)
    {
        account.clone_from(&call.account);
        crate::rules::check_remembered_destination(
            &question,
            call.account.as_deref(),
            call.account_owner.as_ref().map(Author::id),
            call.target
                .as_ref()
                .map(stonetread_core::ToolTarget::as_str),
        )?;
        if call.status == ToolCallStatus::AwaitingApproval {
            call.status = answered_call(question.kind, approves);
            if call.status == ToolCallStatus::Rejected {
                call.error = reason;
                call.finished_at = Some(now);
            }
        }
    }
    if let Some(scope) = remembers {
        remember(tx, &question, scope, by, account)?;
    }
    taken.news.push(ThreadNews::Answered {
        question: question.to_pending(),
        answer_message: None,
    });
    taken.outcome.answered.push(question.question_id.clone());
    // C1, C2.
    let carrier = pick_carrier(tx, &question.run_id)?;
    taken.continue_with(carrier);
    Ok(())
}

/// A5: writes the remembered approval an approving answer asked for, renewing the live row for
/// the same five things (G3).
fn remember(
    tx: &mut Tx<'_>,
    question: &QuestionRecord,
    remember_scope: Remember,
    by: Option<&Author>,
    account: Option<String>,
) -> Result<()> {
    let Some(grant) = remembered(question, by)? else {
        return Ok(());
    };
    let asking = tx
        .rows
        .run(&question.run_id)
        .and_then(|run| run.requested_by.clone());
    let requested_by = grant.requested_by(question, asking)?;
    let scope = tx.scope();
    tx.put_grant(GrantPut {
        agent_instance: question.body.agent_instance.clone(),
        agent: question.agent.clone(),
        key: grant.offer.key.clone(),
        account: account.unwrap_or_default(),
        account_owner: question.body.account_owner.as_ref().map(id_only),
        target: question.body.target.clone(),
        requested_by,
        thread: match remember_scope {
            Remember::Thread => Some(tx.rows.parent.as_ref().unwrap_or(&scope).clone()),
            Remember::Always => None,
        },
        granted_by: id_only(grant.granted_by),
        question: Some((scope, question.question_id.clone())),
        expires_at: grant
            .offer
            .expires_in
            .map(|expires_in| later(tx.now, expires_in)),
    });
    Ok(())
}

/// A6 and C1 for one client tool result.
fn take_tool_result(
    tx: &mut Tx<'_>,
    result: ClientToolResult,
    by: Option<&Author>,
    taken: &mut Taken,
) -> Result<()> {
    let now = tx.now;
    let Some(call) = tx
        .rows
        .tool_calls
        .iter()
        .find(|call| call.tool_call_id == result.tool_call_id)
        .cloned()
    else {
        return Err(unknown_call(&result.tool_call_id, &tx.scope()));
    };
    refuse_client_result(&call.tool_call_id, call.status)?;
    if !takes_result(call.result_seq, call.status) {
        taken.outcome.ignored_tool_results.push(result.tool_call_id);
        return Ok(());
    }
    let tool = result_message(result);
    if tx.seq_of(&message_key(&tool)).is_some() {
        return Err(result_id_taken(&call.tool_call_id, &tool));
    }
    let Some(message) = tx.store_message(tool, None)? else {
        return Err(Error::store("the tool message was not stored"));
    };
    if let Some(stored) = tx.rows.call_mut(&call.tool_call_id) {
        stored.status = ToolCallStatus::Succeeded;
        stored.result_seq = Some(message.seq);
        stored.finished_at = Some(now);
    }
    let mut asking = call.run_id.clone();
    for row in &mut tx.rows.questions {
        let question = &mut row.question;
        if question.tool_call_id.as_ref() == Some(&call.tool_call_id)
            && question.kind == QuestionKind::ClientTool
            && question.status == QuestionStatus::Pending
        {
            question.status = QuestionStatus::Answered;
            question.answer = Some(result_answer(question));
            question.answered_by = by.map(id_only);
            question.answered_at = Some(now);
            asking.clone_from(&question.run_id);
            taken.outcome.answered.push(question.question_id.clone());
        }
    }
    taken.news.push(ThreadNews::ClientToolResult {
        call: call.tool_call_id.clone(),
        message,
    });
    // C1: a client tool result is carried on like an answer to a blocking question.
    let carrier = pick_carrier(tx, &asking)?;
    taken.continue_with(carrier);
    Ok(())
}

/// A11 and C1 for one sub-agent's result.
fn take_subagent_result(
    tx: &mut Tx<'_>,
    result: SubagentResult,
    by: Option<&Author>,
    taken: &mut Taken,
) -> Result<()> {
    check_subagent_result(&result)?;
    let now = tx.now;
    let question_id = QuestionId::for_call(&result.tool_call_id);
    let Some(asking) = tx
        .rows
        .question(&question_id)
        .filter(|question| question.kind == QuestionKind::Subagent)
        .map(|question| {
            (
                question.status,
                question.run_id.clone(),
                question.expires_at,
            )
        })
    else {
        return Err(no_subagent_call(&result.tool_call_id, &tx.scope()));
    };
    let Some(call) = tx
        .rows
        .tool_calls
        .iter()
        .find(|call| call.tool_call_id == result.tool_call_id)
        .cloned()
    else {
        return Err(no_subagent_call(&result.tool_call_id, &tx.scope()));
    };
    let (status, asking, expires_at) = asking;
    // A11: a closed question takes nothing: the parent was stopped, it expired, or this
    // result came before.
    if status != QuestionStatus::Pending {
        taken.outcome.ignored_tool_results.push(result.tool_call_id);
        return Ok(());
    }
    if expires_at.is_some_and(|at| at <= tx.now) {
        if let Some(expired) = super::stop::expire_due(tx, &question_id)? {
            taken.answer_news.push(ThreadNews::Closed {
                question: expired.question,
                status: QuestionStatus::Expired,
            });
            taken.continue_with(expired.continued.map(|run| run.run_id));
        }
        taken.outcome.ignored_tool_results.push(result.tool_call_id);
        return Ok(());
    }
    if call.status == ToolCallStatus::AwaitingSubagent && call.result_seq.is_none() {
        if tx.seq_of(&message_key(&result.message)).is_some() {
            return Err(result_id_taken(&call.tool_call_id, &result.message));
        }
        let Some(message) = tx.store_server_message(result.message)? else {
            return Err(Error::store("the tool message was not stored"));
        };
        if let Some(stored) = tx.rows.call_mut(&call.tool_call_id) {
            stored.status = result.status;
            stored.result_seq = Some(message.seq);
            stored.error = result.error;
            stored.finished_at = Some(now);
        }
    }
    if let Some(question) = tx.rows.question_mut(&question_id) {
        let asked = question.to_pending();
        question.status = QuestionStatus::Answered;
        question.answer = Some(result_answer(question));
        question.answered_by = by.map(id_only);
        question.answered_at = Some(now);
        taken.outcome.answered.push(question_id);
        taken.answer_news.push(ThreadNews::Answered {
            question: asked,
            answer_message: None,
        });
    }
    // C1, C4: a running ordinary parent defers picking its carrier until finish.
    if !tx.rows.subagents_wait(&asking)
        && tx
            .rows
            .run(&asking)
            .is_some_and(crate::rules::can_reserve_for_result)
    {
        let carrier = pick_carrier(tx, &asking)?;
        taken.continue_with(carrier);
    }
    Ok(())
}
