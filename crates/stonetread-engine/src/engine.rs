//! `Engine`: the run lifecycle of one process, with its builder and the methods the facade's
//! `Runtime` and the output part call (api.md "`Runtime`"; overview.md "뒤에서 도는 일").

mod threads;

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;

use futures::FutureExt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use stonetread_core::{
    Agent, AgentKey, AgentResolver, Answer, AppGateFn, Author, CancelOutcome, CancelTarget,
    ClientToolResult, ClockOffset, ClosedQuestions, ContextPolicy, DataMap, Error, EventTranslator,
    ExecutionScope, Grant, GrantId, GrantQuery, MayAnswerFn, Message, ModelProvider, ModelRegistry,
    NewGrant, OutputSpeed, Result, Role, RunFinishedHandler, RunRef, RunRequest, RunStatus, Store,
};
use tokio::sync::{OnceCell, mpsc, oneshot, watch};
use tokio::task::{AbortHandle, JoinHandle};
use tokio_util::sync::CancellationToken;

use crate::body::RunBody;
use crate::clock::{Freeze, LocalClock};
use crate::handle::RunHandle;
use crate::input::{AcceptedMessage, ExternalMessage, Incoming, Received};
use crate::lease::{Health, Lease};
use crate::observers::{ObserverDispatcher, Registration, stop_key};
use crate::questions::{OutsideInput, QuestionVisibility, Questions};
use crate::queue::{self, RunQueue};
use crate::run_loop::{LoopParts, RunLoop};
use crate::settings::{EngineSettings, SHUTDOWN_MARGIN, SHUTDOWN_TOOL_WAIT};
use crate::writer::{Command, Jobs, RunWriter};

/// The engine of one process: it starts, owns, writes and finishes runs. Cheap to clone;
/// clones share everything. The facade's `Runtime` holds one.
#[derive(Clone)]
pub struct Engine {
    pub(crate) inner: Arc<Inner>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("worker_name", &self.inner.settings.worker.name)
            .finish_non_exhaustive()
    }
}

/// What every part of the engine shares.
pub(crate) struct Inner {
    pub(crate) files: Option<std::sync::Weak<dyn stonetread_core::files::FileStore>>,
    pub(crate) delegated_approvals: bool,
    pub(crate) collaborators: crate::team::Leads,
    pub(crate) task_observers: Vec<(String, Arc<crate::TaskObserverFn>)>,
    pub(crate) team_scheduler: crate::team::Scheduler,
    pub(crate) store: Arc<dyn Store>,
    pub(crate) translator: Arc<dyn EventTranslator>,
    pub(crate) settings: Arc<EngineSettings>,
    pub(crate) clock: LocalClock,
    pub(crate) body: Mutex<Option<Arc<dyn RunBody>>>,
    pub(crate) questions: Questions,
    pub(crate) observers: ObserverDispatcher,
    pub(crate) lease: Arc<Lease>,
    pub(crate) health: Arc<Health>,
    pub(crate) freeze: Freeze,
    pub(crate) writer: mpsc::UnboundedSender<Command>,
    /// The writer's jobs and cycle calls, for shutdown to wait for and stop.
    pub(crate) jobs: Jobs,
    /// Held by a sweep; shutdown takes it to stop the sweep between two actions.
    sweeping: tokio::sync::Mutex<()>,
    /// Cuts short a sweep that has not reached a safe point by the shutdown deadline.
    stop_sweep: CancellationToken,
    pub(crate) queue: RunQueue,
    /// Raised whenever a run finished, was lost, let go or cancelled here; `RunHandle::wait`
    /// watches it besides reading the store.
    pub(crate) changed: watch::Sender<u64>,
    /// The writer's task and the background loops.
    pub(crate) background: Mutex<Vec<AbortHandle>>,
    pub(crate) shut_down: OnceCell<()>,
    /// `shutdown()` returned (or `shutdown_now()` ran): every call answers `SHUT_DOWN`.
    pub(crate) done: std::sync::atomic::AtomicBool,
}

impl Inner {
    /// `SHUT_DOWN` once the engine has shut down.
    pub(crate) fn open(&self) -> Result<()> {
        if self.done.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(Error::shut_down());
        }
        Ok(())
    }

    /// Marks the engine shut down and wakes every waiting handle, which then answers `SHUT_DOWN`.
    fn mark_done(&self) {
        self.done.store(true, std::sync::atomic::Ordering::SeqCst);
        // Finished handles retain the store, but no longer need agents or application data.
        let body = self
            .body
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        drop(body);
        self.notify();
    }

    pub(crate) fn notify(&self) {
        self.changed
            .send_modify(|count| *count = count.wrapping_add(1));
    }

    pub(crate) fn abort_background(&self) {
        self.team_scheduler.abort();
        for task in self
            .background
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
        {
            task.abort();
        }
    }

    /// One write cycle, as if `flush_interval` had passed; returns when it is over.
    pub(crate) async fn cycle(&self) {
        let (done, over) = oneshot::channel();
        if self
            .writer
            .send(Command::Cycle(
                self.settings.worker.flush_interval,
                Some(done),
            ))
            .is_ok()
        {
            let _ = over.await;
        }
    }
}

/// How long a stop waits for a running tool before its call is recorded `unknown`.
const CANCEL_GRACE: Duration = Duration::from_secs(2);

/// Builds an [`Engine`]. `store` and `translator` are required; without a `body`, the agent
/// loop needs an agent or a resolver. Only tool-only definitions may run
/// without a model provider.
#[must_use]
pub struct EngineBuilder {
    store: Option<Arc<dyn Store>>,
    clock: ClockOffset,
    translator: Option<Arc<dyn EventTranslator>>,
    task_observers: Vec<(String, Arc<crate::TaskObserverFn>)>,
    observers: Vec<Registration>,
    may_answer: Option<Arc<MayAnswerFn>>,
    may_view_question: Option<Arc<stonetread_core::MayViewQuestionFn>>,
    delegated_approvals: bool,
    settings: EngineSettings,
    body: Option<Arc<dyn RunBody>>,
    manual: bool,
    task_leads: Vec<(stonetread_core::AgentKey, stonetread_core::Collaboration)>,
    task_lead_policy: Option<Arc<crate::TaskLeadPolicyFn>>,
    background_task_policy: Option<Arc<crate::BackgroundTaskPolicyFn>>,
    agent_loop: AgentLoop,
}

