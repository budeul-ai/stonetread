//! `record_input`: storage.md's row 답, with the client tool results and people's messages of
//! `receive`, all in one transaction (A1 to A10, C1 to C3).

use serde_json::Value;
use sqlx::Row;
use sqlx::types::Json;
use stonetread_core::{
    Answer, Author, ClientToolResult, Error, EventPlan, ExecutionScope, InputOutcome, Message,
    QuestionId, QuestionKind, QuestionMessage, QuestionRecord, QuestionStatus, Remember, RunStatus,
    StoredMessage, SubagentResult, ThreadInput, ThreadNews, ToolCallStatus,
};

use super::tx::Tx;
use super::{MysqlStore, Res};
use crate::checks::WaitCheck;
use crate::rules::later;
use crate::rules::{
    Answering, Taken, answered_call, check_subagent_result, judge_answer, no_subagent_call,
    question_message, refuse_client_result, remembered, result_answer, result_id_taken,
    result_message, takes_result, unknown_call,
};

// A standalone scope is admitted by its root request. An answer from another worker must
// find that same scope; only ordinary conversation input can create a new conversation.
async fn input_scope(store: &MysqlStore, id: &ExecutionScope) -> Res<Tx> {
    if let Some(root) = id.standalone_root() {
        return Tx::linked_scope(store, id)
            .await?
            .ok_or_else(|| Error::run_not_found(id, root).into());
    }
    Tx::scope_or_new(store, id).await
}

/// Read the team while the owning conversation is locked. Every team revision
/// needs its exclusive lock. Read only the asking job and its ancestors.
pub(super) async fn still_waiting(
    tx: &mut Tx,
    run: &stonetread_core::RunRecord,
    check: WaitCheck,
) -> Res<bool> {
    if let Some(parent) = &run.request.subagent_parent {
        return super::request::waits_for_child(tx, parent).await;
    }
    if let Some(link) = &run.request.team {
        let mut id = link.task.clone();
        // Collaboration allows at most sixteen delegations below the root.
        for _ in 0..=16 {
            let job: Option<Option<Json<Value>>> = sqlx::query_scalar(
                "SELECT JSON_EXTRACT(state, CONCAT('$.jobs.', JSON_QUOTE(?))) \
                 FROM st_agent_teams WHERE root_key=? AND scope_id=? AND active=1",
            )
            .bind(&id)
            .bind(&link.root)
            .bind(tx.scope.parent_id)
            .fetch_optional(&mut *tx.conn)
            .await?;
            let Some(Json(job)) = job.flatten() else {
                return Ok(false);
            };
            if !crate::checks::task_waits(&job, &id, link, run, check, tx.now) {
                return Ok(false);
            }
            if id == link.root {
                return Ok(true);
            }
            let Some(parent) = job["view"]["parent_id"].as_str() else {
                return Ok(false);
            };
            parent.clone_into(&mut id);
        }
        return Ok(false);
    }
    Ok(true)
}

pub(super) async fn record_input(
    store: &MysqlStore,
    input: ThreadInput,
    plan: EventPlan<'_>,
) -> Res<InputOutcome> {
    let mut tx = input_scope(store, &input.scope).await?;
    let result = record_in(&mut tx, input, plan).await;
    tx.finish(result).await
}

pub(super) async fn answer_once(
    store: &MysqlStore,
    input: ThreadInput,
    control: &crate::receipt::Control,
    first: &QuestionId,
    plan: EventPlan<'_>,
) -> Res<Option<InputOutcome>> {
    let closed = || Error::question_not_pending(first);
    let mut tx = Tx::linked_scope_for_input(store, &input.scope, true)
        .await?
        .ok_or_else(closed)?;
    let result = async {
        tx.refuse_closed()?;
        let owner = tx.scope.parent_id.unwrap_or(tx.scope.id);
        if control.replayed(read_at(&mut tx, owner, &control.key).await?.as_ref())? {
            return Ok(None);
        }
        if input.answers.is_empty() && input.messages.is_empty() {
            return Err(closed().into());
        }
        let outcome = record_in(&mut tx, input, plan).await?;
        save_at(&mut tx, owner, &control.key, &control.entry()).await?;
        Ok(Some(outcome))
    }
    .await;
    tx.finish(result).await
}

