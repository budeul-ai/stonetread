//! A resume answers a private question, but the conversation owns the wire
//! request and the response. Never index a private answer as a public effect.
use stonetread_core::{
    ClosedQuestions, Error, ExecutionScope, InputOutcome, QuestionId, ResponseEnd,
    ResponseRecorded, Result, RunId, RunRecord, RunRef, ThreadInput,
};

use super::{Receipt, ResponseInput, Writes, conflict, fingerprint};

pub(crate) fn mixed_input() -> Error {
    Error::invalid_argument("a delegated resume cannot include new messages or other results")
}

/// Compare the material as submitted, before filtering answers a concurrent
/// request may have closed. This proof never contains raw arguments or answers.
pub(super) fn proof(input: &ThreadInput) -> Result<Option<String>> {
    let Some(run) = &input.delegated else {
        return Ok(None);
    };
    run.scope.validate()?;
    run.run_id.validate()?;
    if run.scope.standalone_root().is_none()
        || !input.tool_results.is_empty()
        || !input.subagent_results.is_empty()
    {
        return Err(mixed_input());
    }
    Ok(input.submission.as_ref().map(|s| {
        // Authentication supplies the sender. A refreshed display name does
        // not change what was submitted over the wire.
        let history: Vec<_> = input
            .messages
            .iter()
            .map(|m| {
                (
                    &m.id,
                    &m.role,
                    &m.for_agent,
                    &m.content,
                    &m.question_id,
                    &m.metadata,
                )
            })
            .collect();
        fingerprint(serde_json::json!([
            run,
            s.user_ids,
            s.question_replies,
            s.answers,
            s.tools,
            s.last_tool,
            history,
            input.client_tools,
        ]))
    }))
}

impl ResponseInput {
    /// This lookup precedes all pending-status checks. A confirmed replay only
    /// follows the original parent and does not schedule a second private turn.
    pub(crate) fn delegated_replay(&self, existing: Receipt) -> Result<ResponseRecorded> {
        let (_, offered) = self.tracked.as_ref().ok_or_else(conflict)?;
        let empty = InputOutcome::default();
        let proposed = Receipt::new(&self.request, &empty, None, Some(offered));
        let receipt = existing.replay(&proposed, offered, &[])?;
        // An account owner who is not the requester only receives an ACK.
        // Keep that decision on replay even when the parent has since finished.
        Ok(ResponseRecorded {
            request_runs: receipt.runs,
            input: empty,
            response_run: None,
        })
    }

    /// A thread and child are always locked in that order. Only the answers
    /// cross scopes. Echoes have been verified in the parent's journal.
    pub(crate) fn child_input(
        &self,
        mut input: ThreadInput,
        child: &RunRef,
    ) -> Result<ThreadInput> {
        if let Some((_, offered)) = &self.tracked {
            let pending: std::collections::BTreeMap<_, _> = input
                .answers
                .iter()
                .map(|a| (a.question_id.as_str(), a))
                .collect();
            for (id, digest) in &offered.all.answers {
                let Some(answer) = pending.get(id.as_str()) else {
                    return Err(Error::question_not_pending(&QuestionId::from(id.clone())));
                };
                if fingerprint(answer.to_stored()) != *digest {
                    return Err(conflict());
                }
            }
            if input.answers.len() != offered.all.answers.len() {
                return Err(conflict());
            }
        }
        if input.answers.is_empty() {
            return Err(Error::invalid_argument(
                "a delegated response needs an answer",
            ));
        }
        input.scope = child.scope.clone();
        input.closed = ClosedQuestions::Fail;
        input.client_tools = None;
        input.messages.clear();
        input.question_messages.clear();
        Ok(input)
    }

    /// A different approver may answer the card but must not acquire its
    /// requester's conversation output by following this response.
    pub(crate) fn response_target(&self, run: Option<&RunRecord>) -> Result<Option<RunId>> {
        let run = run
            .filter(|run| run.scope == self.request.scope && run.agent == self.request.agent)
            .ok_or_else(|| Error::invalid_argument("wrong agent or thread for delegated resume"))?;
        Ok((run.requested_by == self.request.requested_by).then(|| run.run_id.clone()))
    }

    pub(crate) fn delegated_record(
        &self,
        mut input: InputOutcome,
        parent: Option<RunId>,
        last_message_seq: u64,
    ) -> (ResponseRecorded, Option<Writes>) {
        let request_runs: Vec<_> = parent.iter().cloned().collect();
        let writes = self.tracked.as_ref().map(|(key, offered)| {
            let mut receipt = Receipt::new(&self.request, &input, None, Some(offered));
            receipt.runs.clone_from(&request_runs);
            Writes {
                key: key.clone(),
                effects: Vec::new(),
                receipt,
                resume_parent: parent,
            }
        });
        input.last_message_seq = last_message_seq;
        (
            ResponseRecorded {
                request_runs,
                input,
                response_run: None,
            },
            writes,
        )
    }
}

impl Receipt {
    /// Queued input can be blocked by an earlier run not listed in this
    /// request's targets. It must still have the same agent and requester.
    pub(crate) fn check_end_owner(&self, parent: Option<&RunRecord>) -> Result<()> {
        if self.runs.is_empty()
            || !parent.is_some_and(|p| {
                p.agent == self.agent
                    && p.requested_by
                        .as_ref()
                        .is_some_and(|by| by.id() == self.author)
            })
        {
            return Err(conflict());
        }
        Ok(())
    }
}

