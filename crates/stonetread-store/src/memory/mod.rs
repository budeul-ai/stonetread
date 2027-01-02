//! `MemoryStore`: the store in the process's memory.
//!
//! It keeps the contract of [`Store`] as a store on `migrations/0001_init.sql` would, refusing
//! what that schema's unique keys and checks refuse. One lock guards the whole state and every
//! method holds it from start to end, so every method is atomic. A method that can fail
//! half-way works on a copy of the one thread it touches (see `state`) and keeps the copy only
//! when it succeeds. There are no background tasks.

mod delegated_response;
mod dispatch;
mod grants;
mod input;
mod own;
mod reads;
mod reconcile;
mod request;
mod retention;
mod rules;
mod state;
mod stop;
mod sweeps;
mod team;
mod usage;
mod writes;

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use stonetread_core::store::RunAdmission;
use stonetread_core::{
    AgentKey, Author, CancelOutcome, CancelTarget, ClockOffset, CompactionRecord, EventBatch,
    EventDraft, EventPlan, EventRange, ExecutionScope, ExpiredQuestion, Fence, Fenced, Grant,
    GrantId, GrantLookup, GrantQuery, InputOutcome, LeaseState, MessageQuery, ModelCallFinish,
    ModelCallRecord, ModelCallStart, NewCompaction, NewGrant, NewRun, ObserverRow, PostQuestion,
    PostedQuestion, Prepared, PruneOutcome, QuestionId, QuestionQuery, QuestionRecord, Release,
    ResponseRecorded, RunFinish, RunFinished, RunId, RunPreparation, RunQuery, RunRecord, RunRef,
    RunRequested, RunStartWrite, RunSummary, RunSummaryQuery, StartOutcome, StepInput, StepStart,
    StepWrite, StepWritten, Store, StoreFuture, StoredConversation, StoredEvent, StoredMessage,
    SubagentPark, ThreadActivity, ThreadHead, ThreadInput, ThreadRecord, ToolCallQuery,
    ToolCallRecord, ToolCallStart, ToolCallStarted, ToolCallUpdate,
};
use time::{Duration as TimeDelta, UtcDateTime};

use self::state::World;

/// The store in memory, for tests and small demos. A clone is a second handle on the same
/// state, as a second process is on one database.
#[derive(Clone, Default)]
pub struct MemoryStore {
    state: Arc<Mutex<World>>,
    agents: crate::MemoryAgents,
    clock: ClockOffset,
}

impl fmt::Debug for MemoryStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemoryStore")
            .field("clock", &self.clock)
            .finish_non_exhaustive()
    }
}

impl MemoryStore {
    /// Shared definitions for every clone of this store.
    #[must_use]
    pub fn agents(&self) -> crate::MemoryAgents {
        self.agents.clone()
    }
    /// An empty store on the system's clock.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty store whose clock is the system's UTC time plus `clock` (T2). Give the same
    /// offset to every handle that should share time.
    #[must_use]
    pub fn with_clock(clock: ClockOffset) -> Self {
        Self {
            state: Arc::default(),
            agents: crate::MemoryAgents::new(),
            clock,
        }
    }

    /// The store's clock, to the microsecond as the schema keeps time (T1, T2).
    fn clock_now(&self) -> UtcDateTime {
        let now = UtcDateTime::now().saturating_add(TimeDelta::microseconds(self.clock.micros()));
        now.replace_microsecond(now.microsecond())
            .expect("microsecond precision")
    }

    /// Runs `f` under the lock, at the store's time read under it, so times follow the order
    /// in which methods take effect.
    fn with<T>(&self, f: impl FnOnce(&mut World, UtcDateTime) -> T) -> T {
        let mut world = self.world();
        let now = self.clock_now();
        f(&mut world, now)
    }

