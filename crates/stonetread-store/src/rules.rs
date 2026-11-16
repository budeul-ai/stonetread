//! The pure rules both stores apply: decisions on values each store has in hand, written once.
//! The order of reads and writes inside a transaction stays with each store.

use chrono::{DateTime, Utc};
use stonetread_core::{
    AgentKey, Answer, AnswerKind, Author, ClientToolResult, ClosedQuestions, Error, ErrorCode,
    Fence, Fenced, InputOutcome, Message, QuestionKind, QuestionRecord, QuestionStatus, Remember,
    RememberOffer, Result, RunId, RunRecord, RunStatus, StoredRunRequest, ThreadId, ThreadNews,
    ToolCallId, ToolCallStatus,
};

// ---- the write check (storage.md "쓰기 확인") ----

/// Why a fenced write does not happen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Miss {
    AlreadyApplied,
    Lost,
    OutOfStep,
}

impl Miss {
    pub(crate) fn fenced<T>(self) -> Fenced<T> {
        match self {
            Self::AlreadyApplied => Fenced::AlreadyApplied,
            Self::Lost => Fenced::Lost,
            Self::OutOfStep => Fenced::OutOfStep,
        }
    }
}

/// W1 to W4, W7 on the run row as it is (its attempt, `write_seq` and status; `None` when there
/// is no row), or `None` when the write matches. `finishing`: the write is `finish_run`, whose
/// reply may be lost after the run is no longer running (W2).
pub(crate) fn judge(
    found: Option<(u32, u32, RunStatus)>,
    fence: Fence,
    finishing: bool,
) -> Option<Miss> {
    let Some((attempt, write_seq, status)) = found else {
        return Some(Miss::Lost);
    };
    if attempt != fence.attempt {
        return Some(Miss::Lost);
    }
    let written_before = fence.write_seq.checked_add(1) == Some(write_seq);
    if status != RunStatus::Running {
        let finished_by_this = finishing && status.is_finished() && written_before;
        return Some(if finished_by_this {
            Miss::AlreadyApplied
        } else {
            Miss::Lost
        });
    }
    if write_seq == fence.write_seq {
        None
    } else if written_before {
        Some(Miss::AlreadyApplied)
    } else {
        Some(Miss::OutOfStep)
    }
}

// ---- runs ----

/// A queued run that nobody has started, made now.
pub(crate) fn queued_run(
    thread_id: ThreadId,
    run_id: RunId,
    agent: AgentKey,
    requested_by: Option<Author>,
    request: StoredRunRequest,
    now: DateTime<Utc>,
) -> RunRecord {
    RunRecord {
        thread_id,
        run_id,
        agent,
        status: RunStatus::Queued,
        requested_by,
        continues: None,
        starts_after: None,
        merged_into: None,
        model: None,
        request,
        agent_snapshot: None,
        input_through_seq: 0,
        summary: None,
        first_event_seq: None,
        last_event_seq: None,
        totals: None,
        error: None,
        lease_owner: None,
        attempt: 0,
        failed_attempts: 0,
        lease_handed_over: false,
        lease_until: None,
        write_seq: 0,
        cancel_requested_at: None,
        created_at: now,
        started_at: None,
        finished_at: None,
    }
}

/// The run a request stored is no longer there (it is read back in the same transaction).
pub(crate) fn requested_run_missing() -> Error {
    Error::store("the requested run went missing")
}

// ---- the continuation sweep (C4) ----

/// C4: whether a call without a result, with this latest blocking question, leaves its step
/// owed a run: approved or rejected after an answer, expired when the question gates the call
/// (storage.md 만료), or unknown after a declined retry.
pub(crate) fn step_owed(status: ToolCallStatus, question: &QuestionRecord) -> bool {
    match status {
        ToolCallStatus::Approved | ToolCallStatus::Rejected => {
            question.status == QuestionStatus::Answered
        }
        ToolCallStatus::Expired => {
            question.status == QuestionStatus::Expired && question.gates_call
        }
        // A retry that was declined: its stored answer is a `Reject`.
        ToolCallStatus::Unknown => {
            question.kind == QuestionKind::Retry
                && question.status == QuestionStatus::Answered
                && declined(question)
        }
        _ => false,
    }
}

/// Whether a question's stored answer is a `Reject` (C4's declined retry).
fn declined(question: &QuestionRecord) -> bool {
    question.answer.clone().is_some_and(|stored| {
        Answer::from_stored(question.question_id.clone(), stored)
            .is_ok_and(|answer| matches!(answer.kind, AnswerKind::Reject { .. }))
    })
}

// ---- record_input (A1 to A10, C1 to C3) ----

/// What the answers, results and messages of one `record_input` did, gathered as they are
/// taken.
#[derive(Default)]
pub(crate) struct Taken {
    pub outcome: InputOutcome,
    pub news: Vec<ThreadNews>,
    pub answer_news: Vec<ThreadNews>,
    pub continued: Vec<RunId>,
}

impl Taken {
    /// A run this call picked or made to carry a step on or to read an answer, once.
    pub(crate) fn continue_with(&mut self, run_id: Option<RunId>) {
        if let Some(run_id) = run_id
            && !self.continued.contains(&run_id)
        {
            self.continued.push(run_id);
        }
    }
}

