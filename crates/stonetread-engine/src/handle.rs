//! `RunHandle`, and building a `RunResult` and a `FinishedRun` from the store (api.md "메시지,
//! run, 구독"; runtime.md "연결과 따로 산다").

use std::fmt;
use std::sync::Arc;

use crate::body::StoreReads;
use stonetread_core::{
    Error, ExecutionScope, FinishedRun, Message, MessageQuery, Outcome, QuestionKind,
    QuestionQuery, QuestionRecord, QuestionStatus, Result, RunId, RunRecord, RunRef, RunResult,
    RunStatus, RunsOn, ToolCall, ToolCallQuery, ToolCallRecord, ToolCallStatus, split_toolset_tool,
};

use crate::engine::Inner;
use crate::plans::failed_without_error;
use crate::wait::Waiter;
mod progress;
pub use progress::RunProgress;
mod results;
pub use results::{RunToolOutcome, ToolDispatch, ToolResultRef, VerifiedToolResult};
pub(crate) use results::{
    invocation_result, matches_call, ordered, read_batch, task_dispatch, task_result,
};

/// A run identity bound to an engine. Dropping it never stops work.
/// A reattached handle checks the exact identity when it is used.
#[derive(Clone)]
pub struct RunHandle {
    /// The named conversation or independent operation that contains the run.
    pub scope: ExecutionScope,
    /// The run.
    pub run_id: RunId,
    /// The observed status at submission or during progress lookup. A handle
    /// reattached by identity has no snapshot. Use [`Self::current_status`]
    /// for the exact run's current stored status.
    pub status: Option<RunStatus>,
    pub(crate) admitted_input: Option<Box<stonetread_core::TaskSource>>,
    inner: Arc<Inner>,
}