/// Registrations consumed together when building the default run body.
#[derive(Default)]
struct AgentLoop {
    providers: Vec<Arc<dyn ModelProvider>>,
    agents: Vec<Agent>,
    resolver: Option<Arc<dyn AgentResolver>>,
    agent_policy: Option<Arc<stonetread_core::agent::AgentPolicyFn>>,
    tool_only_resolver: bool,
    gate: Option<Arc<AppGateFn>>,
    data: DataMap,
    policy: ContextPolicy,
    speed: OutputSpeed,
    cancel_grace: Duration,
}

impl EngineBuilder {
    /// The store. Required.
    pub fn store(mut self, store: Arc<dyn Store>) -> Self {
        self.store = Some(store);
        self
    }

    /// The store's clock offset (zero in production). The engine's own clock follows it.
    pub fn clock(mut self, clock: ClockOffset) -> Self {
        self.clock = clock;
        self
    }

    /// The translator of the output part. Required.
    pub fn translator(mut self, translator: Arc<dyn EventTranslator>) -> Self {
        self.translator = Some(translator);
        self
    }

    /// A named observer (api.md `.observer(name, ..)`). A name is 1 to 64 printable ASCII
    /// characters without spaces, and no two are the same; `start` checks.
    pub fn observer(
        mut self,
        name: impl Into<String>,
        handler: Arc<dyn RunFinishedHandler>,
    ) -> Self {
        let name = name.into();
        let stop = handler.observe_stops().then(|| stop_key(&name));
        self.observers.push(Registration {
            name,
            stop,
            handler,
        });
        self
    }

    /// Register a root-task observer. Names are shared with run observers.
    pub fn task_observer(mut self, name: String, handler: Arc<crate::TaskObserverFn>) -> Self {
        self.task_observers.push((name, handler));
        self
    }

    /// Allow a delegated tool to ask for approval or input. Off by default.
    pub fn delegated_approvals(mut self, enabled: bool) -> Self {
        self.delegated_approvals = enabled;
        self
    }

    /// Authorize disclosure separately from an actual answer.
    pub fn may_view_question(mut self, f: Arc<stonetread_core::MayViewQuestionFn>) -> Self {
        self.may_view_question = Some(f);
        self
    }

    /// Who may answer (api.md `.may_answer(f)`). Without it, the default rule.
    pub fn may_answer(mut self, f: Arc<MayAnswerFn>) -> Self {
        self.may_answer = Some(f);
        self
    }

    /// The settings; `start` checks them.
    pub fn settings(mut self, settings: EngineSettings) -> Self {
        self.settings = settings;
        self
    }

    /// What a run does once this process owns it, in place of the agent loop (the lifecycle
    /// tests' scripted body).
    #[cfg(feature = "testing")]
    pub fn body(mut self, body: Arc<dyn RunBody>) -> Self {
        self.body = Some(body);
        self
    }

    /// Background loops off: the test drives the write cycle, the lease and the sweep.
    #[cfg(feature = "testing")]
    pub fn manual_ticks(mut self) -> Self {
        self.manual = true;
        self
    }

    /// A model provider. May be called several times; the first is the default (api.md "모델").
    pub fn model_provider(mut self, provider: Arc<dyn ModelProvider>) -> Self {
        self.agent_loop.providers.push(provider);
        self
    }

    /// A fixed agent, found by its key; used before the resolver. Two with one key:
    /// `start` refuses with `INVALID_ARGUMENT`.
    pub fn agent(mut self, agent: Agent) -> Self {
        self.agent_loop.agents.push(agent);
        self
    }

    /// Allow this resolver-backed agent to accept independent tasks. The
    /// resolver still runs for each turn and applies the application's policy.
    pub fn task_lead(
        mut self,
        key: impl Into<stonetread_core::AgentKey>,
        policy: stonetread_core::Collaboration,
    ) -> Self {
        self.task_leads.push((key.into(), policy));
        self
    }

    /// Fallback admission for explicit task requests to unregistered, resolved keys.
    pub fn task_lead_policy(mut self, policy: Arc<crate::TaskLeadPolicyFn>) -> Self {
        self.task_lead_policy = Some(policy);
        self
    }

    /// Bind foreground commands to the authenticated host's decisions.
    pub fn background_task_policy(
        mut self,
        policy: Option<Arc<crate::BackgroundTaskPolicyFn>>,
    ) -> Self {
        self.background_task_policy = policy;
        self
    }

    /// Puts an agent together for each run whose key has no fixed agent.
    pub fn agent_resolver(mut self, resolver: Arc<dyn AgentResolver>) -> Self {
        self.agent_loop.tool_only_resolver = false;
        self.agent_loop.resolver = Some(resolver);
        self
    }

    /// Resolve only explicit host invocations, returning a tool-only agent.
    pub fn tool_only_resolver(mut self, resolver: Arc<dyn AgentResolver>) -> Self {
        self.agent_loop.tool_only_resolver = true;
        self.agent_loop.resolver = Some(resolver);
        self
    }

    /// Apply the host's resource check to every agent resolution.
    #[doc(hidden)]
    pub fn agent_policy(
        mut self,
        policy: Option<Arc<stonetread_core::agent::AgentPolicyFn>>,
    ) -> Self {
        self.agent_loop.agent_policy = policy;
        self
    }

    /// The application's gate (api.md `.gate(f)`).
    pub fn gate(mut self, gate: Arc<AppGateFn>) -> Self {
        self.agent_loop.gate = Some(gate);
        self
    }

    /// What tools read with `cx.data::<T>()`.
    pub fn data(mut self, data: DataMap) -> Self {
        self.agent_loop.data = data;
        self
    }

    /// The context policy of an agent without its own. Default: `ContextPolicy::default()`.
    pub fn context_policy(mut self, policy: ContextPolicy) -> Self {
        self.agent_loop.policy = policy;
        self
    }

    /// The output speed when neither the run, the agent nor the model gives one. Default:
    /// unlimited.
    pub fn output_speed(mut self, speed: OutputSpeed) -> Self {
        self.agent_loop.speed = speed;
        self
    }

    /// How long a stop waits for a running tool (2 s), shortened for tests.
    #[cfg(feature = "testing")]
    pub fn cancel_grace(mut self, grace: Duration) -> Self {
        self.agent_loop.cancel_grace = grace;
        self
    }

