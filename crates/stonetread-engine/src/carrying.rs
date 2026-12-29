//! A call that did not finish in the run that made it: what it waits on, and what the run that
//! finds it does next (runtime.md "이어 가기는 따로 된
//! run이 아니다", "결과를 모르는 도구 호출"). Everything here is decided from stored rows; `tools.rs`
//! carries the decision out.

use std::collections::HashMap;

use serde_json::Value;
use stonetread_core::{
    AgentKey, AllowedBy, Answer, AnswerKind, Author, Error, ErrorCode, ExecutionScope, QuestionId,
    QuestionKind, QuestionQuery, QuestionRecord, QuestionStatus, Result, RunId, RunRecord, RunsOn,
    ToolCallQuery, ToolCallRecord, ToolCallStatus,
};

use crate::body::StoreReads;
use crate::recheck::Recheck;
use crate::sentences::{
    APPROVAL_EXPIRED, CLIENT_DID_NOT_ANSWER, CLIENT_STOPPED, CLIENT_WAITING, INPUT_EXPIRED,
    NO_RESULT, NOBODY_ANSWERED, NOT_RUN, NOT_RUN_APPROVED, NOT_RUN_STOPPED, RESULT_UNKNOWN,
    RESULT_UNKNOWN_AFTER_RETRY, RESULT_UNKNOWN_NOBODY_ANSWERED, SUBAGENT_EXPIRED, SUBAGENT_STOPPED,
    approved_not_run, declined_to_answer, person_rejected, tool_said, unknown_not_again,
    unknown_not_run_again,
};

/// What an answer, an expiry or a lost result left: the statuses any run of the agent carries on.
const LEFT: [ToolCallStatus; 5] = [
    ToolCallStatus::Approved,
    ToolCallStatus::Denied,
    ToolCallStatus::Rejected,
    ToolCallStatus::Expired,
    ToolCallStatus::Unknown,
];

/// One call without a result, with the two blocking questions a call can have
/// (`QuestionId::for_call` and `QuestionId::retry_of`; a call has no other blocking question).
pub(crate) struct Waiting {
    pub(crate) call: ToolCallRecord,
    /// Its own question: an approval, a gate's input, a waiting `ask_user`, a client tool call.
    pub(crate) asked: Option<QuestionRecord>,
    /// "Run it again?", asked once its result was unknown.
    pub(crate) retry: Option<QuestionRecord>,
}

impl Waiting {
    /// The latest blocking question of the call in this status: the retry question, which is
    /// always the later one, before the call's own.
    pub(crate) fn latest(&self, status: QuestionStatus) -> Option<&QuestionRecord> {
        [&self.retry, &self.asked]
            .into_iter()
            .flatten()
            .find(|question| question.blocking && question.status == status)
    }

    /// The original input survives a later retry decision, including an explicit JSON null.
    pub(crate) fn original_input(&self) -> Result<Option<Value>> {
        let Some(question) = self.asked.as_ref().filter(|question| {
            question.kind == QuestionKind::Input && question.status == QuestionStatus::Answered
        }) else {
            return Ok(None);
        };
        Ok(match stored_answer(question)?.kind {
            AnswerKind::Reply(value) => Some(value),
            _ => None,
        })
    }

    /// Who gave the answer the call was last moved by.
    pub(crate) fn answered_by(&self) -> Option<Author> {
        self.latest(QuestionStatus::Answered)
            .and_then(|question| question.answered_by.clone())
    }
}

/// The agent's calls without a result in `statuses`, in call order, each with its blocking
/// questions: two reads, however many calls there are (one when none waits).
pub(crate) async fn waiting(
    store: &StoreReads,
    thread: &ExecutionScope,
    agent: &AgentKey,
    statuses: &[ToolCallStatus],
) -> Result<Vec<Waiting>> {
    let query = ToolCallQuery::new(thread)
        .agent(agent.clone())
        .statuses(statuses.iter().copied())
        .without_result();
    let mut calls = store.tool_calls(&query).await?;
    if calls.is_empty() {
        return Ok(Vec::new());
    }
    calls.sort_by_key(|call| (call.message_seq, call.ordinal));
    // A call's blocking questions have these two keys and no other (storage.md "키").
    let query = QuestionQuery::new(thread).ids(calls.iter().flat_map(|call| {
        [
            QuestionId::for_call(&call.tool_call_id),
            QuestionId::retry_of(&call.tool_call_id),
        ]
    }));
    let mut questions: HashMap<QuestionId, QuestionRecord> = store
        .questions(&query)
        .await?
        .into_iter()
        .map(|question| (question.question_id.clone(), question))
        .collect();
    Ok(calls
        .into_iter()
        .map(|call| Waiting {
            asked: questions.remove(&QuestionId::for_call(&call.tool_call_id)),
            retry: questions.remove(&QuestionId::retry_of(&call.tool_call_id)),
            call,
        })
        .collect())
}

/// The calls that wait for `run`: what an answer, an expiry or a lost result left of its agent's
/// calls, and at a takeover the run's own `pending` calls and every `running` call (they are its
/// doing: one run of a thread runs at a time).
pub(crate) async fn waiting_for(
    store: &StoreReads,
    run: &RunRecord,
    agent: &AgentKey,
    takeover: bool,
) -> Result<Vec<Waiting>> {
    let mut statuses = LEFT.to_vec();
    if takeover {
        statuses.extend([ToolCallStatus::Pending, ToolCallStatus::Running]);
    }
    let mut found = waiting(store, &run.scope, agent, &statuses).await?;
    found.retain(|waiting| {
        waiting.call.status != ToolCallStatus::Pending || waiting.call.run_id == run.run_id
    });
    Ok(found)
}