pub(super) async fn record_in(
    tx: &mut Tx,
    input: ThreadInput,
    plan: EventPlan<'_>,
) -> Res<InputOutcome> {
    tx.refuse_closed()?;
    crate::checks::private_answers(&input, tx.scope.parent_id.is_some())?;
    // Only explicit answers close blocking approvals, inputs or retries.
    // Card replies are nonblocking; client/tool results close other kinds.
    let interrupts_before = if input.answers.is_empty() {
        0
    } else {
        tx.interrupt_count().await?
    };
    let mut taken = Taken::default();
    let by = input.by.as_ref();
    let mut asking = None;
    for answer in &input.answers {
        take_answer(tx, answer, &input, &mut taken, &mut asking).await?;
    }
    for result in input.tool_results {
        take_tool_result(tx, result, by, &mut taken).await?;
    }
    for result in input.subagent_results {
        take_subagent_result(tx, result, by, &mut taken).await?;
    }
    let mut shown = Vec::new();
    // Batch ordinary messages (K3, K4). Each explicit reply needs its question checked
    // before its message is stored, after all preceding messages have taken effect.
    let mut messages = input.messages.into_iter().peekable();
    while messages.peek().is_some() {
        let ordinary = std::iter::from_fn(|| {
            messages.next_if(|message| {
                question_message(&input.question_messages, message) != Some(QuestionMessage::Reply)
            })
        })
        .collect();
        for stored in tx.store_messages(ordinary, None).await? {
            if question_message(&input.question_messages, &stored)
                != Some(QuestionMessage::Ordinary)
                && let Some(question) = pending_card(tx, &stored).await?
            {
                answer_card(tx, question, stored, by, &mut taken).await?;
            } else {
                if stored.visible {
                    shown.push(stored.clone());
                }
                taken.outcome.messages.push(stored);
            }
        }
        if let Some(reply) = messages.next() {
            let Some(question) = pending_card(tx, &reply).await? else {
                taken.closed_reply(&reply, input.closed)?;
                continue;
            };
            if let Some(stored) = tx.store_message(reply, None).await? {
                answer_card(tx, question, stored, by, &mut taken).await?;
            }
        }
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
    // A9, F5.
    tx.restart_client_tool_clock(interrupts_before, input.client_tool_timeout)
        .await?;
    // A10: once, after everything else.
    tx.tell(plan, news).await?;
    for run_id in &continued {
        let Some(mut row) = tx.run(run_id).await? else {
            continue;
        };
        // C1, C3: the client tools the sender's screen offers now, when given, are those of
        // each queued run this call picked or made (an empty list included); a running run is
        // not changed.
        if let Some(tools) = &input.client_tools
            && row.run.status == RunStatus::Queued
        {
            row.run.request.client_tools = Some(tools.clone());
            let json = super::request::request_json(&row.run.request)?;
            row.run.request = super::request::stored_request(&json)?;
            sqlx::query("UPDATE st_runs SET request = ? WHERE id = ?")
                .bind(json)
                .bind(row.id)
                .execute(&mut *tx.conn)
                .await?;
        }
        outcome.continued.push(row.run);
    }
    outcome.last_message_seq = tx.scope.last_message_seq;
    Ok(outcome)
}

/// A2 to A5 and C1 for one answer to a blocking question.
async fn take_answer(
    tx: &mut Tx,
    answer: &Answer,
    input: &ThreadInput,
    taken: &mut Taken,
    asking_run_id: &mut Option<stonetread_core::RunId>,
) -> Res<()> {
    let by = input.by.as_ref();
    let found = tx.question(answer.question_id.as_str()).await?;
    if tx.scope.parent_id.is_some() {
        let (_, question) = found
            .as_ref()
            .filter(|(_, q)| q.status == QuestionStatus::Pending && q.gates_call)
            .ok_or_else(|| Error::question_not_pending(&answer.question_id))?;
        if crate::checks::first_private_answer(input, question, asking_run_id)? {
            let run = tx
                .run(&question.run_id)
                .await?
                .ok_or_else(|| Error::question_not_pending(&answer.question_id))?;
            if !still_waiting(tx, &run.run, WaitCheck::Commit).await? {
                return Err(Error::question_not_pending(&answer.question_id).into());
            }
        }
    }
    let Some(Answering {
        row: question_row,
        question,
        approves,
        reason,
        remembers,
    }) = judge_answer(found, answer, input.closed, tx.now)?
    else {
        taken.outcome.skipped.push(answer.question_id.clone());
        return Ok(());
    };
    sqlx::query(
        "UPDATE st_questions SET status = 'answered', answer = ?, answered_by = ?, \
         answered_at = ? WHERE id = ? AND status = 'pending'",
    )
    .bind(Json(answer.to_stored()))
    .bind(by.map(|by| by.id().to_owned()))
    .bind(time::OffsetDateTime::from(tx.now))
    .bind(question_row)
    .execute(&mut *tx.conn)
    .await?;
    // A3: an answer only moves the call; the run that carries on writes its result.
    let account = move_call(tx, &question, approves, reason).await?;
    if let Some(scope) = remembers {
        remember(tx, question_row, &question, scope, by, account).await?;
    }
    taken.news.push(ThreadNews::Answered {
        question: question.to_pending(),
        answer_message: None,
    });
    taken.outcome.answered.push(question.question_id.clone());
    // C1, C2.
    let asking = asking_run(tx, &question).await?;
    let carrier = match asking {
        Some(asking) => tx.pick_carrier(asking).await?,
        None => None,
    };
    taken.continue_with(carrier);
    Ok(())
}

/// A3 for the call of an answered question; gives the call's account, for A5.
async fn move_call(
    tx: &mut Tx,
    question: &QuestionRecord,
    approves: bool,
    reason: Option<String>,
) -> Res<Option<String>> {
    let Some(call_id) = &question.tool_call_id else {
        return Ok(None);
    };
    let Some(row) = sqlx::query(
        "SELECT status, account, account_owner, tool_target FROM st_tool_calls WHERE scope_id = ? AND tool_call_key = ?",
    )
    .bind(tx.scope.id)
    .bind(call_id.as_str())
    .fetch_optional(&mut *tx.conn)
    .await? else {
        return Ok(None);
    };
    let status: String = row.try_get("status")?;
    let account: Option<String> = row.try_get("account")?;
    crate::rules::check_remembered_destination(
        question,
        account.as_deref(),
        row.try_get("account_owner")?,
        row.try_get("tool_target")?,
    )?;
    if status != ToolCallStatus::AwaitingApproval.as_str() {
        return Ok(account);
    }
    let status = answered_call(question.kind, approves);
    let finished = status == ToolCallStatus::Rejected;
    let error = reason.filter(|_| finished);
    sqlx::query(
        "UPDATE st_tool_calls SET status = ?, error = COALESCE(?, error), \
         finished_at = IF(?, ?, finished_at) WHERE scope_id = ? AND tool_call_key = ?",
    )
    .bind(status.as_str())
    .bind(error)
    .bind(finished)
    .bind(time::OffsetDateTime::from(tx.now))
    .bind(tx.scope.id)
    .bind(call_id.as_str())
    .execute(&mut *tx.conn)
    .await?;
    Ok(account)
}

/// The asking run's row id.
async fn asking_run(tx: &mut Tx, question: &QuestionRecord) -> Res<Option<u64>> {
    Ok(tx.run(&question.run_id).await?.map(|run| run.id))
}

/// A5: writes the remembered approval an approving answer asked for, renewing the live row for
/// the same five things (G3).
async fn remember(
    tx: &mut Tx,
    question_row: u64,
    question: &QuestionRecord,
    scope: Remember,
    by: Option<&Author>,
    account: Option<String>,
) -> Res<()> {
    let Some(grant) = remembered(question, by)? else {
        return Ok(());
    };
    let asking = if grant.for_requester {
        tx.run(&question.run_id)
            .await?
            .and_then(|run| run.run.requested_by)
    } else {
        None
    };
    let requested_by = grant
        .requested_by(question, asking)?
        .map_or_else(String::new, |requester| requester.id().to_owned());
    let thread = match scope {
        Remember::Thread => Some(tx.scope.parent_id.unwrap_or(tx.scope.id)),
        Remember::Always => None,
    };
    super::grants::upsert(
        &mut tx.conn,
        tx.now,
        super::grants::GrantPut {
            agent_instance: question.body.agent_instance.as_ref(),
            agent: question.agent.as_str(),
            key: &grant.offer.key,
            account: account.as_deref().unwrap_or_default(),
            account_owner: question.body.account_owner.as_ref(),
            target: question.body.target.as_ref(),
            requested_by: &requested_by,
            thread,
            granted_by: grant.granted_by.id(),
            question: Some(question_row),
            expires_at: grant
                .offer
                .expires_in
                .map(|expires_in| later(tx.now, expires_in)),
        },
    )
    .await?;
    Ok(())
}

/// A6 and C1 for one client tool result.
async fn take_tool_result(
    tx: &mut Tx,
    result: ClientToolResult,
    by: Option<&Author>,
    taken: &mut Taken,
) -> Res<()> {
    let found: Option<(String, Option<u64>, u64)> = sqlx::query_as(
        "SELECT status, result_seq, run_id FROM st_tool_calls WHERE scope_id = ? \
         AND tool_call_key = ?",
    )
    .bind(tx.scope.id)
    .bind(result.tool_call_id.as_str())
    .fetch_optional(&mut *tx.conn)
    .await?;
    let Some((status, result_seq, call_run)) = found else {
        return Err(unknown_call(&result.tool_call_id, &tx.scope.key).into());
    };
    let status = ToolCallStatus::parse(&status);
    if let Some(status) = status {
        refuse_client_result(&result.tool_call_id, status)?;
    }
    if !status.is_some_and(|status| takes_result(result_seq, status)) {
        taken.outcome.ignored_tool_results.push(result.tool_call_id);
        return Ok(());
    }
    let call = result.tool_call_id.clone();
    let tool = result_message(result);
    if tx.message_seq(&tool).await?.is_some() {
        return Err(result_id_taken(&call, &tool).into());
    }
    let Some(message) = tx.store_message(tool, None).await? else {
        return Err(Error::store("the tool message was not stored").into());
    };
    let seq = message.seq;
    sqlx::query(
        "UPDATE st_tool_calls SET status = 'succeeded', result_seq = ?, finished_at = ? \
         WHERE scope_id = ? AND tool_call_key = ?",
    )
    .bind(seq)
    .bind(time::OffsetDateTime::from(tx.now))
    .bind(tx.scope.id)
    .bind(call.as_str())
    .execute(&mut *tx.conn)
    .await?;
    let mut asking = call_run;
    let call_key = call.to_string();
    let questions = tx
        .questions_where(
            "q.tool_call_key = ? AND q.kind = 'client_tool' AND q.status = 'pending'",
            &[&call_key],
        )
        .await?;
    for (id, question) in questions {
        sqlx::query(
            "UPDATE st_questions SET status = 'answered', answer = ?, answered_by = ?, \
             answered_at = ? WHERE id = ?",
        )
        .bind(Json(result_answer(&question)))
        .bind(by.map(|by| by.id().to_owned()))
        .bind(time::OffsetDateTime::from(tx.now))
        .bind(id)
        .execute(&mut *tx.conn)
        .await?;
        if let Some(run) = tx.run(&question.run_id).await? {
            asking = run.id;
        }
        taken.outcome.answered.push(question.question_id);
    }
    taken
        .news
        .push(ThreadNews::ClientToolResult { call, message });
    // C1: a client tool result is carried on like an answer to a blocking question.
    let carrier = tx.pick_carrier(asking).await?;
    taken.continue_with(carrier);
    Ok(())
}

/// A11 and C1 for one sub-agent's result.
async fn take_subagent_result(
    tx: &mut Tx,
    result: SubagentResult,
    by: Option<&Author>,
    taken: &mut Taken,
) -> Res<()> {
    check_subagent_result(&result)?;
    let question_id = QuestionId::for_call(&result.tool_call_id);
    let Some((question_row, question)) = tx
        .question(question_id.as_str())
        .await?
        .filter(|(_, question)| question.kind == QuestionKind::Subagent)
    else {
        return Err(no_subagent_call(&result.tool_call_id, &tx.scope.key).into());
    };
    let found: Option<(String, Option<u64>)> = sqlx::query_as(
        "SELECT status, result_seq FROM st_tool_calls WHERE scope_id = ? AND tool_call_key = ? \
         FOR UPDATE",
    )
    .bind(tx.scope.id)
    .bind(result.tool_call_id.as_str())
    .fetch_optional(&mut *tx.conn)
    .await?;
    let Some((status, result_seq)) = found else {
        return Err(no_subagent_call(&result.tool_call_id, &tx.scope.key).into());
    };
    // A11: a closed question takes nothing: the parent was stopped, it expired, or this
    // result came before.
    if question.status != QuestionStatus::Pending {
        taken.outcome.ignored_tool_results.push(result.tool_call_id);
        return Ok(());
    }
    if question.expires_at.is_some_and(|at| at <= tx.now) {
        if let Some(expired) = Box::pin(super::stop::expire_due(tx, &question_id)).await? {
            taken.answer_news.push(ThreadNews::Closed {
                question: expired.question,
                status: QuestionStatus::Expired,
            });
            taken.continue_with(expired.continued.map(|run| run.run_id));
        }
        taken.outcome.ignored_tool_results.push(result.tool_call_id);
        return Ok(());
    }
    if ToolCallStatus::parse(&status) == Some(ToolCallStatus::AwaitingSubagent)
        && result_seq.is_none()
    {
        if tx.message_seq(&result.message).await?.is_some() {
            return Err(result_id_taken(&result.tool_call_id, &result.message).into());
        }
        let call = result.tool_call_id.clone();
        let Some(message) = tx.store_server_message(result.message).await? else {
            return Err(Error::store("the tool message was not stored").into());
        };
        sqlx::query(
            "UPDATE st_tool_calls SET status = ?, result_seq = ?, error = ?, finished_at = ? \
             WHERE scope_id = ? AND tool_call_key = ?",
        )
        .bind(result.status.as_str())
        .bind(message.seq)
        .bind(result.error)
        .bind(time::OffsetDateTime::from(tx.now))
        .bind(tx.scope.id)
        .bind(call.as_str())
        .execute(&mut *tx.conn)
        .await?;
    }
    sqlx::query(
        "UPDATE st_questions SET status = 'answered', answer = ?, answered_by = ?, \
         answered_at = ? WHERE id = ?",
    )
    .bind(Json(result_answer(&question)))
    .bind(by.map(|by| by.id().to_owned()))
    .bind(time::OffsetDateTime::from(tx.now))
    .bind(question_row)
    .execute(&mut *tx.conn)
    .await?;
    taken.outcome.answered.push(question.question_id.clone());
    taken.answer_news.push(ThreadNews::Answered {
        question: question.to_pending(),
        answer_message: None,
    });
    // C1, C4: a running ordinary parent defers picking its carrier until finish.
    if let Some(asking) = tx.run(&question.run_id).await?
        && crate::rules::can_reserve_for_result(&asking.run)
        && !tx.subagents_wait(asking.id).await?
    {
        let carrier = tx.pick_carrier(asking.id).await?;
        taken.continue_with(carrier);
    }
    Ok(())
}

/// The posted question this message can still answer, under the thread lock.
async fn pending_card(tx: &mut Tx, message: &Message) -> Res<Option<(u64, QuestionRecord)>> {
    let Some(id) = &message.question_id else {
        return Ok(None);
    };
    Ok(tx
        .question(id.as_str())
        .await?
        .filter(|(_, question)| !question.blocking && question.status == QuestionStatus::Pending))
}

/// A7 and C3 for a message answering a pending question that did not wait.
async fn answer_card(
    tx: &mut Tx,
    (question_row, question): (u64, QuestionRecord),
    stored: StoredMessage,
    by: Option<&Author>,
    taken: &mut Taken,
) -> Res<()> {
    // A7: who answered is the message's author, or the sender when it has none.
    let answered_by = stored.author.as_ref().or(by).map(|by| by.id().to_owned());
    let answer = Answer::reply(
        question.question_id.clone(),
        Value::String(stored.content.clone()),
    );
    sqlx::query(
        "UPDATE st_questions SET status = 'answered', answer = ?, answered_by = ?, \
         answered_at = ?, answer_message_seq = ? WHERE id = ?",
    )
    .bind(Json(answer.to_stored()))
    .bind(answered_by)
    .bind(time::OffsetDateTime::from(tx.now))
    .bind(stored.seq)
    .bind(question_row)
    .execute(&mut *tx.conn)
    .await?;
    taken.outcome.answered.push(question.question_id.clone());
    taken.outcome.answer_messages.push(stored.clone());
    taken.answer_news.push(ThreadNews::Answered {
        question: question.to_pending(),
        answer_message: Some(stored),
    });
    let reader = match asking_run(tx, &question).await? {
        Some(asking) => tx.pick_reader(asking, None).await?,
        None => None,
    };
    taken.continue_with(reader);
    Ok(())
}

pub(super) async fn record_response(
    store: &MysqlStore,
    input: ThreadInput,
    response: &crate::receipt::ResponseInput,
    plan: EventPlan<'_>,
) -> Res<stonetread_core::ResponseRecorded> {
    let mut tx = if input.delegated.is_some() {
        Tx::scope(store, &input.scope)
            .await?
            .ok_or_else(|| Error::thread_not_found(&input.scope))?
    } else {
        input_scope(store, &input.scope).await?
    };
    let result = async {
        tx.refuse_closed()?;
        let existing = match response.request_key() {
            Some(key) => receipt(&mut tx, key).await?,
            None => None,
        };
        let (record, writes) = if let Some(child) = input.delegated.clone() {
            if let Some(prior) = existing {
                return Ok(response.delegated_replay(prior)?);
            }
            Box::pin(delegated(store, &mut tx, input, &child, response, plan)).await?
        } else {
            let input = Box::pin(record_in(&mut tx, input, plan)).await?;
            let reserved = match response.reservation(&input, existing.as_ref())? {
                Some(run) => Some(Box::pin(super::request::request_in(&mut tx, run, plan)).await?),
                None => None,
            };
            let mut review = response.review(input, existing, reserved)?;
            while let Some((key, verify)) = review.next_check() {
                verify(receipt(&mut tx, &key).await?)?;
            }
            review.finish()?
        };
        if let Some(writes) = writes {
            // Keep client tools in the POST boundary, separate from thread-wide cards.
            let open = tx
                .questions_where("q.status = 'pending' AND q.blocking = 1", &[])
                .await?;
            let waiting_elsewhere = if let Some(viewer) = response.viewer() {
                blocked(&mut tx, viewer, &open).await?
            } else {
                false
            };
            let questions = open
                .into_iter()
                .filter(|(_, q)| q.kind != QuestionKind::Subagent)
                .map(|(_, q)| q.to_pending())
                .collect();
            for (key, entry) in
                writes.entries(tx.scope.last_event_seq, questions, waiting_elsewhere)
            {
                save_receipt(&mut tx, &key, &entry).await?;
            }
        }
        Ok(record)
    }
    .await;
    tx.finish(result).await
}

/// The child is locked only after its conversation. The receipt is written
/// through the very same transaction, so even a late failure rolls back the
/// answer, any remembered grant, and the newly reserved child continuation.
async fn delegated(
    store: &MysqlStore,
    tx: &mut Tx,
    mut input: ThreadInput,
    child: &stonetread_core::RunRef,
    response: &crate::receipt::ResponseInput,
    plan: EventPlan<'_>,
) -> Res<(
    stonetread_core::ResponseRecorded,
    Option<crate::receipt::Writes>,
)> {
    // A new message here would be rolled back with the whole request. Reuse the
    // bulk history lookup instead of doing one read per user message.
    let history = std::mem::take(&mut input.messages);
    if !tx.store_messages(history, None).await?.is_empty() {
        return Err(crate::receipt::mixed_input().into());
    }
    let input = response.child_input(input, child)?;
    let private = tx.lock_child(&child.scope).await?;
    tx.now = super::tx::clock(&mut tx.conn, store.clock.micros()).await?;
    let conversation = std::mem::replace(&mut tx.scope, private);
    let parent = tx
        .run(&child.run_id)
        .await?
        .and_then(|row| row.run.request.subagent_parent)
        .filter(|parent| parent.scope() == &conversation.key)
        .ok_or_else(|| Error::invalid_argument("unknown delegated run"))?;
    let outcome = record_in(tx, input, plan).await?;
    tx.scope = conversation;
    let run = tx.run_lean(parent.run_id()).await?;
    let target = response.response_target(run.as_ref().map(|row| &row.run))?;
    Ok(response.delegated_record(outcome, target, tx.scope.last_message_seq))
}

/// The conversation lock serializes admission and sealing with both private
/// answers and delegated question creation. Query only a foreign parked
/// subagent's live gates. Ordinary requests need no extra statement.
async fn blocked(
    tx: &mut Tx,
    viewer: crate::receipt::Viewer<'_>,
    open: &[(u64, QuestionRecord)],
) -> Res<bool> {
    use super::rows;
    let sql = format!(
        "SELECT {} FROM st_execution_scopes t JOIN st_questions q ON q.scope_id = t.id \
         WHERE t.parent_scope_id = ? AND t.scope_key = ? AND t.deleted_at IS NULL \
         AND q.status = 'pending' AND q.gates_call = 1 AND q.blocking = 1",
        rows::QUESTION_COLUMNS,
    );
    for (_, park) in open {
        let Some(child) = viewer.other_child(park, tx.now) else {
            continue;
        };
        let scope = ExecutionScope::standalone(&child.run_id);
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(tx.scope.id)
            .bind(scope.storage_key())
            .fetch_all(&mut *tx.conn)
            .await?;
        for row in &rows {
            if crate::receipt::blocks(park, &rows::question(row)?, tx.now) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(super) async fn finish_response(
    store: &MysqlStore,
    scope: &ExecutionScope,
    request: &stonetread_core::RunId,
    end: &stonetread_core::ResponseEnd,
) -> Res<stonetread_core::ResponseEnd> {
    let mut tx = Tx::scope(store, scope)
        .await?
        .ok_or_else(|| Error::thread_not_found(scope))?;
    let result = async {
        tx.refuse_closed()?;
        let key = format!("r:{request}");
        let Some(crate::receipt::Entry::Request(mut record)) = read_entry(&mut tx, &key).await? else {
            return Err(Error::invalid_argument("untracked response").into());
        };
        if let Some(first) = record.boundary.as_ref().and_then(|b| b.end.as_ref()) {
            return Ok(first.clone());
        }
        if record.queued_ack(end) {
            let run = tx.run_lean(&end.parent).await?;
            if let Some(viewer) = record.queued_viewer(end, run.as_ref().map(|r| &r.run))? {
                let open = tx.questions_where("q.status = 'pending' AND q.kind = 'subagent'", &[]).await?;
                if !blocked(&mut tx, viewer, &open).await? {
                    return Err(crate::receipt::not_waiting().into());
                }
            }
        }
        if let Some(child) = &end.child {
            let owner = tx.run_lean(&end.parent).await?;
            record.check_end_owner(owner.as_ref().map(|row| &row.run))?;
            let private = tx.lock_child(&child.scope).await?;
            tx.now = super::tx::clock(&mut tx.conn, store.clock.micros()).await?;
            let conversation = std::mem::replace(&mut tx.scope, private);
            let asking = tx.run(&child.run_id).await?.ok_or_else(crate::receipt::not_waiting)?;
            let parent = asking.run.request.subagent_parent.as_ref()
                .filter(|p| p.scope() == &conversation.key && p.run_id() == &end.parent)
                .ok_or_else(|| Error::invalid_argument("wrong delegated parent"))?;
            if !super::request::waits_for_child(&mut tx, parent).await? {
                return Err(crate::receipt::not_waiting().into());
            }
            let pending = tx.run_questions_where(asking.id, "q.status = 'pending'").await?;
            crate::receipt::check_pending(scope, child, end, tx.now, pending.iter().map(|(_, q)| q))?;
            tx.scope = conversation;
        }
        let selected = crate::receipt::bind_end(&mut record, tx.scope.last_event_seq, end.clone())?;
        sqlx::query(
            "UPDATE st_response_receipts SET receipt=JSON_SET(receipt, '$.boundary.end', CAST(? AS JSON)) \
             WHERE scope_id=? AND receipt_key=?",
        )
        .bind(Json(&selected))
        .bind(tx.scope.id)
        .bind(key)
        .execute(&mut *tx.conn)
        .await?;
        Ok(selected)
    }.await;
    tx.finish(result).await
}

pub(super) async fn response_boundary(
    store: &MysqlStore,
    scope: &ExecutionScope,
    request: &stonetread_core::RunId,
) -> Res<Option<stonetread_core::store::ResponseBoundary>> {
    let row: Option<Option<Json<stonetread_core::store::ResponseBoundary>>> = sqlx::query_scalar(
        "SELECT JSON_EXTRACT(r.receipt, '$.boundary') FROM st_response_receipts r \
         JOIN st_execution_scopes s ON s.id = r.scope_id \
         WHERE s.scope_key = ? AND r.receipt_key = ?",
    )
    .bind(scope.storage_key())
    .bind(format!("r:{request}"))
    .fetch_optional(&store.pool)
    .await?;
    Ok(row.flatten().map(|Json(boundary)| boundary))
}

pub(super) async fn save_receipt(tx: &mut Tx, key: &str, entry: &crate::receipt::Entry) -> Res<()> {
    save_at(tx, tx.scope.id, key, entry).await
}

async fn save_at(tx: &mut Tx, scope: u64, key: &str, entry: &crate::receipt::Entry) -> Res<()> {
    sqlx::query(
        "INSERT INTO st_response_receipts (scope_id, receipt_key, receipt) VALUES (?, ?, ?)",
    )
    .bind(scope)
    .bind(key)
    .bind(Json(entry))
    .execute(&mut *tx.conn)
    .await?;
    Ok(())
}

pub(super) async fn read_entry(tx: &mut Tx, key: &str) -> Res<Option<crate::receipt::Entry>> {
    read_at(tx, tx.scope.id, key).await
}

async fn read_at(tx: &mut Tx, scope: u64, key: &str) -> Res<Option<crate::receipt::Entry>> {
    let item: Option<Json<crate::receipt::Entry>> = sqlx::query_scalar(
        "SELECT receipt FROM st_response_receipts WHERE scope_id=? AND receipt_key=?",
    )
    .bind(scope)
    .bind(key)
    .fetch_optional(&mut *tx.conn)
    .await?;
    Ok(item.map(|entry| entry.0))
}

async fn receipt(tx: &mut Tx, key: &str) -> Res<Option<crate::receipt::Receipt>> {
    use crate::receipt::Entry;
    let mut at = key.to_owned();
    for _ in 0..2 {
        match read_entry(tx, &at).await? {
            Some(
                Entry::External(_)
                | Entry::Control { .. }
                | Entry::Invocation { .. }
                | Entry::RunFiles { .. },
            ) => {
                return Err(Error::internal("unexpected external receipt").into());
            }
            Some(Entry::Request(receipt)) => return Ok(Some(*receipt)),
            Some(Entry::Effect { request }) => at = request,
            None if at == key => return Ok(None),
            None => break,
        }
    }
    Err(Error::internal("response receipt has no request record").into())
}
