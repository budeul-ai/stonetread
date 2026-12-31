//! The pure rules both stores apply: decisions on values each store has in hand, written once.
//! The order of reads and writes inside a transaction stays with each store.

use std::collections::BTreeMap;
use std::time::Duration;

use sha2::{Digest, Sha256};
use stonetread_core::{
    AgentKey, Answer, AnswerKind, Author, ClientToolResult, ClosedQuestions, Error, ErrorCode,
    ExecutionScope, Fence, Fenced, InputOutcome, Message, MessageId, NewRun, QuestionKind,
    QuestionMessage, QuestionRecord, QuestionStatus, Remember, RememberOffer, Result, RunId,
    RunRecord, RunStatus, StoredRunRequest, ThreadNews, ToolCallId, ToolCallStatus,
};
use time::UtcDateTime;

/// T1/T2. Both store clocks and persisted durations have microsecond precision.
pub(crate) fn micros(duration: Duration) -> i64 {
    i64::try_from(duration.as_micros()).unwrap_or(i64::MAX)
}

pub(crate) fn later(now: UtcDateTime, duration: Duration) -> UtcDateTime {
    now.saturating_add(time::Duration::microseconds(micros(duration)))
}

pub(crate) fn earlier(now: UtcDateTime, duration: Duration) -> UtcDateTime {
    now.saturating_sub(time::Duration::microseconds(micros(duration)))
}

/// K5. Deletion wins if an archived conversation was subsequently deleted.
pub(crate) fn refuse_closed(scope: &ExecutionScope, archived: bool, deleted: bool) -> Result<()> {
    if deleted {
        return Err(Error::new(
            ErrorCode::ThreadDeleted,
            format!("thread `{scope}` is deleted"),
        ));
    }
    if archived {
        return Err(Error::new(
            ErrorCode::ThreadArchived,
            format!("thread `{scope}` is archived: no run starts in it"),
        ));
    }
    Ok(())
}

/// The scope lock protects the immutable card and the transition. Never
/// accept a key alone, a different principal, or a retry of a sent call.
pub(crate) enum Withdrawal {
    Apply,
    Unchanged(bool),
}

pub(crate) fn withdrawal(
    target: &stonetread_core::RunRef,
    expected: &stonetread_core::PendingQuestion,
    run: &RunRecord,
    q: &QuestionRecord,
    call: &stonetread_core::ToolCallRecord,
    now: UtcDateTime,
) -> Withdrawal {
    if run.run_ref() != *target
        || q.scope != target.scope
        || q.run_id != target.run_id
        || q.agent != run.agent
        || q.kind != QuestionKind::Approval
        || !q.blocking
        || !q.gates_call
        || q.to_pending() != *expected
        || q.body.requested_by != run.requested_by
        || q.body.account != call.account
        || q.body.account_owner != call.account_owner
        || q.body.target != call.target
        || q.body.tool.as_deref() != Some(&call.name)
        || q.body.arguments.as_deref() != Some(&call.arguments)
        || q.tool_call_id.as_ref() != Some(&call.tool_call_id)
        || q.question_id != stonetread_core::QuestionId::for_call(&call.tool_call_id)
        || call.scope != target.scope
        || call.run_id != target.run_id
        || call.started_at.is_some()
        || call.retries != 0
        || call.grant_id.is_some()
        || call.allowed_by.is_some()
    {
        return Withdrawal::Unchanged(false);
    }
    if stonetread_core::store::approval_withdrawn(q, call) {
        return Withdrawal::Unchanged(true);
    }
    if run.status != RunStatus::Interrupted
        || run.cancel_requested_at.is_some()
        || q.status != QuestionStatus::Pending
        || q.answer.is_some()
        || q.answered_by.is_some()
        || q.answered_at.is_some()
        || q.expires_at.is_some_and(|at| at <= now)
        || call.status != ToolCallStatus::AwaitingApproval
        || call.finished_at.is_some()
        || call.result_seq.is_some()
    {
        return Withdrawal::Unchanged(false);
    }
    Withdrawal::Apply
}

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