pub(crate) fn check_end(scope: &ExecutionScope, request: &RunId, end: &ResponseEnd) -> Result<()> {
    scope.validate_conversation()?;
    request.validate()?;
    end.parent.validate()?;
    if let Some(child) = &end.child {
        child.scope.validate()?;
        child.run_id.validate()?;
        if child.scope.standalone_root().is_none() {
            return Err(Error::invalid_argument("a child must have a private scope"));
        }
    }
    end.interrupts.iter().try_for_each(QuestionId::validate)
}

/// Called under the conversation lock. Returning the stored value rather than
/// blindly replacing it is what makes simultaneous readers converge.
pub(crate) fn bind_end(
    receipt: &mut Receipt,
    through: u64,
    end: ResponseEnd,
) -> Result<ResponseEnd> {
    let boundary = receipt.boundary.as_mut().ok_or_else(conflict)?;
    if let Some(first) = &boundary.end {
        return Ok(first.clone());
    }
    if end.through_seq > through {
        return Err(Error::invalid_argument("response ends past the event head"));
    }
    boundary.end = Some(end.clone());
    Ok(end)
}

/// A viewer may have raced another device's answer. Re-examine only the
/// selected run's current open IDs while both journals are locked. A stale
/// candidate must not turn a fresh request into a replay of a closed card.
pub(crate) fn check_pending<'a>(
    scope: &ExecutionScope,
    child: &RunRef,
    end: &ResponseEnd,
    now: time::UtcDateTime,
    questions: impl Iterator<Item = &'a stonetread_core::QuestionRecord>,
) -> Result<()> {
    let thread = scope.validate_conversation()?;
    let pending = questions
        .filter(|q| {
            q.run_id == child.run_id
                && q.status == stonetread_core::QuestionStatus::Pending
                && q.scope == child.scope
                && q.body.origin.subagent.is_some()
                && crate::checks::delegated_question(q, thread)
                && q.expires_at.is_none_or(|at| at > now)
        })
        .map(|q| &q.question_id)
        .collect::<std::collections::BTreeSet<_>>();
    if pending.is_empty() || end.interrupts.iter().any(|id| !pending.contains(id)) {
        return Err(not_waiting());
    }
    Ok(())
}

pub(crate) fn not_waiting() -> Error {
    Error::new(
        stonetread_core::ErrorCode::QuestionNotPending,
        "the delegated run is no longer waiting for this answer",
    )
}

/// The only information a different requester may receive about a private
/// approval is that the same agent cannot start their queued turn yet.
#[derive(Clone, Copy)]
pub(crate) struct Viewer<'a> {
    agent: &'a stonetread_core::AgentKey,
    author: &'a str,
}

impl ResponseInput {
    pub(crate) fn viewer(&self) -> Option<Viewer<'_>> {
        self.tracked.as_ref()?;
        Some(Viewer {
            agent: &self.request.agent,
            author: self.request.requested_by.as_ref()?.id(),
        })
    }
}

impl Receipt {
    /// A normal terminal end has its own events. A queued ACK stops at the
    /// admission cursor before this target's first event, and can only be
    /// fixed while our turn still waits on the other person's approval.
    pub(crate) fn queued_ack(&self, end: &ResponseEnd) -> bool {
        end.child.is_none()
            && end.interrupts.is_empty()
            && self.runs.contains(&end.parent)
            && self
                .boundary
                .as_ref()
                .is_some_and(|b| b.resume_parent.is_none() && end.through_seq == b.through_seq)
    }

    pub(crate) fn queued_viewer(
        &self,
        end: &ResponseEnd,
        run: Option<&RunRecord>,
    ) -> Result<Option<Viewer<'_>>> {
        let run = run.ok_or_else(not_waiting)?;
        if run
            .first_event_seq
            .is_some_and(|seq| seq <= end.through_seq)
        {
            return Ok(None);
        }
        self.check_end_owner(Some(run))?;
        if run.status != stonetread_core::RunStatus::Queued || run.cancel_requested_at.is_some() {
            return Err(not_waiting());
        }
        Ok(Some(Viewer {
            agent: &self.agent,
            author: &self.author,
        }))
    }
}

impl Viewer<'_> {
    /// A parked subagent alone never terminates the HTTP request.
    pub(crate) fn other_child(
        self,
        park: &stonetread_core::QuestionRecord,
        now: time::UtcDateTime,
    ) -> Option<&stonetread_core::SubagentTask> {
        if park.kind == stonetread_core::QuestionKind::Subagent
            && park.status == stonetread_core::QuestionStatus::Pending
            && park.blocking
            && &park.agent == self.agent
            && park
                .body
                .requested_by
                .as_ref()
                .is_some_and(|by| by.id() != self.author)
            && park.expires_at.is_some_and(|at| at > now)
        {
            park.body.subagent.as_ref()
        } else {
            None
        }
    }
}

/// Match only the private, unexpired gate for this exact parked child.
/// A task in another journal cannot make a queued POST complete.
pub(crate) fn blocks(
    parked: &stonetread_core::QuestionRecord,
    question: &stonetread_core::QuestionRecord,
    now: time::UtcDateTime,
) -> bool {
    let Some(task) = &parked.body.subagent else {
        return false;
    };
    question.status == stonetread_core::QuestionStatus::Pending
        && question.body.requested_by == parked.body.requested_by
        && question.agent == task.agent
        && question.body.origin.subagent.as_ref() == Some(&task.run_id)
        && question.expires_at.is_some_and(|at| at > now)
        && parked
            .scope
            .conversation_id()
            .is_some_and(|thread| crate::checks::delegated_question(question, thread))
}
