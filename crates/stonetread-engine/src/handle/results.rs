//! Read the committed call and reply at their own positions. Do not infer
//! provenance from neighboring messages, agent text, or a shared dispatch.
use super::RunHandle;
mod batch;
pub(crate) use batch::{ordered, read_batch};
mod dispatch;
use crate::body::StoreReads;
use crate::{TaskToolOutcome, ToolOutcomeReason, team::reason_for};
pub use dispatch::ToolDispatch;
pub(crate) use dispatch::task_dispatch;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};
use stonetread_core::{
    AgentKey, AllowedBy, Author, Error, ExecutionScope, Message, MessageQuery, QuestionId,
    QuestionKind, QuestionQuery, QuestionRecord, QuestionStatus, Result, Role, RunId, RunRecord,
    RunRef, RunStatus, RunsOn, StoredMessage, TeamLink, ToolCallId, ToolCallQuery, ToolCallRecord,
    ToolCallStatus, ToolConnection, ToolEffect, ToolInvocation, ToolTarget,
};

/// A single call as recorded on the originating run. No arguments, account
/// labels, free-form errors, approval identities or result text.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunToolOutcome {
    pub run: RunRef,
    pub agent: AgentKey,
    pub tool_call_id: ToolCallId,
    pub tool: String,
    pub runs_on: RunsOn,
    pub effect: ToolEffect,
    pub toolset: Option<String>,
    pub status: ToolCallStatus,
    pub reason: Option<ToolOutcomeReason>,
    pub message_seq: u64,
    pub result_seq: Option<u64>,
    pub retries: u8,
}

/// A durable pointer to one version of a committed tool response. This is
/// neither a bearer credential nor proof of a business outcome. Keep it in
/// trusted server state and recheck application permissions before resolving.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolResultRef {
    pub run: RunRef,
    pub tool_call_id: ToolCallId,
    pub message_seq: u64,
    pub result_seq: u64,
    /// None for a client result submitted outside a run.
    pub result_run_id: Option<RunId>,
    /// Opaque version of the stored source, call, approval and exact response.
    pub revision: String,
}

/// Private, explicit server read. The recorded strings may be confidential.
/// This type does not serialize and its Debug view contains only the pointer.
/// A tool's recorded output may already have been limited by the runtime.
#[non_exhaustive]
pub struct VerifiedToolResult {
    pub reference: ToolResultRef,
    pub call: RunToolOutcome,
    pub run_status: RunStatus,
    pub result_run_status: Option<RunStatus>,
    pub allowed_by: Option<AllowedBy>,
    /// The requester on the original run, which may differ from the approver.
    pub requested_by: Option<Author>,
    pub agent_instance: Option<stonetread_core::AgentInstanceId>,
    pub approved_by: Option<Author>,
    /// The original connection and fixed destination, never current catalog values.
    pub connection: Option<ToolConnection>,
    pub target: Option<ToolTarget>,
    pub arguments: String,
    pub content: String,
}

impl fmt::Debug for VerifiedToolResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VerifiedToolResult")
            .field("reference", &self.reference)
            .finish_non_exhaustive()
    }
}

impl RunHandle {
    /// Metadata for a call originating in precisely this run, even when its
    /// result was produced by a later continuation. The host authorizes the
    /// scope before handing out this trusted server handle.
    pub async fn tool_call(&self, id: &ToolCallId) -> Result<Option<RunToolOutcome>> {
        let store = &self.inner.reads();
        let run = self.run_ref();
        if crate::invocation::private_scope(&run.scope) {
            return Ok(None);
        }
        let Some(row) = crate::visibility::find_run(store, &run).await? else {
            return Ok(None);
        };
        let meta = match lookup(store, &run, id).await? {
            Some(call) => Some(metadata(store, &row, &call).await?),
            None => None,
        };
        store.ensure_visible(&row).await?;
        Ok(meta)
    }

