//! `Engines` (brief 3.1): one or two engines (phase 3's lifecycle with phase 4's loop) on one
//! store, with this crate's `Translator`, a `ScriptedProvider`, the store wrapped in `Waking`, one
//! `Subscriptions` per engine (a "pod"), and the engines' manual or background ticks.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use stonetread_agui::{EventTailer, Subscriptions, TailerSettings, Translator, Waking};
use stonetread_core::{
    Agent, AppGateFn, ClockOffset, FinishedRun, MayAnswerFn, ObserverError, OutputSpeed,
    RunFinishedHandler, RunRef, RunStatus, Store, ThreadId,
};
use stonetread_engine::{Engine, EngineSettings, TestControl};
use stonetread_model_provider::scripted::{Reply, ScriptedProvider};
use stonetread_store::MemoryStore;
use stonetread_store::testing::TestDatabase;
use tokio::sync::watch;

use super::Backend;

/// How far past a lease the clock moves for a takeover (the default lease is 15 s).
pub const PAST_THE_LEASE: Duration = Duration::from_secs(17);

/// The scripted model of a test: a `ScriptedProvider` the test adds replies to by reference
/// (`queue`, `queue_for`), after the engines are built as well.
#[derive(Clone, Default)]
pub struct Model {
    pub provider: ScriptedProvider,
}

impl Model {
    pub fn new() -> Self {
        Self::default()
    }

    /// The next reply of the default script.
    pub fn then(&self, reply: Reply) -> &Self {
        self.provider.queue(reply);
        self
    }

    /// The next reply of `model`'s own script (agents whose model is `scripted:{model}`).
    pub fn then_for(&self, model: &str, reply: Reply) -> &Self {
        self.provider.queue_for(model, reply);
        self
    }

    pub fn remaining(&self) -> usize {
        self.provider.remaining()
    }

    /// Requests that found no reply (phase 4 7A.113).
    pub fn overdrawn(&self) -> usize {
        self.provider.overdrawn()
    }
}

/// A point something waits at until the test lets it go.
#[derive(Clone)]
pub struct Hold {
    entered: watch::Sender<u32>,
    released: watch::Sender<bool>,
}

impl Default for Hold {
    fn default() -> Self {
        Self::new()
    }
}

impl Hold {
    pub fn new() -> Self {
        Self {
            entered: watch::Sender::new(0),
            released: watch::Sender::new(false),
        }
    }

    pub async fn wait(&self) {
        self.entered.send_modify(|count| *count += 1);
        let mut released = self.released.subscribe();
        let _ = released.wait_for(|released| *released).await;
    }

    /// Resolves once something waits here; fails the test after 5 s.
    pub async fn entered(&self) {
        let mut entered = self.entered.subscribe();
        tokio::time::timeout(Duration::from_secs(5), entered.wait_for(|count| *count > 0))
            .await
            .expect("nothing came to the hold within 5 s")
            .expect("the hold is alive");
    }

    pub fn release(&self) {
        self.released.send_replace(true);
    }
}

/// An observer that records the runs it is told of, and can hold or fail its next call.
#[derive(Default)]
pub struct Observer {
    calls: Mutex<Vec<FinishedRun>>,
    hold: Mutex<Option<Hold>>,
    fail: Mutex<bool>,
}

impl Observer {
    pub fn count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    /// Its next call waits at the returned hold.
    pub fn hold_next(&self) -> Hold {
        let hold = Hold::new();
        *self.hold.lock().unwrap() = Some(hold.clone());
        hold
    }

    pub fn fail_always(&self) {
        *self.fail.lock().unwrap() = true;
    }
}

impl RunFinishedHandler for Observer {
    fn run_finished<'a>(
        &'a self,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(run.clone());
            if *self.fail.lock().unwrap() {
                return Err(ObserverError::new("the observer is down"));
            }
            let hold = self.hold.lock().unwrap().take();
            if let Some(hold) = hold {
                hold.wait().await;
            }
            Ok(())
        })
    }
}