    /// Shared with the facade's workerless definition validator.
    #[doc(hidden)]
    pub fn validate_static_agents<'a>(
        agents: impl IntoIterator<Item = &'a Agent>,
        models: &ModelRegistry,
        data: &DataMap,
        require_declared_permissions: bool,
        policy: &ContextPolicy,
    ) -> Result<()> {
        policy.validate()?;
        let check_summary =
            |policy: &stonetread_core::ContextPolicy| -> stonetread_core::Result<()> {
                if let stonetread_core::Compaction::Auto {
                    summary_model: Some(name),
                    ..
                } = &policy.compaction
                {
                    models
                        .resolve(name)
                        .map_err(|e| Error::invalid_argument(e.to_string()))?
                        .spec
                        .validate()?;
                }
                Ok(())
            };
        check_summary(policy)?;
        for agent in agents {
            crate::assemble::check_tools(agent, data, None, require_declared_permissions)
                .map_err(Error::invalid_argument)?;
            if agent.is_tool_only() {
                continue;
            }
            if let Some(policy) = agent.context_policy() {
                check_summary(policy)?;
            }
            {
                let selected = models
                    .resolve(agent.model())
                    .map_err(|e| Error::invalid_argument(e.to_string()))?;
                selected.spec.validate().map_err(|error| {
                    Error::invalid_argument(format!(
                        "the model `{}` of agent `{}`: {}",
                        agent.model(),
                        agent.key(),
                        error.message()
                    ))
                })?;
            }
        }
        Ok(())
    }

    /// The agent loop, when no body was given.
    fn agent_loop(
        config: AgentLoop,
        require_declared_permissions: bool,
        visibility: QuestionVisibility,
    ) -> Result<Arc<dyn RunBody>> {
        let AgentLoop {
            providers,
            agents,
            resolver,
            agent_policy,
            tool_only_resolver,
            gate,
            data,
            policy,
            speed,
            cancel_grace,
        } = config;
        if providers.is_empty()
            && (!agents.iter().all(Agent::is_tool_only)
                || resolver.is_some() && !tool_only_resolver
                || agents.is_empty() && resolver.is_none())
        {
            return Err(Error::invalid_argument(
                "the agent loop needs a model provider",
            ));
        }
        if agents.is_empty() && resolver.is_none() {
            return Err(Error::invalid_argument(
                "the agent loop needs an agent or an agent resolver",
            ));
        }
        speed.validate()?;
        let mut fixed = HashMap::new();
        for agent in agents {
            let key = agent.key().clone();
            if fixed.insert(key.clone(), agent).is_some() {
                return Err(Error::invalid_argument(format!(
                    "two agents have the key `{key}`"
                )));
            }
        }
        for provider in &providers {
            // The provider's name is stored with every model call (2.12).
            stonetread_core::limits::check_provider_name(provider.name())?;
        }
        let models = providers
            .into_iter()
            .fold(ModelRegistry::new(), ModelRegistry::provider);
        Self::validate_static_agents(
            fixed.values(),
            &models,
            &data,
            require_declared_permissions,
            &policy,
        )?;
        Ok(Arc::new(RunLoop {
            parts: Arc::new(LoopParts {
                models,
                agents: fixed,
                resolver,
                agent_policy,
                tool_only_resolver,
                gate,
                visibility,
                require_declared_permissions,
                data,
                policy,
                speed,
                cancel_grace,
            }),
        }))
    }

    fn validate_registration(&self) -> Result<()> {
        if self.observers.iter().any(|o| o.stop.is_some())
            && self
                .store
                .as_ref()
                .is_some_and(|s| !s.supports_stop_observers())
        {
            return Err(Error::invalid_argument(
                "this store does not support stop observers",
            ));
        }
        if self.delegated_approvals
            && self
                .store
                .as_ref()
                .is_some_and(|store| !store.supports_delegated_approvals())
        {
            return Err(Error::invalid_argument(
                "this store does not support delegated approvals",
            ));
        }
        if (!self.task_leads.is_empty() || self.task_lead_policy.is_some())
            && self.agent_loop.resolver.is_none()
        {
            return Err(Error::invalid_argument(
                "task_lead and task_lead_policy require an agent source or resolver",
            ));
        }
        for key in self.observers.iter().filter_map(|o| o.stop.as_deref()) {
            stonetread_core::limits::check_observer_name(key)?;
        }
        check_observers(
            self.observers
                .iter()
                .map(|o| o.name.as_str())
                .chain(self.task_observers.iter().map(|(name, _)| name.as_str()))
                .chain(self.settings.retired_observers.iter().map(String::as_str)),
        )
    }

    /// Checks everything and starts the background tasks. `INVALID_ARGUMENT` names what is
    /// wrong.
    #[allow(clippy::unused_async, clippy::unused_async_trait_impl)]
    pub async fn start(self) -> Result<Engine> {
        self.validate_registration()?;
        let store = self
            .store
            .ok_or_else(|| Error::invalid_argument("an engine needs a store"))?;
        let translator = self
            .translator
            .ok_or_else(|| Error::invalid_argument("an engine needs a translator"))?;
        let settings = Arc::new(self.settings);
        let visibility = QuestionVisibility {
            check: self.may_view_question,
            hook_timeout: settings.limits.hook_timeout,
        };
        let collaborators = crate::team::Leads::new(
            &self.agent_loop.agents,
            self.task_leads,
            self.task_lead_policy,
            self.background_task_policy,
            settings.allow_threadless_tasks,
        )?;
        let files = crate::files::registered(&self.agent_loop.data);
        let body = match self.body {
            Some(body) => body,
            None => Self::agent_loop(
                self.agent_loop,
                settings.require_declared_permissions,
                visibility.clone(),
            )?,
        };
        settings.validate()?;

        let clock = LocalClock::new(self.clock);
        let freeze = Freeze::default();
        let health = Arc::new(Health::new(
            clock.clone(),
            settings.worker.store_write_timeout,
        ));
        let (writer_tx, writer_rx) = mpsc::unbounded_channel();
        let lease = Arc::new(Lease::new(
            store.clone(),
            &settings,
            clock.clone(),
            health.clone(),
            freeze.clone(),
            writer_tx.clone(),
        ));
        let jobs = Jobs::new(
            store.clone(),
            translator.clone(),
            health.clone(),
            freeze.clone(),
            &settings,
        );
        let writer = RunWriter::new(jobs.clone(), lease.clone(), settings.worker.flush_interval);
        // The engine's own observer reaches the engine through a weak handle.
        let inner = Arc::new_cyclic(|engine| Inner {
            files,
            collaborators,
            task_observers: self.task_observers,
            team_scheduler: crate::team::Scheduler::default(),
            delegated_approvals: self.delegated_approvals,
            questions: Questions::new(
                store.clone(),
                translator.clone(),
                self.may_answer,
                visibility,
                &settings,
                crate::observers::stop_names(&self.observers),
            ),
            observers: ObserverDispatcher::new(
                store.clone(),
                self.observers,
                Arc::new(crate::subagents::Delivery {
                    inner: engine.clone(),
                }),
                health.clone(),
                freeze.clone(),
                clock.clone(),
                settings.worker.observer_retry_for,
                settings.retired_observers.clone(),
            ),
            jobs,
            sweeping: tokio::sync::Mutex::new(()),
            stop_sweep: CancellationToken::new(),
            queue: RunQueue::new(settings.worker.max_concurrent_runs),
            store,
            translator,
            settings,
            clock,
            body: Mutex::new(Some(body)),
            lease,
            health,
            freeze,
            writer: writer_tx,
            changed: watch::Sender::new(0),
            background: Mutex::new(Vec::new()),
            shut_down: OnceCell::new(),
            done: std::sync::atomic::AtomicBool::new(false),
        });

        start_workers(&inner, writer, writer_rx, self.manual);
        Ok(Engine { inner })
    }
}