/// What the run that finds a waiting call does with it.
#[derive(Debug, PartialEq)]
pub(crate) enum Next {
    /// Nothing: it is not this run's to move (the model reads the stand-in).
    Leave,
    /// Its result is written and it is closed: `from` → `to`, with `error` on the call.
    Close {
        from: ToolCallStatus,
        to: ToolCallStatus,
        content: String,
        error: Option<String>,
    },
    /// This run's own call, cut off before it was gated: it goes through a step's calls again.
    Gate,
    /// Approved, and this run carries its step on: the re-check, then a start.
    Start(Approval),
    /// Its result is unknown: the unknown rules. `was_running`: found `running` at a takeover.
    Unknown { was_running: bool },
}

/// The answer an approved call runs with.
#[derive(Debug, PartialEq)]
pub(crate) struct Approval {
    pub(crate) by: Option<Author>,
    /// The answer was to "run it again?".
    pub(crate) retry: bool,
    /// A gate's input, as it was given.
    pub(crate) input: Option<Value>,
}

/// Resolves a call that is waiting for `run`, according to its stored status.
/// ([`waiting_for`]). A stored answer that does not read back is `INTERNAL`.
pub(crate) fn next(waiting: &Waiting, run: &RunRecord) -> Result<Next> {
    use ToolCallStatus::{Approved, Expired, Pending, Rejected, Running, Succeeded, Unknown};
    let call = &waiting.call;
    Ok(match call.status {
        ToolCallStatus::Denied
            if waiting
                .asked
                .as_ref()
                .is_some_and(|q| stonetread_core::store::approval_withdrawn(q, call)) =>
        {
            Next::Close {
                from: ToolCallStatus::Denied,
                to: ToolCallStatus::Denied,
                content: crate::sentences::APPROVAL_WITHDRAWN.to_owned(),
                error: None,
            }
        }
        Pending => Next::Gate,
        Running => Next::Unknown { was_running: true },
        Approved => {
            let Some(question) = waiting.latest(QuestionStatus::Answered) else {
                return Ok(Next::Leave);
            };
            let answer = stored_answer(question)?;
            if is_waiting_ask_user(question) {
                // The answer is the result; nothing runs.
                Next::Close {
                    from: Approved,
                    to: Succeeded,
                    content: answer_text(answer),
                    error: None,
                }
            } else if run.continues.as_ref() == Some(&question.run_id) {
                // Only the carrier runs an approved call.
                Next::Start(Approval {
                    by: question.answered_by.clone(),
                    retry: question.kind == QuestionKind::Retry,
                    input: waiting.original_input()?,
                })
            } else {
                Next::Leave
            }
        }
        Rejected => {
            let Some(question) = waiting.latest(QuestionStatus::Answered) else {
                return Ok(Next::Leave);
            };
            Next::Close {
                from: Rejected,
                to: Rejected,
                content: rejected_sentence(question)?,
                error: None,
            }
        }
        Expired => Next::Close {
            from: Expired,
            to: Expired,
            content: tool_said(expired_sentence(waiting), said(call)),
            error: None,
        },
        Unknown => match &waiting.retry {
            Some(question) if question.status == QuestionStatus::Answered => {
                match declined_retry(question)? {
                    Some(sentence) => Next::Close {
                        from: Unknown,
                        to: Unknown,
                        content: tool_said(&sentence, said(call)),
                        error: None,
                    },
                    // An approved retry with the call still `unknown`: a crash between two
                    // writes; the stand-in covers it.
                    None => Next::Leave,
                }
            }
            // A retry question that is open, stopped or expired: the call has moved on.
            Some(_) => Next::Leave,
            None => Next::Unknown { was_running: false },
        },
        _ => Next::Leave,
    })
}

/// What a carrier that failed before it reached them leaves of the agent's approved calls
/// ([`waiting`] with `Approved`): the rows of D10, beside D2, D11 and
/// D1, which they mirror. `continues`: the run the carrier continues; `code`: its error.
pub(crate) fn after_failed_carrier(
    waiting: &Waiting,
    continues: &RunId,
    code: ErrorCode,
) -> Result<Next> {
    use ToolCallStatus::{Approved, Failed, Succeeded, Unknown};
    let call = &waiting.call;
    let Some(question) = waiting.latest(QuestionStatus::Answered) else {
        return Ok(Next::Leave);
    };
    if &question.run_id != continues {
        // Another step's call: its own carrier runs it.
        return Ok(Next::Leave);
    }
    Ok(if is_waiting_ask_user(question) {
        // Its answer is its result, as the carrier would have written it; nothing runs.
        Next::Close {
            from: Approved,
            to: Succeeded,
            content: answer_text(stored_answer(question)?),
            error: None,
        }
    } else if call.started_at.is_some() {
        // An approved retry of a call that had started once.
        let why = format!("the run that was to do it failed before it started ({code})");
        Next::Close {
            from: Approved,
            to: Unknown,
            content: tool_said(
                &unknown_not_again(call.runs_on == RunsOn::Toolset, &why),
                said(call),
            ),
            error: None,
        }
    } else {
        Next::Close {
            from: Approved,
            to: Failed,
            content: approved_not_run(code),
            error: Some(code.as_str().to_owned()),
        }
    })
}

/// What the model reads of a rejected call: the person's reason, in the words for its kind.
fn rejected_sentence(question: &QuestionRecord) -> Result<String> {
    let reason = match stored_answer(question)?.kind {
        AnswerKind::Reject { reason } => reason,
        _ => String::new(),
    };
    Ok(if is_waiting_ask_user(question) {
        declined_to_answer(&reason)
    } else {
        person_rejected(&reason)
    })
}