    /// Explicitly read the original invocation and its successful response.
    /// Authenticate the original requester and check application permissions
    /// first. None matches only a run with no requester. A missing or
    /// inconsistent record, rejection, or unknown effect has no verified reply.
    /// Host invocations require the authenticated `tool_invocation` view.
    pub async fn tool_result(
        &self,
        id: &ToolCallId,
        by: Option<&Author>,
    ) -> Result<Option<VerifiedToolResult>> {
        resolve(&self.inner.reads(), &self.run_ref(), id, by, None, None).await
    }
}

impl ToolResultRef {
    /// Resolve this exact revision on a newly acquired handle. A different
    /// run, position or source revision yields None, never the new contents.
    pub async fn resolve(
        &self,
        handle: &RunHandle,
        by: Option<&Author>,
    ) -> Result<Option<VerifiedToolResult>> {
        if self.run != handle.run_ref() {
            return Ok(None);
        }
        resolve(
            &handle.inner.reads(),
            &self.run,
            &self.tool_call_id,
            by,
            None,
            Some(self),
        )
        .await
    }
}

pub(crate) async fn task_result(
    store: &StoreReads,
    link: &TeamLink,
    by: &Author,
    outcome: &TaskToolOutcome,
) -> Result<Option<VerifiedToolResult>> {
    let run = RunRef::standalone_child(&link.instance, &outcome.run_id);
    resolve(
        store,
        &run,
        &outcome.tool_call_id,
        Some(by),
        Some((link, outcome)),
        None,
    )
    .await
}

async fn task_journal(
    store: &StoreReads,
    link: &TeamLink,
    run: &RunRef,
    owner: &Author,
) -> Result<Option<stonetread_core::store::TaskJournal>> {
    Ok(store
        .task_journal(&link.thread, &link.task, owner)
        .await?
        .filter(|journal| {
            link.root == TeamLink::root_of(&link.task)
                && link.instance == journal.instance_id
                && run.scope.standalone_root().map(RunId::as_str) == Some(link.instance.as_str())
                && journal.run_ids.contains(&run.run_id)
        }))
}

async fn lookup(
    store: &StoreReads,
    run: &RunRef,
    id: &ToolCallId,
) -> Result<Option<ToolCallRecord>> {
    id.validate()?;
    let query = ToolCallQuery::new(&run.scope).run(&run.run_id).ids([id]);
    let mut rows = store.tool_calls(&query).await?;
    if rows.len() != 1 {
        return Ok(None);
    }
    Ok(rows.pop().filter(|row| {
        row.scope == run.scope && row.run_id == run.run_id && row.tool_call_id == *id
    }))
}

async fn metadata(
    store: &StoreReads,
    run: &RunRecord,
    call: &ToolCallRecord,
) -> Result<RunToolOutcome> {
    let (effect, toolset) = run
        .agent_snapshot
        .as_ref()
        .filter(|snapshot| snapshot.key == run.agent)
        .map_or_default(|snapshot| snapshot.tool_declaration(&call.name, call.runs_on));
    Ok(RunToolOutcome {
        run: run.run_ref(),
        agent: run.agent.clone(),
        tool_call_id: call.tool_call_id.clone(),
        tool: call.name.clone(),
        runs_on: call.runs_on,
        effect,
        toolset: toolset.map(str::to_owned),
        status: call.status,
        reason: reason_for(store, call).await?,
        message_seq: call.message_seq,
        result_seq: call.result_seq,
        retries: call.retries,
    })
}

// Exact single-position reads, never an unbounded scan through other calls.
async fn message(
    store: &StoreReads,
    scope: &ExecutionScope,
    seq: u64,
    role: Role,
) -> Result<Option<StoredMessage>> {
    let Some(before) = seq.checked_sub(1) else {
        return Ok(None);
    };
    let mut rows = store
        .messages(
            &MessageQuery::new(scope)
                .after_seq(before)
                .through_seq(seq)
                .roles([role]),
        )
        .await?;
    if rows.len() != 1 {
        return Ok(None);
    }
    Ok(rows
        .pop()
        .filter(|m| m.seq == seq && m.role == role && !m.incomplete))
}

