//! `RunLoop`: what a run does once this process owns it (runtime.md "agent loop: run 하나가
//! 무엇을 하는가"): assemble the agent, carry on what an answer let through, then step after
//! step build the request, stream the model, write the step and run its tools, until it ends.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use serde_json::Value;
use stonetread_core::{
    Agent, AgentKey, AgentResolver, AgentSnapshot, AppGateFn, Author, ContextPolicy, DataMap,
    Error, ErrorCode, JsonObject, Message, MessageId, MessageQuery, ModelCallFinish, ModelRegistry,
    NewQuestion, OutputSpeed, ResolvedModel, Role, RunEvent, RunFinish, RunStatus, ToolCallId,
    ToolCallQuery, ToolCallStatus, ToolCallUpdate,
};

mod progress;
mod step;
mod stream;
mod tool_history;
mod turns;

pub(crate) use progress::Progress;
pub(crate) use step::{Window, request_of};
use tool_history::ToolHistory;

use crate::assemble::ToolTable;
use crate::body::{OwnedRun, Ownership, RunBody, RunEnd, RunLost};
use crate::settings::WRITE_RETRY_WAITS;
use crate::tools::StepOutcome;
use crate::{assemble, summarizer, tools};

/// What the agent loop of an engine is built from.
pub(crate) struct LoopParts {
    pub(crate) models: ModelRegistry,
    pub(crate) agents: HashMap<AgentKey, Agent>,
    pub(crate) resolver: Option<Arc<dyn AgentResolver>>,
    pub(crate) agent_policy: Option<Arc<stonetread_core::agent::AgentPolicyFn>>,
    pub(crate) tool_only_resolver: bool,
    pub(crate) gate: Option<Arc<AppGateFn>>,
    pub(crate) visibility: crate::questions::QuestionVisibility,
    pub(crate) require_declared_permissions: bool,
    pub(crate) data: DataMap,
    pub(crate) policy: ContextPolicy,
    pub(crate) speed: OutputSpeed,
    /// How long a stop waits for a running tool.
    pub(crate) cancel_grace: Duration,
}

/// The engine's `RunBody`: the agent loop.
pub(crate) struct RunLoop {
    pub(crate) parts: Arc<LoopParts>,
}

tokio::task_local! {
    pub(crate) static RUN_DATA: DataMap;
}

/// Application data for the run currently invoking a resolver, source, skill, gate or tool.
#[must_use]
pub fn current_run_data() -> Option<DataMap> {
    RUN_DATA.try_with(Clone::clone).ok()
}

impl RunBody for RunLoop {
    fn run(&self, run: OwnedRun) -> BoxFuture<'static, RunEnd> {
        let parts = self.parts.clone();
        Box::pin(RUN_DATA.scope(parts.data.clone(), async move {
            let budget = match crate::budget::Budget::load(&run).await {
                Ok(budget) => budget,
                Err(exit) => return end_without_live(exit),
            };
            let deadline = budget.deadline;
            let signals = run.signals.clone();
            let mut work = Box::pin(async move {
                match assemble::assemble(parts, run, budget).await {
                    Ok(mut live) => {
                        // A takeover continues the same invocation on a new attempt.
                        if matches!(live.owned.ownership, Ownership::Started) {
                            crate::gen_ai::agent(live.key().as_str());
                        }
                        let outcome = drive(&mut live).await;
                        finish(live, outcome).await
                    }
                    Err(exit) => end_without_live(exit),
                }
            });
            let Some(deadline) = deadline else {
                return work.await;
            };
            // Use the ordinary cancellation path to capture partial model output and the
            // uncertain outcomes of dispatched tools. Lease loss always takes precedence.
            tokio::select! {
                biased;
                // A resumed turn may have no budget left. An already elapsed
                // timer can yield once before waking, enough to issue a call.
                () = async {
                    if deadline > tokio::time::Instant::now() {
                        tokio::time::sleep_until(deadline).await;
                    }
                } => {
                    signals.fire_cancel();
                    match work.await {
                        RunEnd::Finished(mut finish) => {
                            finish.status = RunStatus::Failed;
                            finish.error = Some(crate::budget::exhausted("running time"));
                            finish.summary = None;
                            finish.questions.clear();
                            RunEnd::Finished(finish)
                        }
                        other => other,
                    }
                }
                result = &mut work => result
            }
        }))
    }
}