fn start_workers(
    inner: &Arc<Inner>,
    writer: RunWriter,
    writer_rx: mpsc::UnboundedReceiver<Command>,
    manual: bool,
) {
    // Hold the list lock while registering: an immediate failure must stop every sibling.
    let mut background = inner
        .background
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    background.push(supervise(inner, "writer", writer.run(writer_rx, !manual)));
    background.push(supervise(
        inner,
        "store writes",
        inner.jobs.unresponsive.clone().cancelled_owned(),
    ));
    if !manual {
        background.push(supervise(inner, "lease", lease_loop(inner.clone())));
        background.push(supervise(inner, "sweep", sweep_loop(inner.clone())));
    }
}

/// Losing an essential task invalidates this worker. Let the leases lapse so another worker
/// resumes from durable writes, even when a store call's commit was unconfirmed.
fn supervise(
    inner: &Arc<Inner>,
    name: &'static str,
    task: impl Future<Output = ()> + Send + 'static,
) -> AbortHandle {
    let worker = Arc::downgrade(inner);
    tokio::spawn(async move {
        let panicked = AssertUnwindSafe(task).catch_unwind().await.is_err();
        if let Some(inner) = worker.upgrade()
            && !inner.queue.is_closed()
        {
            tracing::error!(
                task = name,
                panicked,
                "an essential task exited; stopping this worker"
            );
            inner.queue.close();
            inner.stop_sweep.cancel();
            inner.jobs.abort();
            inner.lease.deadline_all();
            inner.queue.abort_bodies();
            inner.queue.abort_supervisors();
            inner.observers.abort_all();
            inner.abort_background();
            inner.mark_done();
        }
    })
    .abort_handle()
}

/// A stop received here is told to the runs this process holds at once; a queued run stopped
/// directly wakes the waiting handles.
pub(crate) fn stopped(inner: &Inner, outcome: &CancelOutcome) {
    for run in &outcome.requested {
        if let Some(signals) = inner.lease.signals(run) {
            signals.fire_cancel();
        }
    }
    if !outcome.cancelled.is_empty() {
        #[cfg(feature = "telemetry")]
        inner.queue.links.forget(&outcome.cancelled);
        inner.notify();
    }
}

/// Every observer has a valid name, and no two have the same. A name that starts with
/// `stonetread.` is the engine's own (subagents.md "결과 전달").
fn check_observers<'a>(names: impl Iterator<Item = &'a str>) -> Result<()> {
    let mut seen: Vec<&str> = Vec::new();
    for name in names {
        stonetread_core::limits::check_observer_name(name)?;
        if name.starts_with(crate::subagents::OBSERVER_PREFIX) {
            return Err(Error::invalid_argument(format!(
                "the observer name `{name}` starts with `{}`, which is kept for the engine's own",
                crate::subagents::OBSERVER_PREFIX
            )));
        }
        if seen.contains(&name) {
            return Err(Error::invalid_argument(format!(
                "two observers are named `{name}`"
            )));
        }
        seen.push(name);
    }
    Ok(())
}

/// Renewals every third of the lease, and a look for stop requests every write cycle, on a
/// task of their own so a slow write cycle does not delay them (storage.md "쓰기 주기": "담당
/// 기한은 다른 연결에서 뒤로 미룬다").
async fn lease_loop(inner: Arc<Inner>) {
    let mut renew = tokio::time::interval(inner.settings.renew_every());
    let mut cancels = tokio::time::interval(inner.settings.worker.flush_interval);
    renew.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    cancels.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = renew.tick() => inner.lease.renew_now().await,
            _ = cancels.tick() => inner.lease.check_cancels().await,
        }
    }
}

/// The sweep and the observer round, every `sweep_interval`.
async fn sweep_loop(inner: Arc<Inner>) {
    let mut interval = tokio::time::interval(inner.settings.sweep_interval);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        if inner.queue.is_closed() {
            return;
        }
        // The deliveries run on their own; the next sweep does not wait for them.
        drop(Box::pin(sweep(&inner)).await);
    }
}

pub(crate) async fn sweep(inner: &Arc<Inner>) -> Vec<JoinHandle<()>> {
    let _sweeping = inner.sweeping.lock().await;
    if inner.queue.is_closed() {
        return Vec::new();
    }
    inner
        .stop_sweep
        .run_until_cancelled(async {
            Box::pin(queue::sweep(inner)).await;
            inner.observers.round().await
        })
        .await
        .unwrap_or_default()
}

impl Engine {
    /// Check visibility using the same policy as the pending-approval list.
    pub async fn may_view_question(
        &self,
        question: &stonetread_core::PendingQuestion,
        by: &Author,
    ) -> bool {
        self.inner.questions.may_view_question(question, by).await
    }

    /// A builder with the default settings.
    pub fn builder() -> EngineBuilder {
        EngineBuilder {
            store: None,
            clock: ClockOffset::new(),
            translator: None,
            observers: Vec::new(),
            task_observers: Vec::new(),
            may_answer: None,
            may_view_question: None,
            delegated_approvals: false,
            settings: EngineSettings::default(),
            body: None,
            manual: false,
            task_leads: Vec::new(),
            task_lead_policy: None,
            background_task_policy: None,
            agent_loop: AgentLoop {
                cancel_grace: CANCEL_GRACE,
                ..AgentLoop::default()
            },
        }
    }

    /// The name written as `lease_owner` (api.md `worker.name`).
    #[must_use]
    pub fn worker_name(&self) -> &str {
        &self.inner.settings.worker.name
    }

