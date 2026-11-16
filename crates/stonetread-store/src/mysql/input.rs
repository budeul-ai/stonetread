//! `record_input`: storage.md's row 답, with the client tool results and people's messages of
//! `receive`, all in one transaction (A1 to A10, C1 to C3).

use serde_json::Value;
use sqlx::types::Json;
use stonetread_core::{
    Answer, AnswerKind, Author, ClientToolResult, ClosedQuestions, Error, ErrorCode, EventPlan,
    InputOutcome, Message, QuestionKind, QuestionRecord, QuestionStatus, Remember, RunId,
    RunStatus, ThreadInput, ThreadNews, ToolCallStatus,
};

use super::tx::{Tx, later};
use super::{MysqlStore, Res};

/// What the answers, results and messages of one call did, gathered as they are taken.
#[derive(Default)]
struct Taken {
    outcome: InputOutcome,
    news: Vec<ThreadNews>,
    answer_news: Vec<ThreadNews>,
    continued: Vec<RunId>,
}

impl Taken {
    fn continue_with(&mut self, run_id: Option<RunId>) {
        if let Some(run_id) = run_id
            && !self.continued.contains(&run_id)
        {
            self.continued.push(run_id);
        }
    }
}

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
    for message in input.messages {
        take_message(tx, message, by, &mut taken, &mut shown).await?;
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
    if let Some((_, question)) = &found
        && !question.blocking
    {
        // A8: the engine turns an answer to a question that did not wait into a message.
        return Err(Error::invalid_argument(format!(
            "question `{}` does not wait: it is answered by a message",
            answer.question_id
        ))
        .into());
    }
    let Some((question_row, question)) =
        found.filter(|(_, question)| question.status == QuestionStatus::Pending)
    else {
        return match closed {
            ClosedQuestions::Skip => {
                taken.outcome.skipped.push(answer.question_id.clone());
                Ok(())
            }
            ClosedQuestions::Fail => Err(Error::question_not_pending(&answer.question_id).into()),
        };
    };
    if question.kind == QuestionKind::ClientTool {
        // A8: its result comes as a `ClientToolResult`.
        return Err(Error::invalid_argument(format!(
            "question `{}` waits for a client tool's result, not an answer",
            answer.question_id
        ))
        .into());
    }
    crate::checks::answer_fits(question.kind, answer)?;
    // A4. An offer without a key offers nothing.
    let offered = question
        .body
        .remember
        .as_ref()
        .is_some_and(|offer| !offer.key.is_empty());
    if answer.remember.is_some() && !offered {
        return Err(Error::new(
            ErrorCode::RememberNotOffered,
            format!(
                "question `{}` offered nothing to remember",
                answer.question_id
            ),
        )
        .into());
    }
    let approves = match question.kind {
        QuestionKind::Input => !matches!(answer.kind, AnswerKind::Reject { .. }),
        _ => answer.approves(),
    };
    let reason = match &answer.kind {
        AnswerKind::Reject { reason } => Some(reason.clone()),
        _ => None,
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
    // A5: remembering is taken only with an approving answer to an approval.
    if let (Some(scope), true) = (
        answer.remember,
        approves && question.kind == QuestionKind::Approval,
    ) {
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
    let (status, error, finished) = if approves {
        (ToolCallStatus::Approved, None, false)
    } else if question.kind == QuestionKind::Retry {
        (ToolCallStatus::Unknown, None, false)
    } else {
        (ToolCallStatus::Rejected, reason, true)
    };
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
    let Some(offer) = question
        .body
        .remember
        .as_ref()
        .filter(|offer| !offer.key.is_empty())
    else {
        return Ok(());
    };
    let Some(granted_by) = by else {
        return Err(Error::invalid_argument(
            "an answer that remembers an approval must say who gave it",
        )
        .into());
    };
    let requested_by = if offer.any_requester {
        String::new()
    } else {
        let asking = tx.run(&question.run_id).await?;
        let Some(requester) = asking.and_then(|run| run.run.requested_by) else {
            // `ck_grants_requester`: a row for nobody in particular must be for anyone.
            return Err(Error::store(format!(
                "question `{}`: a run nobody asked for cannot remember an approval for its requester",
                question.question_id
            ))
            .into());
        };
        requester.id().to_owned()
    };
    let thread = match scope {
        Remember::Thread => Some(tx.thread.id),
        Remember::Always => None,
    };
    super::grants::upsert(
        &mut tx.conn,
        tx.now,
        super::grants::GrantPut {
            agent: question.agent.as_str(),
            key: &offer.key,
            account: account.as_deref().unwrap_or_default(),
            requested_by: &requested_by,
            thread,
            granted_by: granted_by.id(),
            question: Some(question_row),
            expires_at: offer.expires_in.map(|expires_in| later(tx.now, expires_in)),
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
        return Err(Error::new(
            ErrorCode::ToolCallNotFound,
            format!(
                "tool call `{}` is not in thread `{}`",
                result.tool_call_id, tx.thread.key
            ),
        )
        .into());
    };
    // A6: a call that has its result, or no longer waits for the client, takes nothing.
    if result_seq.is_some() || status != ToolCallStatus::AwaitingClient.as_str() {
        taken.outcome.ignored_tool_results.push(result.tool_call_id);
        return Ok(());
    }
    // A6: the screen's id for the tool message when it gave one; no author, no run.
    let mut tool = Message::tool(result.tool_call_id.clone(), result.content);
    if let Some(message_id) = result.message_id {
        tool.id = message_id;
    }
    // A6: an id the thread already has is refused, unlike K4.
    if tx.message_seq(&tool).await?.is_some() {
        return Err(Error::invalid_argument(format!(
            "the result of `{}` has id `{}`, which the thread already has",
            result.tool_call_id, tool.id
        ))
        .into());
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
    .bind(result.tool_call_id.as_str())
    .execute(&mut *tx.conn)
    .await?;
    let mut asking = call_run;
    let call_key = result.tool_call_id.to_string();
    let questions = tx
        .questions_where(
            "q.tool_call_key = ? AND q.kind = 'client_tool' AND q.status = 'pending'",
            &[&call_key],
        )
        .await?;
    for (id, question) in questions {
        // A6: the result is in the tool message and the call row, not in the question.
        sqlx::query(
            "UPDATE st_questions SET status = 'answered', answer = ?, answered_by = ?, \
             answered_at = ? WHERE id = ?",
        )
        .bind(Json(
            Answer::reply(question.question_id.clone(), Value::Null).to_stored(),
        ))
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
    taken.news.push(ThreadNews::ClientToolResult {
        call: result.tool_call_id,
        message,
    });
    // C1: a client tool result is carried on like an answer to a blocking question.
    let carrier = tx.pick_carrier(asking).await?;
    taken.continue_with(carrier);
    Ok(())
}

/// A7 and C3 for one message: it answers a pending question that did not wait, or it is an
/// ordinary message.
async fn take_message(
    tx: &mut Tx,
    message: Message,
    by: Option<&Author>,
    taken: &mut Taken,
    shown: &mut Vec<stonetread_core::StoredMessage>,
) -> Res<()> {
    let answers = match &message.question_id {
        Some(question_id) => tx
            .question(question_id.as_str())
            .await?
            .filter(|(_, question)| {
                !question.blocking && question.status == QuestionStatus::Pending
            }),
        None => None,
    };
    let Some(stored) = tx.store_message(message, None).await? else {
        return Ok(());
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