/// What the model reads of a retry question answered "no", with the person's reason (D33);
/// `None`: it was answered "yes".
fn declined_retry(question: &QuestionRecord) -> Result<Option<String>> {
    Ok(match stored_answer(question)?.kind {
        AnswerKind::Reject { reason } if question.is_observation_only() => {
            Some(crate::sentences::observation_declined(&reason))
        }
        AnswerKind::Reject { reason } => Some(unknown_not_run_again(&reason)),
        _ => None,
    })
}

/// What the model reads for a call without a result: the first row
/// that fits, by the kind of call, whether it had started, then its status. The rows of a
/// rejected, an expired and a declined call are the sentences [`next`] writes as their result,
/// so what is stood in for and what is stored cannot differ (the lead's U1). `questions` holds
/// the call's two blocking questions when it has them.
pub(crate) fn stand_in(
    call: &ToolCallRecord,
    questions: &HashMap<QuestionId, QuestionRecord>,
) -> String {
    use ToolCallStatus::{Approved, AwaitingClient, Cancelled, Expired, Rejected, Unknown};
    if call.status == ToolCallStatus::Denied
        && questions
            .get(&QuestionId::for_call(&call.tool_call_id))
            .is_some_and(|q| stonetread_core::store::approval_withdrawn(q, call))
    {
        return crate::sentences::APPROVAL_WITHDRAWN.to_owned();
    }
    if call.runs_on == RunsOn::Client {
        return match call.status {
            AwaitingClient => CLIENT_WAITING,
            Cancelled => CLIENT_STOPPED,
            _ => CLIENT_DID_NOT_ANSWER,
        }
        .to_owned();
    }
    let waiting = Waiting {
        call: call.clone(),
        asked: questions
            .get(&QuestionId::for_call(&call.tool_call_id))
            .cloned(),
        retry: questions
            .get(&QuestionId::retry_of(&call.tool_call_id))
            .cloned(),
    };
    if waiting
        .asked
        .as_ref()
        .is_some_and(|question| question.kind == QuestionKind::Subagent)
    {
        // A `delegate_task` call whose sub-agent was stopped or did not finish in time. One that
        // still waits is read by no run: its agent's runs wait for it (core O3).
        return match call.status {
            Cancelled => SUBAGENT_STOPPED,
            Expired => SUBAGENT_EXPIRED,
            _ => NOT_RUN,
        }
        .to_owned();
    }
    let declined = waiting
        .retry
        .as_ref()
        .filter(|question| question.status == QuestionStatus::Answered)
        .and_then(|question| declined_retry(question).ok().flatten());
    if call.started_at.is_some() {
        let sentence = match call.status {
            Unknown if call.retries >= 1 => RESULT_UNKNOWN_AFTER_RETRY.to_owned(),
            Unknown => declined.unwrap_or_else(|| RESULT_UNKNOWN.to_owned()),
            Expired if waiting.latest(QuestionStatus::Expired).is_some() => {
                expired_sentence(&waiting).to_owned()
            }
            Expired => RESULT_UNKNOWN_NOBODY_ANSWERED.to_owned(),
            _ => return NO_RESULT.to_owned(),
        };
        return tool_said(&sentence, said(call));
    }
    match call.status {
        Cancelled => NOT_RUN_STOPPED.to_owned(),
        Rejected => waiting
            .latest(QuestionStatus::Answered)
            .and_then(|question| rejected_sentence(question).ok())
            .unwrap_or_else(|| person_rejected(call.error.as_deref().unwrap_or_default())),
        Expired => expired_sentence(&waiting).to_owned(),
        Approved => NOT_RUN_APPROVED.to_owned(),
        _ => NOT_RUN.to_owned(),
    }
}

/// What the tool said when it could not tell whether a call it started took effect: the `error`
/// of a server call that started and has no result (D31). Nothing else writes one there.
pub(crate) fn said(call: &ToolCallRecord) -> Option<&str> {
    (call.started_at.is_some() && call.runs_on == RunsOn::Server)
        .then_some(call.error.as_deref())
        .flatten()
}

/// What the model reads of an `expired` call, by the kind of question that expired.
fn expired_sentence(waiting: &Waiting) -> &'static str {
    match waiting.latest(QuestionStatus::Expired) {
        Some(question) => match question.kind {
            QuestionKind::Approval => APPROVAL_EXPIRED,
            QuestionKind::Input if question.gates_call => INPUT_EXPIRED,
            QuestionKind::Input => NOBODY_ANSWERED,
            QuestionKind::Retry if question.is_observation_only() => {
                crate::sentences::OBSERVATION_EXPIRED
            }
            QuestionKind::Retry => RESULT_UNKNOWN_NOBODY_ANSWERED,
            QuestionKind::ClientTool => CLIENT_DID_NOT_ANSWER,
            QuestionKind::Subagent => SUBAGENT_EXPIRED,
        },
        None if waiting.call.runs_on == RunsOn::Client => CLIENT_DID_NOT_ANSWER,
        None => APPROVAL_EXPIRED,
    }
}

/// An answered waiting `ask_user`'s answer, as its result.
pub(crate) fn answer_text(answer: Answer) -> String {
    match answer.kind {
        AnswerKind::Reply(Value::String(text)) => text,
        AnswerKind::Reply(value) => value.to_string(),
        _ => String::new(),
    }
}

/// The answer as it was given (core row 3); one that does not read back is `INTERNAL`.
pub(crate) fn stored_answer(question: &QuestionRecord) -> Result<Answer> {
    let stored = question.answer.clone().unwrap_or(Value::Null);
    Answer::from_stored(question.question_id.clone(), stored).map_err(|error| {
        Error::internal(format!(
            "the stored answer of question `{}` does not read back: {error}",
            question.question_id
        ))
    })
}

/// A waiting `ask_user`: an input question that gates no call.
pub(crate) fn is_waiting_ask_user(question: &QuestionRecord) -> bool {
    question.kind == QuestionKind::Input && !question.gates_call
}

