//! Private host-selected invocations use the same worker, call journal,
//! permission decisions and continuation writes as model-produced calls.
use crate::run_loop::{Exit, Live, may_start, read};
use crate::tools::{self, StepOutcome, StoredCall};
use crate::{Engine, RunHandle, TaskToolOutcome, queue};
use std::sync::Arc;
use stonetread_core::{
    AllowedBy, Author, CallOrigin, Error, ExecutionScope, GrantId, Message, NewToolCall,
    PendingQuestion, QuestionQuery, QuestionStatus, Result, RunId, RunQuery, RunRef, RunStatus,
    StepWrite, ThreadMoment, ToolCall, ToolCallQuery, ToolCallStatus, ToolInvocation,
};
use time::UtcDateTime;

pub(crate) fn private_scope(scope: &ExecutionScope) -> bool {
    scope.standalone_root().is_some_and(ToolInvocation::is_root)
}

/// One owner can answer during a visibility callback. Retry only the read,
/// never an admission, an answer, or a tool body.
async fn consistent<T, F: std::future::Future<Output = Result<Option<T>>>>(
    mut view: impl FnMut() -> F,
) -> Result<T> {
    for _ in 0..3 {
        if let Some(snapshot) = view().await? {
            return Ok(snapshot);
        }
    }
    Err(Error::store("tool invocation changed during snapshot"))
}

fn same_runs(before: &[stonetread_core::RunRecord], after: &[stonetread_core::RunRecord]) -> bool {
    before.len() == after.len()
        && before.iter().zip(after).all(|(a, b)| {
            a.run_id == b.run_id
                && a.status == b.status
                && a.attempt == b.attempt
                && a.write_seq == b.write_seq
                && a.cancel_requested_at == b.cancel_requested_at
        })
}

/// The call's outcome is independent of the worker run's terminal status.
/// Result text and questions are private to the authenticated viewer.
#[derive(Clone)]
#[non_exhaustive]
pub struct ToolInvocationSnapshot {
    /// The latest run in this operation. Answer only the run that asked.
    pub run: RunRef,
    /// A successful run may still have a denied or unsuccessful tool call.
    pub status: RunStatus,
    /// None until the single call has been journaled.
    pub call: Option<TaskToolOutcome>,
    /// How execution was authorized, once started.
    pub allowed_by: Option<AllowedBy>,
    /// The exact grant consumed by this call, if any.
    pub grant_id: Option<GrantId>,
    /// The person who answered the question, including a rejection.
    pub answered_by: Option<Author>,
    /// When the decision was recorded by the store.
    pub answered_at: Option<UtcDateTime>,
    /// The authorizer recorded with a verified successful result, including
    /// remembered consent. For a question's decision use `answered_by`.
    pub approved_by: Option<Author>,
    /// The one pending decision after visibility and deadline checks.
    pub question: Option<PendingQuestion>,
    /// Only a successful call's own output. Apply the application's disclosure policy.
    pub result: Option<String>,
}