/// The immutable inputs of a standalone admission. The first call's message IDs are kept in
/// storage. Retrying with freshly generated delivery IDs leaves the same messages in place.
pub(crate) fn standalone_admission(request: &NewRun) -> Result<Option<[u8; 32]>> {
    if request.scope.standalone_root() != Some(&request.run_id) {
        return Ok(None);
    }
    request_proof(request).map(Some)
}

pub(crate) fn request_proof(request: &NewRun) -> Result<[u8; 32]> {
    fn as_json(value: impl serde::Serialize) -> Result<serde_json::Value> {
        serde_json::to_value(value).map_err(|error| {
            Error::invalid_argument(format!("a run's request is not JSON: {error}"))
        })
    }

    fn hash_json(hash: &mut Sha256, mut value: serde_json::Value) {
        value.sort_all_objects();
        hash.update(value.to_string());
        hash.update(b"\n");
    }

    let mut hash = Sha256::new();
    let mut settings = request.request.clone();
    if request.scope.conversation_id().is_some() {
        hash.update(b"stonetread assigned run v1\n");
        hash_json(&mut hash, as_json(&request.starts_after)?);
    } else {
        hash.update(b"stonetread standalone request v1\n");
        // No browser participates in a standalone job.
        settings.client_tools = None;
    }
    hash_json(
        &mut hash,
        as_json((
            &request.agent,
            request.requested_by.as_ref().map(Author::id),
            settings,
        ))?,
    );
    for message in &request.messages {
        let serde_json::Value::Object(mut message) = as_json(message)? else {
            return Err(Error::internal(
                "a serialized message must be a JSON object",
            ));
        };
        if request.scope.conversation_id().is_none() || message.get("parts").is_none() {
            message.remove("id");
        }
        hash_json(&mut hash, serde_json::Value::Object(message));
    }
    Ok(hash.finalize().into())
}

pub(crate) fn check_standalone_replay(
    request: &NewRun,
    admission: [u8; 32],
    stored: Option<[u8; 32]>,
) -> Result<()> {
    if !request.run_id_given {
        return Err(Error::internal(
            "generated standalone run id already exists",
        ));
    }
    let stored =
        stored.ok_or_else(|| Error::store("the standalone run's admission went missing"))?;
    if stored != admission {
        return Err(Error::invalid_argument(format!(
            "standalone run `{}` already exists with a different request",
            request.run_id
        )));
    }
    Ok(())
}

