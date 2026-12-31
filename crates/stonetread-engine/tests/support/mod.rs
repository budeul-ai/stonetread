//! The harness of the lifecycle's scenario tests: one or two engines on one store
//! sharing one clock, a test translator, one scripted body, one observer, and manual ticks.

#![allow(dead_code, unused_imports)]

pub mod agents;
pub mod body;
pub mod hold;
pub mod observer;
pub mod policies;
pub mod store;
pub mod tools;
pub mod toolset;
pub mod translator;

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;
use stonetread_core::{
    Answer, AnswerKind, Author, ClockOffset, ExecutionScope, MayAnswerFn, Message, NewQuestion,
    QuestionBody, QuestionId, QuestionKind, QuestionQuery, QuestionRecord, RunFinish, RunId,
    RunQuery, RunRecord, RunRef, RunRequest, RunStatus, Store, StoredEvent, ToolCallId,
    ToolCallQuery, ToolCallRecord,
};
use stonetread_engine::{Engine, EngineSettings, TestControl};
use stonetread_store::MemoryStore;
use stonetread_store::testing::TestDatabase;

pub use agents::{Parts, TestResolver, agent, agent_own};
pub use body::{Act, ScriptedBody, act, call, delta, end, text};
pub use hold::{Hold, PATIENCE};
pub use observer::TestObserver;
pub use store::{ANY, Call, Fault, TestStore};
pub use translator::TestTranslator;

/// One engine of the harness, with its own view of the store.
pub struct Pod {
    pub engine: Engine,
    pub store: Arc<TestStore>,
    pub control: TestControl,
    pub name: String,
}

impl Pod {
    pub async fn tick_flush(&self) {
        self.control.tick_flush().await;
    }
    pub async fn tick_lease(&self) {
        self.control.tick_lease().await;
    }
    pub async fn tick_sweep(&self) {
        self.control.tick_sweep().await;
    }
    pub fn kill(&self) {
        self.control.kill();
    }

    /// Sweeps until `done` holds; fails the test after [`PATIENCE`]. For a sweep whose work is
    /// there only once the engine has done what follows something the test saw: a body that
    /// returned is let go, a finished run frees its place, after the test sees its end. One sweep
    /// can come before that, and nothing sweeps again (the timing audit of 2026-11-16).
    pub async fn sweep_until<F, Fut>(&self, what: &str, done: F)
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = bool>,
    {
        tick_until(what, || self.tick_sweep(), done).await;
    }

    /// Write cycles until `done` holds; fails the test after [`PATIENCE`]. For paced text whose
    /// arrival in the writer the test cannot see: a fixed number of cycles can all come before it.
    pub async fn flush_until<F, Fut>(&self, what: &str, done: F)
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = bool>,
    {
        tick_until(what, || self.tick_flush(), done).await;
    }
}

/// Ticks, then looks, until `done` holds; fails the test after [`PATIENCE`].
async fn tick_until<T, TFut, F, Fut>(what: &str, mut tick: T, mut done: F)
where
    T: FnMut() -> TFut,
    TFut: Future<Output = ()>,
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = Instant::now() + PATIENCE;
    loop {
        tick().await;
        if done().await {
            return;
        }
        assert!(Instant::now() < deadline, "timed out ticking until {what}");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// A change to an engine's settings.
pub type Change = Box<dyn Fn(&mut EngineSettings)>;

/// The store the engines share ([M] `MemoryStore`, [Y] MySQL with an own pool for each engine).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    Memory,
    Mysql,
}