/// Why a run stops before it ends normally.
#[derive(Debug)]
pub(crate) enum Exit {
    /// The run is not this process's any more, or its writes or reads keep failing here.
    Lost,
    /// Shutdown: the step in progress is written; hand the run over.
    Released,
    /// A stop: finish `Cancelled`.
    Cancelled,
    /// Finish `Failed` with this error.
    Failed(Error),
}

impl From<RunLost> for Exit {
    fn from(_: RunLost) -> Self {
        Self::Lost
    }
}

/// An activity message this run made or changed.
#[derive(Debug, Clone)]
pub(crate) struct ActivitySoFar {
    pub(crate) kind: String,
    /// `None`: made by an earlier run, its content not read yet.
    pub(crate) content: Option<JsonObject>,
    /// Patches to apply to the stored content at the finish.
    pub(crate) pending_patches: Vec<Vec<Value>>,
    pub(crate) made_here: bool,
}

/// What a run's tools change while they run, from their own tasks.
#[derive(Debug, Default)]
pub(crate) struct Shared {
    /// The shared state as this run sees it.
    pub(crate) state: Option<Value>,
    /// A tool changed it in this run (or an earlier attempt did).
    pub(crate) state_changed: bool,
    pub(crate) activities: indexmap::IndexMap<MessageId, ActivitySoFar>,
    /// `read_skill` and `read_skill_file` misses, counted in memory.
    pub(crate) skill_misses: u32,
    /// Pin the first successful lazy read even if another call is still in flight.
    pub(crate) skill_versions: BTreeMap<String, String>,
    /// A tool's state or activity was too large for the store, and that was logged (once a run).
    pub(crate) warned_too_large: bool,
}

/// How this run compacts, with the code of a custom compaction when this process has it.
#[derive(Clone)]
pub(crate) enum CompactionMode {
    Off,
    Auto {
        trigger_at: f32,
        keep_recent: u32,
        summary_model: Option<String>,
    },
    Custom {
        name: String,
        code: Arc<dyn stonetread_core::CustomCompaction>,
    },
}

/// How this run is summarized at its finish.
#[derive(Clone)]
pub(crate) enum SummaryMode {
    Off,
    Cut {
        request_chars: u32,
        response_chars: u32,
    },
    Custom {
        name: String,
        code: Arc<dyn stonetread_core::CustomSummary>,
    },
}

/// Engine-side policy derived from the stored delegation, never from model input.
#[derive(Clone, Debug, Default)]
pub(crate) struct ApprovalContext {
    pub(crate) origin: stonetread_core::CallOrigin,
    pub(crate) ask: bool,
    pub(crate) reuse_thread_grants: bool,
    pub(crate) resource_thread: Option<stonetread_core::ThreadId>,
    pub(crate) remaining_ms: Option<u64>,
    pub(crate) deadline_ms: Option<i64>,
    pub(crate) limit_hit: bool,
}

/// A host invocation never resolves a model or enters the model loop.
pub(crate) enum Driver {
    Model(ResolvedModel, Arc<stonetread_core::RunStart>),
    Tool(Arc<stonetread_core::ToolInvocation>),
}