/// A change to an engine's settings.
pub type Change = Box<dyn Fn(&mut EngineSettings)>;

/// How the engines are set up.
#[allow(clippy::struct_excessive_bools)]
pub struct Setup {
    pods: usize,
    model: Model,
    agents: Vec<Agent>,
    gate: Option<Arc<AppGateFn>>,
    may_answer: Option<Arc<MayAnswerFn>>,
    observer: bool,
    manual: bool,
    manual_tailer: bool,
    speed: Option<OutputSpeed>,
    settings: Vec<Change>,
    probe: bool,
}

impl Setup {
    /// `pods` engines with background ticks (2 ms write cycle, 10 ms sweep) and fast tailers.
    pub fn new(pods: usize, model: &Model) -> Self {
        Self {
            pods,
            model: model.clone(),
            agents: Vec::new(),
            gate: None,
            may_answer: None,
            observer: false,
            manual: false,
            manual_tailer: false,
            speed: None,
            settings: Vec::new(),
            probe: false,
        }
    }

    pub fn agent(mut self, agent: Agent) -> Self {
        self.agents.push(agent);
        self
    }

    pub fn gate(mut self, gate: Arc<AppGateFn>) -> Self {
        self.gate = Some(gate);
        self
    }

    pub fn may_answer(mut self, may_answer: Arc<MayAnswerFn>) -> Self {
        self.may_answer = Some(may_answer);
        self
    }

    /// One observer, `observer`, on every engine.
    pub fn observer(mut self) -> Self {
        self.observer = true;
        self
    }

    /// The engines tick only when the test says (`TestControl`).
    pub fn manual(mut self) -> Self {
        self.manual = true;
        self
    }

    /// The tailers tick only when the test says (`EventTailer::tick`).
    pub fn manual_tailer(mut self) -> Self {
        self.manual_tailer = true;
        self
    }

    /// Every engine's store goes through a `Probe` (faults and hooks).
    pub fn probe(mut self) -> Self {
        self.probe = true;
        self
    }

    pub fn speed(mut self, speed: OutputSpeed) -> Self {
        self.speed = Some(speed);
        self
    }

    pub fn settings(mut self, change: impl Fn(&mut EngineSettings) + 'static) -> Self {
        self.settings.push(Box::new(change));
        self
    }

    pub async fn memory(self) -> Engines {
        Engines::start(self, ClockOffset::new(), None).await
    }

    /// On `backend`; `None` when it is MySQL and no server is named (the test is skipped).
    pub async fn on(self, backend: Backend) -> Option<Engines> {
        let clock = ClockOffset::new();
        let database = match backend {
            Backend::Memory => None,
            Backend::Mysql => {
                Some(TestDatabase::create_with_clock("st_agui", clock.clone()).await?)
            }
        };
        Some(Engines::start(self, clock, database).await)
    }
}

/// One engine and what reads beside it in the same process.
pub struct Pod {
    pub engine: Engine,
    pub control: TestControl,
    pub tailer: EventTailer,
    pub subscriptions: Subscriptions,
    /// The store as this pod's engine sees it (wrapped in `Waking`).
    pub store: Arc<dyn Store>,
    /// The probe under `store`, with `Setup::probe`.
    pub probe: Option<Arc<super::probe::Probe>>,
}

impl Pod {
    pub async fn tick(&self) {
        self.control.tick_flush().await;
    }

    pub async fn sweep(&self) {
        self.control.tick_sweep().await;
    }
}

pub struct Engines {
    pub clock: ClockOffset,
    /// The first pod's store, unwrapped.
    pub base: Arc<dyn Store>,
    pub model: Model,
    pub observer: Arc<Observer>,
    pub pods: Vec<Pod>,
    /// Dropped after the engines.
    database: Option<TestDatabase>,
}