/// A test that runs on both stores, [M][Y]: `both!(name, #[tokio::test(..)]);` next to
/// `async fn name(backend: Backend)` makes the tests `name::memory` and `name::mysql`, which run
/// that body on each. On MySQL the body returns early (skipped, said once on stderr) when
/// `STONETREAD_TEST_MYSQL_URL` is not set, and fails when `STONETREAD_REQUIRE_MYSQL` is set too.
/// `both!(name)` runs them on `#[tokio::test]`, `both!(name, threads)` on two worker threads.
#[macro_export]
macro_rules! both {
    ($name:ident) => {
        $crate::both!($name, #[tokio::test]);
    };
    ($name:ident, threads) => {
        $crate::both!($name, #[tokio::test(flavor = "multi_thread", worker_threads = 2)]);
    };
    ($name:ident, #[$attr:meta]) => {
        mod $name {
            use super::Backend;

            #[$attr]
            async fn memory() {
                super::$name(Backend::Memory).await;
            }

            #[$attr]
            #[cfg_attr(not(stonetread_test_mysql), ignore = "requires STONETREAD_TEST_MYSQL_URL")]
            async fn mysql() {
                super::$name(Backend::Mysql).await;
            }
        }
    };
}

/// How the harness is set up.
pub struct Setup {
    pub engines: usize,
    pub auto: bool,
    /// Observer names, each with the engines that have it (empty: every engine).
    pub observers: Vec<(&'static str, Vec<usize>)>,
    pub settings: Vec<Change>,
    pub per_engine: Vec<(usize, Change)>,
    pub may_answer: Option<Arc<MayAnswerFn>>,
    /// The agent loop's parts; without them, the scripted body.
    pub parts: Option<Parts>,
}

impl Setup {
    pub fn new(engines: usize) -> Self {
        Self {
            engines,
            auto: false,
            observers: Vec::new(),
            settings: Vec::new(),
            per_engine: Vec::new(),
            may_answer: None,
            parts: None,
        }
    }

    /// The engines run the agent loop with these parts.
    pub fn agents(mut self, parts: Parts) -> Self {
        self.parts = Some(parts);
        self
    }

    pub fn may_answer(mut self, f: Arc<MayAnswerFn>) -> Self {
        self.may_answer = Some(f);
        self
    }

    /// Background loops on, with a 2 ms write cycle and a 10 ms sweep.
    pub fn auto(mut self) -> Self {
        self.auto = true;
        self
    }

    pub fn observer(mut self, name: &'static str) -> Self {
        self.observers.push((name, Vec::new()));
        self
    }

    pub fn observer_on(mut self, name: &'static str, engines: Vec<usize>) -> Self {
        self.observers.push((name, engines));
        self
    }

    pub fn settings(mut self, change: impl Fn(&mut EngineSettings) + 'static) -> Self {
        self.settings.push(Box::new(change));
        self
    }

    pub fn engine_settings(
        mut self,
        engine: usize,
        change: impl Fn(&mut EngineSettings) + 'static,
    ) -> Self {
        self.per_engine.push((engine, Box::new(change)));
        self
    }

    pub async fn memory(self) -> Harness {
        Harness::start(self, ClockOffset::new(), None).await
    }

    /// On `backend`; `None` when it is MySQL and no server is named (the test is skipped).
    pub async fn on(self, backend: Backend) -> Option<Harness> {
        let clock = ClockOffset::new();
        let database = match backend {
            Backend::Memory => None,
            Backend::Mysql => {
                Some(TestDatabase::create_with_clock("st_engine", clock.clone()).await?)
            }
        };
        Some(Harness::start(self, clock, database).await)
    }
}

pub struct Harness {
    pub clock: ClockOffset,
    pub base: Arc<dyn Store>,
    pub body: Arc<ScriptedBody>,
    pub translator: Arc<TestTranslator>,
    pub observer: Arc<TestObserver>,
    pub pods: Vec<Pod>,
    setup: Setup,
    /// The MySQL database, dropped after the engines.
    database: Option<TestDatabase>,
    /// The test leaves the model's script as `assert_done` would not accept, on purpose.
    overdrawn_ok: std::sync::atomic::AtomicBool,
}

impl Drop for Harness {
    /// Every test ends with its script used as scripted, unless it says
    /// otherwise.
    fn drop(&mut self) {
        if std::thread::panicking() || self.overdrawn_ok.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        if let Some(parts) = &self.setup.parts {
            // Every reply taken, none asked for on an empty script, every scripted call of a
            // tool the request offered.
            parts.provider.assert_done();
        }
    }
}

/// The default name of the `i`-th engine.
fn pod_name(index: usize) -> String {
    format!("pod-{}", (b'a' + u8::try_from(index).unwrap()) as char)
}

impl Harness {
    /// `n` engines on one `MemoryStore`, manual ticks.
    pub async fn memory(engines: usize) -> Self {
        Setup::new(engines).memory().await
    }

    /// `n` engines running the agent loop with these parts, manual ticks.
    pub async fn agents(engines: usize, parts: Parts) -> Self {
        Setup::new(engines).agents(parts).memory().await
    }

    /// `n` engines on `backend`, manual ticks; `None`: skipped (see [`Setup::on`]).
    pub async fn on(backend: Backend, engines: usize) -> Option<Self> {
        Setup::new(engines).on(backend).await
    }

    /// `n` engines running the agent loop on `backend`; `None`: skipped.
    pub async fn agents_on(backend: Backend, engines: usize, parts: Parts) -> Option<Self> {
        Setup::new(engines).agents(parts).on(backend).await
    }

    async fn start(setup: Setup, clock: ClockOffset, database: Option<TestDatabase>) -> Self {
        install_capture();
        let base: Arc<dyn Store> = match &database {
            Some(database) => Arc::new(database.store()),
            None => Arc::new(MemoryStore::with_clock(clock.clone())),
        };
        let mut harness = Self {
            clock,
            base,
            body: Arc::new(ScriptedBody::default()),
            translator: Arc::new(TestTranslator::default()),
            observer: Arc::new(TestObserver::default()),
            pods: Vec::new(),
            setup,
            database,
            overdrawn_ok: std::sync::atomic::AtomicBool::new(false),
        };
        for _ in 0..harness.setup.engines {
            harness.add_engine().await;
        }
        harness
    }

    /// One more engine on the same store and clock.
    pub async fn add_engine(&mut self) -> &Pod {
        let index = self.pods.len();
        let name = pod_name(index);
        // On MySQL every engine after the first has a pool of its own: another process.
        let inner: Arc<dyn Store> = match &self.database {
            Some(database) if index > 0 => Arc::new(database.second_store().await),
            _ => self.base.clone(),
        };
        let store = Arc::new(TestStore::new(inner));
        let mut settings = EngineSettings {
            worker: stonetread_engine::WorkerSettings {
                name: name.clone(),
                ..stonetread_engine::WorkerSettings::default()
            },

            ..EngineSettings::default()
        };
        if self.setup.auto {
            settings.worker.flush_interval = Duration::from_millis(2);
            settings.sweep_interval = Duration::from_millis(10);
        }
        for change in &self.setup.settings {
            change(&mut settings);
        }
        for (engine, change) in &self.setup.per_engine {
            if *engine == index {
                change(&mut settings);
            }
        }
        let mut builder = Engine::builder()
            .store(store.clone())
            .clock(self.clock.clone())
            .translator(self.translator.clone())
            .settings(settings);
        builder = match &self.setup.parts {
            Some(parts) => parts.apply(builder),
            None => builder.body(self.body.clone()),
        };
        for (observer, engines) in &self.setup.observers {
            if engines.is_empty() || engines.contains(&index) {
                builder = builder.observer(*observer, self.observer.clone());
            }
        }
        if let Some(may_answer) = &self.setup.may_answer {
            builder = builder.may_answer(may_answer.clone());
        }
        if !self.setup.auto {
            builder = builder.manual_ticks();
        }
        let engine = builder.start().await.expect("the engine starts");
        let control = engine.test_control();
        self.pods.push(Pod {
            engine,
            store,
            control,
            name,
        });
        self.pods.last().unwrap()
    }

    /// This test leaves the model's script as `assert_done` would not accept (a reply over,
    /// a request on an empty script), on purpose.
    pub fn overdrawn_ok(&self) {
        self.overdrawn_ok
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn a(&self) -> &Pod {
        &self.pods[0]
    }

    pub fn b(&self) -> &Pod {
        &self.pods[1]
    }

    pub fn last(&self) -> &Pod {
        self.pods.last().unwrap()
    }

    pub fn advance(&self, by: Duration) {
        self.clock.advance(by);
    }

    pub async fn events(&self, thread: &ExecutionScope) -> Vec<StoredEvent> {
        self.base.events(thread, 0, None, 100_000).await.unwrap()
    }

    pub async fn event_types(&self, thread: &ExecutionScope) -> Vec<String> {
        self.events(thread)
            .await
            .into_iter()
            .map(|event| event.event_type)
            .collect()
    }

    pub async fn run(&self, run: &RunRef) -> RunRecord {
        self.base.run(run).await.unwrap().expect("the run exists")
    }

    pub async fn runs(&self, thread: &ExecutionScope) -> Vec<RunRecord> {
        self.base.runs(&RunQuery::new(thread)).await.unwrap()
    }

    pub async fn questions(&self, thread: &ExecutionScope) -> Vec<QuestionRecord> {
        self.base
            .questions(&QuestionQuery::new(thread))
            .await
            .unwrap()
    }

    pub async fn question(&self, thread: &ExecutionScope, id: &QuestionId) -> QuestionRecord {
        self.questions(thread)
            .await
            .into_iter()
            .find(|question| &question.question_id == id)
            .expect("the question exists")
    }

    pub async fn calls(&self, thread: &ExecutionScope) -> Vec<ToolCallRecord> {
        self.base
            .tool_calls(&ToolCallQuery::new(thread))
            .await
            .unwrap()
    }

    pub async fn call(&self, thread: &ExecutionScope, id: &ToolCallId) -> ToolCallRecord {
        self.calls(thread)
            .await
            .into_iter()
            .find(|call| &call.tool_call_id == id)
            .expect("the call exists")
    }

    pub async fn messages(&self, thread: &ExecutionScope) -> Vec<stonetread_core::StoredMessage> {
        self.base
            .messages(&stonetread_core::MessageQuery::new(thread))
            .await
            .unwrap()
    }

    /// Waits until the run has this status.
    pub async fn wait_status(&self, run: &RunRef, status: RunStatus) {
        let base = self.base.clone();
        wait_until(&format!("{} to be {status:?}", run.run_id), || {
            let base = base.clone();
            let run = run.clone();
            async move {
                base.run(&run)
                    .await
                    .unwrap()
                    .is_some_and(|record| record.status == status)
            }
        })
        .await;
    }

    /// Waits until the body of the run has ended this many times.
    pub async fn wait_ended(&self, run: &RunRef, times: usize) {
        let log = self.body.log.clone();
        let id = run.run_id.clone();
        wait_until(&format!("the body of {id} to end"), || {
            let log = log.clone();
            let id = id.clone();
            async move { log.ended(&id).len() >= times }
        })
        .await;
    }
}

/// Polls `check` until it is true; fails the test after [`PATIENCE`]. Never a fixed sleep.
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

/// What the engine logs on this thread, while the guard lives, as text. In a current-thread
/// test the engine's tasks run on the test's thread and log to it.
///
/// One subscriber for the whole process writes each line to the sink of the thread that logs
/// it, if that thread has one. A subscriber of one thread's own (`set_default`) misses lines
/// whenever another test of the same process (plain `cargo test`) has met the same log
/// statement first, since tracing caches whether a statement is wanted.
pub fn capture() -> (Arc<std::sync::Mutex<Vec<u8>>>, Captured) {
    install_capture();
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    SINK.with(|sink| *sink.borrow_mut() = Some(log.clone()));
    (log, Captured)
}

/// Installs the one subscriber, once per process. `Harness::start` calls it too, before any
/// engine logs: a log statement first met while the subscriber is being installed is cached as
/// unwanted for the whole process, and a later capture would miss its lines (the takeover
/// probe's finding 4).
pub fn install_capture() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| {
        let subscriber = tracing_subscriber::fmt()
            .with_writer(|| ThreadSink)
            .with_ansi(false)
            .finish();
        // A subscriber another part of the process set first keeps working; this one is not
        // installed then, and the capture sees nothing.
        let _ = tracing::subscriber::set_global_default(subscriber);
    });
}

thread_local! {
    /// Where this thread's log lines go while a capture lives.
    static SINK: std::cell::RefCell<Option<Arc<std::sync::Mutex<Vec<u8>>>>> =
        const { std::cell::RefCell::new(None) };
}

/// Writes a log line to the sink of the thread that logs it; without one, nowhere.
struct ThreadSink;

impl std::io::Write for ThreadSink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        SINK.with(|sink| {
            if let Some(log) = &*sink.borrow() {
                log.lock().unwrap().extend_from_slice(bytes);
            }
        });
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Ends this thread's capture when dropped.
pub struct Captured;

impl Drop for Captured {
    fn drop(&mut self) {
        SINK.with(|sink| *sink.borrow_mut() = None);
    }
}

/// The captured log as text.
pub fn logged(log: &std::sync::Mutex<Vec<u8>>) -> String {
    String::from_utf8(log.lock().unwrap().clone()).unwrap()
}

// ---- data ----

pub fn thread(id: &str) -> ExecutionScope {
    ExecutionScope::from(id)
}

pub fn run_ref(thread: &ExecutionScope, run: &RunId) -> RunRef {
    RunRef {
        scope: thread.clone(),
        run_id: run.clone(),
    }
}

pub fn person(id: &str) -> Author {
    Author::user(id)
}

/// A person's message.
pub fn said(by: &str, text: &str) -> Message {
    Message::user(text).author(person(by))
}

/// Seed the thread with minsu's numbered messages (m1 through mn).
pub async fn thread_of(h: &Harness, thread: &ExecutionScope, n: usize) {
    let messages: Vec<Message> = (1..=n).map(|i| said("minsu", &format!("m{i}"))).collect();
    h.a().engine.append(thread, messages).await.unwrap();
}

/// Run the request on the first engine and wait for its result.
pub async fn ran(h: &Harness, request: RunRequest) -> stonetread_core::RunResult {
    h.a()
        .engine
        .run(request)
        .await
        .unwrap()
        .wait()
        .await
        .unwrap()
}

/// A request for `agent` in `thread`.
pub fn ask(thread: &ExecutionScope, agent: &str) -> RunRequest {
    RunRequest::new(thread, agent)
}

/// A blocking question for a call of the run, with the default rule's requester.
pub fn approval(call: &ToolCallId, requester: Option<&Author>) -> NewQuestion {
    NewQuestion {
        question_id: QuestionId::for_call(call),
        kind: QuestionKind::Approval,
        blocking: true,
        gates_call: true,
        tool_call_id: Some(call.clone()),
        body: QuestionBody {
            message: "May this run?".into(),
            tool: Some("send".into()),
            arguments: Some("{}".into()),
            requested_by: requester.cloned(),
            ..QuestionBody::default()
        },
        expires_in: None,
    }
}

/// A client tool question for a call of the run.
pub fn client_tool(call: &ToolCallId) -> NewQuestion {
    NewQuestion {
        question_id: QuestionId::for_call(call),
        kind: QuestionKind::ClientTool,
        blocking: true,
        gates_call: false,
        tool_call_id: Some(call.clone()),
        body: QuestionBody {
            message: String::new(),
            tool: Some("open".into()),
            ..QuestionBody::default()
        },
        expires_in: None,
    }
}

/// A blocking input question of a call, a gate's (`gates_call`) or a waiting `ask_user`'s.
pub fn input(call: &ToolCallId, gates_call: bool, requester: Option<&Author>) -> NewQuestion {
    NewQuestion {
        question_id: QuestionId::for_call(call),
        kind: QuestionKind::Input,
        blocking: true,
        gates_call,
        tool_call_id: Some(call.clone()),
        body: QuestionBody {
            message: "Which one?".into(),
            requested_by: requester.cloned(),
            ..QuestionBody::default()
        },
        expires_in: None,
    }
}

/// A question that does not wait, the first a call posted.
pub fn posted(call: &ToolCallId, requester: Option<&Author>) -> NewQuestion {
    NewQuestion {
        question_id: QuestionId::posted(call, 1),
        kind: QuestionKind::Input,
        blocking: false,
        gates_call: false,
        tool_call_id: Some(call.clone()),
        body: QuestionBody {
            message: "Anything else?".into(),
            requested_by: requester.cloned(),
            ..QuestionBody::default()
        },
        expires_in: None,
    }
}

/// A finish that leaves these blocking questions.
pub fn ends_on(status: RunStatus, questions: Vec<NewQuestion>) -> Act {
    let mut finish = RunFinish::new(status);
    finish.questions = questions;
    Act::End(finish)
}

/// The payload of every event of this type.
pub fn payloads(events: &[StoredEvent], event_type: &str) -> Vec<Value> {
    events
        .iter()
        .filter(|event| event.event_type == event_type)
        .map(|event| event.payload.clone())
        .collect()
}

// ---- asserts on the log ----

/// Fails, showing what is there, unless there is nothing.
#[track_caller]
pub fn assert_empty<T: std::fmt::Debug>(items: &[T]) {
    assert!(items.is_empty(), "expected nothing, found {items:?}");
}

/// The thread's events are numbered 1, 2, 3.. without a gap (from the first not pruned).
pub fn assert_gapless(events: &[StoredEvent]) {
    for pair in events.windows(2) {
        assert_eq!(pair[1].seq, pair[0].seq + 1, "a gap in the event log");
    }
}

/// `first..=last` event seq of every finished run of the thread.
pub async fn run_ranges(h: &Harness, thread: &ExecutionScope) -> Vec<(RunId, u64, u64)> {
    h.runs(thread)
        .await
        .into_iter()
        .filter_map(|run| Some((run.run_id, run.first_event_seq?, run.last_event_seq?)))
        .collect()
}

/// No event of a wrapping run lies inside a run's range.
pub fn assert_no_wrapping_inside_runs(events: &[StoredEvent], ranges: &[(RunId, u64, u64)]) {
    for event in events.iter().filter(|event| event.run_id.is_none()) {
        for (run, first, last) in ranges {
            assert!(
                !(first..=last).contains(&&event.seq),
                "a wrapping event ({}) lies inside run {run}",
                event.seq
            );
        }
    }
}

/// Every news `CUSTOM` lies inside the range of the run it names.
pub fn assert_news_inside(events: &[StoredEvent], ranges: &[(RunId, u64, u64)]) {
    for event in events
        .iter()
        .filter(|event| event.event_type == "CUSTOM" && event.payload["name"] == "test.news")
    {
        let run = event
            .run_id
            .as_ref()
            .expect("news inside a run carries its id");
        if let Some((_, first, last)) = ranges.iter().find(|(id, ..)| id == run) {
            assert!(
                (first..=last).contains(&&event.seq),
                "news {} lies outside its run {run}",
                event.seq
            );
        }
    }
}

/// An `Answer` approving `call`'s question.
pub fn approve(call: &ToolCallId) -> Answer {
    Answer::approve(QuestionId::for_call(call))
}

pub fn reply(id: &QuestionId, value: Value) -> Answer {
    Answer::reply(id.clone(), value)
}

// ---- the agent loop's requests ----

/// The text of every message of a request after the instructions.
pub fn texts(request: &stonetread_model_provider::scripted::ScriptedRequest) -> Vec<String> {
    request
        .messages()
        .iter()
        .map(|message| message.text().to_owned())
        .collect()
}

/// The framework's mark on each message after the system messages (D25).
pub fn marks(
    request: &stonetread_model_provider::scripted::ScriptedRequest,
) -> Vec<Option<stonetread_core::FrameworkMessage>> {
    request
        .messages()
        .iter()
        .map(stonetread_core::ChatMessage::framework)
        .collect()
}

/// The mark of the one message of the request whose text `found` picks; fails the test when no
/// message does.
pub fn mark_of(
    request: &stonetread_model_provider::scripted::ScriptedRequest,
    found: impl Fn(&str) -> bool,
) -> Option<stonetread_core::FrameworkMessage> {
    request
        .messages()
        .iter()
        .find(|message| found(message.text()))
        .unwrap_or_else(|| panic!("no such message in {:?}", texts(request)))
        .framework()
}

/// The mark of the `Tool` message that answers `call` (D25).
pub fn result_mark(
    request: &stonetread_model_provider::scripted::ScriptedRequest,
    call: &str,
) -> Option<stonetread_core::FrameworkMessage> {
    request
        .messages()
        .iter()
        .find(|message| {
            matches!(message, stonetread_core::ChatMessage::Tool { tool_call_id, .. } if tool_call_id == call)
        })
        .unwrap_or_else(|| panic!("no result for {call}"))
        .framework()
}

/// Whether some message of the request contains `needle`.
pub fn mentions(
    request: &stonetread_model_provider::scripted::ScriptedRequest,
    needle: &str,
) -> bool {
    request
        .messages()
        .iter()
        .any(|message| message.text().contains(needle))
}

/// The `Tool` messages of a request: (call id, content).
pub fn results(
    request: &stonetread_model_provider::scripted::ScriptedRequest,
) -> Vec<(String, String)> {
    request
        .messages()
        .iter()
        .filter_map(|message| match message {
            stonetread_core::ChatMessage::Tool {
                tool_call_id,
                content,
                ..
            } => Some((tool_call_id.clone(), content.clone())),
            _ => None,
        })
        .collect()
}

/// The thread's calls of this tool, in order.
pub async fn calls_named(h: &Harness, thread: &ExecutionScope, name: &str) -> Vec<ToolCallRecord> {
    let mut calls: Vec<ToolCallRecord> = h
        .calls(thread)
        .await
        .into_iter()
        .filter(|call| call.name == name)
        .collect();
    calls.sort_by_key(|call| (call.message_seq, call.ordinal));
    calls
}

/// The interrupts of a result that ended interrupted.
pub fn interrupts(result: &stonetread_core::RunResult) -> Vec<stonetread_core::PendingQuestion> {
    match &result.outcome {
        stonetread_core::Outcome::Interrupted(asks) => asks.clone(),
        other => panic!("not interrupted: {other:?}"),
    }
}

/// The error of a result that ended failed.
pub fn failure(result: &stonetread_core::RunResult) -> stonetread_core::Error {
    match &result.outcome {
        stonetread_core::Outcome::Failed(error) => error.clone(),
        other => panic!("not failed: {other:?}"),
    }
}

/// A model error for scripts.
pub fn model_down() -> stonetread_core::ModelError {
    stonetread_core::ModelError::Transport("the line dropped".into())
}
