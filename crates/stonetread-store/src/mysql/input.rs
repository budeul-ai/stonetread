//! `record_input`: storage.md's row 답, with the client tool results and people's messages of
//! `receive`, all in one transaction (A1 to A10, C1 to C3).

use serde_json::Value;
use sqlx::types::Json;
use stonetread_core::{
    Answer, Author, ClientToolResult, ClosedQuestions, Error, EventPlan, InputOutcome,
    QuestionRecord, QuestionStatus, Remember, RunStatus, ThreadInput, ThreadNews, ToolCallStatus,
};

use super::tx::{Tx, later};
use super::{MysqlStore, Res};
use crate::rules::{
    Answering, Taken, answered_call, judge_answer, remembered, result_answer, result_id_taken,
    result_message, takes_result, unknown_call,
};

pub(super) async fn record_input(
    store: &MysqlStore,
    input: ThreadInput,
    plan: EventPlan<'_>,
) -> Res<InputOutcome> {
    let mut tx = Tx::thread_or_new(store, &input.thread_id).await?;
    let result = record_in(&mut tx, input, plan).await;
    tx.finish(result).await
}

async fn record_in(tx: &mut Tx, input: ThreadInput, plan: EventPlan<'_>) -> Res<InputOutcome> {
    tx.refuse_closed()?;
    let interrupts_before = tx.interrupt_count().await?;
    let mut taken = Taken::default();
    let by = input.by.as_ref();
    for answer in &input.answers {
        take_answer(tx, answer, by, input.closed, &mut taken).await?;
    }
    for result in input.tool_results {
        take_tool_result(tx, result, by, &mut taken).await?;
    }
    let mut shown = Vec::new();
    // K3, K4: the input's messages in one lookup and one insert; A7 then, one by one, in order
    // (storing a message changes no question).
    for stored in tx.store_messages(input.messages, None).await? {
        take_message(tx, stored, by, &mut taken, &mut shown).await?;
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
            sqlx::query("UPDATE st_runs SET request = ? WHERE id = ?")
                .bind(Json(&row.run.request))
                .bind(row.id)
                .execute(&mut *tx.conn)
                .await?;
        }
        outcome.continued.push(row.run);
    }
    outcome.last_message_seq = tx.thread.last_message_seq;
    Ok(outcome)
}

/// A2 to A5 and C1 for one answer to a blocking question.
async fn take_answer(
    tx: &mut Tx,
    answer: &Answer,
    by: Option<&Author>,
    closed: ClosedQuestions,
    taken: &mut Taken,
) -> Res<()> {
    let found = tx.question(answer.question_id.as_str()).await?;
    let Some(Answering {
        row: question_row,
        question,
        approves,
        reason,
        remembers,
    }) = judge_answer(found, answer, closed)?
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
    .bind(tx.now)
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
    let found: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT status, account FROM st_tool_calls WHERE thread_id = ? AND tool_call_key = ?",
    )
    .bind(tx.thread.id)
    .bind(call_id.as_str())
    .fetch_optional(&mut *tx.conn)
    .await?;
    let Some((status, account)) = found else {
        return Ok(None);
    };
    if status != ToolCallStatus::AwaitingApproval.as_str() {
        return Ok(account);
    }
    let status = answered_call(question.kind, approves);
    let finished = status == ToolCallStatus::Rejected;
    let error = reason.filter(|_| finished);
    sqlx::query(
        "UPDATE st_tool_calls SET status = ?, error = COALESCE(?, error), \
         finished_at = IF(?, ?, finished_at) WHERE thread_id = ? AND tool_call_key = ?",
    )
    .bind(status.as_str())
    .bind(error)
    .bind(finished)
    .bind(tx.now)
    .bind(tx.thread.id)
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
        Remember::Thread => Some(tx.thread.id),
        Remember::Always => None,
    };
    super::grants::upsert(
        &mut tx.conn,
        tx.now,
        super::grants::GrantPut {
            agent: question.agent.as_str(),
            key: &grant.offer.key,
            account: account.as_deref().unwrap_or_default(),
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
        "SELECT status, result_seq, run_id FROM st_tool_calls WHERE thread_id = ? \
         AND tool_call_key = ?",
    )
    .bind(tx.thread.id)
    .bind(result.tool_call_id.as_str())
    .fetch_optional(&mut *tx.conn)
    .await?;
    let Some((status, result_seq, call_run)) = found else {
        return Err(unknown_call(&result.tool_call_id, &tx.thread.key).into());
    };
    if !ToolCallStatus::parse(&status).is_some_and(|status| takes_result(result_seq, status)) {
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
         WHERE thread_id = ? AND tool_call_key = ?",
    )
    .bind(seq)
    .bind(tx.now)
    .bind(tx.thread.id)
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
        .bind(tx.now)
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

/// A7 and C3 for one message the input stored: it answers a pending question that did not
/// wait, or it is an ordinary message.
async fn take_message(
    tx: &mut Tx,
    stored: stonetread_core::StoredMessage,
    by: Option<&Author>,
    taken: &mut Taken,
    shown: &mut Vec<stonetread_core::StoredMessage>,
) -> Res<()> {
    let answers = match &stored.message.question_id {
        Some(question_id) => tx
            .question(question_id.as_str())
            .await?
            .filter(|(_, question)| {
                !question.blocking && question.status == QuestionStatus::Pending
            }),
        None => None,
    };
    let Some((question_row, question)) = answers else {
        if stored.visible {
            shown.push(stored.clone());
        }
        taken.outcome.messages.push(stored);
        return Ok(());
    };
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
    .bind(tx.now)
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