impl Engines {
    async fn start(setup: Setup, clock: ClockOffset, database: Option<TestDatabase>) -> Self {
        let base: Arc<dyn Store> = match &database {
            Some(database) => Arc::new(database.store()),
            None => Arc::new(MemoryStore::with_clock(clock.clone())),
        };
        let observer = Arc::new(Observer::default());
        let mut pods = Vec::new();
        for index in 0..setup.pods {
            // On MySQL every pod after the first has a pool of its own: another process.
            let inner: Arc<dyn Store> = match &database {
                Some(database) if index > 0 => Arc::new(database.second_store().await),
                _ => Arc::clone(&base),
            };
            let mut tailing = TailerSettings::new(Duration::from_millis(5));
            tailing.idle_poll = Duration::from_millis(50);
            tailing.manual = setup.manual_tailer;
            let tailer = EventTailer::start(Arc::clone(&inner), tailing);
            let probe = setup
                .probe
                .then(|| super::probe::Probe::new(Arc::clone(&inner)));
            let engine_store: Arc<dyn Store> = match &probe {
                Some(probe) => probe.clone(),
                None => Arc::clone(&inner),
            };
            let store: Arc<dyn Store> = Arc::new(Waking::new(engine_store, tailer.clone()));
            let subscriptions =
                Subscriptions::new(Arc::clone(&inner), tailer.clone(), Duration::from_millis(5));
            let mut settings = EngineSettings {
                worker_name: format!("pod-{}", char::from(b'a' + u8::try_from(index).unwrap())),
                ..EngineSettings::default()
            };
            if !setup.manual {
                settings.flush_interval = Duration::from_millis(2);
                settings.sweep_interval = Duration::from_millis(10);
            }
            for change in &setup.settings {
                change(&mut settings);
            }
            let mut builder = Engine::builder()
                .store(Arc::clone(&store))
                .clock(clock.clone())
                .translator(Arc::new(Translator::new()))
                .settings(settings)
                .model_provider(Arc::new(setup.model.provider.clone()));
            for agent in &setup.agents {
                builder = builder.agent(agent.clone());
            }
            if let Some(gate) = &setup.gate {
                builder = builder.gate(Arc::clone(gate));
            }
            if let Some(may_answer) = &setup.may_answer {
                builder = builder.may_answer(Arc::clone(may_answer));
            }
            if let Some(speed) = setup.speed {
                builder = builder.output_speed(speed);
            }
            if setup.observer {
                let handler: Arc<dyn RunFinishedHandler> = observer.clone();
                builder = builder.observer("observer", handler);
            }
            if setup.manual {
                builder = builder.manual_ticks();
            }
            let engine = builder.start().await.expect("the engine starts");
            let control = engine.test_control();
            pods.push(Pod {
                engine,
                control,
                tailer,
                subscriptions,
                store,
                probe,
            });
        }
        Self {
            clock,
            base,
            model: setup.model,
            observer,
            pods,
            database,
        }
    }

    pub fn a(&self) -> &Pod {
        &self.pods[0]
    }

    pub fn b(&self) -> &Pod {
        &self.pods[1]
    }

    /// The thread's last event seq.
    pub async fn head(&self, thread: &ThreadId) -> u64 {
        self.base
            .thread_heads(std::slice::from_ref(thread))
            .await
            .unwrap()
            .first()
            .map_or(0, |head| head.last_event_seq)
    }

    /// What the store holds for a screen: the conversation snapshot's messages.
    pub async fn conversation(&self, thread: &ThreadId) -> Vec<ag_ui::Message> {
        let snapshot = stonetread_agui::snapshot(self.base.as_ref(), thread)
            .await
            .unwrap();
        let json = serde_json::to_value(&snapshot).unwrap();
        serde_json::from_value(json["messages"].clone()).unwrap()
    }

    /// The thread's shared state as stored.
    pub async fn state(&self, thread: &ThreadId) -> Option<serde_json::Value> {
        self.base.thread(thread).await.unwrap().unwrap().state
    }

    pub async fn status(&self, run: &RunRef) -> RunStatus {
        self.base.run(run).await.unwrap().unwrap().status
    }