/// One run on this process.
pub(crate) struct Live {
    pub(crate) approval: ApprovalContext,
    pub(crate) tokenizer: crate::TokenCounter,
    pub(crate) owned: OwnedRun,
    pub(crate) parts: Arc<LoopParts>,
    /// The code: tools, toolsets, skills.
    pub(crate) agent: Agent,
    /// The instructions, model, policy: what the run uses.
    pub(crate) snapshot: AgentSnapshot,
    pub(crate) compaction: CompactionMode,
    pub(crate) summary: SummaryMode,
    pub(crate) driver: Driver,
    pub(crate) author: Author,
    pub(crate) table: ToolTable,
    pub(crate) shared: Arc<Mutex<Shared>>,
    pub(crate) progress: Progress,
    pub(crate) tool_budget: crate::budget::ToolBudget,
    pub(crate) pending: PendingFinish,
    pub(crate) delegation: DelegationState,
}

/// Data that must be settled atomically with the run's terminal state.
#[derive(Default)]
pub(crate) struct PendingFinish {
    pub(crate) questions: Vec<NewQuestion>,
    /// Incomplete messages to store with the finish.
    pub(crate) cut_short: Vec<Message>,
    /// A model call row a stop or a failure left open, finished with the finish.
    pub(crate) open_model_call: Option<ModelCallFinish>,
    /// On a stop: the calls still running, made `unknown` by the finish.
    pub(crate) unfinished_calls: Vec<ToolCallId>,
}

#[derive(Default)]
pub(crate) struct DelegationState {
    /// This run parked `delegate_task` calls (now or in an earlier attempt): it ends once its step's
    /// other tools are done.
    pub(crate) delegated: bool,
    /// The sub-agents this attempt announced as started: each is closed before the finish
    /// (subagents.md step 5).
    pub(crate) parked: Vec<(stonetread_core::RunId, AgentKey)>,
}

impl Live {
    pub(crate) fn model(&self) -> &ResolvedModel {
        match &self.driver {
            Driver::Model(model, _) => model,
            Driver::Tool(_) => unreachable!("private tool invocations do not run model steps"),
        }
    }

    pub(crate) fn model_start(&self) -> Arc<stonetread_core::RunStart> {
        match &self.driver {
            Driver::Model(_, start) => Arc::clone(start),
            Driver::Tool(_) => unreachable!("private tool invocations do not run model steps"),
        }
    }

    pub(crate) fn invocation(&self) -> Option<&stonetread_core::ToolInvocation> {
        match &self.driver {
            Driver::Model(..) => None,
            Driver::Tool(request) => Some(request),
        }
    }
    pub(crate) fn store(&self) -> &crate::body::StoreReads {
        &self.owned.store
    }

    pub(crate) fn shared(&self) -> MutexGuard<'_, Shared> {
        // Nothing panics while the lock is held.
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn key(&self) -> &AgentKey {
        &self.snapshot.key
    }

    pub(crate) fn question_timeout(&self) -> Option<Duration> {
        self.owned.settings.limits.question_timeout
    }
}

/// A store read of the body: made again while it fails with `STORE_FAILED`, with the waits of
/// the writer's retries; still failing, the run stops here. Another error fails the run.
pub(crate) async fn read<T, F, Fut>(call: F) -> Result<T, Exit>
where
    F: Fn() -> Fut,
    Fut: Future<Output = stonetread_core::Result<T>>,
{
    let mut waits = WRITE_RETRY_WAITS.iter();
    loop {
        match call().await {
            Ok(value) => return Ok(value),
            Err(error) if error.code() == ErrorCode::StoreFailed => {
                let Some(wait) = waits.next() else {
                    tracing::error!(%error, "a read of the run kept failing; the run stops here");
                    return Err(Exit::Lost);
                };
                tracing::warn!(%error, ?wait, "a read of the run failed; reading again");
                tokio::time::sleep(*wait).await;
            }
            Err(error) => return Err(Exit::Failed(error)),
        }
    }
}