impl fmt::Debug for RunHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunHandle")
            .field("scope", &self.scope)
            .field("run_id", &self.run_id)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl RunHandle {
    pub(crate) fn attach(inner: &Arc<Inner>, run: &RunRef) -> Self {
        Self {
            scope: run.scope.clone(),
            run_id: run.run_id.clone(),
            status: None,
            admitted_input: None,
            inner: inner.clone(),
        }
    }

    pub(crate) fn new(inner: &Arc<Inner>, record: &RunRecord) -> Self {
        Self {
            scope: record.scope.clone(),
            run_id: record.run_id.clone(),
            status: Some(record.status),
            admitted_input: None,
            inner: inner.clone(),
        }
    }

    /// A newly stored, public user input in a named conversation, when
    /// `run` stored exactly one message and its explicit author matches the requester.
    /// Replays, absorbed requests, standalone runs and reconstructed handles
    /// return `None`. Absence alone does not identify a replay. This observation
    /// grants no permissions and a queued run may still absorb later inputs.
    #[must_use]
    pub fn admitted_input(&self) -> Option<&stonetread_core::TaskSource> {
        self.admitted_input.as_deref()
    }

    pub(crate) fn engine(&self) -> crate::Engine {
        crate::Engine {
            inner: self.inner.clone(),
        }
    }

    /// Stop this run and close its open questions and waiting calls. A merged
    /// handle stops the run it merged into, including its continuations.
    pub async fn cancel(&self) -> Result<()> {
        let run = self.run_ref();
        crate::visibility::read_run(&self.inner.reads(), &run).await?;
        self.engine().cancel(&run).await
    }

    /// Answer only questions asked by this exact run. An answer to a
    /// subagent may return its waiting parent. Authenticate the caller first.
    pub async fn answer(
        &self,
        answers: impl IntoIterator<Item = stonetread_core::Answer>,
        by: &stonetread_core::Author,
    ) -> Result<Self> {
        self.engine()
            .answer_run(&self.run_ref(), answers.into_iter().collect(), by)
            .await
    }

    /// Answer this exact run once per request key. Retry on the original
    /// handle with the same request key, answers and authenticated caller.
    /// Conversation runs share their thread's keys. Independent continuations
    /// share keys only with their own standalone root.
    pub async fn answer_once(
        &self,
        request_id: &str,
        answers: impl IntoIterator<Item = stonetread_core::Answer>,
        by: &stonetread_core::Author,
    ) -> Result<()> {
        self.engine()
            .answer_run_once(
                &self.run_ref(),
                request_id,
                answers.into_iter().collect(),
                by,
            )
            .await
    }

    /// Withdraw this run's unstarted approval when host policy changes.
    /// Use the original server-side question after checking host authority.
    /// Returns true for an exact withdrawal or replay. A decision that won
    /// the race still requires a fresh access check at tool dispatch.
    pub async fn withdraw_approval(
        &self,
        expected: &stonetread_core::PendingQuestion,
    ) -> Result<bool> {
        let run = self.run_ref();
        crate::visibility::read_run(&self.inner.reads(), &run).await?;
        self.engine().withdraw_approval(&run, expected).await
    }

    /// Read the plan that owns this conversation run, including a blocking continuation.
    pub async fn dispatch(&self) -> Result<Option<crate::DispatchHandle>> {
        let row = crate::visibility::read_run(&self.inner.reads(), &self.run_ref()).await?;
        let Some(thread) = self.conversation_id() else {
            return Ok(None);
        };
        let Some(id) = row.request.dispatch_id else {
            return Ok(None);
        };
        self.engine().dispatch_handle(thread, id).await.map(Some)
    }

    /// Stored messages of a standalone root with their sequence numbers.
    /// For conversations use the thread's history. Private host invocations
    /// require an authenticated invocation lookup instead.
    pub async fn messages(&self) -> Result<Vec<stonetread_core::StoredMessage>> {
        let store = &self.inner.reads();
        let run = &self.run_ref();
        run.scope.validate()?;
        run.run_id.validate()?;
        // No authenticated viewer accompanies this API. Keep both the source
        // and the continuation of a host invocation behind its owner view.
        if run
            .scope
            .standalone_root()
            .is_some_and(stonetread_core::ToolInvocation::is_root)
        {
            return Err(Error::run_not_found(&run.scope, &run.run_id));
        }
        if run.scope.standalone_root() != Some(&run.run_id) {
            return Err(Error::invalid_argument(
                "`RunHandle::messages` reads a standalone run's own messages; a conversation's are read with `stored_messages`",
            ));
        }
        let record = crate::visibility::load_record(store, run)
            .await?
            .ok_or_else(|| Error::run_not_found(&run.scope, &run.run_id))?;
        let messages = store
            .messages(&MessageQuery::new(run.scope.clone()))
            .await?;
        store.ensure_visible(&record).await?;
        Ok(messages)
    }

    /// The conversation ID, or `None` for an independent execution.
    #[must_use]
    pub fn conversation_id(&self) -> Option<&stonetread_core::ThreadId> {
        self.scope.conversation_id()
    }

    /// The root run of the independent operation, if any.
    #[must_use]
    pub fn standalone_root(&self) -> Option<&RunId> {
        self.scope.standalone_root()
    }

    /// The run, by its thread and id.
    #[must_use]
    pub fn run_ref(&self) -> RunRef {
        RunRef {
            scope: self.scope.clone(),
            run_id: self.run_id.clone(),
        }
    }

    /// Continuations and dispatch membership in this handle's scope.
    pub async fn relations(&self) -> Result<crate::RunRelations> {
        self.scope.validate()?;
        self.run_id.validate()?;
        let links = crate::RunRelations::load(self.inner.store.as_ref(), &self.scope).await?;
        links.require(&self.run_id)?;
        Ok(links)
    }

    /// The run's status as the store has it now: `Merged` for a run another took (`wait`
    /// follows it), `RUN_NOT_FOUND` when its thread was purged. A read: it works after the engine
    /// shut down.
    pub async fn current_status(&self) -> Result<RunStatus> {
        Ok(
            crate::visibility::read_run(&self.inner.reads(), &self.run_ref())
                .await?
                .status,
        )
    }

    /// Waits for the run to end and returns its result. A merged run is followed to the run
    /// that merged it, and that run's result is returned (runtime.md "합쳐진 run의 handle이면
    /// 합친 run이 끝나기를 기다린다"). A run whose every open wait is for its sub-agents is
    /// followed to the run that carries it on once they are done (subagents.md "세워 두기"); a
    /// run that also waits for the caller (a client tool, an approval, an input) is its own
    /// result at once. A delegated approval also returns an interruption to
    /// this trusted server API. Use the viewer-specific question list before
    /// sending its contents to a user. Does not wait for observers. The run may finish on another process:
    /// besides this engine's own notice, the store is read again from every write cycle up to
    /// every second.
    ///
    /// Host-selected invocations disclose only the outcome and usage here.
    /// An interruption has an empty question list. Read private data using
    /// `tool_invocation` and the authenticated account owner or requester.
    pub async fn wait(&self) -> Result<RunResult> {
        let mut waiter = Waiter::runs(&self.inner);
        let mut current = self.run_ref();
        loop {
            waiter.begin();
            match waiter.read(observe(&self.inner, &current)).await? {
                Some(Read::Done(result)) => return Ok(result),
                Some(Read::Next(run_id)) => current.run_id = run_id,
                Some(Read::Unfinished) | None => waiter.pause().await?,
            }
        }
    }
}