    /// Waits until the run has `status`, 5 s at most.
    pub async fn wait_status(&self, run: &RunRef, status: RunStatus) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let now = self.status(run).await;
            if now == status {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "{} is {now:?}, not {status:?}, after 5 s",
                run.run_id
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    /// The takeover of `from`'s runs by `to`: `from` dies, the clock moves past the lease, and
    /// `to` sweeps.
    pub async fn take_over(&self, from: usize, to: usize) {
        self.pods[from].control.kill();
        self.clock.advance(PAST_THE_LEASE);
        self.pods[to].control.tick_sweep().await;
    }

    /// The end of every test (brief 3): the script used up, never overdrawn, and no scripted
    /// call of a tool its request did not offer (`ScriptedProvider::assert_done`); no failed
    /// check on any pod; then the engines and the tailers shut down.
    pub async fn finish(self) {
        assert_eq!(self.model.remaining(), 0, "replies left in the script");
        assert_eq!(self.model.overdrawn(), 0, "requests that found no reply");
        self.model.provider.assert_done();
        self.finish_with_checks(0).await;
    }

    /// As `finish`, with this many failed production checks in all.
    pub async fn finish_with_checks(self, failures: u64) {
        let found: u64 = self
            .pods
            .iter()
            .map(|pod| pod.tailer.check_failures())
            .sum();
        assert_eq!(found, failures, "failed production checks");
        for pod in &self.pods {
            pod.engine.shutdown().await;
            pod.subscriptions.close();
            pod.tailer.close().await;
        }
        drop(self.database);
    }
}

// ---- tools, a toolset, requests ----

/// How many times a tool ran.
#[derive(Clone, Default, Debug)]
pub struct Counter(Arc<AtomicUsize>);

impl Counter {
    pub fn get(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

/// A tool that needs an approval (`approval()`), counting its runs, answering "sent".
pub fn approval_tool(name: &str) -> (stonetread_core::Tool, Counter) {
    let counter = Counter::default();
    let seen = counter.clone();
    let tool = stonetread_core::Tool::function(
        name,
        format!("The {name} tool."),
        serde_json::json!({ "type": "object", "properties": { "to": { "type": "string" } } }),
        move |_cx, _args| {
            seen.0.fetch_add(1, Ordering::SeqCst);
            async move { Ok::<_, stonetread_core::ToolError>("sent") }
        },
    )
    .approval();
    (tool, counter)
}

/// A tool whose gate is `gate`, counting its runs, answering "done".
pub fn gated_tool(
    name: &str,
    gate: impl Fn(&serde_json::Value, &stonetread_core::ToolContext) -> stonetread_core::Gate
    + Send
    + Sync
    + 'static,
) -> (stonetread_core::Tool, Counter) {
    let counter = Counter::default();
    let seen = counter.clone();
    let tool = stonetread_core::Tool::function(
        name,
        format!("The {name} tool."),
        serde_json::json!({ "type": "object", "properties": {} }),
        move |_cx, _args| {
            seen.0.fetch_add(1, Ordering::SeqCst);
            async move { Ok::<_, stonetread_core::ToolError>("done") }
        },
    )
    .gate(gate);
    (tool, counter)
}

/// A tool that waits at `hold` (or until the run is stopped), counting its runs.
pub fn held_tool(name: &str, hold: &Hold, idempotent: bool) -> (stonetread_core::Tool, Counter) {
    let counter = Counter::default();
    let seen = counter.clone();
    let hold = hold.clone();
    let mut tool = stonetread_core::Tool::function(
        name,
        format!("The {name} tool."),
        serde_json::json!({ "type": "object", "properties": {} }),
        move |cx, _args| {
            seen.0.fetch_add(1, Ordering::SeqCst);
            let hold = hold.clone();
            async move {
                tokio::select! {
                    () = hold.wait() => Ok::<_, stonetread_core::ToolError>("done".to_owned()),
                    () = cx.cancelled() => Err(stonetread_core::ToolError::stopped("stopped")),
                }
            }
        },
    );
    if idempotent {
        tool = tool.idempotent();
    }
    (tool, counter)
}

/// A toolset of one tool, `send`, on an account with an owner; its gate asks for an approval
/// that may be remembered for any requester.
pub struct Mailbox;

impl stonetread_core::Toolset for Mailbox {
    fn name(&self) -> &'static str {
        "mail"
    }

    fn account(&self) -> Option<&str> {
        Some("work")
    }

    fn account_owner(&self) -> Option<&stonetread_core::Author> {
        static OWNER: std::sync::OnceLock<stonetread_core::Author> = std::sync::OnceLock::new();
        Some(OWNER.get_or_init(|| stonetread_core::Author::user("2").name("Jiyoung")))
    }

    fn list_tools<'a>(
        &'a self,
        _start: &'a stonetread_core::RunStart,
    ) -> BoxFuture<'a, Result<stonetread_core::ToolsetListing, stonetread_core::ToolsetCallError>>
    {
        Box::pin(async {
            Ok(stonetread_core::ToolsetListing {
                tools: vec![stonetread_core::ToolsetTool::new(
                    "send",
                    "Sends a mail.",
                    serde_json::json!({ "type": "object", "properties": { "to": { "type": "string" } } }),
                )],
                revision: None,
                stale: false,
            })
        })
    }