/// The run after assembly: carrying on, then steps.
async fn drive(live: &mut Live) -> Result<RunStatus, Exit> {
    crate::team::guard(live).await?;
    if let Driver::Tool(request) = &live.driver {
        return Box::pin(crate::invocation::drive(live, request.clone())).await;
    }
    let carried = Box::pin(tools::carry_on(live)).await?;
    match carried.outcome {
        StepOutcome::Interrupted => return Ok(RunStatus::Interrupted),
        StepOutcome::Waits => return Ok(RunStatus::Succeeded),
        StepOutcome::Next => {}
    }
    // runtime.md: "run이 마지막으로 저장한 메시지가 도구 호출 없는 답이면 끝내고".
    if matches!(live.owned.ownership, Ownership::TakenOver(_))
        && !carried.any
        && last_stored_is_own_answer(live).await?
    {
        return Ok(RunStatus::Succeeded);
    }
    // One cache per owned attempt. A new owner rebuilds it from the stored boundary.
    let mut history = Vec::new();
    let mut tool_history = ToolHistory::default();
    loop {
        let signals = &live.owned.signals;
        if signals.is_cancelled() {
            return Err(Exit::Cancelled);
        }
        if signals.should_release() {
            return Err(Exit::Released);
        }
        if signals.is_lost() {
            return Err(Exit::Lost);
        }
        if crate::team::before_step(live).await? {
            return Ok(RunStatus::Succeeded);
        }
        if live.progress.counted_steps() >= live.snapshot.max_steps {
            return Err(Exit::Failed(Error::new(
                ErrorCode::TooManySteps,
                format!(
                    "the run reached its limit of {} steps",
                    live.snapshot.max_steps
                ),
            )));
        }
        if !live.owned.signals.may_start_work() {
            return Err(Exit::Lost);
        }
        let calls = step::run(live, &mut history, &mut tool_history).await?;
        // An answer ends the run even during shutdown. If it called tools, the next owner
        // can run them from the committed step.
        if calls.is_empty() {
            return Ok(RunStatus::Succeeded);
        }
        if live.owned.signals.should_release() {
            return Err(Exit::Released);
        }
        match tools::run_step(live, calls).await? {
            StepOutcome::Next => {}
            StepOutcome::Interrupted => return Ok(RunStatus::Interrupted),
            StepOutcome::Waits => return Ok(RunStatus::Succeeded),
        }
    }
}

/// Whether the run's last stored message that is not incomplete is its own answer without
/// tool calls.
async fn last_stored_is_own_answer(live: &Live) -> Result<bool, Exit> {
    let query = MessageQuery::new(&live.owned.record.scope).run(live.owned.record.run_id.clone());
    let messages = read(|| live.store().messages(&query)).await?;
    crate::files::check_generation(&messages)?;
    Ok(messages
        .iter()
        .rev()
        .find(|stored| !stored.message.incomplete && stored.message.role != Role::Activity)
        .is_some_and(|stored| {
            stored.message.role == Role::Assistant
                && stored.message.tool_calls.is_empty()
                && stored
                    .message
                    .author
                    .as_ref()
                    .is_some_and(|author| author.id() == live.key().as_str())
        }))
}

/// An application hook awaited inside a run, raced with the tools' token, which fires on a stop,
/// when the run is lost here, and at the shutdown deadline. A configured hook timeout
/// also ends the wait; synchronous work already running on a blocking thread can outlive it.
pub(crate) async fn hooked<T>(
    signals: &crate::body::RunSignals,
    hook: impl std::future::Future<Output = T>,
) -> Result<T, Exit> {
    let token = signals.cancel_token();
    let bounded = async {
        if let Some(timeout) = signals.hook_timeout() {
            tokio::time::timeout(timeout, hook).await.map_err(|_| {
                Exit::Failed(Error::new(
                    ErrorCode::AgentSetupFailed,
                    "the application hook timed out",
                ))
            })
        } else {
            Ok(hook.await)
        }
    };
    tokio::select! {
        biased;
        out = bounded => out,
        () = token.cancelled() => Err(if signals.is_lost() {
            Exit::Lost
        } else if signals.is_cancelled() {
            Exit::Cancelled
        } else {
            // The shutdown deadline: the taker does this part again.
            Exit::Released
        }),
    }
}

