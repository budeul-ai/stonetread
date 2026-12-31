//! The engine around an `McpToolset`, for the tests that run whole runs: one or two engines on
//! one `MemoryStore` sharing a clock, manual ticks, the scripted model, and a resolver that
//! builds the agent (and so its `McpToolset`) anew for every run, as an application's resolver
//! does (skills-and-toolsets.md "toolset": 앱은 `AgentResolver`에서 커넥터 하나로 `McpToolset`
//! 하나를 만든다).

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use serde_json::{Value, json};
use stonetread_core::{
    Agent, AgentResolver, AppGateFn, Author, ChatMessage, ClockOffset, EventDraft, EventTranslator,
    ExecutionScope, Message, QuestionQuery, QuestionRecord, ReadBackBase, ResolveError, RunEvent,
    RunRecord, RunRef, RunRequest, RunResult, RunScope, RunStart, Store, StoredEvent, ThreadMoment,
    ToolCallId, ToolCallQuery, ToolCallRecord,
};
use stonetread_engine::{Engine, RunHandle};
use stonetread_model_provider::scripted::{ScriptedProvider, ScriptedRequest};
use stonetread_store::MemoryStore;

/// How far past its lease a killed engine's run is before another takes it over (the lease is
/// 15 s; runtime.md "인계의 여유(1초)").
pub const PAST_THE_LEASE: Duration = Duration::from_secs(17);

/// How long a test waits for something to happen before it fails. Never a fixed sleep.
pub const PATIENCE: Duration = Duration::from_secs(5);

/// The engines' translator: one wire event per internal event (its serde form), read back the
/// same way. The output part's own translator is not under test here.
struct Plain;

impl EventTranslator for Plain {
    fn run_event(&self, _run: &RunScope<'_>, event: &RunEvent) -> Vec<EventDraft> {
        let payload = serde_json::to_value(event).unwrap();
        let event_type = payload["type"].as_str().unwrap_or("event").to_uppercase();
        vec![EventDraft::new(event_type, payload)]
    }

    fn news(&self, at: &ThreadMoment) -> Vec<EventDraft> {
        let draft = |event_type: &str, payload: Value| EventDraft::new(event_type, payload);
        match &at.running_run {
            Some(run) => vec![draft("CUSTOM", json!({"type": "custom", "run": run}))],
            None => vec![
                draft("RUN_STARTED", json!({"type": "run_started", "wrap": true})),
                draft(
                    "RUN_FINISHED",
                    json!({"type": "run_finished", "wrap": true}),
                ),
            ],
        }
    }

    fn read_back(&self, events: &[StoredEvent], _base: &ReadBackBase) -> Vec<RunEvent> {
        events
            .iter()
            .filter_map(|event| serde_json::from_value(event.payload.clone()).ok())
            .collect()
    }
}

/// A resolver that builds the agent for every run with `make`.
struct Builds(Arc<dyn Fn() -> Agent + Send + Sync>);

impl AgentResolver for Builds {
    fn resolve<'a>(&'a self, start: &'a RunStart) -> BoxFuture<'a, Result<Agent, ResolveError>> {
        let agent = (self.0)();
        let found = if agent.key() == start.agent() {
            Ok(agent)
        } else {
            Err(ResolveError::not_found(start.agent()))
        };
        Box::pin(std::future::ready(found))
    }
}

/// Agent `a` on the scripted model, with this toolset.
pub fn agent_with(toolset: stonetread_mcp::McpToolset) -> Agent {
    Agent::builder("a")
        .model("scripted")
        .toolset(toolset)
        .build()
        .unwrap()
}

/// Engines on one store, their clock, and the model they share.
pub struct Pods {
    pub store: Arc<MemoryStore>,
    pub clock: ClockOffset,
    pub engines: Vec<Engine>,
    pub model: ScriptedProvider,
}

impl Pods {
    /// `engines` engines whose resolver builds the agent with `make` for every run.
    pub async fn start(
        engines: usize,
        model: &ScriptedProvider,
        make: impl Fn() -> Agent + Send + Sync + 'static,
    ) -> Self {
        Self::start_with_gate(engines, model, make, None).await
    }

    /// The same, with the application's gate (Runtime `.gate(f)`).
    pub async fn start_with_gate(
        engines: usize,
        model: &ScriptedProvider,
        make: impl Fn() -> Agent + Send + Sync + 'static,
        gate: Option<Arc<AppGateFn>>,
    ) -> Self {
        Self::start_workers(engines, model, make, gate, false).await
    }

    pub async fn start_workers(
        engines: usize,
        model: &ScriptedProvider,
        make: impl Fn() -> Agent + Send + Sync + 'static,
        gate: Option<Arc<AppGateFn>>,
        tasks: bool,
    ) -> Self {
        Self::start_with_data(
            engines,
            model,
            make,
            gate,
            tasks,
            stonetread_core::DataMap::new(),
        )
        .await
    }