/// What an approved call the re-check refuses is closed with: `(status, result, error)`;
/// `None`: it starts. A person approved it, so a gate that asks now raises no second question; a
/// call that already started goes back to `unknown` and the model reads why it was not run again.
pub(crate) fn approved_refused(
    found: Recheck,
    call: &ToolCallRecord,
) -> Option<(ToolCallStatus, String, Option<String>)> {
    match found {
        Recheck::Pass | Recheck::Asks => None,
        Recheck::GrantGone => Some((
            ToolCallStatus::Unknown,
            crate::sentences::RESULT_UNKNOWN_GRANT_GONE.to_owned(),
            None,
        )),
        Recheck::Refuse(refusal) if call.started_at.is_some() => {
            let (content, error) = refusal.of_started(call.runs_on == RunsOn::Toolset);
            Some((
                ToolCallStatus::Unknown,
                tool_said(&content, said(call)),
                error,
            ))
        }
        Recheck::Refuse(refusal) => Some((refusal.status, refusal.content, Some(refusal.error))),
    }
}

/// The unknown rules that need no re-check: the result of a call that is final as it
/// is; `None`: the re-check, then [`retry_after`]. `stopped`: the run that made the call was
/// stopped, which is final for the calls it left behind.
pub(crate) fn unknown_is_final(
    stopped: bool,
    retries: u8,
    idempotent: bool,
    allowed_by: AllowedBy,
) -> Option<&'static str> {
    if stopped {
        Some(RESULT_UNKNOWN)
    } else if retries >= 1 {
        Some(RESULT_UNKNOWN_AFTER_RETRY)
    } else if !idempotent && allowed_by == AllowedBy::Gate {
        // A call a gate opened, not idempotent: never run again.
        Some(RESULT_UNKNOWN)
    } else {
        None
    }
}

/// How an `unknown` call goes on after the re-check.
#[derive(Debug, PartialEq)]
pub(crate) enum Retry {
    /// It stays `unknown`, with this result and `error`.
    Told(String, Option<String>),
    /// A person is asked whether to run it again (2.8).
    Ask,
    /// It is started again, once.
    Again,
}

