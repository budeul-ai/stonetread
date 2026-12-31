//! Resolve loss of a server reply by recording what the application has
//! independently observed. No path here invokes a tool or answers its retry.
use super::{Engine, TaskHandle, TaskToolOutcome, ToolOutcomeReason};
use crate::body::StoreReads;
use stonetread_core::{
    Author, ErrorCode, ExecutionScope, MessageQuery, PendingQuestion, QuestionId, QuestionKind,
    QuestionQuery, QuestionRecord, QuestionStatus, Result, Role, RunId, RunRecord, RunRef,
    StoredMessage, TeamLink, ToolCallId, ToolCallQuery, ToolCallRecord, ToolCallStatus, ToolTarget,
    store::{RetryTarget, ToolObservation, VerifiedToolObservation},
};

/// Identities verified by the host for a single retry or observation.
///
/// Pass `&Author` directly for the requester's own approval. Use
/// [`Self::delegated`] only after checking both actors and the current
/// connection. For either form, use [`Self::target`] when the host configured
/// a fixed destination. This does not grant access to the conversation or tool.
#[derive(Clone, Copy)]
pub struct RetryAccess<'a> {
    requester: &'a Author,
    connection: Option<(&'a Author, &'a str)>,
    target: Option<&'a ToolTarget>,
}

impl<'a> From<&'a Author> for RetryAccess<'a> {
    fn from(requester: &'a Author) -> Self {
        Self {
            requester,
            connection: None,
            target: None,
        }
    }
}

impl<'a> RetryAccess<'a> {
    /// Confirm a toolset call approved once by the owner of this connection.
    /// Resolve these identities from current host policy, never from model
    /// input, a browser request body or the pending question alone.
    #[must_use]
    pub fn delegated(requester: &'a Author, owner: &'a Author, connection_id: &'a str) -> Self {
        Self {
            requester,
            connection: Some((owner, connection_id)),
            target: None,
        }
    }

    /// Pin the current fixed destination for a host read. Supply this on each
    /// read and commit of a targeted call, including a self-approved one.
    /// Omitting it permits only calls without a fixed destination.
    #[must_use]
    pub fn target(mut self, target: &'a ToolTarget) -> Self {
        self.target = Some(target);
        self
    }

    fn matches(self, target: &RetryTarget) -> bool {
        if target.approval.requested_by.as_ref() != Some(self.requester)
            || target.approval.target.as_ref() != self.target
        {
            return false;
        }
        match self.connection {
            None => &target.approved_by == self.requester,
            Some((owner, id)) => {
                owner == &target.approved_by
                    && owner.validate().is_ok()
                    && target.approval.account_owner.as_ref() == Some(owner)
                    && target.approval.toolset.is_some()
                    && !id.trim().is_empty()
                    && target.approval.account.as_deref() == Some(id)
            }
        }
    }
}

struct Attempt {
    target: RetryTarget,
    call: ToolCallRecord,
    question: QuestionRecord,
}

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

impl Attempt {
    async fn load(
        store: &StoreReads,
        scope: &ExecutionScope,
        id: &ToolCallId,
    ) -> Result<Option<Self>> {
        let mut calls = store
            .tool_calls(&ToolCallQuery::new(scope).ids([id]))
            .await?;
        if calls.len() != 1 {
            return Ok(None);
        }
        let Some(call) = calls
            .pop()
            .filter(|c| c.scope == *scope && c.tool_call_id == *id)
        else {
            return Ok(None);
        };
        let questions = store
            .questions(
                &QuestionQuery::new(scope)
                    .tool_call(id)
                    .ids([QuestionId::for_call(id), QuestionId::retry_of(id)]),
            )
            .await?;
        if questions.len() != 2 {
            return Ok(None);
        }
        let Some(approval) = questions.iter().find(|q| q.kind == QuestionKind::Approval) else {
            return Ok(None);
        };
        let Some(retry) = questions.iter().find(|q| q.kind == QuestionKind::Retry) else {
            return Ok(None);
        };
        let Some(origin) = store.run(&RunRef::new(scope, &call.run_id)).await? else {
            return Ok(None);
        };
        let Some(asking) = store.run(&RunRef::new(scope, &retry.run_id)).await? else {
            return Ok(None);
        };
        let Some(target) = RetryTarget::from_records(&origin, &asking, approval, retry, &call)
        else {
            return Ok(None);
        };
        let Some(source) = message(store, scope, call.message_seq, Role::Assistant).await? else {
            return Ok(None);
        };
        if !crate::handle::matches_call(&source, &call) || origin.request.team.is_none() {
            return Ok(None);
        }
        Ok(Some(Self {
            target,
            call,
            question: retry.clone(),
        }))
    }

