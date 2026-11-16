//! `record_input`: storage.md's row 답, with the client tool results and people's messages of
//! `receive`, all in one transaction (A1 to A10, C1 to C3).

use chrono::{DateTime, Utc};
use serde_json::Value;
use stonetread_core::{
    Answer, AnswerKind, Author, ClientToolResult, ClosedQuestions, Error, ErrorCode, EventPlan,
    InputOutcome, QuestionKind, QuestionRecord, QuestionStatus, Remember, Result, RunId, RunStatus,
    ThreadInput, ThreadNews, ToolCallStatus,
};

use super::request::refuse_closed;
use super::rules::{pick_carrier, pick_reader, restart_client_tool_clock, tool_message};
use super::state::{GrantPut, Tx, World, id_only, later, message_key};

/// What the answers, results and messages of one call did, gathered as they are taken.
struct Taken {
    outcome: InputOutcome,
    news: Vec<ThreadNews>,
    answer_news: Vec<ThreadNews>,
    continued: Vec<RunId>,
}

impl Taken {
    fn new() -> Self {
        Self {
            outcome: InputOutcome {
                messages: Vec::new(),
                answer_messages: Vec::new(),
                answered: Vec::new(),
                skipped: Vec::new(),
                ignored_tool_results: Vec::new(),
                continued: Vec::new(),
                last_message_seq: 0,
            },
            news: Vec::new(),
            answer_news: Vec::new(),
            continued: Vec::new(),
        }
    }

    fn continue_with(&mut self, run_id: Option<RunId>) {
        if let Some(run_id) = run_id
            && !self.continued.contains(&run_id)
        {
            self.continued.push(run_id);
        }
    }
}