impl std::fmt::Debug for ToolInvocationSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolInvocationSnapshot")
            .field("run", &self.run)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl Engine {
    /// Atomically admit or reattach to one host request.
    pub async fn invoke_tool(&self, request: ToolInvocation) -> Result<RunHandle> {
        crate::trace::admission("tool_invocation", async {
            self.inner.open()?;
            request.validate()?;
            let plan = |moment: &ThreadMoment| self.inner.translator.news(moment);
            let admitted = self
                .inner
                .store
                .request_tool_invocation(request, &plan)
                .await?;
            let replayed = admitted.how == stonetread_core::RequestOutcome::Existing;
            Ok((
                queue::admitted_handle(&self.inner, admitted.run, replayed).await?,
                replayed,
            ))
        })
        .await
    }

    /// Only an invocation receipt can open this view. Ordinary runs and
    /// team journals cannot be read by presenting a run ID here.
    pub async fn tool_invocation(
        &self,
        root: &RunId,
        by: &Author,
    ) -> Result<ToolInvocationSnapshot> {
        self.inner.open()?;
        root.validate()?;
        by.validate()?;
        let scope = ExecutionScope::standalone(root);
        let missing = || Error::run_not_found(&scope, root);
        if !ToolInvocation::is_root(root) {
            return Err(missing());
        }
        let store = &self.inner.reads();
        let request = store
            .tool_invocation(root)
            .await?
            .filter(|t| t.root_id() == root && t.account_owner().unwrap_or(t.requested_by()) == by)
            .ok_or_else(missing)?;
        let snapshot = consistent(|| self.invocation_view(&request, by)).await?;
        // A purge can race both the decision check and the journal reads.
        if store.tool_invocation(root).await?.as_ref() != Some(&request) {
            return Err(missing());
        }
        Ok(snapshot)
    }

    async fn invocation_view(
        &self,
        request: &ToolInvocation,
        by: &Author,
    ) -> Result<Option<ToolInvocationSnapshot>> {
        let root = request.root_id();
        let scope = ExecutionScope::standalone(root);
        let store = &self.inner.reads();
        let missing = || Error::run_not_found(&scope, root);
        let run_query = RunQuery::new(&scope);
        let runs = store.runs(&run_query).await?;
        let original = runs
            .iter()
            .find(|r| r.run_id == *root)
            .ok_or_else(missing)?;
        if runs.len() > 2
            || runs.iter().any(|run| {
                run.agent != *request.agent()
                    || run.requested_by.as_ref() != Some(request.requested_by())
                    || run.scope != scope
                    || run.request.team.is_some()
                    || run.request.subagent_parent.is_some()
                    || run.request.dispatch_id.is_some()
                    || run.request.client_tools.is_some()
                    || (run.run_id != *root && run.continues.as_ref() != Some(root))
            })
        {
            return Err(missing());
        }
        let latest = runs
            .iter()
            .find(|r| r.continues.as_ref() == Some(root))
            .unwrap_or(original);
        let id = request.tool_call_id();
        let call_query = ToolCallQuery::new(&scope).ids([&id]);
        let calls = store.tool_calls(&call_query).await?;
        let mut state = ToolInvocationSnapshot::new(latest);
        if let Some(call) = calls.first() {
            // A worker can prepare and dispatch between the two reads.
            // Read the view again instead of mistaking that for deletion.
            let Some(snapshot) = original.agent_snapshot.as_ref() else {
                return Ok(None);
            };
            if calls.len() != 1
                || call.scope != scope
                || call.tool_call_id != id
                || call.run_id != *root
                || call.name != request.tool()
                || call.arguments != request.arguments()
                || call.has_destination() && !call.matches_destination(snapshot)
                || !matches_binding(snapshot, request, call.runs_on)
            {
                return Err(missing());
            }
            self.read_invocation_decision(request, by, &mut state)
                .await?;
            let (effect, set) = snapshot.tool_declaration(&call.name, call.runs_on);
            state.allowed_by = call.allowed_by;
            state.grant_id = call.grant_id;
            state.call = Some(TaskToolOutcome {
                origin: CallOrigin::direct(&scope, request.agent()),
                run_id: root.clone(),
                tool_call_id: id.clone(),
                tool: call.name.clone(),
                effect,
                toolset: set.map(str::to_owned),
                status: call.status,
                reason: crate::team::reason_for(store, call).await?,
            });
            if latest.status == RunStatus::Succeeded
                && latest.cancel_requested_at.is_none()
                && call.status == ToolCallStatus::Succeeded
            {
                let Some(verified) =
                    crate::handle::invocation_result(store, original, request, by).await?
                else {
                    return Ok(None);
                };
                if !state.authorized(&verified, by)
                    || verified.reference.result_run_id.as_ref() != Some(&latest.run_id)
                    || verified.arguments != request.arguments()
                    || verified.call.tool != request.tool()
                    || !call.matches_destination(snapshot)
                {
                    return Ok(None);
                }
                state.approved_by = verified.approved_by;
                state.result = Some(verified.content);
            }
        }
        // Compare in reverse order. Starting or finishing a continuation
        // advances the run set. Answers and expiry also move the call itself.
        if calls != store.tool_calls(&call_query).await?
            || !same_runs(&runs, &store.runs(&run_query).await?)
        {
            return Ok(None);
        }
        Ok(Some(state))
    }

    async fn read_invocation_decision(
        &self,
        request: &ToolInvocation,
        by: &Author,
        state: &mut ToolInvocationSnapshot,
    ) -> Result<()> {
        let scope = &state.run.scope;
        let store = &self.inner.reads();
        let questions = store
            .questions(&QuestionQuery::new(scope).tool_call(request.tool_call_id()))
            .await?;
        if questions.len() > 1 {
            return Err(Error::run_not_found(scope, request.root_id()));
        }
        for q in questions {
            let pending = q.to_pending();
            if q.scope != *scope
                || pending.run_id != *request.root_id()
                || pending.agent != *request.agent()
                || !pending.gates_call
                || pending.tool_call_id != Some(request.tool_call_id())
                || pending.tool.as_deref() != Some(request.tool())
                || pending.arguments.as_deref() != Some(request.arguments())
                || pending.requested_by.as_ref() != Some(request.requested_by())
                || pending.account.as_deref() != request.account()
                || pending.account_owner.as_ref() != request.account_owner()
                || pending.target.as_ref() != request.expected_target()
                || q.answered_by.as_ref().is_some_and(|author| author != by)
                || !pending.default_may_answer(by)
                || !self.inner.questions.may_view_question(&pending, by).await
            {
                return Err(Error::run_not_found(scope, request.root_id()));
            }
            state.answered_by = q.answered_by;
            state.answered_at = q.answered_at;
            let now = store.now().await?;
            if q.status == QuestionStatus::Pending
                && q.expires_at.is_none_or(|end| end > now)
                && request.deadline().is_none_or(|end| end > now)
            {
                state.question = Some(pending);
            }
        }
        Ok(())
    }
}