/// Nothing starts in a run that is stopped or near the end of its lease (runtime.md "run을 맡은
/// 쪽도 자기 기한을 본다"): before a model request and before tools start.
pub(crate) fn may_start(live: &Live) -> Result<(), Exit> {
    if live.owned.signals.is_cancelled() {
        return Err(Exit::Cancelled);
    }
    if !live.owned.signals.may_start_work() {
        return Err(Exit::Lost);
    }
    Ok(())
}

/// A run that ended before its agent was assembled.
fn end_without_live(exit: Exit) -> RunEnd {
    match exit {
        Exit::Lost => RunEnd::Lost,
        Exit::Released => RunEnd::Released,
        Exit::Cancelled => RunEnd::Finished(RunFinish::new(RunStatus::Cancelled)),
        Exit::Failed(error) => {
            let mut finish = RunFinish::new(RunStatus::Failed);
            finish.error = Some(error);
            RunEnd::Finished(finish)
        }
    }
}

/// The finish. The lifecycle fills the observers, their hold and the client tool
/// clock.
async fn finish(mut live: Live, outcome: Result<RunStatus, Exit>) -> RunEnd {
    let totals = live.progress.totals;
    // A refused write leaves the fence valid. The supervisor can still settle
    // the reserved call. A true lease loss leaves the reservation for takeover.
    if matches!(outcome, Err(Exit::Lost)) && live.owned.signals.refusal().is_some() {
        return RunEnd::Finished(RunFinish {
            totals,
            model_call: live.pending.open_model_call.take(),
            ..RunFinish::new(RunStatus::Failed)
        });
    }
    let (status, error) = match outcome {
        Ok(status) => (status, None),
        Err(Exit::Lost) => return RunEnd::Lost,
        Err(Exit::Released) => return RunEnd::Released,
        Err(Exit::Cancelled) => (RunStatus::Cancelled, None),
        Err(Exit::Failed(error)) => (RunStatus::Failed, Some(error)),
    };
    // The sub-agents this attempt started on the stream are suspended before it ends, as a
    // takeover's repair suspends them. One a stop closed is told closed after the finish, once:
    // by the finish's own news (core F6) or by the stop's (subagents.md "AG-UI").
    for (run, agent) in std::mem::take(&mut live.delegation.parked) {
        live.owned.port.emit(RunEvent::SubagentFinished {
            run,
            agent,
            end: stonetread_core::SubagentEnd::Suspended,
        });
    }
    let mut finish = RunFinish::new(status);
    finish.error = error;
    finish.totals = totals;
    finish.model_call = live.pending.open_model_call.take();
    if matches!(status, RunStatus::Succeeded | RunStatus::Interrupted) {
        finish.questions = std::mem::take(&mut live.pending.questions);
        for question in &mut finish.questions {
            question
                .body
                .agent_instance
                .clone_from(&live.owned.record.request.agent_instance);
        }
    }
    // A stop leaves the calls still running `unknown` (runtime.md "멈출 수 없는 도구는...
    // `unknown`으로 적는다"), with their result: a stop is final for them.
    finish.tool_call_updates = live
        .pending
        .unfinished_calls
        .iter()
        .map(|call| {
            let (message, event) = tools::unknown_result(&live, call);
            live.owned.port.emit(event);
            ToolCallUpdate {
                tool_call_id: call.clone(),
                expect: vec![ToolCallStatus::Running],
                status: ToolCallStatus::Unknown,
                account: None,
                account_owner: None,
                target: None,
                error: None,
                result: Some(message),
                allowed_by: None,
            }
        })
        .collect();
    // A read here that fails with another code than STORE_FAILED does not drop the finish: the
    // finish keeps the data it can and records the error. If retries still return STORE_FAILED,
    // the worker gives up ownership of the run.
    let mut failed: Option<Error> = None;
    if status == RunStatus::Cancelled {
        // This run's calls that never started become `cancelled` too, so a stop leaves the same
        // calls whether the body or the lifecycle saw it.
        match never_started(&live).await {
            Ok(pending) => finish.tool_call_updates.extend(pending),
            Err(Exit::Failed(error)) => failed = Some(error),
            Err(exit) => return end_without_live(exit),
        }
    }
    let mut messages = std::mem::take(&mut live.pending.cut_short);
    match activities(&live).await {
        Ok((made, rewritten)) => {
            messages.extend(made);
            finish.activities = rewritten;
        }
        Err(Exit::Failed(error)) => failed = failed.or(Some(error)),
        Err(exit) => return end_without_live(exit),
    }
    finish.messages = messages;
    {
        let shared = live.shared();
        if shared.state_changed {
            finish.state.clone_from(&shared.state);
        }
    }
    if status == RunStatus::Succeeded && failed.is_none() {
        match summarizer::summarize(&live).await {
            Ok(summary) => finish.summary = summary,
            Err(Exit::Failed(error)) => failed = Some(error),
            Err(exit) => return end_without_live(exit),
        }
    }
    if let Some(error) = failed {
        finish.status = RunStatus::Failed;
        finish.error = Some(error);
        finish.questions.clear();
        finish.summary = None;
    }
    RunEnd::Finished(finish)
}