pub(crate) fn matches_call(source: &StoredMessage, call: &ToolCallRecord) -> bool {
    source.run_id.as_ref() == Some(&call.run_id)
        && source
            .tool_calls
            .get(usize::from(call.ordinal))
            .is_some_and(|tool| {
                tool.id == call.tool_call_id
                    && tool.name == call.name
                    && tool.arguments == call.arguments
                    && tool.runs_on == call.runs_on
                    && tool.account == call.account
                    && tool.account_owner == call.account_owner
                    && tool.target == call.target
            })
}

fn matches_outcome(meta: &RunToolOutcome, outcome: &TaskToolOutcome) -> bool {
    meta.tool == outcome.tool
        && meta.toolset == outcome.toolset
        && meta.effect == outcome.effect
        && meta.status == outcome.status
        && meta.reason == outcome.reason
        && outcome.origin.path.last() == Some(&meta.agent)
}

// A retry decision can have a different author from the initial approval.
// Do not identify a grant or a retry as the original approval question.
fn needs_answer(call: &ToolCallRecord) -> bool {
    call.runs_on == RunsOn::Client
        || (call.allowed_by == Some(AllowedBy::Approval) && call.retries == 0)
}

async fn answered(
    store: &StoreReads,
    run: &RunRecord,
    call: &ToolCallRecord,
    reply: &StoredMessage,
    history: History<'_>,
) -> Result<bool> {
    let id = QuestionId::for_call(&call.tool_call_id);
    let loaded;
    let q = match history {
        History::Single(_) => {
            let query = QuestionQuery::new(&call.scope).ids([&id]).run(&call.run_id);
            loaded = store.questions(&query).await?;
            let [q] = loaded.as_slice() else {
                return Ok(false);
            };
            q
        }
        History::Batch(_, answers) => {
            let Some(q) = answers.get(&id) else {
                return Ok(false);
            };
            q
        }
    };
    Ok(q.scope == call.scope
        && q.run_id == call.run_id
        && q.question_id == id
        && q.agent == run.agent
        && q.status == QuestionStatus::Answered
        && q.tool_call_id.as_ref() == Some(&call.tool_call_id)
        && q.body.tool.as_ref() == Some(&call.name)
        && q.body.arguments.as_ref() == Some(&call.arguments)
        && q.body.requested_by == run.requested_by
        && q.answered_at.is_some()
        && if call.runs_on == RunsOn::Client {
            q.kind == QuestionKind::ClientTool
        } else {
            q.answered_by == reply.approved_by
                && q.body.account == call.account
                && q.body.account_owner == call.account_owner
                && q.body.target == call.target
                && match q.kind {
                    // Answered includes refusals. A stored approval must have an
                    // actor and belong to this exact host-selected instance.
                    QuestionKind::Approval => {
                        q.answered_by.is_some()
                            && q.body.agent_instance == run.request.agent_instance
                            && crate::carrying::stored_answer(q).is_ok_and(|a| a.approves())
                    }
                    QuestionKind::Input => true,
                    _ => false,
                }
        })
}

fn matches_reply(source: &RunRecord, call: &ToolCallRecord, reply: &StoredMessage) -> bool {
    if reply.tool_call_id.as_ref() != Some(&call.tool_call_id) {
        return false;
    }
    match call.runs_on {
        RunsOn::Client => {
            reply.run_id.is_none()
                && reply.author.is_none()
                && reply.allowed_by.is_none()
                && reply.approved_by.is_none()
        }
        RunsOn::Server | RunsOn::Toolset => {
            reply.run_id.is_some()
                && reply.allowed_by == call.allowed_by
                && reply
                    .author
                    .as_ref()
                    .is_some_and(|author| author.id() == source.agent.as_str())
                && (call.allowed_by != Some(AllowedBy::Gate) || reply.approved_by.is_none())
        }
    }
}