    fn world(&self) -> MutexGuard<'_, World> {
        // A method changes the state only after everything it does has succeeded (it works on
        // a copy, or makes changes that cannot fail), so a panic inside one leaves the state
        // whole and the lock can be taken again.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Store for MemoryStore {
    fn team_store(&self) -> Option<&dyn stonetread_core::TeamStore> {
        Some(self)
    }
    fn now(&self) -> StoreFuture<'_, UtcDateTime> {
        Box::pin(async move { Ok(self.clock_now()) })
    }

    fn request_run<'a>(
        &'a self,
        request: NewRun,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, RunRequested> {
        Box::pin(async move {
            if request.request.team.is_some() {
                return Err(stonetread_core::Error::invalid_argument(
                    "team runs require admit_team_run",
                ));
            }
            crate::checks::new_run(&request)?;
            self.with(|world, now| request::request_run(world, now, request, plan))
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
        Box::pin(async move {
            crate::checks::input(&input)?;
            input.scope.validate_conversation()?;
            self.with(|world, now| {
                let scope = input.scope.clone();
                request::refuse_closed(world, &scope)?;
                world.transact(&scope, now, |tx| {
                    let mut accepted = input::record_in(tx, input, events)?;
                    for record in crate::dispatch::routed(&scope, &accepted, &routes)? {
                        let run = record.reservation(tx.now);
                        tx.rows.check_assignee(&run.agent, &run.request)?;
                        tx.add_run(run.clone());
                        Arc::make_mut(&mut tx.rows.dispatches)
                            .insert(record.snapshot.message_id.clone(), Arc::new(record));
                        accepted.continued.push(run);
                    }
                    Ok(accepted)
                })
            })
        })
    }
    fn record_dispatch<'a>(
        &'a self,
        thread: &'a stonetread_core::ThreadId,
        message: stonetread_core::Message,
        plan: stonetread_core::DispatchPlan,
        events: EventPlan<'a>,
    ) -> StoreFuture<'a, stonetread_core::DispatchAdmission> {
        Box::pin(async move {
            let record = crate::dispatch::Record::new(thread, &message, &plan)?;
            self.with(|world, now| {
                let scope = ExecutionScope::from(thread);
                request::refuse_closed(world, &scope)?;
                world.transact(&scope, now, |tx| {
                    dispatch::admit(tx, record, message, events)
                })
            })
        })
    }

    fn dispatch_snapshot<'a>(
        &'a self,
        thread: &'a stonetread_core::ThreadId,
        id: &'a stonetread_core::MessageId,
    ) -> StoreFuture<'a, stonetread_core::DispatchSnapshot> {
        Box::pin(async move {
            thread.validate()?;
            id.validate()?;
            let world = self.world();
            let rows = &world
                .scopes
                .get(&ExecutionScope::from(thread))
                .ok_or_else(crate::dispatch::missing)?
                .rows;
            let conversation = rows
                .conversation
                .as_ref()
                .ok_or_else(crate::dispatch::missing)?;
            rows.dispatches
                .get(id)
                .ok_or_else(crate::dispatch::missing)?
                .view(
                    conversation.archived_at.is_some(),
                    rows.deleted_at.is_some(),
                )
        })
    }

    fn request_tool_invocation<'a>(
        &'a self,
        input: stonetread_core::ToolInvocation,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, RunRequested> {
        Box::pin(async move {
            use crate::invocation;
            input.validate()?;
            let run = invocation::new_run(&input);
            let scope = run.scope.clone();
            self.with(|world, now| {
                request::refuse_closed(world, &scope)?;
                world.transact(&scope, now, |tx| {
                    let result = request::request_in(tx, run, plan)?;
                    if let Some(entry) = invocation::receipt(
                        &input,
                        &result,
                        tx.rows.receipts.get(invocation::KEY),
                        now,
                    )? {
                        Arc::make_mut(&mut tx.rows.receipts)
                            .insert(invocation::KEY.to_owned(), entry);
                    }
                    Ok(result)
                })
            })
        })
    }

    fn tool_invocation<'a>(
        &'a self,
        root: &'a RunId,
    ) -> StoreFuture<'a, Option<stonetread_core::ToolInvocation>> {
        Box::pin(async move {
            use crate::invocation;
            root.validate()?;
            let scope = ExecutionScope::standalone(root);
            self.with(|world, _| {
                request::refuse_closed(world, &scope)?;
                let entry = world
                    .scopes
                    .get(&scope)
                    .and_then(|s| s.rows.receipts.get(invocation::KEY));
                invocation::read(root, entry)
            })
        })
    }

    fn accept_external_message<'a>(
        &'a self,
        request: stonetread_core::ExternalMessageAdmission,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, stonetread_core::ExternalMessageAccepted> {
        Box::pin(async move {
            use crate::receipt::{Entry, ExternalInput, ExternalReceipt};
            let input = ExternalInput::prepare(request)?;
            self.with(|world, now| {
                let scope = input.run.scope.clone();
                request::refuse_closed(world, &scope)?;
                world.transact(&scope, now, |tx| {
                    if let Some(entry) = tx.rows.receipts.get(&input.key) {
                        let receipt = ExternalReceipt::verify(entry, &input.proof)?;
                        let run = tx.rows.run(&receipt.run_id).ok_or_else(|| {
                            stonetread_core::Error::run_not_found(&scope, &receipt.run_id)
                        })?;
                        return Ok(receipt.accepted(run.clone(), true));
                    }
                    let reserved = request::request_in(tx, input.run, plan)?;
                    let receipt = ExternalReceipt::new(input.proof, &reserved)?;
                    let accepted = receipt.accepted(reserved.run, false);
                    Arc::make_mut(&mut tx.rows.receipts)
                        .insert(input.key, Entry::External(receipt));
                    Ok(accepted)
                })
            })
        })
    }

    fn record_input<'a>(
        &'a self,
        input: ThreadInput,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, InputOutcome> {
        Box::pin(async move {
            crate::checks::input(&input)?;
            self.with(|world, now| input::record_input(world, now, input, plan))
        })
    }

    fn record_answer_once<'a>(
        &'a self,
        input: ThreadInput,
        request_id: &'a str,
        submitted: &'a [stonetread_core::Answer],
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Option<InputOutcome>> {
        Box::pin(async move {
            let control = crate::receipt::Control::answers(&input, request_id, submitted)?;
            self.with(|world, now| {
                let scope = world
                    .scopes
                    .get(&input.scope)
                    .and_then(|s| s.rows.parent.clone())
                    .unwrap_or_else(|| input.scope.clone());
                request::refuse_closed(world, &scope)?;
                request::refuse_closed(world, &input.scope)?;
                let closed =
                    || stonetread_core::Error::question_not_pending(&submitted[0].question_id);
                let parent = world.scopes.get(&scope).ok_or_else(closed)?;
                if control.replayed(parent.rows.receipts.get(&control.key))? {
                    return Ok(None);
                }
                if input.answers.is_empty() && input.messages.is_empty() {
                    return Err(closed());
                }
                let outcome = input::record_input(world, now, input, plan)?;
                // The world lock is still held. A child transaction cannot remove its owner.
                let rows = &mut world
                    .scopes
                    .get_mut(&scope)
                    .expect("locked parent scope")
                    .rows;
                Arc::make_mut(&mut rows.receipts).insert(control.key.clone(), control.entry());
                Ok(Some(outcome))
            })
        })
    }

    fn supports_delegated_approvals(&self) -> bool {
        true
    }

    fn finish_response<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        request: &'a RunId,
        end: stonetread_core::ResponseEnd,
    ) -> StoreFuture<'a, stonetread_core::ResponseEnd> {
        Box::pin(async move {
            crate::receipt::check_end(scope, request, &end)?;
            self.with(|world, now| delegated_response::finish(world, now, scope, request, end))
        })
    }

    fn record_response<'a>(
        &'a self,
        input: ThreadInput,
        agent: AgentKey,
        candidate_run_id: RunId,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, ResponseRecorded> {
        Box::pin(async move {
            let mut input = input;
            let response =
                crate::receipt::ResponseInput::prepare(&mut input, agent, candidate_run_id)?;
            self.with(|world, now| {
                request::refuse_closed(world, &input.scope)?;
                if let Some(child) = input.delegated.clone() {
                    return delegated_response::record(world, now, &response, input, &child, plan);
                }
                let thread = input.scope.clone();
                let waiting_elsewhere = response
                    .viewer()
                    .is_some_and(|viewer| delegated_response::blocked(world, &thread, viewer, now));
                world.transact(&thread, now, |tx| {
                    let existing = match response.request_key() {
                        Some(key) => crate::receipt::lookup(&tx.rows.receipts, key)?,
                        None => None,
                    };
                    let input = input::record_in(tx, input, plan)?;
                    let reserved = response
                        .reservation(&input, existing.as_ref())?
                        .map(|run| request::request_in(tx, run, plan))
                        .transpose()?;
                    let mut review = response.review(input, existing, reserved)?;
                    while let Some((key, verify)) = review.next_check() {
                        verify(crate::receipt::lookup(&tx.rows.receipts, &key)?)?;
                    }
                    let (record, writes) = review.finish()?;
                    if let Some(writes) = writes {
                        let entries = writes.entries(
                            tx.rows.last_event_seq,
                            tx.rows.response_questions(),
                            waiting_elsewhere,
                        );
                        Arc::make_mut(&mut tx.rows.receipts).extend(entries);
                    }
                    Ok(record)
                })
            })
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
        true
    }

    fn cancel_observed<'a>(
        &'a self,
        target: CancelTarget,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
        observers: &'a [String],
    ) -> StoreFuture<'a, CancelOutcome> {
        Box::pin(async move {
            crate::checks::target(&target, client_tool_timeout)?;
            crate::checks::stop_observers(observers)?;
            self.with(|world, now| {
                stop::cancel(world, now, &target, client_tool_timeout, plan, observers)
            })
        })
    }

    fn cancel_requests<'a>(&'a self, runs: &'a [RunRef]) -> StoreFuture<'a, Vec<RunRef>> {
        Box::pin(async move {
            crate::checks::runs(runs)?;
            Ok(self.with(|world, _| reads::cancel_requests(world, runs)))
        })
    }

    fn expire_question<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        question_id: &'a QuestionId,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Option<ExpiredQuestion>> {
        Box::pin(async move {
            scope.validate()?;
            question_id.validate()?;
            crate::checks::duration("the client tool timeout", client_tool_timeout)?;
            self.with(|world, now| {
                stop::expire_question(world, now, scope, question_id, client_tool_timeout, plan)
            })
        })
    }

    fn withdraw_approval<'a>(
        &'a self,
        run: &'a RunRef,
        expected: &'a stonetread_core::PendingQuestion,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, (bool, Option<RunRecord>)> {
        Box::pin(async move {
            crate::checks::run(run)?;
            expected.id.validate()?;
            crate::checks::duration("the client tool timeout", client_tool_timeout)?;
            self.with(|world, now| {
                stop::withdraw_approval(world, now, run, expected, client_tool_timeout, plan)
            })
        })
    }

    fn reconcile_retry<'a>(
        &'a self,
        target: &'a stonetread_core::store::RetryTarget,
        observation: &'a stonetread_core::store::ToolObservation,
        client_tool_timeout: Duration,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, (bool, Option<RunRecord>)> {
        Box::pin(async move {
            crate::checks::retry_target(target, client_tool_timeout)?;
            self.with(|world, now| {
                reconcile::record(world, now, target, observation, client_tool_timeout, plan)
            })
        })
    }

    fn start_run<'a>(
        &'a self,
        run: &'a RunRef,
        start: RunStartWrite,
    ) -> StoreFuture<'a, StartOutcome> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::start(&start)?;
            self.with(|world, now| own::start_run(world, now, run, start))
        })
    }

    fn take_over<'a>(
        &'a self,
        run: &'a RunRef,
        lease_owner: &'a str,
        lease_duration: Duration,
    ) -> StoreFuture<'a, Option<RunRecord>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::lease(lease_owner, lease_duration)?;
            self.with(|world, now| own::take_over(world, now, run, lease_owner, lease_duration))
        })
    }

    fn renew_leases<'a>(
        &'a self,
        lease_owner: &'a str,
        runs: &'a [(RunRef, u32)],
        lease_duration: Duration,
    ) -> StoreFuture<'a, Vec<LeaseState>> {
        Box::pin(async move {
            crate::checks::renewals(lease_owner, runs, lease_duration)?;
            Ok(self.with(|world, now| {
                own::renew_leases(world, now, lease_owner, runs, lease_duration)
            }))
        })
    }

    fn release_run<'a>(
        &'a self,
        run: &'a RunRef,
        lease_owner: &'a str,
        attempt: u32,
        how: Release,
    ) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            crate::checks::run(run)?;
            stonetread_core::limits::check_lease_owner(lease_owner)?;
            self.with(|world, now| own::release_run(world, now, run, lease_owner, attempt, how));
            Ok(())
        })
    }

    fn prepare_run<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        preparation: RunPreparation,
    ) -> StoreFuture<'a, Fenced<Prepared>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::preparation(&preparation)?;
            self.with(|world, now| writes::prepare_run(world, now, run, fence, preparation))
        })
    }

    fn begin_step<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        step: StepStart,
    ) -> StoreFuture<'a, Fenced<StepInput>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::model_call_start(&step.model_call)?;
            self.with(|world, now| writes::begin_step(world, now, run, fence, &step))
        })
    }

    fn write_step<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        step: StepWrite,
    ) -> StoreFuture<'a, Fenced<StepWritten>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::step(&step)?;
            self.with(|world, now| writes::write_step(world, now, run, fence, step))
        })
    }

    fn start_tool_calls<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        calls: Vec<ToolCallStart>,
    ) -> StoreFuture<'a, Fenced<Vec<ToolCallStarted>>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::starts(&calls)?;
            self.with(|world, now| writes::start_tool_calls(world, now, run, fence, calls))
        })
    }

    fn update_tool_calls<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        updates: Vec<ToolCallUpdate>,
        events: Vec<EventDraft>,
    ) -> StoreFuture<'a, Fenced<Vec<bool>>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::updates(&updates)?;
            crate::checks::events(&events)?;
            self.with(|world, now| {
                writes::update_tool_calls(world, now, run, fence, updates, events)
            })
        })
    }

    fn post_question<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        post: PostQuestion,
    ) -> StoreFuture<'a, Fenced<PostedQuestion>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::post(&post)?;
            self.with(|world, now| writes::post_question(world, now, run, fence, post))
        })
    }

    fn park_subagents<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        park: SubagentPark,
    ) -> StoreFuture<'a, Fenced<()>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::park(&park)?;
            self.with(|world, now| writes::park_subagents(world, now, run, fence, park))
        })
    }

    fn flush_events(&self, batches: Vec<EventBatch>) -> StoreFuture<'_, Vec<Fenced<EventRange>>> {
        Box::pin(async move {
            crate::checks::batches(&batches)?;
            self.with(|world, now| writes::flush_events(world, now, batches))
        })
    }

    fn save_compaction<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        compaction: NewCompaction,
    ) -> StoreFuture<'a, Fenced<()>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::compaction(&compaction)?;
            self.with(|world, now| writes::save_compaction(world, now, run, fence, compaction))
        })
    }

    fn start_model_call<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        call: ModelCallStart,
    ) -> StoreFuture<'a, Fenced<u64>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::model_call_start(&call)?;
            self.with(|world, now| writes::start_model_call(world, now, run, fence, &call))
        })
    }

    fn finish_model_call<'a>(
        &'a self,
        run: &'a RunRef,
        fence: Fence,
        finish: ModelCallFinish,
    ) -> StoreFuture<'a, Fenced<()>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::model_call_finish(Some(&finish))?;
            self.with(|world, now| writes::finish_model_call_of(world, now, run, fence, finish))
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
            crate::checks::run(run)?;
            crate::checks::finish(&finish)?;
            self.with(|world, now| writes::finish_run(world, now, run, fence, finish, plan))
        })
    }

    fn startable_runs(&self, limit: u32) -> StoreFuture<'_, Vec<RunRef>> {
        Box::pin(
            async move { Ok(self.with(|world, now| sweeps::startable_runs(world, now, limit))) },
        )
    }

    fn expired_leases(&self, grace: Duration, limit: u32) -> StoreFuture<'_, Vec<RunRef>> {
        Box::pin(async move {
            crate::checks::duration("the grace", grace)?;
            Ok(self.with(|world, now| sweeps::expired_leases(world, now, grace, limit)))
        })
    }

    fn expired_questions(&self, limit: u32) -> StoreFuture<'_, Vec<(ExecutionScope, QuestionId)>> {
        Box::pin(
            async move { Ok(self.with(|world, now| sweeps::expired_questions(world, now, limit))) },
        )
    }

    fn threads_to_prune(
        &self,
        older_than: Duration,
        limit: u32,
    ) -> StoreFuture<'_, Vec<ExecutionScope>> {
        Box::pin(async move {
            crate::checks::duration("the age of an event to prune", older_than)?;
            Ok(self.with(|world, now| sweeps::threads_to_prune(world, now, older_than, limit)))
        })
    }

    fn prune_events<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        older_than: Duration,
        max_rows: u32,
    ) -> StoreFuture<'a, PruneOutcome> {
        Box::pin(async move {
            scope.validate()?;
            crate::checks::duration("the age of an event to prune", older_than)?;
            Ok(self
                .with(|world, now| sweeps::prune_events(world, now, scope, older_than, max_rows)))
        })
    }

    fn due_observers(&self, limit: u32) -> StoreFuture<'_, Vec<ObserverRow>> {
        Box::pin(async move {
            Ok(self
                .with(|world, now| sweeps::due_observers(world, now, None, limit))
                .into_iter()
                .map(|(row, _)| row)
                .collect())
        })
    }

    fn due_observers_for<'a>(
        &'a self,
        names: &'a [String],
        limit: u32,
    ) -> StoreFuture<'a, Vec<ObserverRow>> {
        Box::pin(async move {
            Ok(self
                .due_observer_times(names, limit)
                .await?
                .into_iter()
                .map(|(row, _)| row)
                .collect())
        })
    }
    fn due_observer_times<'a>(
        &'a self,
        names: &'a [String],
        limit: u32,
    ) -> StoreFuture<'a, Vec<(ObserverRow, Option<time::UtcDateTime>)>> {
        Box::pin(async move {
            for name in names {
                crate::checks::observer(name)?;
            }
            if names.is_empty() || limit == 0 {
                return Ok(Vec::new());
            }
            Ok(self.with(|world, now| sweeps::due_observers(world, now, Some(names), limit)))
        })
    }

    fn claim_observer<'a>(
        &'a self,
        run: &'a RunRef,
        observer: &'a str,
        hold_for: Duration,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::observer(observer)?;
            crate::checks::duration("an observer's hold", hold_for)?;
            Ok(self.with(|world, now| sweeps::claim_observer(world, now, run, observer, hold_for)))
        })
    }

    fn observer_delivered<'a>(&'a self, run: &'a RunRef, observer: &'a str) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::observer(observer)?;
            self.with(|world, _| sweeps::observer_delivered(world, run, observer));
            Ok(())
        })
    }

    fn observer_failed<'a>(
        &'a self,
        run: &'a RunRef,
        observer: &'a str,
        error: &'a str,
        retry_in: Option<Duration>,
    ) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            crate::checks::run(run)?;
            crate::checks::observer_failure(observer, error, retry_in)?;
            self.with(|world, now| {
                sweeps::observer_failed(world, now, run, observer, error, retry_in);
            });
            Ok(())
        })
    }

    fn undelivered_observers(&self) -> StoreFuture<'_, u64> {
        Box::pin(async move { Ok(self.with(|world, _| sweeps::undelivered_observers(world))) })
    }

    fn find_grant<'a>(&'a self, lookup: &'a GrantLookup) -> StoreFuture<'a, Option<Grant>> {
        Box::pin(async move {
            crate::checks::lookup(lookup)?;
            Ok(self.with(|world, now| grants::find_grant(world, now, lookup)))
        })
    }

    fn grant_approver<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        agent: &'a AgentKey,
        grant_id: GrantId,
    ) -> StoreFuture<'a, Option<Author>> {
        Box::pin(async move {
            scope.validate()?;
            agent.validate()?;
            Ok(self.with(|world, _| grants::grant_approver(world, scope, agent, grant_id)))
        })
    }

    fn grants<'a>(&'a self, query: &'a GrantQuery) -> StoreFuture<'a, Vec<Grant>> {
        Box::pin(async move {
            query.validate()?;
            Ok(self.with(|world, now| grants::grants(world, now, query)))
        })
    }

    fn put_grant(&self, grant: NewGrant) -> StoreFuture<'_, Grant> {
        Box::pin(async move { self.with(|world, now| grants::put_grant(world, now, &grant)) })
    }

    fn revoke_grant<'a>(&'a self, grant_id: GrantId, by: &'a Author) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            by.validate()?;
            Ok(self.with(|world, now| grants::revoke_grant(world, now, grant_id, by)))
        })
    }

    fn thread<'a>(&'a self, scope: &'a ExecutionScope) -> StoreFuture<'a, Option<ThreadRecord>> {
        Box::pin(async move {
            scope.validate()?;
            Ok(self.with(|world, _| reads::thread(world, scope)))
        })
    }

    fn scope_state<'a>(
        &'a self,
        scope: &'a ExecutionScope,
    ) -> StoreFuture<'a, Option<serde_json::Value>> {
        Box::pin(async move {
            scope.validate()?;
            Ok(self.with(|world, _| {
                world
                    .scopes
                    .get(scope)
                    .and_then(|scope| scope.rows.state.clone())
            }))
        })
    }

    fn conversation<'a>(
        &'a self,
        scope: &'a ExecutionScope,
    ) -> StoreFuture<'a, StoredConversation> {
        Box::pin(async move {
            scope.validate()?;
            self.with(|world, _| reads::conversation(world, scope))
        })
    }

    fn thread_heads<'a>(
        &'a self,
        thread_ids: &'a [ExecutionScope],
    ) -> StoreFuture<'a, Vec<ThreadHead>> {
        Box::pin(async move {
            crate::checks::threads(thread_ids)?;
            Ok(self.with(|world, _| reads::thread_heads(world, thread_ids)))
        })
    }

    fn thread_usage<'a>(
        &'a self,
        thread: &'a stonetread_core::ThreadId,
        by: &'a Author,
    ) -> StoreFuture<'a, stonetread_core::ThreadUsage> {
        Box::pin(async move {
            thread.validate()?;
            by.validate()?;
            usage::thread_usage(&self.world(), thread, by, None)
        })
    }

    fn task_journal<'a>(
        &'a self,
        thread: &'a stonetread_core::ThreadId,
        task_id: &'a str,
        by: &'a Author,
    ) -> StoreFuture<'a, Option<stonetread_core::store::TaskJournal>> {
        Box::pin(async move {
            thread.validate()?;
            by.validate()?;
            let report = usage::thread_usage(&self.world(), thread, by, Some(task_id))?;
            Ok(report.into_task_journal(task_id))
        })
    }

    fn thread_activity<'a>(&'a self, scope: &'a ExecutionScope) -> StoreFuture<'a, ThreadActivity> {
        Box::pin(async move {
            scope.validate()?;
            Ok(self.with(|world, now| sweeps::thread_activity(world, now, scope)))
        })
    }

    fn archive_thread<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome> {
        Box::pin(async move {
            scope.validate()?;
            self.with(|world, now| stop::archive_thread(world, now, scope, plan))
        })
    }

    fn delete_thread<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, CancelOutcome> {
        Box::pin(async move {
            scope.validate()?;
            self.with(|world, now| stop::delete_thread(world, now, scope, plan))
        })
    }

    fn prune_history(
        &self,
        inactive_grants_before: Option<time::UtcDateTime>,
        completed_model_calls_before: Option<time::UtcDateTime>,
        max_rows: u32,
    ) -> StoreFuture<'_, u32> {
        Box::pin(async move {
            crate::checks::cleanup_batch("history cleanup", max_rows)?;
            Ok(self.with(|world, now| {
                retention::prune_history(
                    world,
                    now,
                    inactive_grants_before,
                    completed_model_calls_before,
                    max_rows,
                )
            }))
        })
    }

    fn purge_standalone<'a>(
        &'a self,
        root: &'a RunId,
        finished_before: UtcDateTime,
        max_rows: u32,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            root.validate()?;
            crate::checks::cleanup_batch("standalone purge", max_rows)?;
            Ok(self.with(|world, now| {
                stop::purge_standalone(world, now, root, finished_before, max_rows)
            }))
        })
    }

    fn purge_thread<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        max_rows: u32,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            scope.validate()?;
            self.with(|world, now| stop::purge_thread(world, now, scope, max_rows))
        })
    }

    fn run_admission<'a>(
        &'a self,
        run: &'a RunRef,
        agent: &'a AgentKey,
    ) -> StoreFuture<'a, RunAdmission> {
        Box::pin(async move {
            crate::checks::run(run)?;
            agent.validate()?;
            self.with(|world, _| {
                request::refuse_closed(world, &run.scope)?;
                let Some(scope) = world.scopes.get(&run.scope) else {
                    return Ok(RunAdmission::Vacant);
                };
                if let Some(row) = scope.rows.run(&run.run_id) {
                    return Ok(RunAdmission::Existing {
                        agent: row.agent.clone(),
                        requested_by: row.requested_by.clone(),
                    });
                }
                if run.scope.conversation_id().is_some()
                    && let Some(row) = scope.rows.runs.iter().find(|row| &row.run.agent == agent)
                {
                    return Ok(RunAdmission::First {
                        requested_by: row.run.requested_by.clone(),
                        agent_instance: row.run.request.agent_instance.clone(),
                    });
                }
                Ok(RunAdmission::Vacant)
            })
        })
    }

    fn run<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Option<RunRecord>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            Ok(self.with(|world, _| reads::run(world, run)))
        })
    }

    fn runs<'a>(&'a self, query: &'a RunQuery) -> StoreFuture<'a, Vec<RunRecord>> {
        Box::pin(async move {
            query.scope.validate()?;
            if let Some(id) = &query.agent {
                id.validate()?;
            }
            Ok(self.with(|world, _| reads::runs(world, query)))
        })
    }

    fn dispatch_links<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        inputs: &'a [stonetread_core::MessageId],
    ) -> StoreFuture<'a, Vec<(RunId, stonetread_core::MessageId)>> {
        Box::pin(async move {
            scope.validate()?;
            let wanted: std::collections::HashSet<_> = inputs.iter().collect();
            let world = self.world();
            let Some(state) = world.scopes.get(scope) else {
                return Ok(Vec::new());
            };
            Ok(state
                .rows
                .runs
                .iter()
                .filter_map(|row| {
                    let id = row.run.request.dispatch_id.as_ref()?;
                    wanted
                        .contains(id)
                        .then(|| (row.run.run_id.clone(), id.clone()))
                })
                .collect())
        })
    }

    fn response_boundary<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        request: &'a RunId,
    ) -> StoreFuture<'a, Option<stonetread_core::store::ResponseBoundary>> {
        Box::pin(async move {
            scope.validate()?;
            request.validate()?;
            let world = self.world();
            let Some(state) = world.scopes.get(scope) else {
                return Ok(None);
            };
            Ok(match state.rows.receipts.get(&format!("r:{request}")) {
                Some(crate::receipt::Entry::Request(receipt)) => receipt.boundary.clone(),
                _ => None,
            })
        })
    }

    fn first_continuation<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        agent: &'a AgentKey,
        asking: &'a RunId,
    ) -> StoreFuture<'a, Option<RunId>> {
        Box::pin(async move {
            scope.validate()?;
            agent.validate()?;
            asking.validate()?;
            Ok(self.with(|world, _| reads::first_continuation(world, scope, agent, asking)))
        })
    }

    fn message_tails<'a>(
        &'a self,
        threads: &'a [stonetread_core::ThreadId],
    ) -> StoreFuture<'a, Vec<stonetread_core::store::MessageTail>> {
        Box::pin(async move {
            crate::checks::message_tails(threads)?;
            Ok(self.with(|world, _| {
                use stonetread_core::store::MessageTail;
                threads
                    .iter()
                    .map(|thread| {
                        let head = world
                            .scopes
                            .get(&ExecutionScope::from(thread))
                            .filter(|s| s.rows.deleted_at.is_none())
                            .map_or(0, |s| s.rows.last_message_seq);
                        let message = reads::messages(world, &MessageTail::query(thread, head))
                            .pop()
                            .filter(|m| m.for_agent.is_none() && m.tool_calls.is_empty());
                        MessageTail {
                            thread: thread.clone(),
                            head,
                            message,
                        }
                    })
                    .collect()
            }))
        })
    }

    fn public_messages<'a>(
        &'a self,
        keys: &'a [(stonetread_core::ThreadId, stonetread_core::MessageId)],
    ) -> StoreFuture<'a, Vec<Option<StoredMessage>>> {
        Box::pin(async move {
            crate::checks::public_messages(keys)?;
            Ok(self.with(|world, _| {
                keys.iter()
                    .map(|(thread, id)| {
                        let mut query = MessageQuery::new(thread).visible_only();
                        query.public_id_hint = Some(id.clone());
                        reads::messages(world, &query).pop()
                    })
                    .collect()
            }))
        })
    }

    fn supports_public_id_hint(&self) -> bool {
        true
    }

    fn messages<'a>(&'a self, query: &'a MessageQuery) -> StoreFuture<'a, Vec<StoredMessage>> {
        Box::pin(async move {
            crate::checks::messages_query(query)?;
            Ok(self.with(|world, _| reads::messages(world, query)))
        })
    }

    fn tool_calls<'a>(&'a self, query: &'a ToolCallQuery) -> StoreFuture<'a, Vec<ToolCallRecord>> {
        Box::pin(async move {
            crate::checks::calls_query(query)?;
            Ok(self.with(|world, _| reads::tool_calls(world, query)))
        })
    }

    fn questions<'a>(&'a self, query: &'a QuestionQuery) -> StoreFuture<'a, Vec<QuestionRecord>> {
        Box::pin(async move {
            crate::checks::questions_query(query)?;
            Ok(self.with(|world, _| reads::questions(world, query)))
        })
    }

    fn question_candidates<'a>(
        &'a self,
        query: &'a stonetread_core::store::QuestionSearch,
    ) -> StoreFuture<'a, stonetread_core::store::QuestionBatch> {
        Box::pin(async move {
            let known = std::collections::BTreeMap::new();
            Ok(self.recheck_questions(query, &known).await?.0)
        })
    }

    fn recheck_questions<'a>(
        &'a self,
        query: &'a stonetread_core::store::QuestionSearch,
        known: &'a std::collections::BTreeMap<String, (stonetread_core::ThreadId, u64)>,
    ) -> StoreFuture<'a, (stonetread_core::store::QuestionBatch, Vec<String>)> {
        Box::pin(async move {
            crate::checks::question_search(query)?;
            self.with(|world, _| reads::question_candidates(world, query, known))
        })
    }

    fn delegated_questions<'a>(
        &'a self,
        thread: &'a stonetread_core::ThreadId,
        ids: &'a [QuestionId],
    ) -> StoreFuture<'a, Vec<QuestionRecord>> {
        Box::pin(async move {
            thread.validate()?;
            ids.iter().try_for_each(QuestionId::validate)?;
            Ok(self.with(|world, _| reads::delegated_questions(world, thread, ids)))
        })
    }

    fn latest_compaction<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        agent: &'a AgentKey,
    ) -> StoreFuture<'a, Option<CompactionRecord>> {
        Box::pin(async move {
            scope.validate()?;
            agent.validate()?;
            Ok(self.with(|world, _| reads::latest_compaction(world, scope, agent)))
        })
    }

    fn model_calls<'a>(&'a self, run: &'a RunRef) -> StoreFuture<'a, Vec<ModelCallRecord>> {
        Box::pin(async move {
            crate::checks::run(run)?;
            Ok(self.with(|world, _| reads::model_calls(world, run)))
        })
    }

    fn events<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        after_seq: u64,
        through_seq: Option<u64>,
        limit: u32,
    ) -> StoreFuture<'a, Vec<StoredEvent>> {
        Box::pin(async move {
            scope.validate()?;
            Ok(self.with(|world, _| reads::events(world, scope, after_seq, through_seq, limit)))
        })
    }

    fn event_page<'a>(
        &'a self,
        scope: &'a ExecutionScope,
        after_seq: u64,
        through_seq: Option<u64>,
        limit: u32,
        byte_limit: usize,
    ) -> StoreFuture<'a, Vec<StoredEvent>> {
        Box::pin(async move {
            scope.validate()?;
            Ok(self.with(|world, _| {
                reads::event_page(world, scope, after_seq, through_seq, limit, byte_limit)
            }))
        })
    }

    fn run_summaries<'a>(&'a self, query: &'a RunSummaryQuery) -> StoreFuture<'a, Vec<RunSummary>> {
        Box::pin(async move {
            query.validate()?;
            Ok(self.with(|world, _| reads::run_summaries(world, query)))
        })
    }
}
