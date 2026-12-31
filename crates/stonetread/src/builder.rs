//! Configures the runtime, validates settings, and assembles its components.

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use stonetread_agui::{EventTailer, Subscriptions, TailerSettings, Translator, Waking};
#[cfg(feature = "testing")]
use stonetread_core::ClockOffset;
use stonetread_core::limits::{
    check_duration, check_lease_owner, check_observer_name, check_provider_name,
};
use stonetread_core::{
    Agent, AgentResolver, Answer, AppGateFn, Author, ContextPolicy, DataMap, Error, GateError,
    IntoStore, MayAnswerFn, ModelProvider, OutputSpeed, PendingQuestion, Result, Store, ToolCall,
    ToolContext,
};
use stonetread_engine::{Engine, EngineSettings, TaskLeadPolicyFn};

use crate::hooks::{GateOutput, MayAnswerOutput};
use crate::observer::{ObserverAdapter, RunObserver, RuntimeCell};
use crate::runtime::{Inner, Runtime};

/// What a [`Runtime`] is made from (api.md "`Runtime`"). Every setting has the default api.md
/// gives. Configure the store and an agent or resolver. Ordinary agents require
/// a model provider. An exclusively tool-only host needs none.
#[must_use]
pub struct RuntimeBuilder {
    definitions: crate::definition::Config,
    store: Option<Arc<dyn Store>>,
    providers: Vec<Arc<dyn ModelProvider>>,
    agents: Vec<Agent>,
    task_leads: Vec<(stonetread_core::AgentKey, stonetread_core::Collaboration)>,
    task_lead_policy: Option<Arc<TaskLeadPolicyFn>>,
    resolver: Option<Arc<dyn AgentResolver>>,
    tool_only_resolver: bool,
    observers: Vec<(String, Arc<dyn RunObserver>)>,
    task_observers: Vec<(String, Arc<dyn crate::TaskObserver>)>,
    data: DataMap,
    gate: Option<Arc<AppGateFn>>,
    may_answer: Option<Arc<MayAnswerFn>>,
    may_view_question: Option<Arc<stonetread_core::MayViewQuestionFn>>,
    delegated_approvals: bool,
    policy: ContextPolicy,
    speed: OutputSpeed,
    settings: EngineSettings,
    #[cfg(feature = "testing")]
    clock: ClockOffset,
    #[cfg(feature = "testing")]
    manual: bool,
}

