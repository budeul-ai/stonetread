//! Read the committed call and reply at their own positions. Do not infer
//! provenance from neighboring messages, agent text, or a shared dispatch.
use super::RunHandle;
mod dispatch;
use crate::{TaskToolOutcome, ToolOutcomeReason, team::reason_for};
pub use dispatch::ToolDispatch;
pub(crate) use dispatch::task_dispatch;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fmt};
use stonetread_core::{
    AgentKey, AllowedBy, Author, Error, ExecutionScope, Message, MessageQuery, QuestionId,
    QuestionKind, QuestionQuery, QuestionStatus, Result, Role, RunId, RunRecord, RunRef, RunStatus,
    RunsOn, Store, StoredMessage, TeamLink, ToolCallId, ToolCallQuery, ToolCallRecord,
    ToolCallStatus, ToolEffect, ToolInvocation,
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
    pub approved_by: Option<Author>,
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
        let store = self.inner.store.as_ref();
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
        crate::visibility::ensure_run(store, &row).await?;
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
        resolve(
            self.inner.store.as_ref(),
            &self.run_ref(),
            id,
            by,
            None,
            None,
        )
        .await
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
            handle.inner.store.as_ref(),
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
    store: &dyn Store,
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
    store: &dyn Store,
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
    store: &dyn Store,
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
    store: &dyn Store,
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
    store: &dyn Store,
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

// The client submits a tool message outside a run. A subsequent carrier
// consumes it, but did not author it. Match the actual answered question.
async fn client_answer(store: &dyn Store, run: &RunRecord, call: &ToolCallRecord) -> Result<bool> {
    let query = QuestionQuery::new(&call.scope)
        .ids([QuestionId::for_call(&call.tool_call_id)])
        .run(&call.run_id)
        .kind(QuestionKind::ClientTool)
        .tool_call(&call.tool_call_id);
    let rows = store.questions(&query).await?;
    let [q] = rows.as_slice() else {
        return Ok(false);
    };
    Ok(q.scope == call.scope
        && q.run_id == call.run_id
        && q.agent == run.agent
        && q.kind == QuestionKind::ClientTool
        && q.status == QuestionStatus::Answered
        && q.tool_call_id.as_ref() == Some(&call.tool_call_id)
        && q.body.tool.as_ref() == Some(&call.name)
        && q.body.arguments.as_ref() == Some(&call.arguments)
        && q.body.requested_by == run.requested_by
        && q.answered_at.is_some())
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
    store: &dyn Store,
    source: &RunRecord,
    result: &RunId,
    journal: Option<&[RunId]>,
) -> Result<Option<RunStatus>> {
    if result == &source.run_id {
        return Ok(Some(source.status));
    }
    let mut seen = BTreeSet::new();
    let mut at = result.clone();
    let mut status = None;
    while at != source.run_id {
        if !seen.insert(at.clone()) || journal.is_some_and(|rows| !rows.contains(&at)) {
            return Ok(None);
        }
        let Some(row) = store.run(&RunRef::new(&source.scope, &at)).await? else {
            return Ok(None);
        };
        if row.scope != source.scope
            || row.run_id != at
            || row.agent != source.agent
            || row.requested_by != source.requested_by
            || row.request.team != source.request.team
            || row.request.subagent_parent != source.request.subagent_parent
            || row.request.dispatch_id != source.request.dispatch_id
        {
            return Ok(None);
        }
        status.get_or_insert(row.status);
        let Some(previous) = row.continues else {
            return Ok(None);
        };
        at = previous;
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
    store: &dyn Store,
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
    crate::visibility::ensure_run(store, &origin).await?;
    result
}

/// Share the same source, reply, continuation and approval verification as
/// ordinary handles, after the host view has authenticated its viewer.
pub(crate) async fn invocation_result(
    store: &dyn Store,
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
    store: &dyn Store,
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
    if call.status != ToolCallStatus::Succeeded
        || call.error.is_some()
        || call.finished_at.is_none()
        || expected.is_some_and(|r| r.message_seq != call.message_seq || r.result_seq != seq)
        || call.runs_on != RunsOn::Client
            && (call.started_at.is_none() || call.allowed_by.is_none())
    {
        return Ok(None);
    }
    let meta = metadata(store, origin, &call).await?;
    if meta.reason.is_some() || task.is_some_and(|outcome| !matches_outcome(&meta, outcome)) {
        return Ok(None);
    }
    if call.runs_on == RunsOn::Client && !client_answer(store, origin, &call).await? {
        return Ok(None);
    }
    let Some(source) = message(store, &run.scope, call.message_seq, Role::Assistant)
        .await?
        .filter(|source| matches_call(source, &call))
    else {
        return Ok(None);
    };
    let Some(reply) = message(store, &run.scope, seq, Role::Tool)
        .await?
        .filter(|reply| matches_reply(origin, &call, reply))
    else {
        return Ok(None);
    };
    let result_run_status = if let Some(result) = &reply.run_id {
        let Some(status) = result_status(
            store,
            origin,
            result,
            journal.as_ref().map(|j| j.run_ids.as_slice()),
        )
        .await?
        else {
            return Ok(None);
        };
        Some(status)
    } else {
        None
    };
    let reference = reference(&meta, origin, &call, &source.message, &reply)?;
    if expected.is_some_and(|saved| *saved != reference) {
        return Ok(None);
    }
    Ok(Some(VerifiedToolResult {
        reference,
        call: meta,
        run_status: origin.status,
        result_run_status,
        allowed_by: call.allowed_by,
        approved_by: reply.message.approved_by,
        arguments: call.arguments,
        content: reply.message.content,
    }))
}
