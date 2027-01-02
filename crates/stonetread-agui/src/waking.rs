//! Notify the local event tailer after a store write commits.

use std::sync::Arc;
use std::time::Duration;
use stonetread_core::{
    AgentKey, CancelOutcome, CancelTarget, EventBatch, EventPlan, EventRange, ExecutionScope,
    ExpiredQuestion, ExternalMessageAccepted, ExternalMessageAdmission, Fence, Fenced,
    InputOutcome, NewRun, PostQuestion, PostedQuestion, QuestionId, ResponseRecorded, Result,
    RunFinish, RunFinished, RunId, RunRef, RunRequested, RunStartWrite, StartOutcome, StepWrite,
    StepWritten, Store, StoreFuture, SubagentPark, TeamRecord, TeamStore, ThreadId, ThreadInput,
    ThreadNews, ToolCallUpdate,
};

use crate::EventTailer;

/// Forwards every `Store` method to the store it wraps, unchanged; after a call that appended
/// events returns `Ok`, wakes the tailer for that thread. Writes nothing of its own (overview.md
/// "출력부는 DB에 아무것도 쓰지 않는다"). The facade gives it to the engine.
#[derive(Clone)]
pub struct Waking {
    inner: Arc<dyn Store>,
    tailer: EventTailer,
}

impl std::fmt::Debug for Waking {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Waking").finish_non_exhaustive()
    }
}

impl Waking {
    /// Wraps `inner`; its writes wake `tailer`.
    #[must_use]
    pub fn new(inner: Arc<dyn Store>, tailer: EventTailer) -> Self {
        Self { inner, tailer }
    }

    fn team_backend(&self) -> Result<&dyn TeamStore> {
        self.inner.team_store().ok_or_else(|| {
            stonetread_core::Error::invalid_argument("the store does not support agent teams")
        })
    }

    fn woke<T>(&self, thread_id: &ExecutionScope, result: Result<T>) -> Result<T> {
        if result.is_ok() {
            self.tailer.wake(thread_id);
        }
        result
    }
}

impl TeamStore for Waking {
    fn team<'a>(&'a self, root: &'a str) -> StoreFuture<'a, Option<TeamRecord>> {
        Box::pin(async move { self.team_backend()?.team(root).await })
    }

    fn teams_by_root<'a>(&'a self, roots: &'a [String]) -> StoreFuture<'a, Vec<TeamRecord>> {
        Box::pin(async move { self.team_backend()?.teams_by_root(roots).await })
    }

    fn teams_by_thread<'a>(
        &'a self,
        threads: &'a [ThreadId],
        after: Option<(&'a ThreadId, &'a str)>,
        limit: u32,
    ) -> StoreFuture<'a, Vec<TeamRecord>> {
        Box::pin(async move {
            self.team_backend()?
                .teams_by_thread(threads, after, limit)
                .await
        })
    }

    fn teams<'a>(
        &'a self,
        thread: Option<&'a ThreadId>,
        after: &'a str,
        limit: u32,
    ) -> StoreFuture<'a, Vec<TeamRecord>> {
        Box::pin(async move { self.team_backend()?.teams(thread, after, limit).await })
    }

    fn save_team_checked<'a>(
        &'a self,
        record: TeamRecord,
        news: Vec<ThreadNews>,
        plan: EventPlan<'a>,
        origin: Option<(&'a stonetread_core::RunId, u32)>,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            let scope = ExecutionScope::from(&record.thread);
            let publish = !news.is_empty();
            let saved = self
                .team_backend()?
                .save_team_checked(record, news, plan, origin)
                .await?;
            if saved && publish {
                self.tailer.wake(&scope);
            }
            Ok(saved)
        })
    }

    fn save_team_for_run<'a>(
        &'a self,
        record: TeamRecord,
        news: Vec<ThreadNews>,
        plan: EventPlan<'a>,
        origin: Option<(&'a stonetread_core::RunRef, u32)>,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            let scope = ExecutionScope::from(&record.thread);
            let publish = !news.is_empty();
            let saved = self
                .team_backend()?
                .save_team_for_run(record, news, plan, origin)
                .await?;
            if saved && publish {
                self.tailer.wake(&scope);
            }
            Ok(saved)
        })
    }

    fn save_team_with_steer<'a>(
        &'a self,
        record: TeamRecord,
        news: Vec<ThreadNews>,
        plan: EventPlan<'a>,
        steer: stonetread_core::TeamSteer<'a>,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            let scope = ExecutionScope::from(&record.thread);
            let publish = !news.is_empty();
            let saved = self
                .team_backend()?
                .save_team_with_steer(record, news, plan, steer)
                .await?;
            if saved && publish {
                self.tailer.wake(&scope);
            }
            Ok(saved)
        })
    }

    fn save_team_with_message<'a>(
        &'a self,
        record: TeamRecord,
        news: Vec<ThreadNews>,
        plan: EventPlan<'a>,
        result: Option<stonetread_core::TeamMessage<'a>>,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            let scope = ExecutionScope::from(&record.thread);
            let saved = self
                .team_backend()?
                .save_team_with_message(record, news, plan, result)
                .await?;
            if saved {
                self.tailer.wake(&scope);
            }
            Ok(saved)
        })
    }

    fn admit_team_run<'a>(
        &'a self,
        request: NewRun,
        version: u64,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Option<RunRequested>> {
        // A task's own run is private. The parent thread gets news through save_team.
        Box::pin(async move {
            self.team_backend()?
                .admit_team_run(request, version, plan)
                .await
        })
    }
}