// Dispatch steps can use the same agent. Only a genuine chain of continuations
// within the original request can have written this server result.
async fn result_status(
    store: &StoreReads,
    source: &RunRecord,
    result: &RunId,
    history: History<'_>,
) -> Result<Option<RunStatus>> {
    if result == &source.run_id {
        return Ok(Some(source.status));
    }
    let mut seen = BTreeSet::new();
    let mut at = result.clone();
    let mut status = None;
    while at != source.run_id {
        if !seen.insert(at.clone()) {
            return Ok(None);
        }
        let loaded;
        let row = match history {
            History::Single(journal) => {
                if journal.is_some_and(|rows| !rows.contains(&at)) {
                    return Ok(None);
                }
                loaded = store.run(&RunRef::new(&source.scope, &at)).await?;
                loaded.as_ref()
            }
            History::Batch(runs, _) => runs.iter().find(|r| r.run_id == at),
        };
        let Some(row) = row else { return Ok(None) };
        if row.scope != source.scope
            || row.run_id != at
            || row.agent != source.agent
            || row.requested_by != source.requested_by
            || row.request.agent_instance != source.request.agent_instance
            || row.request.team != source.request.team
            || row.request.subagent_parent != source.request.subagent_parent
            || row.request.dispatch_id != source.request.dispatch_id
        {
            return Ok(None);
        }
        status.get_or_insert(row.status);
        let Some(previous) = &row.continues else {
            return Ok(None);
        };
        at.clone_from(previous);
    }
    Ok(status)
}

// A version binds the exact bytes to stable identities, not to mutable run
// status, event retention or a worker's lease.
fn reference(
    meta: &RunToolOutcome,
    run: &RunRecord,
    call: &ToolCallRecord,
    source: &Message,
    reply: &StoredMessage,
) -> Result<ToolResultRef> {
    let bytes = serde_json::to_vec(&(
        "stonetread.tool-result.v1",
        meta,
        run.agent_snapshot
            .as_ref()
            .map(|snapshot| (&snapshot.key, &snapshot.definition_revision)),
        &run.requested_by,
        &run.request.team,
        &run.request.subagent_parent,
        &run.request.dispatch_id,
        (&source.id, &source.author),
        (
            &call.account,
            call.account_owner.as_ref().map(stonetread_core::Author::id),
            &call.target,
            call.ordinal,
            &call.arguments,
            call.allowed_by,
            &call.grant_id,
        ),
        (
            &reply.id,
            &reply.run_id,
            &reply.author,
            reply.allowed_by,
            &reply.approved_by,
            &reply.content,
        ),
    ))
    .map_err(|_| Error::store("could not encode the tool result revision"))?;
    Ok(ToolResultRef {
        run: meta.run.clone(),
        tool_call_id: call.tool_call_id.clone(),
        message_seq: call.message_seq,
        result_seq: reply.seq,
        result_run_id: reply.run_id.clone(),
        revision: hex::encode(Sha256::digest(bytes)),
    })
}

async fn resolve(
    store: &StoreReads,
    run: &RunRef,
    id: &ToolCallId,
    by: Option<&Author>,
    task: Option<(&TeamLink, &TaskToolOutcome)>,
    expected: Option<&ToolResultRef>,
) -> Result<Option<VerifiedToolResult>> {
    if let Some(by) = by {
        by.validate()?;
    }
    // A toolset's account owner may differ from the requester. The private
    // view checks the receipt, the question policy and the decision first.
    if crate::invocation::private_scope(&run.scope) {
        return Ok(None);
    }
    let Some(origin) = crate::visibility::find_run(store, run).await? else {
        return Ok(None);
    };
    if origin.requested_by.as_ref() != by {
        return Err(Error::invalid_argument(
            "unknown tool result for this requester",
        ));
    }
    if task.is_some_and(|(link, _)| origin.request.team.as_ref() != Some(link)) {
        return Ok(None);
    }
    // The payload or its source may disappear between reads. Do not
    // misreport a deleted conversation as a missing or changed result.
    let result = read_result(
        store,
        &origin,
        id,
        by,
        task.map(|(_, entry)| entry),
        expected,
    )
    .await;
    store.ensure_visible(&origin).await?;
    result
}

/// Share the same source, reply, continuation and approval verification as
/// ordinary handles, after the host view has authenticated its viewer.
pub(crate) async fn invocation_result(
    store: &StoreReads,
    origin: &RunRecord,
    request: &ToolInvocation,
    viewer: &Author,
) -> Result<Option<VerifiedToolResult>> {
    if origin.scope.standalone_root() != Some(request.root_id())
        || origin.run_id != *request.root_id()
        || origin.requested_by.as_ref() != Some(request.requested_by())
        || request.account_owner().unwrap_or(request.requested_by()) != viewer
        || origin.request.team.is_some()
    {
        return Ok(None);
    }
    read_result(
        store,
        origin,
        &request.tool_call_id(),
        Some(viewer),
        None,
        None,
    )
    .await
}