/// An answer to a blocking question that is taken: its question becomes answered. `R` is the
/// store's handle on the question's row.
pub(crate) struct Answering<R> {
    /// The question's row, as the store read it.
    pub row: R,
    /// The question, as read under the thread's lock.
    pub question: QuestionRecord,
    /// Whether it lets the call go on (an input's reply does; a refusal never does).
    pub approves: bool,
    /// A refusal's reason, for a call it rejects.
    pub reason: Option<String>,
    /// The approval to remember (A5): only an approving answer to an approval.
    pub remembers: Option<Remember>,
}

/// A2 to A5, A8 for one answer, on its question as read under the thread's lock, with the
/// store's handle on its row (`None`: the thread has no such question). `None` when the
/// question is closed or unknown and the input skips such answers; an error refuses the whole
/// input.
pub(crate) fn judge_answer<R>(
    found: Option<(R, QuestionRecord)>,
    answer: &Answer,
    closed: ClosedQuestions,
) -> Result<Option<Answering<R>>> {
    if let Some((_, question)) = &found
        && !question.blocking
    {
        // A8: the engine turns an answer to a question that did not wait into a message.
        return Err(Error::invalid_argument(format!(
            "question `{}` does not wait: it is answered by a message",
            answer.question_id
        )));
    }
    let Some((row, question)) =
        found.filter(|(_, question)| question.status == QuestionStatus::Pending)
    else {
        return match closed {
            ClosedQuestions::Skip => Ok(None),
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
    // A4.
    if answer.remember.is_some() && offer(&question).is_none() {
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
    // A5: remembering is taken only with an approving answer to an approval.
    let remembers = answer
        .remember
        .filter(|_| approves && question.kind == QuestionKind::Approval);
    Ok(Some(Answering {
        row,
        question,
        approves,
        reason,
        remembers,
    }))
}

/// A3: the status an answered question moves its call to from `awaiting_approval` (an answer
/// only moves the call; the run that carries on writes its result). A call left `rejected` is
/// finished, with the refusal's reason as its error.
pub(crate) fn answered_call(kind: QuestionKind, approves: bool) -> ToolCallStatus {
    if approves {
        ToolCallStatus::Approved
    } else if kind == QuestionKind::Retry {
        ToolCallStatus::Unknown
    } else {
        ToolCallStatus::Rejected
    }
}

/// The question's offer to remember; an offer without a key offers nothing (`Ask::offer`).
fn offer(question: &QuestionRecord) -> Option<&RememberOffer> {
    question
        .body
        .remember
        .as_ref()
        .filter(|offer| !offer.key.is_empty())
}

/// A5: the remembered approval an approving answer writes (G3 renews the live row for the same
/// five things), before its requester is known.
pub(crate) struct Remembered<'a> {
    pub offer: &'a RememberOffer,
    pub granted_by: &'a Author,
    /// Whether the asking run's requester is the grant's (`ck_grants_requester`).
    pub for_requester: bool,
}

/// A5 for an answer that remembers: `None` when the question offers nothing; refused when
/// nobody is said to have answered.
pub(crate) fn remembered<'a>(
    question: &'a QuestionRecord,
    by: Option<&'a Author>,
) -> Result<Option<Remembered<'a>>> {
    let Some(offer) = offer(question) else {
        return Ok(None);
    };
    let Some(granted_by) = by else {
        return Err(Error::invalid_argument(
            "an answer that remembers an approval must say who gave it",
        ));
    };
    Ok(Some(Remembered {
        offer,
        granted_by,
        for_requester: !offer.any_requester,
    }))
}

impl Remembered<'_> {
    /// The grant's requester: the asking run's when the offer is for the requester only, which
    /// a run nobody asked for cannot give; nobody (anyone) otherwise.
    pub(crate) fn requested_by(
        &self,
        question: &QuestionRecord,
        asking_requester: Option<Author>,
    ) -> Result<Option<Author>> {
        if !self.for_requester {
            return Ok(None);
        }
        let Some(requester) = asking_requester else {
            // `ck_grants_requester`: a row for nobody in particular must be for anyone.
            return Err(Error::store(format!(
                "question `{}`: a run nobody asked for cannot remember an approval for its requester",
                question.question_id
            )));
        };
        Ok(Some(requester))
    }
}

/// A6: a client tool result names a call the thread does not have.
pub(crate) fn unknown_call(call: &ToolCallId, thread: &ThreadId) -> Error {
    Error::new(
        ErrorCode::ToolCallNotFound,
        format!("tool call `{call}` is not in thread `{thread}`"),
    )
}

/// A6: whether a call takes a client tool's result: one that has its result, or no longer
/// waits for the client, takes nothing (the result is ignored).
pub(crate) fn takes_result(result_seq: Option<u64>, status: ToolCallStatus) -> bool {
    result_seq.is_none() && status == ToolCallStatus::AwaitingClient
}

/// A6: the tool message of a client tool's result, under the screen's id when it gave one; no
/// author, no run.
pub(crate) fn result_message(result: ClientToolResult) -> Message {
    let mut tool = Message::tool(result.tool_call_id, result.content);
    if let Some(message_id) = result.message_id {
        tool.id = message_id;
    }
    tool
}

/// A6: a result whose message id the thread already has is refused, unlike K4.
pub(crate) fn result_id_taken(call: &ToolCallId, message: &Message) -> Error {
    Error::invalid_argument(format!(
        "the result of `{call}` has id `{}`, which the thread already has",
        message.id
    ))
}

/// A6: what a client tool question keeps as its answer: the result is in the tool message and
/// the call row, not in the question.
pub(crate) fn result_answer(question: &QuestionRecord) -> serde_json::Value {
    Answer::reply(question.question_id.clone(), serde_json::Value::Null).to_stored()
}