async fn observe(inner: &Inner, current: &RunRef) -> Result<Read> {
    let store = &inner.reads();
    let record = crate::visibility::load_record(store, current)
        .await?
        .ok_or_else(|| Error::run_not_found(&current.scope, &current.run_id))?;
    let state = follow(store, &record, inner.delegated_approvals).await?;
    store.ensure_visible(&record).await?;
    Ok(state)
}

async fn follow(store: &StoreReads, record: &RunRecord, delegated_approvals: bool) -> Result<Read> {
    if crate::invocation::private_scope(&record.scope) {
        // A handle can be reopened with just a run ID. Never assemble a
        // private question, call, result or free-form error for this reader.
        return Ok(if record.status.is_finished() {
            Read::Done(RunResult {
                outcome: invocation_outcome(record),
                usage: record.totals.map_or_default(|totals| totals.usage),
                messages: Vec::new(),
                client_tool_calls: Vec::new(),
                pending_questions: Vec::new(),
            })
        } else {
            Read::Unfinished
        });
    }
    if record.status == RunStatus::Merged
        && let Some(into) = record.merged_into.clone()
    {
        return Ok(Read::Next(into));
    }
    if !record.status.is_finished() {
        // The same requester may send another message while an
        // earlier delegation is waiting for their answer. Never
        // disclose that earlier request's messages or usage.
        if record.status == RunStatus::Queued
            && record.requested_by.is_some()
            && record.request.team.is_none()
            && record.request.subagent_parent.is_none()
            && delegated_approvals
            && let Some(result) = queued_interrupt(store, record).await?
        {
            return Ok(Read::Done(result));
        }
        return Ok(Read::Unfinished);
    }
    // Use the same question snapshot for the follow decision and result.
    // A second query could see an answer that arrived between the two.
    let questions = store
        .questions(
            &QuestionQuery::new(&record.scope)
                .run(&record.run_id)
                .agent(record.agent.clone()),
        )
        .await?;
    let action = carried_on_by(store, record, &questions).await?;
    match action {
        Followed::Next(run_id) => return Ok(Read::Next(run_id)),
        Followed::Wait => return Ok(Read::Unfinished),
        _ => {}
    }
    let mut result = run_result(store, record, questions).await?;
    match action {
        Followed::Stopped => result.outcome = Outcome::Cancelled,
        Followed::Interrupted(asks) => {
            result.pending_questions.extend(asks.iter().cloned());
            result.outcome = Outcome::Interrupted(asks);
        }
        _ => {}
    }
    Ok(Read::Done(result))
}

/// What one look of `wait` found.
enum Read {
    /// The result to return.
    Done(RunResult),
    /// Not finished yet, or waiting for its sub-agents.
    Unfinished,
    /// Follow this run.
    Next(RunId),
}

/// The result of a finished run, as the store has it. A parked `delegate_task` call's question is
/// the engine's to close, not something the application answers: it is not listed.
async fn run_result(
    store: &StoreReads,
    record: &RunRecord,
    mut pending: Vec<QuestionRecord>,
) -> Result<RunResult> {
    pending.retain(|question| {
        question.status == QuestionStatus::Pending && question.kind != QuestionKind::Subagent
    });
    let messages = run_messages(store, record).await?;
    let calls = store
        .tool_calls(
            &ToolCallQuery::new(&record.scope)
                .run(record.run_id.clone())
                .statuses([ToolCallStatus::AwaitingClient]),
        )
        .await?;
    Ok(RunResult {
        outcome: outcome(record, &pending),
        messages,
        usage: record.totals.map_or_default(|totals| totals.usage),
        client_tool_calls: calls.iter().map(tool_call).collect(),
        pending_questions: pending.iter().map(QuestionRecord::to_pending).collect(),
    })
}