fn matches_binding(
    snapshot: &stonetread_core::AgentSnapshot,
    request: &ToolInvocation,
    runs_on: stonetread_core::RunsOn,
) -> bool {
    use stonetread_core::RunsOn;
    if snapshot.key != *request.agent()
        || request
            .expected_binding()
            .is_some_and(|expected| snapshot.definition_revision.as_deref() != Some(expected))
    {
        return false;
    }
    if !snapshot.matches_destination(
        request.tool(),
        runs_on,
        request.account(),
        request.account_owner(),
        request.expected_target(),
    ) {
        return false;
    }
    match runs_on {
        RunsOn::Client => false,
        RunsOn::Server => snapshot.tools.iter().any(|t| t.name == request.tool()),
        RunsOn::Toolset => {
            let (_, set) = snapshot.tool_declaration(request.tool(), runs_on);
            snapshot
                .toolsets
                .iter()
                .any(|s| Some(s.name.as_str()) == set && !s.stale && !s.unavailable)
        }
    }
}

impl ToolInvocationSnapshot {
    fn authorized(&self, verified: &crate::VerifiedToolResult, by: &Author) -> bool {
        if verified.allowed_by != self.allowed_by {
            return false;
        }
        match self.allowed_by {
            Some(AllowedBy::Approval) => {
                self.answered_by.as_ref() == Some(by) && verified.approved_by.as_ref() == Some(by)
            }
            Some(AllowedBy::Grant) => {
                self.grant_id.is_some() && verified.approved_by.as_ref() == Some(by)
            }
            Some(AllowedBy::Gate) => verified.approved_by.is_none(),
            None => false,
        }
    }

    fn new(latest: &stonetread_core::RunRecord) -> Self {
        Self {
            run: latest.run_ref(),
            status: latest.status,
            call: None,
            allowed_by: None,
            grant_id: None,
            answered_by: None,
            answered_at: None,
            approved_by: None,
            question: None,
            result: None,
        }
    }
}