/// `pending` → `cancelled` for every call of this run still `pending` (written by a step, never
/// gated or started).
async fn never_started(live: &Live) -> Result<Vec<ToolCallUpdate>, Exit> {
    let query = ToolCallQuery::new(&live.owned.record.scope)
        .run(live.owned.record.run_id.clone())
        .statuses([ToolCallStatus::Pending]);
    let calls = read(|| live.store().tool_calls(&query)).await?;
    Ok(calls
        .into_iter()
        .map(|call| ToolCallUpdate {
            tool_call_id: call.tool_call_id,
            expect: vec![ToolCallStatus::Pending],
            status: ToolCallStatus::Cancelled,
            account: None,
            account_owner: None,
            target: None,
            error: None,
            result: None,
            allowed_by: None,
        })
        .collect())
}

/// The activities this run made (new messages) and the ones an earlier run made that it changed
/// (rewritten on their stored content).
async fn activities(live: &Live) -> Result<(Vec<Message>, Vec<(MessageId, JsonObject)>), Exit> {
    let entries: Vec<(MessageId, ActivitySoFar)> = live
        .shared()
        .activities
        .iter()
        .map(|(id, entry)| (id.clone(), entry.clone()))
        .collect();
    if entries.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    // The stored content of the activities an earlier run made, read once.
    let unread = entries
        .iter()
        .any(|(_, entry)| !entry.made_here && entry.content.is_none());
    let stored: HashMap<MessageId, JsonObject> = if unread {
        let query = MessageQuery::new(&live.owned.record.scope).roles([Role::Activity]);
        read(|| live.store().messages(&query))
            .await?
            .into_iter()
            .filter_map(|stored| {
                let id = stored.message.id.clone();
                stored
                    .message
                    .activity
                    .map(|activity| (id, activity.content))
            })
            .collect()
    } else {
        HashMap::new()
    };
    let mut made = Vec::new();
    let mut rewritten = Vec::new();
    for (id, entry) in entries {
        let mut content = entry
            .content
            .clone()
            .or_else(|| stored.get(&id).cloned())
            .unwrap_or_default();
        for patch in &entry.pending_patches {
            content = crate::tool_host::apply_patch(&content, patch).unwrap_or_else(|| {
                tracing::warn!(message = %id, "an activity patch does not apply; it is dropped");
                content.clone()
            });
        }
        if entry.made_here {
            made.push(
                Message::activity(entry.kind.clone(), content)
                    .id(id)
                    .author(live.author.clone()),
            );
        } else {
            rewritten.push((id, content));
        }
    }
    Ok((made, rewritten))
}