    async fn observed(self, store: &StoreReads) -> Result<Option<VerifiedToolObservation>> {
        if self.question.status != QuestionStatus::Cancelled {
            return Ok(None);
        }
        let Some(seq) = self.call.result_seq else {
            return Ok(None);
        };
        let Some(row) = message(store, &self.call.scope, seq, Role::Tool).await? else {
            return Ok(None);
        };
        Ok(VerifiedToolObservation::from_message(
            self.target,
            &self.call,
            &row,
        ))
    }
}

/// The same instance can be assigned another task. Its private journal is
/// shared, the host's observation and the corresponding call arguments are not.
pub(crate) async fn may_read_observation(
    live: &crate::run_loop::Live,
    call: &ToolCallRecord,
    row: &StoredMessage,
) -> Result<bool> {
    let run = &live.owned.record;
    if !live.approval.ask || run.request.team.is_none() || call.scope != run.scope {
        return Ok(false);
    }
    let Some(attempt) = Attempt::load(live.store(), &run.scope, &call.tool_call_id).await? else {
        return Ok(false);
    };
    let target = attempt.target;
    if target.retry.origin != live.approval.origin
        || run.requested_by != target.approval.requested_by
        || target.retry.agent != run.agent
        || call != &attempt.call
    {
        return Ok(false);
    }
    // Read access is distinct from an offer to send the same change again.
    // A host can remove the write action after a lost reply while retaining
    // its read-only tools on the original account.
    if let Some(name) = &target.retry.toolset
        && !live.snapshot.toolsets.iter().any(|s| {
            s.name == *name
                && !s.unavailable
                && !s.stale
                && s.account == call.account
                && s.target == call.target
                && s.owner_id.as_deref() == target.retry.account_owner.as_ref().map(Author::id)
        })
    {
        return Ok(false);
    }
    if !call.matches_destination(&live.snapshot) {
        return Ok(false);
    }
    let Some(found) = VerifiedToolObservation::from_message(target, call, row) else {
        return Ok(false);
    };
    // A host may verify a call without granting the requester access to
    // the owner's questions. Hide both the arguments and the observation
    // from this model unless the requester may read both cards too.
    let Some(requester) = &run.requested_by else {
        return Ok(false);
    };
    let visibility = &live.parts.visibility;
    Ok(visibility.allows_target(&found.target).await
        && (requester == &found.target.approved_by
            || (visibility.allows(&found.target.approval, requester).await
                && visibility.allows(&found.target.retry, requester).await)))
}

// A stopped retry must still cancel its task. Only a reserved message tied to
// this exact approval, start and closed retry can select the original carrier.
pub(super) async fn observed_at(
    store: &StoreReads,
    asking: &RunRecord,
    q: &QuestionRecord,
) -> Result<Option<time::UtcDateTime>> {
    let Some(id) = &q.tool_call_id else {
        return Ok(None);
    };
    let Some(attempt) = Attempt::load(store, &asking.scope, id).await? else {
        return Ok(None);
    };
    if attempt.question != *q || q.run_id != asking.run_id {
        return Ok(None);
    }
    let end = attempt.call.finished_at;
    Ok(attempt.observed(store).await?.and(end))
}

impl TaskHandle {
    async fn attempt(&self, access: RetryAccess<'_>, id: &ToolCallId) -> Result<Option<Attempt>> {
        self.inner.open()?;
        id.validate()?;
        let by = access.requester;
        let team = self.outcome_team(by).await?;
        let view = &team.job(&self.id)?.view;
        let link = TeamLink {
            thread: self.thread.clone(),
            root: view.root_id.clone(),
            task: self.id.clone(),
            instance: view.instance_id.clone(),
        };
        let store = &self.inner.store;
        self.inner.ensure_not_closed(&self.thread).await?;
        let Some(journal) = store
            .task_journal(&self.thread, &self.id, by)
            .await?
            .filter(|j| j.instance_id == link.instance)
        else {
            return Ok(None);
        };
        let scope = ExecutionScope::standalone(&RunId::from(&link.instance));
        let reads = StoreReads::new(store.clone());
        let Some(attempt) = Attempt::load(&reads, &scope, id).await? else {
            return Ok(None);
        };
        let target = &attempt.target;
        if !access.matches(target)
            || (&target.approved_by != by
                && (!self.inner.delegated_approvals || !store.supports_delegated_approvals()))
            || target.retry.origin != team.call_origin(&self.thread, &self.id)?
            || !journal.run_ids.contains(&target.run.run_id)
            || !journal.run_ids.contains(&target.retry.run_id)
            || !self.inner.questions.allows_target(target).await
        {
            return Ok(None);
        }
        self.inner.ensure_not_closed(&self.thread).await?;
        Ok(Some(attempt))
    }