/// What `wait` does at a finished run.
enum Followed {
    /// It is the result.
    Result,
    /// Its sub-agents were stopped and nothing carries it on: its result, as stopped.
    Stopped,
    /// It waits for sub-agents only: wait.
    Wait,
    /// A child needs a person's input.
    Interrupted(Vec<stonetread_core::PendingQuestion>),
    /// Its waits are closed: this run carries it on.
    Next(RunId),
}

/// For a run that ended after parking `delegate_task` calls (`succeeded`, or `interrupted` when its
/// step also asked a person): its own result while it waits for the caller too (a client tool,
/// an approval, an input), else wait while a sub-agent works, then the run that carries it on.
/// Any other run is its own result.
async fn carried_on_by(
    store: &StoreReads,
    record: &RunRecord,
    questions: &[QuestionRecord],
) -> Result<Followed> {
    if !matches!(record.status, RunStatus::Succeeded | RunStatus::Interrupted) {
        return Ok(Followed::Result);
    }
    let delegated: Vec<&QuestionRecord> = questions
        .iter()
        .filter(|question| question.kind == QuestionKind::Subagent)
        .collect();
    if delegated.is_empty() {
        return Ok(Followed::Result);
    }
    // The caller has something to do first: its result says what.
    if questions.iter().any(|question| {
        question.status == QuestionStatus::Pending
            && question.blocking
            && question.kind != QuestionKind::Subagent
    }) {
        return Ok(Followed::Result);
    }
    if delegated
        .iter()
        .any(|question| question.status == QuestionStatus::Pending)
    {
        if let Some(snapshot) = &record.agent_snapshot
            && snapshot
                .subagents
                .iter()
                .any(|target| !target.refuse_questions)
            && let Some(asks) = child_questions(store, &record.scope, delegated).await?
        {
            return Ok(Followed::Interrupted(asks));
        }
        return Ok(Followed::Wait);
    }
    // The first run made to continue it: the one that read the results (C1).
    let carrier = store
        .first_continuation(&record.scope, &record.agent, &record.run_id)
        .await?;
    Ok(match carrier {
        Some(id) => Followed::Next(id),
        // A stop (or an archive) closed the questions and nothing carries the run on.
        None if delegated
            .iter()
            .any(|question| question.status == QuestionStatus::Cancelled) =>
        {
            Followed::Stopped
        }
        None => Followed::Result,
    })
}

/// A queued run has not produced any messages of its own. Only forward
/// questions blocking the same agent and the same authenticated requester.
async fn queued_interrupt(store: &StoreReads, record: &RunRecord) -> Result<Option<RunResult>> {
    let query = QuestionQuery::new(&record.scope)
        .agent(record.agent.clone())
        .kind(QuestionKind::Subagent)
        .status(QuestionStatus::Pending);
    let questions = store.questions(&query).await?;
    let parked = questions
        .iter()
        .filter(|q| q.body.requested_by == record.requested_by)
        .collect();
    Ok(child_questions(store, &record.scope, parked)
        .await?
        .map(|asks| RunResult {
            pending_questions: asks.clone(),
            outcome: Outcome::Interrupted(asks),
            messages: Vec::new(),
            usage: stonetread_core::Usage::default(),
            client_tool_calls: Vec::new(),
        }))
}

/// Return one answerable batch at a time. A child's complete chain shares
/// its first run's scope. The ID of the current asking run can change.
async fn child_questions(
    store: &StoreReads,
    scope: &ExecutionScope,
    parked: Vec<&QuestionRecord>,
) -> Result<Option<Vec<stonetread_core::PendingQuestion>>> {
    for question in parked {
        let Some(task) = &question.body.subagent else {
            continue;
        };
        if question.status != QuestionStatus::Pending {
            continue;
        }
        let child = ExecutionScope::standalone(&task.run_id);
        let items = store
            .questions(
                &QuestionQuery::new(child)
                    .agent(task.agent.clone())
                    .blocking(true)
                    .status(QuestionStatus::Pending),
            )
            .await?;
        if items.is_empty() {
            continue;
        }
        let now = store.now().await?;
        if question.expires_at.is_some_and(|at| at <= now) {
            continue;
        }
        let asks: Vec<_> = items
            .iter()
            .filter(|q| {
                q.gates_call
                    && q.is_interrupt()
                    && q.expires_at.is_some_and(|at| at > now)
                    && q.body.requested_by == question.body.requested_by
                    && q.body.origin.subagent.as_ref() == Some(&task.run_id)
                    && q.body.origin.thread.as_ref() == scope.conversation_id()
            })
            .map(QuestionRecord::to_pending)
            .collect();
        if !asks.is_empty() {
            return Ok(Some(asks));
        }
    }
    Ok(None)
}