    /// Whether this process accepts new run ownership.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        !self.inner.queue.is_closed()
    }

    /// Reads this worker's counters and its store's undelivered observer count.
    pub async fn worker_status(&self) -> Result<crate::WorkerStatus> {
        use std::sync::atomic::Ordering::Relaxed;
        let inner = &self.inner;
        let undelivered = tokio::time::timeout(
            inner.settings.worker.store_write_timeout,
            inner.store.undelivered_observers(),
        )
        .await
        .map_err(|_| Error::store("reading the observer backlog timed out"))??;
        Ok(crate::WorkerStatus {
            ready: self.is_ready(),
            held_runs: inner.lease.runs().len(),
            last_queue_wait_ms: inner.queue.last_queue_wait_ms.load(Relaxed),
            takeovers: inner.queue.takeovers.load(Relaxed),
            oldest_write_ms: inner.jobs.activity.oldest_ms(),
            write_retries: inner.jobs.activity.retries.load(Relaxed),
            write_timeouts: inner.jobs.activity.timeouts.load(Relaxed),
            tail_read_retries: 0,
            undelivered_observers: undelivered,
        })
    }

    /// The engine's settings.
    #[must_use]
    pub fn settings(&self) -> &EngineSettings {
        &self.inner.settings
    }

    /// api.md `run`: stores the request (or lets the queued run of the same agent and
    /// requester take it) and starts the run here when it can start now. Returns at once.
    pub async fn run(&self, request: RunRequest) -> Result<RunHandle> {
        crate::trace::admission("run", queue::request(&self.inner, request)).await
    }

    /// Atomically admits one external user message and obtains its actual response run.
    pub async fn accept_message(
        &self,
        thread: &stonetread_core::ThreadId,
        agent: AgentKey,
        by: &Author,
        message: ExternalMessage,
    ) -> Result<AcceptedMessage> {
        crate::trace::admission("external_message", async {
            self.inner.open()?;
            let admission = stonetread_core::ExternalMessageAdmission {
                scope: ExecutionScope::from(thread),
                agent,
                requester: by.clone(),
                source: message.source,
                request_key: message.request_key,
                text: message.text,
                candidate_run_id: stonetread_core::RunId::generate(),
            };
            admission.validate()?;
            let plan = |moment: &stonetread_core::ThreadMoment| self.inner.translator.news(moment);
            let accepted = self
                .inner
                .store
                .accept_external_message(admission, &plan)
                .await?;
            let run = queue::admitted_handle(&self.inner, accepted.run, accepted.replayed).await?;
            let message = AcceptedMessage {
                message_seq: accepted.message_seq,
                replayed: accepted.replayed,
                run,
            };
            Ok((message, accepted.replayed))
        })
        .await
    }

    /// The engine side of api.md `receive`: stores what the output part read from one AG-UI
    /// request, all or nothing. Every message is stored with `by` as its author.
    ///
    /// Each `may_answer` check runs outside a run. If it exceeds `hook_timeout`, the
    /// entire input is refused before anything is recorded.
    pub async fn receive(
        &self,
        scope: &ExecutionScope,
        incoming: Incoming,
        by: &Author,
    ) -> Result<Received> {
        self.inner.open()?;
        if let Some(received) = self.resume_untracked(scope, &incoming, by).await? {
            return Ok(received);
        }
        let tools = incoming.client_tools.clone();
        let input = Self::incoming_input(scope, incoming, by)?;
        crate::files::admit(&self.inner, scope, Some(by), None, &input.messages).await?;
        let outcome = self.inner.questions.record(input).await?;

        let continued = queue::start_continued(&self.inner, outcome.continued).await;
        Ok(Received {
            messages: outcome.messages.into_iter().map(|m| m.message).collect(),
            answers: outcome
                .answer_messages
                .into_iter()
                .map(|m| m.message)
                .collect(),
            client_tools: tools,
            continued,
            skipped_answers: outcome.skipped,
        })
    }

    /// Commit an AG-UI request together with the reservation for its ordinary messages.
    pub async fn respond(
        &self,
        scope: &ExecutionScope,
        agent: AgentKey,
        incoming: Incoming,
        by: &Author,
    ) -> Result<()> {
        self.record_agent_response(scope, agent, incoming, by, None)
            .await?;
        Ok(())
    }

    /// Record a protocol POST and return the actual runs whose output answers it.
    pub async fn record_agent_response(
        &self,
        scope: &ExecutionScope,
        agent: AgentKey,
        incoming: Incoming,
        by: &Author,
        request_id: Option<(stonetread_core::RunId, stonetread_core::ResponseSubmission)>,
    ) -> Result<Vec<stonetread_core::RunId>> {
        self.record_agent_response_with(
            scope,
            agent,
            incoming,
            by,
            request_id,
            stonetread_core::AguiRunOptions::default(),
        )
        .await
    }

    /// Admit the input, its continuations and the configured response in one store write.
    pub async fn record_agent_response_with(
        &self,
        scope: &ExecutionScope,
        agent: AgentKey,
        incoming: Incoming,
        by: &Author,
        request_id: Option<(stonetread_core::RunId, stonetread_core::ResponseSubmission)>,
        options: stonetread_core::AguiRunOptions,
    ) -> Result<Vec<stonetread_core::RunId>> {
        self.inner.open()?;
        agent.validate()?;
        options.validate()?;
        let input = Self::incoming_input(scope, incoming, by)?;
        crate::files::admit(&self.inner, scope, Some(by), Some(&agent), &input.messages).await?;
        let input = self.prepare_response(input, request_id.is_some()).await?;
        let mut input = input.response_options(options);
        let candidate = if let Some((id, submission)) = request_id {
            input.submission = Some(submission);
            id
        } else {
            stonetread_core::RunId::generate()
        };
        candidate.validate()?;
        let plan = |moment: &stonetread_core::ThreadMoment| self.inner.translator.news(moment);
        let recorded = self
            .inner
            .store
            .record_response(input, agent, candidate, &plan)
            .await?;
        let mut runs = recorded.input.continued;
        if let Some(response) = recorded.response_run
            && !runs.iter().any(|run| run.run_id == response.run_id)
        {
            runs.push(response);
        }
        queue::start_continued(&self.inner, runs).await;
        Ok(recorded.request_runs)
    }

    pub(crate) fn incoming_input(
        scope: &ExecutionScope,
        incoming: Incoming,
        by: &Author,
    ) -> Result<OutsideInput> {
        scope.validate_conversation()?;
        by.validate()?;
        let Incoming {
            answers,
            tool_results,
            mut messages,
            client_tools,
        } = incoming;
        for message in &mut messages {
            if message.role != Role::User {
                return Err(Error::invalid_argument(format!(
                    "message `{}` is not a person's message: receive reads user messages only",
                    message.id
                )));
            }
            message.author = Some(by.clone());
        }
        validate_messages(&messages)?;
        validate_answers(&answers)?;
        validate_results(&tool_results)?;
        Ok(OutsideInput {
            by: Some(by.clone()),
            answers,
            tool_results,
            messages,
            client_tools: Some(client_tools),
            ..OutsideInput::new(scope, ClosedQuestions::Skip)
        })
    }

    /// api.md `append`: messages without a run. A message that answers a question that does
    /// not wait must have an author. Returns the thread's last message seq.
    pub async fn append(&self, scope: &ExecutionScope, messages: Vec<Message>) -> Result<u64> {
        self.inner.open()?;
        scope.validate_conversation()?;
        validate_messages(&messages)?;
        crate::files::admit(&self.inner, scope, None, None, &messages).await?;
        if let Some(message) = messages
            .iter()
            .find(|message| message.question_id.is_some() && message.author.is_none())
        {
            return Err(Error::invalid_argument(format!(
                "message `{}` answers a question and has no author: the one who answers is its author",
                message.id
            )));
        }
        let outcome = self
            .inner
            .questions
            .record(OutsideInput {
                messages,
                ..OutsideInput::new(scope, ClosedQuestions::Skip)
            })
            .await?;
        queue::start_continued(&self.inner, outcome.continued).await;
        Ok(outcome.last_message_seq)
    }

    /// api.md `answer`. Returns the handle of the run that carries on (or reads) the first
    /// answer.
    ///
    /// Each `may_answer` check runs outside a run. If it exceeds `hook_timeout`, the
    /// entire input is refused before anything is recorded.
    pub async fn answer(
        &self,
        scope: &ExecutionScope,
        answers: Vec<Answer>,
        by: &Author,
    ) -> Result<RunHandle> {
        let scope = self.answer_target(scope, &answers, by).await?;
        self.answer_in_scope(&scope, answers, by).await
    }

    /// Submit a keyed answer batch. Return only an acknowledgement, including
    /// on replay, never a handle to another caller's private journal.
    pub async fn answer_once(
        &self,
        scope: &ExecutionScope,
        request_id: &str,
        answers: Vec<Answer>,
        by: &Author,
    ) -> Result<()> {
        let scope = self.answer_target(scope, &answers, by).await?;
        self.answer_once_in(&scope, request_id, answers, by).await
    }

    async fn answer_target(
        &self,
        scope: &ExecutionScope,
        answers: &[Answer],
        by: &Author,
    ) -> Result<ExecutionScope> {
        self.inner.open()?;
        let thread = scope.validate_conversation()?;
        validate_answers(answers)?;
        by.validate()?;
        self.inner.ensure_not_closed(thread).await?;
        if let Some(delegated) = self.delegated_answers(thread, answers).await?
            && let Some(first) = delegated.first()
        {
            return Ok(first.scope.clone());
        }
        Ok(scope.clone())
    }

    /// Withdraw a pending approval when the host no longer permits the request.
    /// Supply a trusted snapshot of the exact question in the asking run.
    /// The operation never attributes an answer to a person.
    pub(crate) async fn withdraw_approval(
        &self,
        run: &RunRef,
        expected: &stonetread_core::PendingQuestion,
    ) -> Result<bool> {
        self.inner.open()?;
        run.scope.validate()?;
        run.run_id.validate()?;
        expected.id.validate()?;
        if expected.origin.is_delegated() && !self.inner.store.supports_delegated_approvals() {
            return Err(Error::invalid_argument(
                "the store does not support delegated approvals",
            ));
        }
        if expected.origin.task.is_some()
            && !self
                .prepare_task_closure(run, expected, stonetread_core::QuestionKind::Approval)
                .await?
        {
            return Ok(false);
        }
        let plan = |moment: &stonetread_core::ThreadMoment| self.inner.translator.news(moment);
        let (withdrawn, continued) = self
            .inner
            .store
            .withdraw_approval(
                run,
                expected,
                self.inner.settings.limits.client_tool_timeout,
                &plan,
            )
            .await?;
        if let Some(next) = continued {
            queue::start_continued(&self.inner, vec![next]).await;
        }
        Ok(withdrawn)
    }

    /// Answers pending questions belonging to this exact run. Approval continuations
    /// stay in the original journal, with their own run IDs.
    pub(crate) async fn answer_run(
        &self,
        run: &RunRef,
        answers: Vec<Answer>,
        by: &Author,
    ) -> Result<RunHandle> {
        self.check_answer_run(run, &answers, by).await?;
        self.answer_in_scope(&run.scope, answers, by).await
    }

    /// Submit keyed answers to this exact run, including a standalone run.
    pub(crate) async fn answer_run_once(
        &self,
        run: &RunRef,
        request_id: &str,
        answers: Vec<Answer>,
        by: &Author,
    ) -> Result<()> {
        self.check_answer_run(run, &answers, by).await?;
        self.answer_once_in(&run.scope, request_id, answers, by)
            .await
    }

    async fn check_answer_run(&self, run: &RunRef, answers: &[Answer], by: &Author) -> Result<()> {
        self.inner.open()?;
        crate::visibility::read_run(&self.inner.reads(), run).await?;
        validate_answers(answers)?;
        by.validate()?;
        let ids: Vec<_> = answers.iter().map(|a| a.question_id.clone()).collect();
        let questions = self
            .inner
            .store
            .questions(&stonetread_core::QuestionQuery::new(&run.scope).ids(ids.clone()))
            .await?;
        let owned: std::collections::HashSet<_> = questions
            .iter()
            .filter(|q| q.run_id == run.run_id)
            .map(|q| &q.question_id)
            .collect();
        if let Some(missing) = ids.iter().find(|id| !owned.contains(*id)) {
            return Err(Error::question_not_pending(missing));
        }
        Ok(())
    }

    #[tracing::instrument(name="stonetread.answer",skip_all,fields(count=answers.len()))]
    async fn answer_in_scope(
        &self,
        scope: &ExecutionScope,
        answers: Vec<Answer>,
        by: &Author,
    ) -> Result<RunHandle> {
        self.inner.open()?;
        by.validate()?;
        validate_answers(&answers)?;
        let Some(first) = answers.first().map(|answer| answer.question_id.clone()) else {
            return Err(Error::invalid_argument("answer was given no answer"));
        };
        let asked = self
            .inner
            .store
            .questions(&stonetread_core::QuestionQuery::new(scope).ids(vec![first.clone()]))
            .await?
            .into_iter()
            .next();
        let parent = match &asked {
            Some(question) => self.answer_parent(question).await?,
            None => None,
        };
        let (input, skipped) = self
            .checked_answer(scope, answers, by, asked.as_ref())
            .await?;
        let outcome = self.inner.questions.commit(input, skipped).await?;
        let handles = queue::start_continued(&self.inner, outcome.continued).await;
        if let Some(parent) = parent {
            return Ok(parent);
        }
        // The run that carries the first answer on.
        match pick_carrying(&self.inner, asked.as_ref(), &handles).await {
            Some(handle) => Ok(handle),
            None => Err(Error::question_not_pending(&first)),
        }
    }

    async fn checked_answer(
        &self,
        scope: &ExecutionScope,
        answers: Vec<Answer>,
        by: &Author,
        asked: Option<&stonetread_core::QuestionRecord>,
    ) -> Result<(
        stonetread_core::ThreadInput,
        Vec<stonetread_core::QuestionId>,
    )> {
        let (input, skipped) = self
            .inner
            .questions
            .prepare(OutsideInput {
                by: Some(by.clone()),
                answers,
                ..OutsideInput::new(scope, ClosedQuestions::Fail)
            })
            .await?;
        // The permission callbacks can outlive an ancestor's deadline. Settle
        // any elapsed team timers before the answer creates a grant or carrier.
        if let Some(question) = asked
            && question.body.origin.task.is_some()
        {
            crate::team::check_task_question(&self.inner, question).await?;
        }
        Ok((input, skipped))
    }

    async fn answer_once_in(
        &self,
        scope: &ExecutionScope,
        request_id: &str,
        answers: Vec<Answer>,
        by: &Author,
    ) -> Result<()> {
        stonetread_core::MessageId::parse(request_id)?;
        let first = answers
            .first()
            .ok_or_else(|| Error::invalid_argument("answer was given no answer"))?;
        let asked = self
            .inner
            .store
            .questions(&stonetread_core::QuestionQuery::new(scope).ids([&first.question_id]))
            .await?
            .into_iter()
            .next();
        if let Some(question) = &asked {
            self.answer_parent(question).await?;
        }
        let input = match self
            .checked_answer(scope, answers.clone(), by, asked.as_ref())
            .await
        {
            Ok((input, _)) => input,
            // Closed answers can only match a previously committed receipt.
            // Never pass an unverified answer or message to the write path.
            Err(error) if error.code() == stonetread_core::ErrorCode::QuestionNotPending => {
                stonetread_core::ThreadInput::new(scope).by(by.clone())
            }
            Err(error) => return Err(error),
        };
        let plan = |moment: &stonetread_core::ThreadMoment| self.inner.translator.news(moment);
        if let Some(outcome) = self
            .inner
            .store
            .record_answer_once(input, request_id, &answers, &plan)
            .await?
        {
            queue::start_continued(&self.inner, outcome.continued).await;
        }
        Ok(())
    }

    /// api.md `submit_tool_results`. One handle per run that carries on.
    pub async fn submit_tool_results(
        &self,
        scope: &ExecutionScope,
        results: Vec<ClientToolResult>,
    ) -> Result<Vec<RunHandle>> {
        self.inner.open()?;
        scope.validate_conversation()?;
        validate_results(&results)?;
        let outcome = self
            .inner
            .questions
            .record(OutsideInput {
                tool_results: results,
                ..OutsideInput::new(scope, ClosedQuestions::Skip)
            })
            .await?;
        Ok(queue::start_continued(&self.inner, outcome.continued).await)
    }

    /// `RunHandle::cancel`: one `Store::cancel`, with no read before it. The store follows a
    /// merged run to the run it was merged into and applies the stop to that run,
    /// to the run it continues and to every run that continues it (core X1).
    pub async fn cancel(&self, run: &RunRef) -> Result<()> {
        self.inner.open()?;
        run.scope.validate()?;
        run.run_id.validate()?;
        let outcome = self
            .inner
            .questions
            .cancel(CancelTarget::Run(run.clone()))
            .await?;
        self.stopped(&outcome);
        crate::subagents::stop_children(
            &self.inner,
            crate::subagents::Stopped::Run(run),
            &outcome.closed_questions,
        )
        .await;
        self.inner
            .observers
            .deliver_cancelled_children(&outcome.cancelled)
            .await;
        Ok(())
    }

    /// A stop received here is told to the runs this process holds at once (runtime.md "중지":
    /// "run을 돌리는 pod가 받은 중지는 바로 알린다"); other owners see it within a write cycle. The
    /// runs asked to stop may be others than the one named (a carrier, a merging run).
    pub(crate) fn stopped(&self, outcome: &CancelOutcome) {
        stopped(&self.inner, outcome);
    }

    /// Reconnect without I/O. The selected operation verifies the stored identity.
    #[must_use]
    pub fn run_handle(&self, run: &RunRef) -> RunHandle {
        RunHandle::attach(&self.inner, run)
    }

    pub(crate) async fn read_handle(&self, run: &RunRef) -> Result<RunHandle> {
        let record = crate::visibility::read_run(&self.inner.reads(), run).await?;
        Ok(RunHandle::new(&self.inner, &record))
    }

    /// The remembered approvals that match (api.md `grants`).
    pub async fn grants(&self, query: &GrantQuery) -> Result<Vec<Grant>> {
        query.validate()?;
        self.inner.store.grants(query).await
    }

    /// Puts in a remembered approval without a question (api.md `grant`). An unknown thread is
    /// `THREAD_NOT_FOUND`, a deleted one `THREAD_DELETED`; an archived one is allowed.
    pub async fn grant(&self, grant: NewGrant) -> Result<Grant> {
        self.inner.open()?;
        grant.validate()?;
        self.inner.store.put_grant(grant).await
    }

    /// Revokes a remembered approval. Revoking one that is revoked or unknown is `Ok`.
    pub async fn revoke_grant(&self, grant_id: GrantId, by: &Author) -> Result<()> {
        self.inner.open()?;
        by.validate()?;
        self.inner
            .store
            .revoke_grant(grant_id, by)
            .await
            .map(|_| ())
    }

    /// For `stonetread::testing::observers_delivered`: returns once no observer row is left
    /// undelivered (abandoned rows do not count). Looks every write cycle.
    pub async fn observers_delivered(&self) -> Result<()> {
        // After shutdown nothing is delivered here any more: nothing to wait for.
        if self.inner.open().is_err() {
            return Ok(());
        }
        while self.inner.store.undelivered_observers().await? > 0 {
            tokio::time::sleep(self.inner.settings.worker.flush_interval).await;
        }
        Ok(())
    }

    /// runtime.md "배포할 때": starts nothing more, lets every run finish the step it is in until
    /// `shutdown_timeout`, aborts what did not, writes one last cycle, lets go of every run,
    /// waits for the observers in flight until the same deadline, and stops. Idempotent.
    pub async fn shutdown(&self) {
        let inner = &self.inner;
        inner
            .shut_down
            .get_or_init(|| async {
                // One deadline for everything.
                let now = tokio::time::Instant::now();
                let deadline = now
                    .checked_add(inner.settings.worker.shutdown_timeout)
                    .unwrap_or(now + Duration::from_hours(24));
                // 1. No start or takeover begins; the sweep stops between two actions.
                inner.queue.close();
                inner.observers.close();
                // 2. Every held run, and any held from now on, is told to release.
                inner.lease.release_signal_all();
                let sweeping = tokio::time::timeout_at(deadline, inner.sweeping.lock()).await;
                if sweeping.is_err() {
                    inner.stop_sweep.cancel();
                }
                // 3. Wait for bodies, team workers and deliveries until the shared deadline.
                if !inner.queue.wait_supervisors(deadline).await {
                    tracing::warn!("shutdown_timeout passed; the runs still working are stopped");
                }
                tokio::join!(
                    inner.observers.wait(deadline),
                    inner.team_scheduler.wait(deadline)
                );
                inner.team_scheduler.abort();
                // 4. At the deadline: text out, tools told, deliveries stopped; the bodies get
                // `SHUTDOWN_TOOL_WAIT` to write what their tools said, then are stopped.
                let _ = inner.writer.send(Command::HurryAll);
                inner.lease.deadline_all();
                inner.observers.abort_all();
                let interrupted_until = deadline + SHUTDOWN_TOOL_WAIT;
                tokio::join!(
                    inner.queue.wait_supervisors(interrupted_until),
                    inner.observers.wait(interrupted_until)
                );
                inner.queue.abort_bodies();
                // 5. Until the deadline plus the margin: the finishes and drains, the write
                // jobs, one last cycle, the releases.
                let last = deadline + SHUTDOWN_MARGIN;
                let drain_until = deadline + SHUTDOWN_MARGIN / 2;
                inner.queue.wait_supervisors(drain_until).await;
                inner.jobs.wait(drain_until).await;
                let flush_until = last - SHUTDOWN_MARGIN / 4;
                let _ = tokio::time::timeout_at(flush_until, inner.cycle()).await;
                let release = inner.lease.release_all(inner.queue.unconfirmed_starts());
                let _ = tokio::time::timeout_at(last, release).await;
                // 6. What still runs stops here, whatever the store does.
                inner.queue.abort_supervisors();
                inner.jobs.abort();
                inner.abort_background();
                drop(sweeping);
                // 7. Every call answers SHUT_DOWN from now on, and every waiting handle too.
                inner.mark_done();
            })
            .await;
    }

    /// The facade's `Drop` of its last `Runtime`: at once and without
    /// waiting, nothing starts and nothing is taken over; every body here is stopped with its
    /// tools; each run held here is let go (`HandOver`) by a task on the current tokio runtime,
    /// when there is one, which this call does not wait for; then every call answers `SHUT_DOWN`.
    /// The writes in flight are cut, so another process takes the runs over from what the store
    /// has. Idempotent; nothing to do after `shutdown()`.
    pub fn shutdown_now(&self) {
        let inner = &self.inner;
        if inner.open().is_err() {
            return;
        }
        inner.queue.close();
        inner.stop_sweep.cancel();
        // A closed writer wakes pending port calls with RunLost. Stop their
        // supervisors first so they cannot discard a lease meant for handover.
        inner.queue.abort_supervisors();
        inner.queue.abort_bodies();
        inner.abort_background();
        let held = inner.lease.runs().len();
        inner.observers.abort_all();
        inner.jobs.abort();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let releasing = inner.clone();
            runtime.spawn(async move {
                releasing
                    .lease
                    .release_all(releasing.queue.unconfirmed_starts())
                    .await;
            });
        }
        if held > 0 {
            tracing::warn!(
                runs = held,
                "the engine was dropped without shutdown(); its runs are let go and will be taken over"
            );
        }
        inner.mark_done();
    }
}