/// The unknown rules after the four re-checks, which come before a retry question is asked: a
/// call that could not be run again is not asked about. `sent`: a toolset's call, whose earlier attempt was sent rather than started.
pub(crate) fn retry_after(
    found: Recheck,
    idempotent: bool,
    allowed_by: AllowedBy,
    sent: bool,
) -> Retry {
    match found {
        Recheck::Refuse(refusal) => {
            let (content, error) = refusal.of_started(sent);
            Retry::Told(content, error)
        }
        // No person ever approved a call a gate opened: it is not run again.
        Recheck::GrantGone => {
            Retry::Told(crate::sentences::RESULT_UNKNOWN_GRANT_GONE.to_owned(), None)
        }
        Recheck::Asks if allowed_by == AllowedBy::Gate => {
            Retry::Told(RESULT_UNKNOWN.to_owned(), None)
        }
        Recheck::Asks | Recheck::Pass if idempotent => Retry::Again,
        Recheck::Asks | Recheck::Pass => Retry::Ask,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use stonetread_core::{QuestionBody, RunStatus, StoredRunRequest, ToolCallId};
    use time::UtcDateTime;

    use super::*;

    fn at() -> UtcDateTime {
        time::macros::utc_datetime!(2027-01-15 08:00)
    }

    fn id() -> ToolCallId {
        "c1".into()
    }

    fn call(status: ToolCallStatus, runs_on: RunsOn) -> ToolCallRecord {
        ToolCallRecord {
            scope: "t".into(),
            tool_call_id: id(),
            run_id: "asking".into(),
            message_seq: 1,
            ordinal: 0,
            name: "send".into(),
            arguments: "{}".into(),
            runs_on,
            account: None,
            account_owner: None,
            target: None,
            status,
            retries: 0,
            allowed_by: None,
            grant_id: None,
            result_seq: None,
            error: None,
            created_at: at(),
            started_at: None,
            finished_at: None,
        }
    }

    /// A blocking question of the call, asked by the run `asking`.
    fn question(
        kind: QuestionKind,
        gates_call: bool,
        status: QuestionStatus,
        answer: Option<Answer>,
    ) -> QuestionRecord {
        let question_id = if kind == QuestionKind::Retry {
            QuestionId::retry_of(&id())
        } else {
            QuestionId::for_call(&id())
        };
        QuestionRecord {
            scope: "t".into(),
            question_id,
            run_id: "asking".into(),
            agent: "a".into(),
            kind,
            blocking: true,
            gates_call,
            tool_call_id: Some(id()),
            body: QuestionBody::default(),
            status,
            answer: answer.map(|answer| answer.to_stored()),
            answered_by: Some(Author::user("minsu")),
            answered_at: Some(at()),
            answer_message_seq: None,
            read_by: None,
            expires_at: None,
            created_at: at(),
        }
    }

    /// The run that finds the call; `continues` the run it carries on.
    fn run(continues: Option<&str>) -> RunRecord {
        RunRecord {
            scope: "t".into(),
            run_id: "finder".into(),
            agent: "a".into(),
            status: RunStatus::Running,
            requested_by: None,
            continues: continues.map(Into::into),
            starts_after: None,
            merged_into: None,
            model: None,
            request: StoredRunRequest::default(),
            agent_snapshot: None,
            input_through_seq: 0,
            summary: None,
            first_event_seq: None,
            last_event_seq: None,
            totals: None,
            error: None,
            lease_owner: None,
            attempt: 1,
            failed_attempts: 0,
            lease_handed_over: false,
            lease_until: None,
            write_seq: 0,
            cancel_requested_at: None,
            created_at: at(),
            started_at: None,
            finished_at: None,
        }
    }

    fn waiting(
        status: ToolCallStatus,
        asked: Option<QuestionRecord>,
        retry: Option<QuestionRecord>,
    ) -> Waiting {
        Waiting {
            call: call(status, RunsOn::Server),
            asked,
            retry,
        }
    }

    fn close(from: ToolCallStatus, to: ToolCallStatus, content: &str) -> Next {
        Next::Close {
            from,
            to,
            content: content.to_owned(),
            error: None,
        }
    }

    // One row per combination: a table, not a sequence.
    #[allow(clippy::too_many_lines)]
    #[test]
    fn every_row_of_the_carrying_table() {
        use QuestionKind::{Approval as Approve, ClientTool, Input, Retry};
        use QuestionStatus::{Answered, Expired as Gone, Pending as Open};
        use ToolCallStatus::{Approved, Expired, Pending, Rejected, Running, Succeeded, Unknown};
        let carrier = run(Some("asking"));
        let other = run(None);
        let minsu = Some(Author::user("minsu"));
        let approve = || Some(Answer::approve(QuestionId::for_call(&id())));
        let reject = || Some(Answer::reject(QuestionId::for_call(&id())).reason("no"));
        let reply = |value| Some(Answer::reply(QuestionId::for_call(&id()), value));
        let retry_answer = |yes: bool| {
            let question = QuestionId::retry_of(&id());
            Some(if yes {
                Answer::approve(question)
            } else {
                Answer::reject(question)
            })
        };
        let rows: Vec<(&str, Waiting, &RunRecord, Next)> = vec![
            // At a takeover: its own `pending` call is gated again; a `running` one is unknown.
            (
                "pending",
                waiting(Pending, None, None),
                &carrier,
                Next::Gate,
            ),
            (
                "running",
                waiting(Running, None, None),
                &carrier,
                Next::Unknown { was_running: true },
            ),
            // Approved.
            (
                "approved, no answer",
                waiting(Approved, None, None),
                &carrier,
                Next::Leave,
            ),
            (
                "approved, by its carrier",
                waiting(
                    Approved,
                    Some(question(Approve, true, Answered, approve())),
                    None,
                ),
                &carrier,
                Next::Start(Approval {
                    by: minsu.clone(),
                    retry: false,
                    input: None,
                }),
            ),
            (
                "approved, another run",
                waiting(
                    Approved,
                    Some(question(Approve, true, Answered, approve())),
                    None,
                ),
                &other,
                Next::Leave,
            ),
            (
                "a gate's input, by its carrier",
                waiting(
                    Approved,
                    Some(question(Input, true, Answered, reply(json!("x")))),
                    None,
                ),
                &carrier,
                Next::Start(Approval {
                    by: minsu.clone(),
                    retry: false,
                    input: Some(json!("x")),
                }),
            ),
            (
                "an approved retry retains its original JSON null input",
                waiting(
                    Approved,
                    Some(question(Input, true, Answered, reply(json!(null)))),
                    Some(question(Retry, true, Answered, retry_answer(true))),
                ),
                &carrier,
                Next::Start(Approval {
                    by: minsu.clone(),
                    retry: true,
                    input: Some(json!(null)),
                }),
            ),
            (
                "an approved retry, by its carrier",
                waiting(
                    Approved,
                    Some(question(Approve, true, Answered, approve())),
                    Some(question(Retry, true, Answered, retry_answer(true))),
                ),
                &carrier,
                Next::Start(Approval {
                    by: minsu.clone(),
                    retry: true,
                    input: None,
                }),
            ),
            (
                "an answered waiting ask_user, any run",
                waiting(
                    Approved,
                    Some(question(Input, false, Answered, reply(json!("내일")))),
                    None,
                ),
                &other,
                close(Approved, Succeeded, "내일"),
            ),
            (
                "an ask_user answered with JSON",
                waiting(
                    Approved,
                    Some(question(Input, false, Answered, reply(json!(2)))),
                    None,
                ),
                &other,
                close(Approved, Succeeded, "2"),
            ),
            // Rejected.
            (
                "rejected, no answer",
                waiting(Rejected, None, None),
                &other,
                Next::Leave,
            ),
            (
                "an approval declined",
                waiting(
                    Rejected,
                    Some(question(Approve, true, Answered, reject())),
                    None,
                ),
                &other,
                close(Rejected, Rejected, &person_rejected("no")),
            ),
            (
                "a waiting ask_user declined",
                waiting(
                    Rejected,
                    Some(question(Input, false, Answered, reject())),
                    None,
                ),
                &other,
                close(Rejected, Rejected, &declined_to_answer("no")),
            ),
            // Expired, by the kind of question that expired.
            (
                "an expired approval",
                waiting(Expired, Some(question(Approve, true, Gone, None)), None),
                &other,
                close(Expired, Expired, APPROVAL_EXPIRED),
            ),
            (
                "an expired gate input",
                waiting(Expired, Some(question(Input, true, Gone, None)), None),
                &other,
                close(Expired, Expired, INPUT_EXPIRED),
            ),
            (
                "an expired waiting ask_user",
                waiting(Expired, Some(question(Input, false, Gone, None)), None),
                &other,
                close(Expired, Expired, NOBODY_ANSWERED),
            ),
            (
                "an expired retry question",
                waiting(
                    Expired,
                    Some(question(Approve, true, Answered, approve())),
                    Some(question(Retry, true, Gone, None)),
                ),
                &other,
                close(Expired, Expired, RESULT_UNKNOWN_NOBODY_ANSWERED),
            ),
            (
                "an expired client call",
                waiting(Expired, Some(question(ClientTool, true, Gone, None)), None),
                &other,
                close(Expired, Expired, CLIENT_DID_NOT_ANSWER),
            ),
            (
                "expired, no expired question",
                waiting(Expired, None, None),
                &other,
                close(Expired, Expired, APPROVAL_EXPIRED),
            ),
            (
                "an expired client call, no question",
                Waiting {
                    call: call(Expired, RunsOn::Client),
                    asked: None,
                    retry: None,
                },
                &other,
                close(Expired, Expired, CLIENT_DID_NOT_ANSWER),
            ),
            // Unknown.
            (
                "unknown, never asked about",
                waiting(Unknown, None, None),
                &other,
                Next::Unknown { was_running: false },
            ),
            (
                "unknown, a retry declined",
                waiting(
                    Unknown,
                    None,
                    Some(question(Retry, true, Answered, retry_answer(false))),
                ),
                &other,
                close(Unknown, Unknown, &unknown_not_run_again("")),
            ),
            (
                "unknown, a retry declined with a reason (D33)",
                waiting(
                    Unknown,
                    None,
                    Some(question(
                        Retry,
                        true,
                        Answered,
                        Some(Answer::reject(QuestionId::retry_of(&id())).reason("it went out")),
                    )),
                ),
                &other,
                close(Unknown, Unknown, &unknown_not_run_again("it went out")),
            ),
            (
                "unknown, a retry approved (a crash between two writes)",
                waiting(
                    Unknown,
                    None,
                    Some(question(Retry, true, Answered, retry_answer(true))),
                ),
                &other,
                Next::Leave,
            ),
            (
                "unknown, a retry question open",
                waiting(Unknown, None, Some(question(Retry, true, Open, None))),
                &other,
                Next::Leave,
            ),
            (
                "any other status",
                waiting(Succeeded, None, None),
                &other,
                Next::Leave,
            ),
        ];
        for (row, waiting, run, expected) in rows {
            assert_eq!(next(&waiting, run).unwrap(), expected, "{row}");
        }
    }

    #[test]
    fn a_stored_answer_that_does_not_read_back_is_internal() {
        let mut asked = question(QuestionKind::Approval, true, QuestionStatus::Answered, None);
        asked.answer = Some(json!({"not": "an answer"}));
        let error = next(
            &waiting(ToolCallStatus::Approved, Some(asked), None),
            &run(Some("asking")),
        )
        .unwrap_err();
        assert_eq!(error.code(), stonetread_core::ErrorCode::Internal);
    }
    fn denied() -> Recheck {
        crate::recheck::refuse(
            ToolCallStatus::Denied,
            "Not allowed: no longer.".to_owned(),
            "a rule refuses it now: no longer",
            None,
        )
    }

    fn account_changed() -> Recheck {
        crate::recheck::refuse(
            ToolCallStatus::Denied,
            "Error (TOOLSET_ACCOUNT_CHANGED): ..".to_owned(),
            "the account changed since then",
            Some(stonetread_core::ErrorCode::ToolsetAccountChanged),
        )
    }

    #[test]
    fn every_row_of_the_refusals_of_an_approved_call() {
        use crate::sentences::unknown_not_again;
        let never_started = call(ToolCallStatus::Approved, RunsOn::Server);
        let mut started = call(ToolCallStatus::Approved, RunsOn::Toolset);
        started.started_at = Some(at());
        // D7 to D10: passes, or refused as the re-check says; a gate that asks raises nothing.
        assert_eq!(approved_refused(Recheck::Pass, &never_started), None);
        assert_eq!(approved_refused(Recheck::Asks, &never_started), None);
        assert_eq!(
            approved_refused(denied(), &never_started),
            Some((
                ToolCallStatus::Denied,
                "Not allowed: no longer.".to_owned(),
                Some("Not allowed: no longer.".to_owned())
            ))
        );
        // D11: an approved retry of a call that was sent goes back to `unknown`.
        assert_eq!(
            approved_refused(account_changed(), &started),
            Some((
                ToolCallStatus::Unknown,
                unknown_not_again(true, "the account changed since then"),
                Some("TOOLSET_ACCOUNT_CHANGED".to_owned())
            ))
        );
    }

    #[test]
    fn every_row_of_the_unknown_rules() {
        use AllowedBy::{Approval, Gate, Grant};
        // E3 to E5: final without a re-check.
        assert_eq!(
            unknown_is_final(true, 0, true, Approval),
            Some(RESULT_UNKNOWN)
        );
        assert_eq!(
            unknown_is_final(true, 1, false, Gate),
            Some(RESULT_UNKNOWN),
            "a stop first"
        );
        assert_eq!(
            unknown_is_final(false, 1, true, Approval),
            Some(RESULT_UNKNOWN_AFTER_RETRY)
        );
        assert_eq!(
            unknown_is_final(false, 0, false, Gate),
            Some(RESULT_UNKNOWN)
        );
        assert_eq!(unknown_is_final(false, 0, true, Gate), None);
        assert_eq!(unknown_is_final(false, 0, false, Approval), None);
        assert_eq!(unknown_is_final(false, 0, false, Grant), None);
        // E6 to E8: after the re-check.
        assert_eq!(
            retry_after(denied(), true, Gate, false),
            Retry::Told(
                crate::sentences::unknown_not_again(false, "a rule refuses it now: no longer"),
                None
            )
        );
        assert_eq!(
            retry_after(account_changed(), false, Approval, true),
            Retry::Told(
                crate::sentences::unknown_not_again(true, "the account changed since then"),
                Some("TOOLSET_ACCOUNT_CHANGED".to_owned())
            )
        );
        assert_eq!(
            retry_after(Recheck::Asks, true, Gate, false),
            Retry::Told(RESULT_UNKNOWN.to_owned(), None),
            "no person ever approved it"
        );
        assert_eq!(retry_after(Recheck::Asks, true, Grant, false), Retry::Again);
        assert_eq!(retry_after(Recheck::Pass, true, Gate, false), Retry::Again);
        assert_eq!(
            retry_after(Recheck::Pass, false, Approval, false),
            Retry::Ask
        );
        assert_eq!(retry_after(Recheck::Asks, false, Grant, false), Retry::Ask);
    }
    #[test]
    fn every_row_of_what_a_failed_carrier_leaves() {
        use QuestionKind::{Approval as Approve, Input};
        use ToolCallStatus::{Approved, Failed, Succeeded, Unknown};
        let code = stonetread_core::ErrorCode::AgentSetupFailed;
        let asking: RunId = "asking".into();
        let approved = || {
            Some(question(
                Approve,
                true,
                QuestionStatus::Answered,
                Some(Answer::approve(QuestionId::for_call(&id()))),
            ))
        };
        let row = |waiting: Waiting, continues: &RunId| {
            after_failed_carrier(&waiting, continues, code).unwrap()
        };
        assert_eq!(
            row(waiting(Approved, approved(), None), &asking),
            Next::Close {
                from: Approved,
                to: Failed,
                content: crate::sentences::approved_not_run(code),
                error: Some("AGENT_SETUP_FAILED".to_owned()),
            },
            "never started"
        );
        let mut started = waiting(Approved, approved(), None);
        started.call.started_at = Some(at());
        assert_eq!(
            row(started, &asking),
            Next::Close {
                from: Approved,
                to: Unknown,
                content: crate::sentences::unknown_not_again(
                    false,
                    "the run that was to do it failed before it started (AGENT_SETUP_FAILED)"
                ),
                error: None,
            },
            "an approved retry"
        );
        let answered = Some(question(
            Input,
            false,
            QuestionStatus::Answered,
            Some(Answer::reply(QuestionId::for_call(&id()), json!("내일"))),
        ));
        assert_eq!(
            row(waiting(Approved, answered, None), &asking),
            close(Approved, Succeeded, "내일"),
            "an answered waiting ask_user"
        );
        assert_eq!(
            row(waiting(Approved, approved(), None), &"another".into()),
            Next::Leave,
            "another step's call"
        );
        assert_eq!(
            row(waiting(Approved, None, None), &asking),
            Next::Leave,
            "no answer"
        );
    }
    /// A call for the stand-in table: its kind, status, whether it started, its retries.
    fn bare(runs_on: RunsOn, status: ToolCallStatus, started: bool, retries: u8) -> ToolCallRecord {
        let mut record = call(status, runs_on);
        record.allowed_by = Some(AllowedBy::Gate);
        record.retries = retries;
        record.started_at = started.then(at);
        record
    }

    fn keyed(questions: Vec<QuestionRecord>) -> HashMap<QuestionId, QuestionRecord> {
        questions
            .into_iter()
            .map(|question| (question.question_id.clone(), question))
            .collect()
    }

    // One row per combination, moved from `context.rs` with the table (step 7).
    #[allow(clippy::too_many_lines)]
    #[test]
    fn every_row_of_the_stand_in_table_in_order() {
        use QuestionKind::{Approval as Approve, ClientTool, Input, Retry};
        use QuestionStatus::{Answered, Expired as Gone};
        use RunsOn::{Client, Server};
        use ToolCallStatus::{
            Approved, AwaitingApproval, AwaitingClient, Cancelled, Expired, Pending, Rejected,
            Running, Unknown,
        };
        let none = HashMap::new();
        let retry_answer = |yes: bool| {
            let question = QuestionId::retry_of(&id());
            Some(if yes {
                Answer::approve(question)
            } else {
                Answer::reject(question)
            })
        };
        let declined = keyed(vec![question(Retry, true, Answered, retry_answer(false))]);
        let declined_with_reason = keyed(vec![question(
            Retry,
            true,
            Answered,
            Some(Answer::reject(QuestionId::retry_of(&id())).reason("it went out")),
        )]);
        let approved_retry = keyed(vec![question(Retry, true, Answered, retry_answer(true))]);
        let rejected_approval = keyed(vec![question(
            Approve,
            true,
            Answered,
            Some(Answer::reject(QuestionId::for_call(&id())).reason("too much")),
        )]);
        let rejected_ask_user = keyed(vec![question(
            Input,
            false,
            Answered,
            Some(Answer::reject(QuestionId::for_call(&id())).reason("later")),
        )]);
        let expired = |kind, gates_call| keyed(vec![question(kind, gates_call, Gone, None)]);
        let (expired_approval, expired_input, expired_ask_user, expired_client) = (
            expired(Approve, true),
            expired(Input, true),
            expired(Input, false),
            expired(ClientTool, true),
        );
        let expired_retry = keyed(vec![
            question(
                Approve,
                true,
                Answered,
                Some(Answer::approve(QuestionId::for_call(&id()))),
            ),
            question(Retry, true, Gone, None),
        ]);
        let mut rejected_with_reason = bare(Server, Rejected, false, 0);
        rejected_with_reason.error = Some("too much".into());
        let cases: Vec<(
            &str,
            ToolCallRecord,
            &HashMap<QuestionId, QuestionRecord>,
            String,
        )> = vec![
            (
                "S1",
                bare(Client, AwaitingClient, false, 0),
                &none,
                CLIENT_WAITING.into(),
            ),
            (
                "S2",
                bare(Client, Cancelled, false, 0),
                &none,
                CLIENT_STOPPED.into(),
            ),
            (
                "S3",
                bare(Client, Expired, false, 0),
                &none,
                CLIENT_DID_NOT_ANSWER.into(),
            ),
            (
                "S4",
                bare(Server, Unknown, true, 1),
                &none,
                RESULT_UNKNOWN_AFTER_RETRY.into(),
            ),
            (
                "S5",
                bare(Server, Unknown, true, 0),
                &declined,
                unknown_not_run_again(""),
            ),
            (
                "S5, with a reason (D33)",
                bare(Server, Unknown, true, 0),
                &declined_with_reason,
                unknown_not_run_again("it went out"),
            ),
            (
                "S6",
                bare(Server, Unknown, true, 0),
                &none,
                RESULT_UNKNOWN.into(),
            ),
            (
                "S6, an approved retry is not a refusal",
                bare(Server, Unknown, true, 0),
                &approved_retry,
                RESULT_UNKNOWN.into(),
            ),
            (
                "S7",
                bare(Server, Expired, true, 0),
                &expired_retry,
                RESULT_UNKNOWN_NOBODY_ANSWERED.into(),
            ),
            (
                "S7, no question",
                bare(Server, Expired, true, 0),
                &none,
                RESULT_UNKNOWN_NOBODY_ANSWERED.into(),
            ),
            (
                "S8 running",
                bare(Server, Running, true, 0),
                &none,
                NO_RESULT.into(),
            ),
            (
                "S8 cancelled",
                bare(Server, Cancelled, true, 0),
                &none,
                NO_RESULT.into(),
            ),
            (
                "S9",
                bare(Server, Cancelled, false, 0),
                &none,
                NOT_RUN_STOPPED.into(),
            ),
            (
                "S10, an approval declined",
                bare(Server, Rejected, false, 0),
                &rejected_approval,
                person_rejected("too much"),
            ),
            (
                "S10, a waiting ask_user declined (U1: was \"A person declined this call\")",
                bare(Server, Rejected, false, 0),
                &rejected_ask_user,
                declined_to_answer("later"),
            ),
            (
                "S10, no question: the call's error",
                rejected_with_reason,
                &none,
                person_rejected("too much"),
            ),
            (
                "S11, an expired approval (U1: was NOT_RUN_EXPIRED)",
                bare(Server, Expired, false, 0),
                &expired_approval,
                APPROVAL_EXPIRED.into(),
            ),
            (
                "S11, an expired gate input",
                bare(Server, Expired, false, 0),
                &expired_input,
                INPUT_EXPIRED.into(),
            ),
            (
                "S11, an expired waiting ask_user",
                bare(Server, Expired, false, 0),
                &expired_ask_user,
                NOBODY_ANSWERED.into(),
            ),
            (
                "S11, an expired client call question on a server call",
                bare(Server, Expired, false, 0),
                &expired_client,
                CLIENT_DID_NOT_ANSWER.into(),
            ),
            (
                "S11, no question",
                bare(Server, Expired, false, 0),
                &none,
                APPROVAL_EXPIRED.into(),
            ),
            (
                "S12",
                bare(Server, Approved, false, 0),
                &none,
                NOT_RUN_APPROVED.into(),
            ),
            (
                "S13 pending",
                bare(Server, Pending, false, 0),
                &none,
                NOT_RUN.into(),
            ),
            (
                "S13 awaiting approval",
                bare(Server, AwaitingApproval, false, 0),
                &none,
                NOT_RUN.into(),
            ),
        ];
        for (row, record, questions, expected) in cases {
            assert_eq!(stand_in(&record, questions), expected, "{row}");
        }
    }

    /// What is stood in for and what is written as the result are one sentence (U1).
    #[test]
    fn the_stand_in_of_a_closed_call_is_the_result_the_carrier_writes() {
        use QuestionKind::{Approval as Approve, Input};
        let answered_no = |kind, gates_call| {
            question(
                kind,
                gates_call,
                QuestionStatus::Answered,
                Some(Answer::reject(QuestionId::for_call(&id())).reason("no")),
            )
        };
        for asked in [
            answered_no(Approve, true),
            answered_no(Input, false),
            question(Approve, true, QuestionStatus::Expired, None),
            question(Input, true, QuestionStatus::Expired, None),
            question(Input, false, QuestionStatus::Expired, None),
        ] {
            let status = if asked.status == QuestionStatus::Expired {
                ToolCallStatus::Expired
            } else {
                ToolCallStatus::Rejected
            };
            let waiting = waiting(status, Some(asked.clone()), None);
            let Next::Close { content, .. } = next(&waiting, &run(None)).unwrap() else {
                panic!("{status:?} is closed");
            };
            assert_eq!(stand_in(&waiting.call, &keyed(vec![asked])), content);
        }
    }
    /// D31: what the tool said follows each sentence about a server call it left unknown, and only
    /// those.
    #[test]
    fn what_the_tool_said_follows_the_sentences_of_its_unknown_call() {
        use RunsOn::{Server, Toolset};
        use ToolCallStatus::{Expired, Rejected, Unknown};
        let said = |runs_on, status, started| {
            let mut record = bare(runs_on, status, started, 0);
            record.error = Some("the server timed out".into());
            record
        };
        let none = HashMap::new();
        assert_eq!(
            stand_in(&said(Server, Unknown, true), &none),
            format!("{RESULT_UNKNOWN} The tool said: the server timed out")
        );
        assert_eq!(
            stand_in(&said(Server, Expired, true), &none),
            format!("{RESULT_UNKNOWN_NOBODY_ANSWERED} The tool said: the server timed out")
        );
        assert_eq!(
            stand_in(&said(Toolset, Unknown, true), &none),
            RESULT_UNKNOWN,
            "a toolset's error is not what a tool said"
        );
        assert_eq!(
            stand_in(&said(Server, Rejected, false), &none),
            person_rejected("the server timed out"),
            "a call that never started: the error is a person's reason"
        );
        let mut blank = said(Server, Unknown, true);
        blank.error = Some("  ".into());
        assert_eq!(stand_in(&blank, &none), RESULT_UNKNOWN);
    }
}