    fn gate(
        &self,
        _tool: &stonetread_core::ToolsetTool,
        _cx: &stonetread_core::ToolContext,
    ) -> stonetread_core::Gate {
        stonetread_core::Gate::approval("Send this mail?")
            .remember("mail.send")
            .any_requester()
    }

    fn call<'a>(
        &'a self,
        call: stonetread_core::ToolsetCall,
        _cx: &'a stonetread_core::ToolContext,
    ) -> BoxFuture<'a, Result<stonetread_core::ToolsetOutput, stonetread_core::ToolsetCallError>>
    {
        Box::pin(async move {
            Ok(stonetread_core::ToolsetOutput {
                content: format!("{} ran", call.tool),
                is_error: false,
            })
        })
    }
}

/// A request body (`RunAgentInput` JSON) read as the output part reads it, then turned into
/// the engine's `Incoming` field by field, as the facade does.
pub async fn read(
    store: &dyn Store,
    thread: &ThreadId,
    body: &serde_json::Value,
) -> stonetread_core::Result<stonetread_engine::Incoming> {
    let input = stonetread_agui::decode(body.to_string().as_bytes())?;
    let read = stonetread_agui::read_request(store, thread, &input).await?;
    Ok(stonetread_engine::Incoming {
        answers: read.answers,
        tool_results: read.tool_results,
        messages: read.messages,
        client_tools: read.client_tools,
    })
}

/// A request body for `thread` with these messages and `resume` entries.
#[allow(clippy::needless_pass_by_value)] // Called with `json!(..)` literals.
pub fn body(
    thread: &ThreadId,
    messages: serde_json::Value,
    resume: serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({
        "threadId": thread.as_str(), "runId": "client-run", "state": {},
        "messages": messages, "tools": [], "context": [], "forwardedProps": {},
        "resume": resume,
    })
}

/// The interrupts a `RUN_FINISHED` carries (none for `success`), as JSON.
pub fn interrupts_of(event: &ag_ui::Event) -> Vec<serde_json::Value> {
    let json = serde_json::to_value(event).unwrap();
    assert_eq!(json["type"], "RUN_FINISHED", "{json}");
    json["outcome"]["interrupts"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

/// The ids of the interrupts a `RUN_FINISHED` carries.
pub fn interrupt_ids(event: &ag_ui::Event) -> Vec<String> {
    interrupts_of(event)
        .iter()
        .map(|interrupt| interrupt["id"].as_str().unwrap().to_owned())
        .collect()
}

/// The `RUN_FINISHED` events of these frames.
pub fn finishes(frames: &[stonetread_agui::Frame]) -> Vec<ag_ui::Event> {
    frames
        .iter()
        .filter(|frame| matches!(frame.event, ag_ui::Event::RunFinished(_)))
        .map(|frame| frame.event.clone())
        .collect()
}