/// Commit the single call before checking it. A takeover of any later point
/// can only finish this call, never synthesize a second one.
pub(crate) async fn drive(
    live: &mut Live,
    request: Arc<ToolInvocation>,
) -> Result<RunStatus, Exit> {
    let id = request.tool_call_id();
    let scope = &live.owned.record.scope;
    let query = ToolCallQuery::new(scope).ids([&id]);
    let recorded = read(|| live.store().tool_calls(&query)).await?;
    if !recorded.is_empty() || live.owned.record.continues.is_some() {
        let carried = Box::pin(tools::carry_on(live)).await?;
        return Ok(end(carried.outcome));
    }
    may_start(live)?;
    let name = request.tool().to_owned();
    let (runs_on, toolset) = live.table.runs_on(&name);
    let arguments = request.arguments().to_owned();
    let mut shown = ToolCall::new(&id, &name, &arguments).runs_on(runs_on);
    shown.toolset.clone_from(&toolset);
    let message = Message::assistant("")
        .author(live.author.clone())
        .visible(false)
        .in_context(false)
        .tool_calls([shown]);
    live.owned
        .port
        .commit_step(StepWrite {
            messages: vec![message],
            tool_calls: vec![NewToolCall {
                tool_call_id: id.clone(),
                name: name.clone(),
                arguments: arguments.clone(),
                runs_on,
            }],
            events: Vec::new(),
            model_call: None,
        })
        .await?;
    let call = StoredCall {
        message_seq: u64::MAX,
        key: id,
        name,
        arguments,
        runs_on,
        toolset,
    };
    Ok(end(tools::run_step(live, vec![call]).await?))
}

fn end(outcome: StepOutcome) -> RunStatus {
    match outcome {
        StepOutcome::Interrupted => RunStatus::Interrupted,
        StepOutcome::Next | StepOutcome::Waits => RunStatus::Succeeded,
    }
}

/// An unavailable resolver on takeover cannot turn a sent operation into
/// a pre-dispatch error. The supervisor commits this alongside its failure.
pub(crate) async fn failed_closings(
    inner: &crate::engine::Inner,
    record: &stonetread_core::RunRecord,
) -> Result<Vec<(stonetread_core::ToolCallUpdate, stonetread_core::RunEvent)>> {
    use crate::ToolOutcomeReason as Why;
    use stonetread_core::{MessageId, RunEvent, ToolCallStatus as Status, ToolCallUpdate};
    let query = ToolCallQuery::new(&record.scope).statuses([
        Status::Pending,
        Status::Approved,
        Status::Running,
    ]);
    let calls = crate::lease::within_store_deadline(
        inner.settings.worker.store_write_timeout,
        inner.store.tool_calls(&query),
    )
    .await?;
    let mut out = Vec::new();
    for call in calls {
        let (status, reason, text) = if call.started_at.is_some() || call.status == Status::Running
        {
            (
                Status::Unknown,
                Why::ResultUnknown,
                crate::sentences::RESULT_UNKNOWN,
            )
        } else {
            (
                Status::Failed,
                Why::RecheckFailed,
                "The fixed tool request could not be revalidated.",
            )
        };
        let message = Message::tool(&call.tool_call_id, text)
            .id(MessageId::for_server())
            .author(crate::plans::run_author(record))
            .metadata(Why::METADATA, reason.as_str());
        let event = RunEvent::ToolResult {
            message: message.id.clone(),
            call: call.tool_call_id.clone(),
            content: text.to_owned(),
            allowed_by: None,
            approved_by: None,
        };
        out.push((
            ToolCallUpdate {
                tool_call_id: call.tool_call_id,
                expect: vec![call.status],
                status,
                account: None,
                account_owner: None,
                target: None,
                error: None,
                result: Some(message),
                allowed_by: None,
            },
            event,
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::consistent;
    #[tokio::test]
    async fn persistent_contention_returns_a_retryable_read_error_after_three_views() {
        let mut reads = 0;
        let result = consistent(|| {
            reads += 1;
            std::future::ready(Ok(None::<()>))
        })
        .await;
        assert_eq!(reads, 3);
        assert_eq!(
            result
                .expect_err("inconsistent views cannot produce outcomes")
                .code(),
            stonetread_core::ErrorCode::StoreFailed
        );
    }
}