/// A queued run that nobody has started, made now.
pub(crate) fn queued_run(
    scope: ExecutionScope,
    run_id: RunId,
    agent: AgentKey,
    requested_by: Option<Author>,
    request: StoredRunRequest,
    now: UtcDateTime,
) -> RunRecord {
    RunRecord {
        scope,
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

/// Bind only this admission's newly inserted user files. An echoed message
/// in history cannot add its file to a new model request.
pub(crate) fn bind_files(request: &mut StoredRunRequest, rows: &[stonetread_core::StoredMessage]) {
    request.file_inputs.extend(rows.iter().filter_map(|row| {
        (row.role == stonetread_core::Role::User && row.attachments().next().is_some())
            .then_some(row.seq)
    }));
}

/// The role's private messages and compactions in one conversation share
/// (scope, agent). Never let another instance adopt that history. The first
/// run survives retention for the lifetime of the conversation.
pub(crate) fn check_assignee(request: &StoredRunRequest, prior: &str) -> Result<()> {
    if request
        .agent_instance
        .as_ref()
        .map_or("", stonetread_core::AgentInstanceId::as_str)
        == prior
    {
        Ok(())
    } else {
        Err(Error::invalid_argument(
            "agent already bound to a different instance in this conversation",
        ))
    }
}

fn check_merge(kept: &StoredRunRequest, next: &StoredRunRequest) -> Result<()> {
    if kept.agent_instance != next.agent_instance
        || kept.delegate_instances != next.delegate_instances
        || ((kept.agent_instance.is_some() || !kept.delegate_instances.is_empty())
            && kept.skills != next.skills)
    {
        return Err(Error::invalid_argument(
            "queued request has a different instance binding or skill",
        ));
    }
    Ok(())
}

/// R3: two admissions share a model turn. Neither message is its sole
/// source. Each admission keeps its own immutable replay proof.
pub(crate) fn absorb_request(
    kept: &mut StoredRunRequest,
    request: &StoredRunRequest,
) -> Result<()> {
    check_merge(kept, request)?;
    kept.source = None;
    kept.file_inputs.extend_from_slice(&request.file_inputs);
    for skill in &request.skills {
        if !kept.skills.contains(skill) {
            kept.skills.push(skill.clone());
        }
    }
    // The latest screen's offer wins, an empty one included; not given leaves them.
    if let Some(tools) = &request.client_tools {
        kept.client_tools = Some(tools.clone());
    }
    Ok(())
}

/// C1: a queued carrier may already have files of its own. Repeated
/// answers to the same asking run must not duplicate the inherited inputs.
pub(crate) fn carry_inputs(queued: &mut RunRecord, asking: &RunRecord) -> Result<()> {
    check_merge(&queued.request, &asking.request)?;
    if queued.continues.as_ref() != Some(&asking.run_id) {
        queued.request.source = None;
        let files = &mut queued.request.file_inputs;
        files.extend_from_slice(&asking.request.file_inputs);
        files.sort_unstable();
        files.dedup();
    }
    Ok(())
}

/// B2: the worker already owns a prepared request. A queued run with its
/// own file selection must get a separate turn.
pub(crate) fn mergeable(running: &RunRecord, queued: &RunRecord) -> bool {
    check_merge(&running.request, &queued.request).is_ok()
        && queued.starts_after.is_none()
        && queued.request.skills.is_empty()
        && queued.request.file_inputs.is_empty()
        && queued.continues.is_none()
}

/// Reject a repeated node while tracing an effective queue dependency.
pub(crate) fn check_dependency(
    seen: &mut std::collections::HashSet<RunId>,
    next: &RunId,
) -> Result<()> {
    if seen.insert(next.clone()) {
        Ok(())
    } else {
        Err(Error::invalid_argument(format!(
            "the requested run dependency forms a cycle at `{next}`"
        )))
    }
}

/// The run a request stored is no longer there (it is read back in the same transaction).
pub(crate) fn requested_run_missing() -> Error {
    Error::store("the requested run went missing")
}

// ---- record_input (A1 to A10, C1 to C3) ----

/// Classification follows the same (agent scope, id) identity as the stored message (K4).
pub(crate) fn question_message(
    intents: &BTreeMap<(Option<AgentKey>, MessageId), QuestionMessage>,
    message: &Message,
) -> Option<QuestionMessage> {
    if intents.is_empty() {
        return None;
    }
    intents
        .get(&(message.for_agent.clone(), message.id.clone()))
        .copied()
}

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
    /// An explicit reply lost its pending question. A7's ordinary-message fallback applies
    /// only to chat messages, so discard this reply or roll back the input, as A2 requires.
    pub(crate) fn closed_reply(
        &mut self,
        message: &Message,
        closed: ClosedQuestions,
    ) -> Result<()> {
        let id = message.question_id.as_ref().ok_or_else(|| {
            Error::invalid_argument("an explicit reply message must name its question")
        })?;
        match closed {
            ClosedQuestions::Fail => Err(Error::question_not_pending(id)),
            ClosedQuestions::Skip => {
                self.outcome.skipped.push(id.clone());
                Ok(())
            }
        }
    }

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
    /// The approval to remember (A5): only an `Approve` to an approval that offers a key.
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
    now: UtcDateTime,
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
    // The sweep can lag behind the deadline. A late answer must not authorize a
    // call or create a grant. Leave the expiry transition and its news to X2.
    let Some((row, question)) = found.filter(|(_, question)| {
        let late = matches!(
            question.kind,
            QuestionKind::Approval | QuestionKind::Retry | QuestionKind::Input
        ) && question.expires_at.is_some_and(|at| at <= now);
        question.status == QuestionStatus::Pending && !late
    }) else {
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
    if question.kind == QuestionKind::Subagent {
        // A8: only the engine closes it, with the sub-agent's result (A11).
        return Err(Error::invalid_argument(format!(
            "question `{}` waits for a sub-agent's result, not an answer",
            answer.question_id
        )));
    }
    question.check_observation_answer(answer)?;
    crate::checks::answer_fits(question.kind, answer)?;
    if let stonetread_core::AnswerKind::Reply(value) = &answer.kind
        && let Some(schema) = &question.body.response_schema
    {
        stonetread_core::limits::check_schema_value(schema, value)?;
    }
    // A4: `remember` is taken only on an `Approve` to an approval that offers a key.
    if let Some(scope) = answer.remember {
        let refused = if !offer(&question).is_some_and(|offer| offer.allows(scope)) {
            Some("did not offer this remember scope")
        } else if question.kind != QuestionKind::Approval || !answer.approves() {
            Some("is remembered only by approving it")
        } else {
            None
        };
        if let Some(why) = refused {
            return Err(Error::new(
                ErrorCode::RememberNotOffered,
                format!("question `{}` {why}", answer.question_id),
            ));
        }
    }
    let approves = match question.kind {
        QuestionKind::Input => !matches!(answer.kind, AnswerKind::Reject { .. }),
        _ => answer.approves(),
    };
    let reason = match &answer.kind {
        AnswerKind::Reject { reason } => Some(reason.clone()),
        _ => None,
    };
    // A5: what A4 let through is remembered.
    let remembers = answer.remember;
    Ok(Some(Answering {
        row,
        question,
        approves,
        reason,
        remembers,
    }))
}

/// The approval shown to the user must identify the original call, including
/// the absence of a connection, owner or fixed target.
pub(crate) fn check_remembered_destination(
    question: &QuestionRecord,
    account: Option<&str>,
    owner: Option<&str>,
    target: Option<&str>,
) -> Result<()> {
    let q = &question.body;
    if q.remember.is_some()
        && (q.account.as_deref() != account
            || q.account_owner.as_ref().map(Author::id) != owner
            || q.target.as_ref().map(stonetread_core::ToolTarget::as_str) != target)
    {
        return Err(Error::invalid_argument("the approval destination changed"));
    }
    Ok(())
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
    if offer.is_resource()
        && question
            .body
            .account_owner
            .as_ref()
            .or(question.body.requested_by.as_ref())
            != Some(granted_by)
    {
        return Err(Error::new(
            ErrorCode::AnswerNotAllowed,
            "a resource approval must come from the account owner or, without an account owner, the requester",
        ));
    }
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
pub(crate) fn unknown_call(call: &ToolCallId, thread: &ExecutionScope) -> Error {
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

/// A6: a client's result never reaches a call that waits for its sub-agent (A11): it is
/// refused as if the call were not there.
pub(crate) fn refuse_client_result(call: &ToolCallId, status: ToolCallStatus) -> Result<()> {
    if status == ToolCallStatus::AwaitingSubagent {
        return Err(Error::new(
            ErrorCode::ToolCallNotFound,
            format!("tool call `{call}` waits for a sub-agent: only the engine gives its result"),
        ));
    }
    Ok(())
}

/// C4: a running dispatch step owns a dedicated reservation that can be discarded on
/// failure. An ordinary run can share the queue with a new user request, so it defers
/// choosing its carrier until it has a successful or interrupted finish.
pub(crate) fn can_reserve_for_result(run: &RunRecord) -> bool {
    run.status != RunStatus::Running || run.request.dispatch_id.is_some()
}

/// F6: collect terminal news and decide whether all results arrived before this finish.
/// Only ordinary parents can owe a deferred reservation, including after early expiry.
pub(crate) fn subagent_finish<'a>(
    run: &RunRecord,
    status: RunStatus,
    scope_closed: bool,
    parked: impl Iterator<Item = &'a QuestionRecord>,
) -> (Vec<ThreadNews>, bool) {
    let mut stopped = Vec::new();
    let mut has_results = false;
    let mut pending = false;
    for question in parked {
        match question.status {
            QuestionStatus::Cancelled => stopped.push(ThreadNews::Closed {
                question: question.to_pending(),
                status: QuestionStatus::Cancelled,
            }),
            QuestionStatus::Pending => pending = true,
            QuestionStatus::Answered | QuestionStatus::Expired => has_results = true,
        }
    }
    let resume = has_results
        && !pending
        && stopped.is_empty()
        && !scope_closed
        && run.cancel_requested_at.is_none()
        && run.request.dispatch_id.is_none()
        && matches!(status, RunStatus::Succeeded | RunStatus::Interrupted);
    (stopped, resume)
}

/// A11: what a sub-agent's result must be before anything is stored: a tool message for its
/// call, and a status the call can end in.
pub(crate) fn check_subagent_result(result: &stonetread_core::SubagentResult) -> Result<()> {
    if !matches!(
        result.status,
        ToolCallStatus::Succeeded | ToolCallStatus::Failed | ToolCallStatus::Cancelled
    ) {
        return Err(Error::invalid_argument(format!(
            "a sub-agent's result for `{}` cannot leave the call `{}`",
            result.tool_call_id,
            result.status.as_str()
        )));
    }
    if result.message.role != stonetread_core::Role::Tool
        || result.message.tool_call_id.as_ref() != Some(&result.tool_call_id)
    {
        return Err(Error::invalid_argument(format!(
            "a sub-agent's result for `{}` must be a tool message for that call",
            result.tool_call_id
        )));
    }
    // The result's id is the server's, so no client message can have taken it.
    if !result.message.id.as_str().starts_with("st-msg-") {
        return Err(Error::invalid_argument(format!(
            "a sub-agent's result for `{}` must have a server message id, not `{}`",
            result.tool_call_id, result.message.id
        )));
    }
    Ok(())
}

/// A11: the call has no `subagent` question to close.
pub(crate) fn no_subagent_call(call: &ToolCallId, scope: &ExecutionScope) -> Error {
    Error::new(
        ErrorCode::ToolCallNotFound,
        format!("tool call `{call}` of `{scope}` gave no sub-agent a task"),
    )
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

/// The first copy of an ordinary input is authoritative even if another screen echoes it.
/// Hidden per-agent context is intentionally deduplicated across runs of the same agent.
/// `from_run`: written by a run, or by the engine's own input (a sub-agent's result, A11), which
/// may use the server's reserved ids.
pub(crate) fn check_message_owner(
    incoming: &Message,
    from_run: bool,
    existing: Option<(&str, bool, bool)>,
) -> Result<()> {
    if let Some((role, same_owner, hidden)) = existing {
        let same_context = hidden && !incoming.visible && incoming.for_agent.is_some();
        if role != incoming.role.as_str() || !(same_owner || same_context) {
            return Err(Error::invalid_argument(format!(
                "message id `{}` belongs to another message source",
                incoming.id
            )));
        }
    } else if !from_run && incoming.for_agent.is_none() && incoming.id.is_server_reserved() {
        return Err(Error::invalid_argument(format!(
            "message id `{}` is reserved for server messages",
            incoming.id
        )));
    }
    Ok(())
}

/// K4 leaves the first text body in place. When a file is involved, require
/// the original sequence of text and file editions, including private results.
pub(crate) fn check_message_files(
    incoming: &Message,
    parts: &[stonetread_core::ContentPart],
    deliverables: &[stonetread_core::FileRef],
) -> Result<()> {
    if incoming.deliverables != deliverables
        || (incoming.parts != parts
            && (incoming.attachments().next().is_some()
                || parts.iter().any(|part| part.as_file().is_some())))
    {
        return Err(Error::invalid_argument(
            "message ID already identifies different file content",
        ));
    }
    Ok(())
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

/// Only the transaction that stored one new public user message can bind it.
/// A conversation high-water mark can also include other people's messages.
pub(crate) fn input_source(
    by: Option<&Author>,
    rows: &[stonetread_core::StoredMessage],
) -> Option<stonetread_core::TaskSource> {
    let [row] = rows else { return None };
    if row.author.as_ref()? != by?
        || row.role != stonetread_core::Role::User
        || !row.is_public_task_text()
    {
        return None;
    }
    Some(stonetread_core::TaskSource {
        message_id: row.id.clone(),
        seq: row.seq,
    })
}

/// Build the response candidate once per call. The input transaction owns message insertion.
pub(crate) fn response_candidate(
    input: &stonetread_core::ThreadInput,
    agent: AgentKey,
    run_id: RunId,
) -> Result<stonetread_core::NewRun> {
    input.scope.validate_conversation()?;
    agent.validate()?;
    run_id.validate()?;
    let by = input
        .by
        .as_ref()
        .ok_or_else(|| Error::invalid_argument("respond requires a requester"))?;
    let tools = input
        .client_tools
        .as_ref()
        .ok_or_else(|| Error::invalid_argument("respond requires the screen's tool list"))?;
    Ok(stonetread_core::NewRun {
        scope: input.scope.clone(),
        agent,
        run_id,
        run_id_given: false,
        requested_by: Some(by.clone()),
        messages: Vec::new(),
        starts_after: input
            .response_options
            .as_deref()
            .and_then(|options| options.starts_after.clone()),
        request: StoredRunRequest {
            skills: input
                .response_options
                .as_deref()
                .map_or_default(|options| options.skills.clone()),
            output_speed: input
                .response_options
                .as_deref()
                .and_then(|options| options.output_speed),
            client_tools: Some(tools.clone()),
            requested_by_name: by.display_name().map(str::to_owned),
            ..StoredRunRequest::default()
        },
    })
}

pub(crate) fn reserved(
    requested: stonetread_core::RunRequested,
    tracked: bool,
) -> Result<RunRecord> {
    if requested.how == stonetread_core::RequestOutcome::Existing {
        return Err(if tracked {
            Error::invalid_argument("requested run ID is already in use")
        } else {
            Error::internal("generated response run id already exists")
        });
    }
    Ok(requested.run)
}

/// A retry can belong to the continuation which dispatched the original call.
/// A replay must identify both runs and the same private observation.
pub(crate) enum Reconciliation {
    Refuse,
    Replay(u64),
    Apply,
}

pub(crate) fn reconciliation(
    target: &stonetread_core::store::RetryTarget,
    original: &RunRecord,
    asking: &RunRecord,
    approval: &QuestionRecord,
    retry: &QuestionRecord,
    call: &stonetread_core::ToolCallRecord,
    now: UtcDateTime,
) -> Reconciliation {
    use stonetread_core::store::RetryTarget;
    if RetryTarget::from_records(original, asking, approval, retry, call).as_ref() != Some(target) {
        return Reconciliation::Refuse;
    }
    match (retry.status, call.status, call.result_seq, call.finished_at) {
        (QuestionStatus::Cancelled, ToolCallStatus::Unknown, Some(seq), Some(_))
            if seq > call.message_seq =>
        {
            Reconciliation::Replay(seq)
        }
        (QuestionStatus::Pending, ToolCallStatus::AwaitingApproval, None, None)
            if now >= target.reported_at
                && original.cancel_requested_at.is_none()
                && asking.cancel_requested_at.is_none()
                && retry.expires_at.is_none_or(|end| end > now) =>
        {
            Reconciliation::Apply
        }
        _ => Reconciliation::Refuse,
    }
}

/// The observation is private. `ThreadNews::Messages` is for visible messages
/// only. The original tool call links to the observation by its result sequence.
pub(crate) fn reconciliation_news(retry: &stonetread_core::PendingQuestion) -> Vec<ThreadNews> {
    vec![ThreadNews::Closed {
        question: retry.clone(),
        status: QuestionStatus::Cancelled,
    }]
}

// A stop may close several blocking questions on one run. Its earlier
// interruption stays immutable. Only a new transition can add a delivery.
// Closing a parked subagent question also stops a parent whose own turn
// already succeeded. A repeated stop has no newly closed question.
pub(crate) fn stopped_runs<'a>(
    outcome: &'a stonetread_core::CancelOutcome,
    news: &'a [ThreadNews],
) -> std::collections::BTreeSet<&'a RunId> {
    outcome
        .cancelled
        .iter()
        .map(|run| &run.run_id)
        .chain(news.iter().filter_map(|item| match item {
            ThreadNews::Closed {
                question,
                status: QuestionStatus::Cancelled,
            } if question.blocking => Some(&question.run_id),
            _ => None,
        }))
        .collect()
}