/// The handle of the run that carries on the first answer: of the asking agent, for its asking
/// run's requester; else the first run that carries on.
async fn pick_carrying(
    inner: &Arc<Inner>,
    asked: Option<&stonetread_core::QuestionRecord>,
    handles: &[RunHandle],
) -> Option<RunHandle> {
    let question = asked?;
    for handle in handles {
        if let Ok(Some(record)) = inner.store.run(&handle.run_ref()).await
            && record.agent == question.agent
            && record.requested_by == question.body.requested_by
        {
            return Some(handle.clone());
        }
    }
    if let Some(first) = handles.first() {
        return Some(first.clone());
    }
    // Nothing was queued: the asking run itself reads the answer (core C3).
    let asking = RunRef {
        scope: question.scope.clone(),
        run_id: question.run_id.clone(),
    };
    match inner.store.run(&asking).await {
        Ok(Some(record)) if record.status == RunStatus::Running => {
            Some(RunHandle::new(inner, &record))
        }
        _ => None,
    }
}

/// The ids and authors of messages (`INVALID_ID`), and that none sets what only the engine
/// writes (`INVALID_ARGUMENT`).
pub(crate) fn validate_messages(messages: &[Message]) -> Result<()> {
    for message in messages {
        message.id.validate()?;
        message.validate_input_parts()?;
        if let Some(author) = &message.author {
            author.validate()?;
        }
        if let Some(question) = &message.question_id {
            question.validate()?;
        }
        if let Some(call) = &message.tool_call_id {
            call.validate()?;
        }
        if let Some(agent) = &message.for_agent {
            agent.validate()?;
        }
        // How a call came to run is the engine's to write, on the result of a call that ran
        // (decisions.md 12; the review of 2026-11-17, item 3).
        let set: Vec<&str> = [
            message.allowed_by.is_some().then_some("allowed_by"),
            message.approved_by.is_some().then_some("approved_by"),
        ]
        .into_iter()
        .flatten()
        .collect();
        if !set.is_empty() {
            return Err(Error::invalid_argument(format!(
                "message `{}` sets `{}`: only the engine writes how a call came to run, on the result of a call that ran",
                message.id,
                set.join("` and `")
            )));
        }
    }
    Ok(())
}

fn validate_answers(answers: &[Answer]) -> Result<()> {
    answers
        .iter()
        .try_for_each(|answer| answer.question_id.validate())
}

fn validate_results(results: &[ClientToolResult]) -> Result<()> {
    for result in results {
        result.tool_call_id.validate()?;
        if let Some(message) = &result.message_id {
            message.validate()?;
        }
    }
    Ok(())
}