impl Store for Waking {
    fn team_store(&self) -> Option<&dyn TeamStore> {
        self.inner.team_store().map(|_| self as &dyn TeamStore)
    }

    stonetread_core::forward_store_methods!((inner);
        run_state, sweeps, observers, grants, thread_admin, reads, progress_rows, public_messages, message_tails, recheck_questions,
        maintenance, event_pages, run_event_range
    );

    fn request_run<'a>(
        &'a self,
        request: NewRun,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, RunRequested> {
        let thread_id = request.scope.clone();
        Box::pin(async move {
            let result = self.inner.request_run(request, plan).await;
            self.woke(&thread_id, result)
        })
    }

    fn dispatch_input<'a>(
        &'a self,
        input: ThreadInput,
        routes: std::collections::BTreeMap<
            stonetread_core::MessageId,
            stonetread_core::DispatchPlan,
        >,
        events: EventPlan<'a>,
    ) -> StoreFuture<'a, InputOutcome> {
        let scope = input.scope.clone();
        Box::pin(async move {
            let result = self.inner.dispatch_input(input, routes, events).await;
            self.woke(&scope, result)
        })
    }

    fn record_dispatch<'a>(
        &'a self,
        thread: &'a stonetread_core::ThreadId,
        message: stonetread_core::Message,
        dispatch: stonetread_core::DispatchPlan,
        events: EventPlan<'a>,
    ) -> StoreFuture<'a, stonetread_core::DispatchAdmission> {
        Box::pin(async move {
            let result = self
                .inner
                .record_dispatch(thread, message, dispatch, events)
                .await?;
            if !result.replayed {
                self.tailer.wake(&ExecutionScope::from(thread));
            }
            Ok(result)
        })
    }
    fn dispatch_snapshot<'a>(
        &'a self,
        thread: &'a stonetread_core::ThreadId,
        message: &'a stonetread_core::MessageId,
    ) -> StoreFuture<'a, stonetread_core::DispatchSnapshot> {
        self.inner.dispatch_snapshot(thread, message)
    }

    fn request_tool_invocation<'a>(
        &'a self,
        request: stonetread_core::ToolInvocation,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, RunRequested> {
        // Standalone scopes have no public event subscription.
        self.inner.request_tool_invocation(request, plan)
    }

    fn accept_external_message<'a>(
        &'a self,
        request: ExternalMessageAdmission,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, ExternalMessageAccepted> {
        let scope = request.scope.clone();
        Box::pin(async move {
            let accepted = self.inner.accept_external_message(request, plan).await?;
            if !accepted.replayed {
                self.tailer.wake(&scope);
            }
            Ok(accepted)
        })
    }

    fn record_input<'a>(
        &'a self,
        input: ThreadInput,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, InputOutcome> {
        let thread_id = input.scope.clone();
        Box::pin(async move {
            let result = self.inner.record_input(input, plan).await;
            self.woke(&thread_id, result)
        })
    }

    fn record_answer_once<'a>(
        &'a self,
        input: ThreadInput,
        request_id: &'a str,
        submitted: &'a [stonetread_core::Answer],
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Option<InputOutcome>> {
        let scope = input.scope.clone();
        Box::pin(async move {
            let outcome = self
                .inner
                .record_answer_once(input, request_id, submitted, plan)
                .await?;
            if outcome.is_some() {
                self.tailer.wake(&scope);
            }
            Ok(outcome)
        })
    }

    fn supports_delegated_approvals(&self) -> bool {
        self.inner.supports_delegated_approvals()
    }

    fn supports_public_id_hint(&self) -> bool {
        self.inner.supports_public_id_hint()
    }

    fn finish_response<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        request: &'a RunId,
        end: stonetread_core::ResponseEnd,
    ) -> StoreFuture<'a, stonetread_core::ResponseEnd> {
        self.inner.finish_response(scope, request, end)
    }

    fn record_response<'a>(
        &'a self,
        input: ThreadInput,
        agent: AgentKey,
        candidate_run_id: RunId,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, ResponseRecorded> {
        let thread_id = input.scope.clone();
        let child = input.delegated.as_ref().map(|run| run.scope.clone());
        Box::pin(async move {
            let result = self
                .inner
                .record_response(input, agent, candidate_run_id, plan)
                .await;
            if result.is_ok()
                && let Some(child) = child
            {
                self.tailer.wake(&child);
            }
            self.woke(&thread_id, result)
        })
    }

    fn cancel<'a>(
        &'a self,
        target: CancelTarget,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome> {
        self.cancel_observed(target, client_tool_timeout, plan, &[])
    }

    fn supports_stop_observers(&self) -> bool {
        self.inner.supports_stop_observers()
    }

    fn cancel_observed<'a>(
        &'a self,
        target: CancelTarget,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
        observers: &'a [String],
    ) -> StoreFuture<'a, CancelOutcome> {
        let thread_id = match &target {
            CancelTarget::Run(run) => run.scope.clone(),
            CancelTarget::Dispatch(thread_id, _) | CancelTarget::Thread(thread_id) => {
                thread_id.clone()
            }
        };
        Box::pin(async move {
            let result = self
                .inner
                .cancel_observed(target, client_tool_timeout, plan, observers)
                .await;
            self.woke(&thread_id, result)
        })
    }

    fn expire_question<'a>(
        &'a self,
        thread_id: &'a ExecutionScope,
        question_id: &'a QuestionId,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Option<ExpiredQuestion>> {
        Box::pin(async move {
            let result = self
                .inner
                .expire_question(thread_id, question_id, client_tool_timeout, plan)
                .await;
            self.woke(thread_id, result)
        })
    }

    fn withdraw_approval<'a>(
        &'a self,
        run: &'a RunRef,
        expected: &'a stonetread_core::PendingQuestion,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, (bool, Option<stonetread_core::RunRecord>)> {
        Box::pin(async move {
            let result = self
                .inner
                .withdraw_approval(run, expected, client_tool_timeout, plan)
                .await;
            self.woke(&run.scope, result)
        })
    }

    fn reconcile_retry<'a>(
        &'a self,
        target: &'a stonetread_core::store::RetryTarget,
        observation: &'a stonetread_core::store::ToolObservation,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, (bool, Option<stonetread_core::RunRecord>)> {
        Box::pin(async move {
            let result = self
                .inner
                .reconcile_retry(target, observation, client_tool_timeout, plan)
                .await;
            self.woke(&target.run.scope, result)
        })
    }

    fn start_run<'a>(
        &'a self,
        run: &'a RunRef,
        start: RunStartWrite,
    ) -> StoreFuture<'a, StartOutcome> {
        Box::pin(async move {
            let result = self.inner.start_run(run, start).await;
            self.woke(&run.scope, result)
        })
    }

    fn write_step<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        step: StepWrite,
    ) -> StoreFuture<'a, Fenced<StepWritten>> {
        Box::pin(async move {
            let result = self.inner.write_step(run, fence, step).await;
            self.woke(&run.scope, result)
        })
    }

    fn update_tool_calls<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        updates: Vec<ToolCallUpdate>,
        events: Vec<stonetread_core::EventDraft>,
    ) -> StoreFuture<'a, Fenced<Vec<bool>>> {
        Box::pin(async move {
            let result = self
                .inner
                .update_tool_calls(run, fence, updates, events)
                .await;
            self.woke(&run.scope, result)
        })
    }

    fn park_subagents<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        park: SubagentPark,
    ) -> StoreFuture<'a, Fenced<()>> {
        Box::pin(async move {
            let result = self.inner.park_subagents(run, fence, park).await;
            self.woke(&run.scope, result)
        })
    }

    fn post_question<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        post: PostQuestion,
    ) -> StoreFuture<'a, Fenced<PostedQuestion>> {
        Box::pin(async move {
            let result = self.inner.post_question(run, fence, post).await;
            self.woke(&run.scope, result)
        })
    }

    fn flush_events(&self, batches: Vec<EventBatch>) -> StoreFuture<'_, Vec<Fenced<EventRange>>> {
        let threads: Vec<ExecutionScope> = batches
            .iter()
            .map(|batch| batch.run.scope.clone())
            .collect();
        Box::pin(async move {
            let result = self.inner.flush_events(batches).await;
            if result.is_ok() {
                for thread_id in &threads {
                    self.tailer.wake(thread_id);
                }
            }
            result
        })
    }

    fn finish_run<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        finish: RunFinish,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Fenced<RunFinished>> {
        Box::pin(async move {
            let result = self.inner.finish_run(run, fence, finish, plan).await;
            self.woke(&run.scope, result)
        })
    }

    fn delete_thread<'a>(
        &'a self,
        thread_id: &'a ExecutionScope,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome> {
        Box::pin(async move {
            let result = self.inner.delete_thread(thread_id, plan).await;
            if result.is_ok() {
                self.tailer.mark_deleted(thread_id);
            }
            self.woke(thread_id, result)
        })
    }
}