/// What an observer is given about a finished run.
pub(crate) async fn finished_run(
    store: &StoreReads,
    record: &RunRecord,
    stopped: bool,
) -> Result<FinishedRun> {
    // A shared observer has no authenticated viewer either.
    let (outcome, summary, messages) = if stopped {
        (Outcome::Cancelled, None, Vec::new())
    } else if crate::invocation::private_scope(&record.scope) {
        (invocation_outcome(record), None, Vec::new())
    } else {
        let pending = if record.status == RunStatus::Interrupted {
            pending_questions(store, record).await?
        } else {
            Vec::new()
        };
        (
            outcome(record, &pending),
            record.summary.clone(),
            run_messages(store, record).await?,
        )
    };
    let started_at = record.started_at.unwrap_or(record.created_at);
    let mut event = FinishedRun::new(
        record.run_id.clone(),
        record.scope.clone(),
        record.agent.clone(),
        crate::plans::requester(record),
        outcome,
        summary,
        record.totals.map_or_default(|totals| totals.usage),
        started_at,
        record.finished_at.unwrap_or(started_at),
        messages,
    )
    .with_parent(record.request.subagent_parent.clone());
    // The scheduler also assembles task results here. Do not grow every
    // task mutation future with the foreground continuation walk.
    if record.request.team.is_none() {
        Box::pin(progress::observer_links(store, record, &mut event)).await?;
    }
    Ok(event)
}

fn invocation_outcome(record: &RunRecord) -> Outcome {
    if record.status == RunStatus::Failed {
        let code = record
            .error
            .as_ref()
            .map_or(stonetread_core::ErrorCode::Internal, Error::code);
        Outcome::Failed(Error::new(code, "private tool invocation failed"))
    } else {
        outcome(record, &[])
    }
}

/// Every pending question the run asked, blocking or not.
async fn pending_questions(store: &StoreReads, record: &RunRecord) -> Result<Vec<QuestionRecord>> {
    store
        .questions(
            &QuestionQuery::new(&record.scope)
                .run(&record.run_id)
                .agent(record.agent.clone())
                .status(QuestionStatus::Pending),
        )
        .await
}

async fn run_messages(store: &StoreReads, record: &RunRecord) -> Result<Vec<Message>> {
    Ok(store
        .messages(&MessageQuery::new(&record.scope).run(record.run_id.clone()))
        .await?
        .into_iter()
        .map(|stored| stored.message)
        .collect())
}

/// How the run ended, from its status: an interrupted run carries its blocking approvals,
/// inputs and retries that are still pending.
fn outcome(record: &RunRecord, pending: &[QuestionRecord]) -> Outcome {
    match record.status {
        RunStatus::Interrupted => Outcome::Interrupted(
            pending
                .iter()
                .filter(|question| question.is_interrupt())
                .map(QuestionRecord::to_pending)
                .collect(),
        ),
        RunStatus::Cancelled => Outcome::Cancelled,
        RunStatus::Failed => Outcome::Failed(
            record
                .error
                .clone()
                .unwrap_or_else(|| Error::internal(failed_without_error())),
        ),
        RunStatus::Succeeded | RunStatus::Queued | RunStatus::Running | RunStatus::Merged => {
            Outcome::Succeeded
        }
    }
}

fn tool_call(record: &ToolCallRecord) -> ToolCall {
    let toolset = (record.runs_on == RunsOn::Toolset)
        .then(|| split_toolset_tool(&record.name).map(|(toolset, _)| toolset.to_owned()))
        .flatten();
    let mut call = ToolCall::new(
        record.tool_call_id.clone(),
        record.name.clone(),
        record.arguments.clone(),
    )
    .runs_on(record.runs_on);
    call.toolset = toolset;
    call.account.clone_from(&record.account);
    call.account_owner.clone_from(&record.account_owner);
    call.target.clone_from(&record.target);
    call
}