    pub async fn start_with_data(
        engines: usize,
        model: &ScriptedProvider,
        make: impl Fn() -> Agent + Send + Sync + 'static,
        gate: Option<Arc<AppGateFn>>,
        tasks: bool,
        data: stonetread_core::DataMap,
    ) -> Self {
        let clock = ClockOffset::new();
        let store = Arc::new(MemoryStore::with_clock(clock.clone()));
        let resolver: Arc<dyn AgentResolver> = Arc::new(Builds(Arc::new(make)));
        let mut started = Vec::new();
        for index in 0..engines {
            let settings = stonetread_engine::EngineSettings {
                worker: stonetread_engine::WorkerSettings {
                    name: format!("pod-{index}"),
                    ..stonetread_engine::WorkerSettings::default()
                },

                ..stonetread_engine::EngineSettings::default()
            };
            let mut builder = Engine::builder()
                .store(store.clone())
                .data(data.clone())
                .clock(clock.clone())
                .translator(Arc::new(Plain))
                .settings(settings)
                .model_provider(Arc::new(model.clone()))
                .agent_resolver(resolver.clone())
                .cancel_grace(Duration::from_millis(500))
                .manual_ticks();
            if tasks {
                builder = builder
                    .task_lead("a", stonetread_core::Collaboration::new())
                    .delegated_approvals(true);
            }
            if let Some(gate) = &gate {
                builder = builder.gate(gate.clone());
            }
            started.push(builder.start().await.unwrap());
        }
        Self {
            store,
            clock,
            engines: started,
            model: model.clone(),
        }
    }

    pub fn a(&self) -> &Engine {
        &self.engines[0]
    }

    pub fn b(&self) -> &Engine {
        &self.engines[1]
    }

    /// A run of agent `a` asked for by `who`, with a message from them.
    pub async fn run(&self, thread: &ExecutionScope, who: &str) -> RunHandle {
        self.a()
            .run(
                RunRequest::new(thread, "a")
                    .message(Message::user("please do it").author(Author::user(who)))
                    .requested_by(Author::user(who)),
            )
            .await
            .unwrap()
    }

    /// Runs and waits for the end.
    pub async fn run_to_end(&self, thread: &ExecutionScope, who: &str) -> RunResult {
        self.run(thread, who).await.wait().await.unwrap()
    }

    /// Engine a dies; after its lease engine b takes its runs over.
    pub async fn take_over(&self) {
        self.a().test_control().kill();
        self.clock.advance(PAST_THE_LEASE);
        self.b().test_control().tick_sweep().await;
    }

    pub async fn run_record(&self, run: &RunRef) -> RunRecord {
        self.store.run(run).await.unwrap().unwrap()
    }

    pub async fn calls(&self, thread: &ExecutionScope) -> Vec<ToolCallRecord> {
        let mut calls = self
            .store
            .tool_calls(&ToolCallQuery::new(thread))
            .await
            .unwrap();
        calls.sort_by_key(|call| (call.message_seq, call.ordinal));
        calls
    }

    /// The thread's one call of this tool.
    pub async fn call_of(&self, thread: &ExecutionScope, name: &str) -> ToolCallRecord {
        let mut calls: Vec<_> = self
            .calls(thread)
            .await
            .into_iter()
            .filter(|call| call.name == name)
            .collect();
        assert_eq!(calls.len(), 1, "one call of {name}");
        calls.remove(0)
    }

    pub async fn questions(&self, thread: &ExecutionScope) -> Vec<QuestionRecord> {
        self.store
            .questions(&QuestionQuery::new(thread))
            .await
            .unwrap()
    }

    /// Every test ends with the script used up and never overdrawn.
    pub fn assert_script_used(&self) {
        assert_eq!(self.model.remaining(), 0, "replies left in the script");
        assert_eq!(
            self.model.overdrawn(),
            0,
            "the model was asked once too often"
        );
    }

    /// The `i`-th request the model received.
    pub fn request(&self, index: usize) -> ScriptedRequest {
        self.model.requests()[index].clone()
    }
}

/// The result the model read for `call` in `request`.
pub fn result_in(request: &ScriptedRequest, call: &ToolCallId) -> String {
    request
        .messages()
        .iter()
        .find_map(|message| match message {
            ChatMessage::Tool {
                tool_call_id,
                content,
                ..
            } if tool_call_id == call.as_str() => Some(content.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no result for {call}"))
}

/// The toolset tools a request offered, by full name.
pub fn offered(request: &ScriptedRequest, toolset: &str) -> Vec<String> {
    let prefix = format!("{toolset}__");
    request
        .tool_names()
        .into_iter()
        .filter(|name| name.starts_with(&prefix))
        .map(str::to_owned)
        .collect()
}

/// Polls `check` until it is true; fails after [`PATIENCE`].
pub async fn wait_until<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = Instant::now() + PATIENCE;
    loop {
        if check().await {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// The questions a run ended interrupted on.
pub fn interrupts(result: &RunResult) -> Vec<stonetread_core::PendingQuestion> {
    match &result.outcome {
        stonetread_core::Outcome::Interrupted(asks) => asks.clone(),
        other => panic!("not interrupted: {other:?}"),
    }
}