impl std::fmt::Debug for RuntimeBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeBuilder")
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl RuntimeBuilder {
    /// Let independent tasks and sub-agents stop for human approval. Disabled by default.
    /// Existing thread grants for tasks require a separate opt-in on the task.
    pub fn delegated_approvals(mut self, enabled: bool) -> Self {
        self.delegated_approvals = enabled;
        self
    }

    /// Select who may see an approval's arguments. Defaults to the account owner,
    /// or the requester when there is no owner. An answer still requires `may_answer`.
    pub fn may_view_question<F, Fut>(mut self, check: F) -> Self
    where
        F: Fn(PendingQuestion, Author) -> Fut + Send + Sync + 'static,
        Fut: Future + Send + 'static,
        Fut::Output: MayAnswerOutput,
    {
        self.may_view_question = Some(Arc::new(move |question, by| {
            caught(
                || check(question.clone(), by.clone()),
                "may_view_question panicked",
                MayAnswerOutput::into_allowed,
            )
        }));
        self
    }

    pub(crate) fn new() -> Self {
        Self {
            definitions: crate::definition::Config::default(),
            store: None,
            providers: Vec::new(),
            agents: Vec::new(),
            task_leads: Vec::new(),
            task_lead_policy: None,
            resolver: None,
            tool_only_resolver: false,
            observers: Vec::new(),
            task_observers: Vec::new(),
            data: DataMap::new(),
            gate: None,
            may_answer: None,
            may_view_question: None,
            delegated_approvals: false,
            policy: ContextPolicy::default(),
            speed: OutputSpeed::Unlimited,
            settings: EngineSettings::default(),
            #[cfg(feature = "testing")]
            clock: ClockOffset::new(),
            #[cfg(feature = "testing")]
            manual: false,
        }
    }

    /// The store: `MysqlStore` in production, `MemoryStore` in tests, or a shared one
    /// (`Arc<S>`, `Arc<dyn Store>`) when the application chooses it at run time. Required. A
    /// second call replaces the first.
    pub fn store(mut self, store: impl IntoStore) -> Self {
        self.store = Some(store.into_store());
        self
    }

    /// Registers a token counter for usage estimates and automatic compaction.
    /// The exact `provider:model` key takes priority over a bare model name. A later
    /// registration for the same key replaces the earlier one. Provider usage takes
    /// priority and models without a registration keep the byte estimate.
    pub fn tokenizer(mut self, model: impl Into<String>, counter: crate::TokenCounter) -> Self {
        self.settings.tokenizers.insert(model.into(), counter);
        self
    }

    /// A model provider. May be called several times; the first is the default (api.md "모델").
    /// Two providers with one name are refused at `build()`.
    pub fn model_provider(mut self, provider: impl ModelProvider + 'static) -> Self {
        self.providers.push(Arc::new(provider));
        self
    }

    /// A fixed agent, found by its key before the resolver is asked. May be called several
    /// times.
    pub fn agent(mut self, agent: Agent) -> Self {
        self.agents.push(agent);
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

    /// Opt in to independent tasks for keys discovered after startup. Called on
    /// each explicit task submission, including retries, for keys not registered
    /// by [`Self::agent`] or [`Self::task_lead`]. Requires an agent source or resolver.
    ///
    /// Authenticate the requester before submitting. Return `Ok(Some(limits))`
    /// only for an authorized thread, agent and requester. `Ok(None)`, an error
    /// or a hook timeout prevents admission. The winning reservation saves its
    /// limits for recovery. Enforce current access in the resolver and tool gates
    /// as well: a change here alone does not revoke an admitted task.
    pub fn task_lead_policy<F, Fut>(mut self, policy: F) -> Self
    where
        F: Fn(crate::ThreadId, crate::AgentKey, Author) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = std::result::Result<Option<crate::Collaboration>, crate::ResolveError>>
            + Send
            + 'static,
    {
        let policy: Arc<TaskLeadPolicyFn> =
            Arc::new(move |thread, agent, by| policy(thread, agent, by).boxed());
        self.definitions.duplicate |= self.task_lead_policy.replace(policy).is_some();
        self
    }

    /// Register implementations available to published definitions.
    pub fn catalog(mut self, catalog: crate::AgentCatalog) -> Self {
        self.definitions.duplicate |= self.definitions.catalog.replace(catalog).is_some();
        self
    }

    /// Resolve non-static agents just before execution, including recovery.
    pub fn agent_source(mut self, source: impl crate::AgentSource) -> Self {
        self.definitions.duplicate |= self.definitions.source.replace(Arc::new(source)).is_some();
        self
    }

    /// Add application-owned settings after the stored definition is authorized.
    pub fn agent_layer<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(crate::RunStart, crate::StoredAgent) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = std::result::Result<crate::AgentLayer, crate::ResolveError>>
            + Send
            + 'static,
    {
        self.definitions.duplicate |= self
            .definitions
            .layer
            .replace(Arc::new(move |s, a| f(s, a).boxed()))
            .is_some();
        self
    }

    /// Check access before opening connections. Re-check any additions made by a layer.
    pub fn agent_policy<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(crate::RunStart, crate::AgentResources) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = std::result::Result<(), crate::ResolveError>> + Send + 'static,
    {
        self.definitions.duplicate |= self
            .definitions
            .authorize
            .replace(Arc::new(move |s, a| f(s, a).boxed()))
            .is_some();
        self
    }

    /// Puts an agent together for each run whose key has no fixed agent.
    pub fn agent_resolver(mut self, resolver: impl AgentResolver) -> Self {
        self.definitions.duplicate |= self.resolver.replace(Arc::new(resolver)).is_some();
        self
    }

    /// Use a dynamic definition only for explicit `invoke_tool` requests.
    /// The resolver must return a `tool_only()` agent. No model provider
    /// is required unless another registered agent needs one.
    pub fn tool_only_resolver(mut self, resolver: impl AgentResolver) -> Self {
        self.tool_only_resolver = true;
        self.agent_resolver(resolver)
    }

    /// A named observer of finished runs. May be called several times; a name is 1 to 64
    /// printable ASCII characters without spaces, and no two are the same.
    pub fn observer(mut self, name: impl Into<String>, observer: impl RunObserver) -> Self {
        self.observers.push((name.into(), Arc::new(observer)));
        self
    }

    /// Observe settled roots and optionally tasks blocked on input. The names in force
    /// at admission travel with the task. All observer names must be distinct. Use the
    /// same names on recovery workers, or explicitly retire a removed observer.
    pub fn task_observer(
        mut self,
        name: impl Into<String>,
        observer: impl crate::TaskObserver,
    ) -> Self {
        self.task_observers.push((name.into(), Arc::new(observer)));
        self
    }

    /// A value tools read with `cx.data::<T>()`. A second value of a type replaces the first.
    pub fn data<T: Send + Sync + 'static>(mut self, value: T) -> Self {
        self.data = std::mem::take(&mut self.data).with(value);
        self
    }

    /// Refuse agents containing a local tool without an explicit open, gate
    /// or approval. Inherited group approvals count as declarations.
    pub fn require_declared_permissions(mut self) -> Self {
        self.settings.require_declared_permissions = true;
        self
    }

    /// The application's gate: every tool call passes it, and it may only tighten. A second
    /// call replaces the first. The
    /// function's future returns a [`PermissionDecision`](stonetread_core::PermissionDecision) or a
    /// `Result<PermissionDecision, impl Into<GateError>>`; a failure refuses the call (runtime.md "gate가
    /// 실패하면 거절이다"). It gets the call and its context by value, so the future may keep
    /// them. Three ways to write it:
    ///
    /// ```no_run
    /// use std::future::ready;
    /// use stonetread::prelude::*;
    ///
    /// // 3. an `async fn` item.
    /// async fn app_gate(call: ToolCall, cx: ToolContext) -> PermissionDecision {
    ///     match cx.requested_by() {
    ///         Some(_) if call.name != "delete_everything" => PermissionDecision::Open,
    ///         _ => PermissionDecision::deny("not for this run"),
    ///     }
    /// }
    ///
    /// # fn example() {
    /// // 1. a sync closure: it decides at once and returns a ready future.
    /// let first = Runtime::builder()
    ///     .gate(|call, _cx| ready(if call.name == "send_mail" { PermissionDecision::approval("send?") } else { PermissionDecision::Open }));
    /// // 2. a closure returning an `async move` block, which may await.
    /// let second = Runtime::builder().gate(|_call, cx| async move {
    ///     match cx.requested_by() {
    ///         Some(_) => PermissionDecision::Open,
    ///         None => PermissionDecision::deny("nobody asked for this run"),
    ///     }
    /// });
    /// let third = Runtime::builder().gate(app_gate);
    /// # }
    /// ```
    ///
    /// An async closure (`async |call, cx| ..`) works too. State the gate reads (a database
    /// handle) is cloned before the future: `move |call, cx| { let db = db.clone(); async move
    /// { .. } }`.
    pub fn gate<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(ToolCall, ToolContext) -> Fut + Send + Sync + 'static,
        Fut: Future + Send + 'static,
        Fut::Output: GateOutput,
    {
        // A gate that panics refuses the call, as one that fails does (runtime.md "gate가 실패하면
        // 거절이다"), whether it panics when called or while its future runs.
        let gate: Arc<AppGateFn> = Arc::new(move |call, cx| {
            caught(|| f(call, cx), "the gate panicked", GateOutput::into_gate)
        });
        self.gate = Some(gate);
        self
    }

    /// Who may answer a question, instead of the default rule (the asking run's requester, or
    /// the account's owner). A second call replaces the first. The function's future returns a `bool` or a
    /// `Result<bool, impl Into<GateError>>`; a failure is "may not". It also decides a client
    /// tool result that arrives through `receive` with a person.
    ///
    /// It gets the question, the answer and who answers by value (core's hook lends them; the
    /// builder clones them for each call), so the future may keep them. Three ways to write it:
    ///
    /// ```no_run
    /// use std::future::ready;
    /// use stonetread::prelude::*;
    ///
    /// // 3. an `async fn` item.
    /// async fn may_answer(question: PendingQuestion, answer: Answer, by: Author) -> bool {
    ///     match (&question.account_owner, answer.remember) {
    ///         (Some(owner), _) => owner == &by,
    ///         (None, Some(Remember::Always)) => false,
    ///         (None, _) => question.requested_by.as_ref() == Some(&by),
    ///     }
    /// }
    ///
    /// # fn example() {
    /// // 1. a sync closure: it decides at once and returns a ready future.
    /// let first = Runtime::builder().may_answer(|_question, _answer, by| ready(by.id() == "user:2"));
    /// // 2. a closure returning an `async move` block, which may await.
    /// let second = Runtime::builder()
    ///     .may_answer(|question, _answer, by| async move { question.requested_by.as_ref() == Some(&by) });
    /// let third = Runtime::builder().may_answer(may_answer);
    /// # }
    /// ```
    ///
    /// An async closure (`async |question, answer, by| ..`) works too. State the function reads
    /// is cloned before the future, as for [`gate`](Self::gate).
    pub fn may_answer<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(PendingQuestion, Answer, Author) -> Fut + Send + Sync + 'static,
        Fut: Future + Send + 'static,
        Fut::Output: MayAnswerOutput,
    {
        // Async closures and futures that keep their arguments: the hook's future is `'static`,
        // and naming a `Send` future of an `AsyncFn` taking references is not possible on stable
        // Rust (`async_fn_traits`, return type notation), so the arguments are passed owned.
        // A `may_answer` that panics is "may not" (`ANSWER_NOT_ALLOWED`), as one that fails is
        // (api.md "실패하면 안 된다로 본다").
        let may_answer: Arc<MayAnswerFn> = Arc::new(move |question, answer, by| {
            caught(
                || f(question.clone(), answer.clone(), by.clone()),
                "may_answer panicked",
                MayAnswerOutput::into_allowed,
            )
        });
        self.may_answer = Some(may_answer);
        self
    }

    /// The context policy of an agent without its own. Default: `ContextPolicy::default()`. A
    /// second call replaces the first.
    pub fn context_policy(mut self, policy: ContextPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// The output speed when neither the run, the agent nor the model gives one. Default:
    /// unlimited. A second call replaces the first.
    pub fn output_speed(mut self, speed: OutputSpeed) -> Self {
        self.speed = speed;
        self
    }

    /// How long a lease lasts; it is renewed every third of it. Default 15 s.
    pub fn lease_duration(mut self, d: Duration) -> Self {
        self.settings.lease_duration = d;
        self
    }

    /// The write cycle, and how often threads with a run are read for subscribers. Default
    /// 100 ms.
    pub fn flush_interval(mut self, d: Duration) -> Self {
        self.settings.flush_interval = d;
        self
    }

    /// The name written as the lease owner. Default: `worker-` and 12 hex digits of a UUID v7.
    pub fn worker_name(mut self, name: impl Into<String>) -> Self {
        self.settings.worker_name = name.into();
        self
    }

    /// Deadline for each attempt of a fenced store write. Default 15 seconds.
    pub fn store_write_timeout(mut self, timeout: Duration) -> Self {
        self.settings.store_write_timeout = timeout;
        self
    }

    /// Retry the same fenced operation within this period after its first transient store error.
    /// Waits start at 50, 200, and 800 ms and then stay at 800 ms. The default is three retries.
    pub fn store_retry_for(mut self, duration: Duration) -> Self {
        self.settings.store_retry_for = Some(duration);
        self
    }

    /// Deadline for an application hook. An already running blocking callback can outlive it.
    pub fn hook_timeout(mut self, timeout: Duration) -> Self {
        self.settings.hook_timeout = Some(timeout);
        self
    }

    /// Deadline for a dispatched tool; a timed-out external effect can have an unknown outcome.
    pub fn tool_timeout(mut self, timeout: Duration) -> Self {
        self.settings.tool_timeout = Some(timeout);
        self
    }

    /// Limit the number of tools dispatched concurrently in one step.
    pub fn max_parallel_tools(mut self, limit: usize) -> Self {
        self.settings.max_parallel_tools = Some(limit);
        self
    }

    /// Maximum admitted model calls across the root run and every continuation, including compactions.
    pub fn operation_max_model_calls(mut self, count: u32) -> Self {
        self.settings.operation_max_model_calls = Some(count);
        self
    }

    /// Skip additional model calls once reported or estimated usage reaches this many tokens.
    /// The final dispatched request can take usage past the limit.
    pub fn operation_max_tokens(mut self, tokens: u64) -> Self {
        self.settings.operation_max_tokens = Some(tokens);
        self
    }

    /// Limit cumulative time the operation's runs spend running. Time queued or waiting for
    /// a human or client between runs is excluded. Lease recovery within a running run counts.
    pub fn operation_timeout(mut self, active_time: Duration) -> Self {
        self.settings.operation_timeout = Some(active_time);
        self
    }

    /// Abandon undelivered rows for this observer after its old workers have drained.
    /// Configure the name during the rollout that removes the observer.
    pub fn retire_observer(mut self, name: impl Into<String>) -> Self {
        self.settings.retired_observers.push(name.into());
        self
    }

    /// How many runs this process runs at once. Default 64.
    pub fn max_concurrent_runs(mut self, n: u32) -> Self {
        self.settings.max_concurrent_runs = n;
        self
    }

    /// How many failed attempts a run may have before it fails with `TOO_MANY_ATTEMPTS` (and a
    /// `RUN_ERROR` goes out). Default 5; at least 1. Only failures count: a lease that lapsed
    /// (the process holding the run died or froze) and a body that panicked. A run handed over
    /// gracefully, by `shutdown()` or a dropped Runtime, is not counted (api.md, the table of
    /// settings).
    pub fn max_attempts(mut self, n: u32) -> Self {
        self.settings.max_attempts = n;
        self
    }

    /// How long a client tool's result is waited for. Default 60 s.
    pub fn client_tool_timeout(mut self, d: Duration) -> Self {
        self.settings.client_tool_timeout = d;
        self
    }

    /// How long a sub-agent's task may take when its `Subagent` sets no `timeout`: then the
    /// `delegate_task` call expires and the parent goes on without the result. Default 30 min; from 1 s
    /// to 24 h (`INVALID_ARGUMENT` at `build()` otherwise).
    pub fn subagent_timeout(mut self, d: Duration) -> Self {
        self.settings.subagent_timeout = d;
        self
    }

    /// How many `delegate_task` calls one step may park; the calls past it fail with a sentence the
    /// model reads. Default 8; from 1 to 64 (`INVALID_ARGUMENT` at `build()` otherwise).
    pub fn max_subagents_per_step(mut self, n: usize) -> Self {
        self.settings.max_subagents_per_step = n;
        self
    }

    /// How long `shutdown` waits for the runs to save their next step. Default 20 s.
    pub fn shutdown_timeout(mut self, d: Duration) -> Self {
        self.settings.shutdown_timeout = d;
        self
    }

    /// How long a failing observer is retried. A delivery that fails is tried
    /// again after 1, 2, 4,.. seconds, at most 5 minutes apart; a failed attempt for a run
    /// that finished longer ago than this gives the observer up for that run, with one `ERROR`
    /// line. Default 24 h; more than zero and at most 366 days (`INVALID_ARGUMENT` at
    /// `build()` otherwise).
    pub fn observer_retry_for(mut self, d: Duration) -> Self {
        self.settings.observer_retry_for = d;
        self
    }

    /// When a question that does not say when it expires expires. Default: never.
    pub fn question_timeout(mut self, d: Duration) -> Self {
        self.settings.question_timeout = Some(d);
        self
    }

    /// The clock offset the engine follows; give the store the same one
    /// (`MemoryStore::with_clock(offset.clone())`) and `advance` it to let time pass.
    #[cfg(feature = "testing")]
    pub fn clock(mut self, clock: ClockOffset) -> Self {
        self.clock = clock;
        self
    }

    /// No background loops: the test drives the write cycle, the lease, the sweep and the
    /// tailer with [`Runtime::test_control`]. The tailer is manual too: a subscription's live
    /// frames come only after `test_control().tick_tail()`.
    #[cfg(feature = "testing")]
    pub fn manual_ticks(mut self) -> Self {
        self.manual = true;
        self
    }

    /// Prepare a reusable draft validator without a store or background workers.
    ///
    /// Register the same catalog, providers, static agents, data and permission
    /// requirements used in production. An optional agent source is checked at
    /// setup just as in [`Self::build`]. Validation never calls the execution
    /// policy, layer, toolset providers or model stream.
    pub async fn build_validator(mut self) -> Result<crate::AgentValidator> {
        self.check_limits()?;
        let models = self.definition_models();
        stonetread_engine::EngineBuilder::validate_static_agents(
            &self.agents,
            &models,
            &self.data,
            self.settings.require_declared_permissions,
            &self.policy,
        )?;
        self.prepare_definitions(models)
            .await?
            .map(crate::AgentValidator)
            .ok_or_else(|| Error::invalid_argument("configure catalog or agent_source first"))
    }

    fn definition_models(&self) -> stonetread_core::ModelRegistry {
        self.providers.iter().cloned().fold(
            stonetread_core::ModelRegistry::new(),
            stonetread_core::ModelRegistry::provider,
        )
    }

    async fn prepare_definitions(
        &mut self,
        models: stonetread_core::ModelRegistry,
    ) -> Result<Option<Arc<crate::definition::Definitions>>> {
        let config = std::mem::take(&mut self.definitions);
        crate::definition::Definitions::setup(
            config,
            models,
            &self.agents,
            self.data.clone(),
            self.settings.require_declared_permissions,
            self.settings.hook_timeout,
            self.resolver.is_some(),
        )
        .await
    }

    /// Checks everything, starts the background work, and returns the Runtime.
    /// `INVALID_ARGUMENT` names the setting that is wrong; nothing is left running then.
    pub async fn build(mut self) -> Result<Runtime> {
        // 1. The store, then the store's limits, before anything starts (core part C-4).
        let Some(store) = self.store.clone() else {
            return Err(Error::invalid_argument(
                "a store is required: give the builder `.store(MysqlStore::connect(&url).await?)` or `.store(MemoryStore::new())`",
            ));
        };
        self.check_limits()?;
        let definitions = Box::pin(self.prepare_definitions(self.definition_models())).await?;
        let resolver = self.resolver.or_else(|| {
            definitions
                .as_ref()
                .filter(|d| d.has_source())
                .map(|d| d.clone() as Arc<dyn AgentResolver>)
        });
        // 2. The tailer. Never a struct literal of `TailerSettings`: its `testing` field would
        // break one as soon as the feature is unified on.
        #[cfg_attr(not(feature = "testing"), allow(unused_mut))]
        let mut tailer_settings = TailerSettings::new(self.settings.flush_interval);
        #[cfg(feature = "testing")]
        {
            tailer_settings.manual = self.manual;
        }
        let tailer = EventTailer::start(store.clone(), tailer_settings);

        // 3. The engine writes through `Waking`, so this process's subscribers see its writes at
        // once (output.md "같은 pod의 구독자는 방금 쓴 묶음을 바로 받는다").
        let waking: Arc<dyn Store> = Arc::new(Waking::new(store.clone(), tailer.clone()));

        // 4. The observers reach the Runtime through a cell filled at the end.
        let cell = RuntimeCell::new();

        // 5. The engine.
        let flush_interval = self.settings.flush_interval;
        let mut engine = Engine::builder()
            .delegated_approvals(self.delegated_approvals)
            .store(waking)
            .translator(Arc::new(Translator::new()))
            .settings(self.settings)
            .data(self.data)
            .context_policy(self.policy)
            .output_speed(self.speed);
        #[cfg(feature = "testing")]
        {
            engine = engine.clock(self.clock);
            if self.manual {
                engine = engine.manual_ticks();
            }
        }
        for provider in self.providers {
            engine = engine.model_provider(provider);
        }
        for agent in self.agents {
            engine = engine.agent(agent);
        }
        for (key, policy) in self.task_leads {
            engine = engine.task_lead(key, policy);
        }
        if let Some(policy) = self.task_lead_policy {
            engine = engine.task_lead_policy(policy);
        }
        if let Some(resolver) = resolver {
            engine = if self.tool_only_resolver {
                engine.tool_only_resolver(resolver)
            } else {
                engine.agent_resolver(resolver)
            };
        }
        for (name, observer) in self.observers {
            engine = engine.observer(
                name.clone(),
                Arc::new(ObserverAdapter::new(name, observer, cell.clone())),
            );
        }
        for (name, observer) in self.task_observers {
            let handler = cell.task_handler(name.clone(), observer);
            engine = engine.task_observer(name, handler);
        }
        if let Some(gate) = self.gate {
            engine = engine.gate(gate);
        }
        if let Some(may_view_question) = self.may_view_question {
            engine = engine.may_view_question(may_view_question);
        }
        if let Some(may_answer) = self.may_answer {
            engine = engine.may_answer(may_answer);
        }
        let engine = match engine.start().await {
            Ok(engine) => engine,
            Err(error) => {
                tailer.close().await;
                return Err(error);
            }
        };

        // 6. The subscriptions read the raw store.
        let subscriptions = Subscriptions::new(store.clone(), tailer.clone(), flush_interval);

        // 7. The Runtime, and the observers' cell.
        let inner = Arc::new(Inner::new(
            engine,
            store,
            subscriptions,
            tailer,
            definitions,
        ));
        cell.set(&inner);
        Ok(Runtime::from_inner(inner))
    }

    /// What the store could not hold later is refused here, naming the builder setting
    /// (review of `MysqlStore` M-3 to M-6).
    fn check_limits(&self) -> Result<()> {
        let mut names = Vec::new();
        for provider in &self.providers {
            check_provider_name(provider.name())
                .map_err(|error| setting("model_provider", &error))?;
            // A model names its provider as `provider:model` (api.md "모델"): a second provider
            // of one name could never be reached.
            if names.contains(&provider.name()) {
                return Err(Error::invalid_argument(format!(
                    "model_provider: two model providers are named `{}`; give them different names",
                    provider.name()
                )));
            }
            names.push(provider.name());
        }
        check_lease_owner(&self.settings.worker_name)
            .map_err(|error| setting("worker_name", &error))?;
        for (name, _) in &self.observers {
            check_observer_name(name).map_err(|error| setting("observer", &error))?;
        }
        check_duration("lease_duration", self.settings.lease_duration)?;
        check_duration("client_tool_timeout", self.settings.client_tool_timeout)?;
        check_duration("observer_retry_for", self.settings.observer_retry_for)?;
        if let Some(question_timeout) = self.settings.question_timeout {
            check_duration("question_timeout", question_timeout)?;
        }
        Ok(())
    }
}

/// The hook's future from `call`, its output turned into the engine's by `into`; a panic,
/// when called or while the future runs, is the `GateError` `panicked`.
fn caught<Fut, T>(
    call: impl FnOnce() -> Fut,
    panicked: &'static str,
    into: fn(Fut::Output) -> std::result::Result<T, GateError>,
) -> BoxFuture<'static, std::result::Result<T, GateError>>
where
    Fut: Future + Send + 'static,
    T: Send + 'static,
{
    match std::panic::catch_unwind(AssertUnwindSafe(call)) {
        Ok(future) => AssertUnwindSafe(future)
            .catch_unwind()
            .map(move |result| result.map_or_else(|_| Err(GateError::new(panicked)), into))
            .boxed(),
        Err(_) => futures::future::ready(Err(GateError::new(panicked))).boxed(),
    }
}

/// The check's message, led by the builder setting it is about.
fn setting(name: &str, error: &Error) -> Error {
    Error::invalid_argument(format!("{name}: {}", error.message()))
}