    /// Inspect a pending retry before reading an external system. Authenticate
    /// the original requester and check current access first. This is limited
    /// to a single owner-approved attempt on this exact task. For a
    /// different connection owner, supply [`RetryAccess::delegated`].
    pub async fn retry_target<'a>(
        &self,
        by: impl Into<RetryAccess<'a>>,
        expected: &PendingQuestion,
    ) -> Result<Option<RetryTarget>> {
        let Some(id) = &expected.tool_call_id else {
            return Ok(None);
        };
        let Some(a) = self.attempt(by.into(), id).await? else {
            return Ok(None);
        };
        if &a.target.retry != expected
            || a.question.status != QuestionStatus::Pending
            || a.call.result_seq.is_some()
            || a.call.finished_at.is_some()
            || !self.inner.delegated_approvals
        {
            return Ok(None);
        }
        let now = self.inner.store.now().await?;
        if a.question.expires_at.is_some_and(|at| at <= now) {
            return Ok(None);
        }
        match super::check_task_question(&self.inner, &a.question).await {
            Ok(()) => Ok(self
                .inner
                .questions
                .allows_target(&a.target)
                .await
                .then_some(a.target)),
            Err(e) if e.code() == ErrorCode::QuestionNotPending => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Record a host-verified current state without sending the action again.
    /// The host checks the original resource, arguments, account and current
    /// permissions immediately before calling this method. Never accept
    /// observations from model responses or untrusted client input.
    ///
    /// An exact replay returns true. No user decision or grant is created.
    /// The original tool outcome remains unknown, with the observation
    /// separately available through [`Self::tool_observation`].
    pub async fn reconcile_retry<'a>(
        &self,
        by: impl Into<RetryAccess<'a>>,
        target: &RetryTarget,
        observation: &ToolObservation,
    ) -> Result<bool> {
        let Some(id) = target.retry.tool_call_id.as_ref() else {
            return Ok(false);
        };
        let Some(attempt) = self.attempt(by.into(), id).await? else {
            return Ok(false);
        };
        if attempt.target != *target
            || !self.inner.delegated_approvals
            || !self.inner.store.supports_delegated_approvals()
        {
            return Ok(false);
        }
        let run = RunRef::new(&target.run.scope, &target.retry.run_id);
        let engine = Engine {
            inner: self.inner.clone(),
        };
        if !engine
            .prepare_task_closure(&run, &target.retry, QuestionKind::Retry)
            .await?
            || !self.inner.questions.allows_target(target).await
        {
            return Ok(false);
        }
        let plan = |m: &stonetread_core::ThreadMoment| self.inner.translator.news(m);
        let (applied, carrier) = self
            .inner
            .store
            .reconcile_retry(
                target,
                observation,
                self.inner.settings.limits.client_tool_timeout,
                &plan,
            )
            .await?;
        if let Some(next) = carrier {
            crate::queue::start_continued(&self.inner, vec![next]).await;
        }
        Ok(applied)
    }

    /// Resolve the private host observation for this exact task and outcome.
    /// A normal response, declined retry or missing source yields None.
    /// Recheck current access and use the same pair of identities for a
    /// delegated call. The returned approval and arguments stay private.
    pub async fn tool_observation<'a>(
        &self,
        by: impl Into<RetryAccess<'a>>,
        outcome: &TaskToolOutcome,
    ) -> Result<Option<VerifiedToolObservation>> {
        if outcome.status != ToolCallStatus::Unknown
            || outcome.reason != Some(ToolOutcomeReason::ResultUnknown)
            || outcome.origin.task.as_deref() != Some(self.id.as_str())
        {
            return Ok(None);
        }
        let Some(a) = self.attempt(by.into(), &outcome.tool_call_id).await? else {
            return Ok(None);
        };
        let store = &self.inner.store;
        let Some(run) = store.run(&a.target.run).await? else {
            return Ok(None);
        };
        let (effect, set) = run
            .agent_snapshot
            .as_ref()
            .map_or_default(|s| s.tool_declaration(&a.call.name, a.call.runs_on));
        if a.call.run_id != outcome.run_id
            || a.target.retry.origin != outcome.origin
            || a.call.name != outcome.tool
            || effect != outcome.effect
            || set != outcome.toolset.as_deref()
        {
            return Ok(None);
        }
        let verified = a.observed(&StoreReads::new(store.clone())).await?;
        self.inner.ensure_not_closed(&self.thread).await?;
        if let Some(found) = &verified
            && !self.inner.questions.allows_target(&found.target).await
        {
            return Ok(None);
        }
        Ok(verified)
    }
}