pub(super) fn record_input(
    world: &mut World,
    now: DateTime<Utc>,
    input: ThreadInput,
    plan: EventPlan<'_>,
) -> Result<InputOutcome> {
    refuse_closed(world, &input.thread_id)?;
    world.transact(&input.thread_id, now, |tx| {
        let interrupts_before = tx.rows.interrupt_count();
        let mut taken = Taken::new();
        let by = input.by.as_ref();
        for answer in &input.answers {
            take_answer(tx, answer, by, input.closed, &mut taken)?;
        }
        for result in input.tool_results {
            take_tool_result(tx, result, by, &mut taken)?;
        }
        let mut shown = Vec::new();
        for message in input.messages {
            // A7: a message that names a pending question that did not wait answers it.
            let answers = message.question_id.clone().filter(|question_id| {
                tx.rows.question(question_id).is_some_and(|question| {
                    !question.blocking && question.status == QuestionStatus::Pending
                })
            });
            let Some(stored) = tx.store_message(message, None) else {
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
                Answer::reply(question_id.clone(), Value::String(stored.content.clone()))
                    .to_stored(),
            );
            question.answered_by = stored.author.as_ref().or(by).map(id_only);
            question.answered_at = Some(now);
            question.answer_message_seq = Some(stored.seq);
            let asking = question.run_id.clone();
            taken.outcome.answered.push(question_id);
            taken.outcome.answer_messages.push(stored.clone());
            taken.answer_news.push(ThreadNews::Answered {
                question: asked,
                answer_message: Some(stored),
            });
            let reader = pick_reader(tx, &asking, None);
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
        tx.tell(plan, news);
        outcome.continued = continued
            .iter()
            .filter_map(|run_id| tx.rows.run(run_id).cloned())
            .collect();
        outcome.last_message_seq = tx.rows.thread.last_message_seq;
        Ok(outcome)
    })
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
    let question = tx.rows.question(&answer.question_id).cloned();
    let pending = question
        .as_ref()
        .filter(|question| question.status == QuestionStatus::Pending);
    if let Some(question) = &question
        && !question.blocking
    {
        // A8: the engine turns an answer to a question that did not wait into a message.
        return Err(Error::invalid_argument(format!(
            "question `{}` does not wait: it is answered by a message",
            answer.question_id
        )));
    }
    let Some(question) = pending else {
        return match closed {
            ClosedQuestions::Skip => {
                taken.outcome.skipped.push(answer.question_id.clone());
                Ok(())
            }
            ClosedQuestions::Fail => Err(Error::question_not_pending(&answer.question_id)),
        };
    };
    if question.kind == QuestionKind::ClientTool {
        // A8: its result comes as a `ClientToolResult`.
        return Err(Error::invalid_argument(format!(
            "question `{}` waits for a client tool's result, not an answer",
            answer.question_id
        )));
    }
    crate::checks::answer_fits(question.kind, answer)?;
    // A4. An offer without a key offers nothing (`Ask::offer`).
    let offer = question
        .body
        .remember
        .as_ref()
        .filter(|offer| !offer.key.is_empty());
    if answer.remember.is_some() && offer.is_none() {
        return Err(Error::new(
            ErrorCode::RememberNotOffered,
            format!(
                "question `{}` offered nothing to remember",
                answer.question_id
            ),
        ));
    }
    let approves = match question.kind {
        QuestionKind::Input => !matches!(answer.kind, AnswerKind::Reject { .. }),
        _ => answer.approves(),
    };
    let reason = match &answer.kind {
        AnswerKind::Reject { reason } => Some(reason.clone()),
        _ => None,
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
        if call.status == ToolCallStatus::AwaitingApproval {
            if approves {
                call.status = ToolCallStatus::Approved;
            } else if question.kind == QuestionKind::Retry {
                call.status = ToolCallStatus::Unknown;
            } else {
                call.status = ToolCallStatus::Rejected;
                call.error = reason;
                call.finished_at = Some(now);
            }
        }
    }
    // A5: remembering is taken only with an approving answer to an approval.
    if let (Some(scope), true) = (
        answer.remember,
        approves && question.kind == QuestionKind::Approval,
    ) {
        remember(tx, question, scope, by, account)?;
    }
    taken.news.push(ThreadNews::Answered {
        question: question.to_pending(),
        answer_message: None,
    });
    taken.outcome.answered.push(question.question_id.clone());
    // C1, C2.
    let carrier = pick_carrier(tx, &question.run_id);
    taken.continue_with(carrier);
    Ok(())
}

/// A5: writes the remembered approval an approving answer asked for, renewing the live row for
/// the same five things (G3).
fn remember(
    tx: &mut Tx<'_>,
    question: &QuestionRecord,
    scope: Remember,
    by: Option<&Author>,
    account: Option<String>,
) -> Result<()> {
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
        ));
    };
    let requested_by = if offer.any_requester {
        None
    } else {
        let asking = tx.rows.run(&question.run_id);
        let Some(requester) = asking.and_then(|run| run.requested_by.clone()) else {
            // `ck_grants_requester`: a row for nobody in particular must be for anyone.
            return Err(Error::store(format!(
                "question `{}`: a run nobody asked for cannot remember an approval for its requester",
                question.question_id
            )));
        };
        Some(requester)
    };
    let thread_id = tx.thread_id();
    tx.put_grant(GrantPut {
        agent: question.agent.clone(),
        key: offer.key.clone(),
        account: account.unwrap_or_default(),
        requested_by,
        thread: match scope {
            Remember::Thread => Some(thread_id.clone()),
            Remember::Always => None,
        },
        granted_by: id_only(granted_by),
        question: Some((thread_id, question.question_id.clone())),
        expires_at: offer.expires_in.map(|expires_in| later(tx.now, expires_in)),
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
        return Err(Error::new(
            ErrorCode::ToolCallNotFound,
            format!(
                "tool call `{}` is not in thread `{}`",
                result.tool_call_id,
                tx.thread_id()
            ),
        ));
    };
    // A6: a call that has its result, or no longer waits for the client, takes nothing.
    if call.result_seq.is_some() || call.status != ToolCallStatus::AwaitingClient {
        taken.outcome.ignored_tool_results.push(result.tool_call_id);
        return Ok(());
    }
    // A6: the screen's id for the tool message when it gave one; no author, no run.
    let mut tool = tool_message(&call.tool_call_id, result.content);
    if let Some(message_id) = result.message_id {
        tool.id = message_id;
    }
    // A6: an id the thread already has is refused, unlike K4.
    if tx.seq_of(&message_key(&tool)).is_some() {
        return Err(Error::invalid_argument(format!(
            "the result of `{}` has id `{}`, which the thread already has",
            call.tool_call_id, tool.id
        )));
    }
    let Some(message) = tx.store_message(tool, None) else {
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
            // A6: the result is in the tool message and the call row, not in the question.
            question.answer =
                Some(Answer::reply(question.question_id.clone(), Value::Null).to_stored());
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
    let carrier = pick_carrier(tx, &asking);
    taken.continue_with(carrier);
    Ok(())
}