async fn read_result(
    store: &StoreReads,
    origin: &RunRecord,
    id: &ToolCallId,
    by: Option<&Author>,
    task: Option<&TaskToolOutcome>,
    expected: Option<&ToolResultRef>,
) -> Result<Option<VerifiedToolResult>> {
    let run = &origin.run_ref();
    if origin
        .agent_snapshot
        .as_ref()
        .is_some_and(|snapshot| snapshot.key != origin.agent)
    {
        return Ok(None);
    }
    let journal = if let Some(link) = &origin.request.team {
        let Some(owner) = by else { return Ok(None) };
        let Some(journal) = task_journal(store, link, run, owner).await? else {
            return Ok(None);
        };
        Some(journal)
    } else {
        None
    };
    let Some(call) = lookup(store, run, id).await? else {
        return Ok(None);
    };
    let Some(seq) = call.result_seq.filter(|seq| *seq > call.message_seq) else {
        return Ok(None);
    };
    if !successful(origin, &call)
        || expected.is_some_and(|r| r.message_seq != call.message_seq || r.result_seq != seq)
    {
        return Ok(None);
    }
    let meta = metadata(store, origin, &call).await?;
    if meta.reason.is_some() || task.is_some_and(|outcome| !matches_outcome(&meta, outcome)) {
        return Ok(None);
    }
    let Some(source) = message(store, &run.scope, call.message_seq, Role::Assistant)
        .await?
        .filter(|source| matches_call(source, &call))
    else {
        return Ok(None);
    };
    let Some(reply) = message(store, &run.scope, seq, Role::Tool).await? else {
        return Ok(None);
    };
    let proof = verify_reply(
        store,
        origin,
        call,
        meta,
        &source,
        reply,
        History::Single(journal.as_ref().map(|j| j.run_ids.as_slice())),
    )
    .await?;
    Ok(proof.filter(|p| expected.is_none_or(|saved| saved == &p.reference)))
}

#[derive(Clone, Copy)]
enum History<'a> {
    Single(Option<&'a [RunId]>),
    Batch(&'a [RunRecord], &'a BTreeMap<QuestionId, QuestionRecord>),
}

fn successful(origin: &RunRecord, call: &ToolCallRecord) -> bool {
    call.status == ToolCallStatus::Succeeded
        && call.error.is_none()
        && call.finished_at.is_some()
        && origin
            .agent_snapshot
            .as_ref()
            .is_some_and(|s| s.key == origin.agent && call.matches_destination(s))
        && (call.runs_on == RunsOn::Client
            || call.started_at.is_some() && call.allowed_by.is_some())
}

async fn verify_reply(
    store: &StoreReads,
    origin: &RunRecord,
    call: ToolCallRecord,
    meta: RunToolOutcome,
    source: &StoredMessage,
    reply: StoredMessage,
    history: History<'_>,
) -> Result<Option<VerifiedToolResult>> {
    if !matches_reply(origin, &call, &reply)
        || needs_answer(&call) && !answered(store, origin, &call, &reply, history).await?
    {
        return Ok(None);
    }
    let result_run_status = if let Some(result) = &reply.run_id {
        let Some(status) = result_status(store, origin, result, history).await? else {
            return Ok(None);
        };
        Some(status)
    } else {
        None
    };
    let reference = reference(&meta, origin, &call, &source.message, &reply)?;
    Ok(Some(VerifiedToolResult {
        reference,
        call: meta,
        run_status: origin.status,
        result_run_status,
        allowed_by: call.allowed_by,
        requested_by: origin.requested_by.clone(),
        agent_instance: origin.request.agent_instance.clone(),
        approved_by: reply.message.approved_by,
        connection: call.connection(),
        target: call.target,
        arguments: call.arguments,
        content: reply.message.content,
    }))
}
