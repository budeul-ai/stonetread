//! Test support: the log builder that plays the engine's part against the store by
//! hand, the stand-in for what a screen holds, stream collection, a probing store wrapper, and a
//! tracing capture.
#![allow(dead_code, clippy::missing_panics_doc, clippy::unwrap_used)]

pub mod engines;
pub mod probe;
pub mod scenarios;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use stonetread_agui::{
    EventTailer, Frame, StreamCheck, Subscription, Subscriptions, TailerSettings, Translator,
};
use stonetread_core::{
    Answer, Author, ClockOffset, ClosedQuestions, EventBatch, EventDraft, EventTranslator,
    ExecutionScope, Fence, Message, NewQuestion, NewRun, NewToolCall, PostQuestion, QuestionBody,
    QuestionId, QuestionKind, RunEvent, RunFinish, RunId, RunRecord, RunRef, RunScope,
    RunStartWrite, RunStatus, StartOutcome, StepWrite, Store, StoredMessage, StoredRunRequest,
    ThreadInput, ThreadMoment, ToolCallId, WireOutcome,
};
use stonetread_store::MemoryStore;
use stonetread_store::testing::TestDatabase;

pub use ag_ui;

/// The thread every log is written in.
pub const THREAD: &str = "t-1";

/// A manual tailer and subscriptions on `store`.
pub fn subscriptions(store: &Arc<dyn Store>) -> (EventTailer, Subscriptions) {
    let mut settings = TailerSettings::new(Duration::from_millis(5));
    settings.idle_poll = Duration::from_millis(50);
    settings.manual = true;
    let tailer = EventTailer::start(Arc::clone(store), settings);
    let subscriptions =
        Subscriptions::new(Arc::clone(store), tailer.clone(), Duration::from_millis(5));
    (tailer, subscriptions)
}

/// A fast background tailer (5 ms cycles, 50 ms idle polls) and subscriptions on `store`.
pub fn fast_subscriptions(store: &Arc<dyn Store>) -> (EventTailer, Subscriptions) {
    let mut settings = TailerSettings::new(Duration::from_millis(5));
    settings.idle_poll = Duration::from_millis(50);
    let tailer = EventTailer::start(Arc::clone(store), settings);
    let subscriptions =
        Subscriptions::new(Arc::clone(store), tailer.clone(), Duration::from_millis(5));
    (tailer, subscriptions)
}

/// A run being written by hand: what the engine's writer holds.
#[derive(Debug, Clone)]
pub struct Running {
    pub run: RunRef,
    pub fence: Fence,
    pub author: Author,
}

impl Running {
    pub fn id(&self) -> &RunId {
        &self.run.run_id
    }
}

/// Which store a test runs on.
#[derive(Debug, Clone, Copy)]
pub enum Backend {
    Memory,
    Mysql,
}

impl Backend {
    /// A log on a fresh store of this kind: a new `MemoryStore`, or a new MySQL database from
    /// `STONETREAD_TEST_MYSQL_URL` (`stonetread_store::testing`), dropped when the last clone of
    /// the log goes.
    pub async fn log(self) -> Log {
        match self {
            Self::Memory => Log::new(),
            Self::Mysql => Log::mysql()
                .await
                .expect("the MySQL variant runs only with a server"),
        }
    }
}

/// Whether the MySQL variants run: with `STONETREAD_TEST_MYSQL_URL` set. Without it the shared
/// harness's rule applies: skipped with a note printed once, or a failure when
/// `STONETREAD_REQUIRE_MYSQL` is set.
pub async fn mysql_runs() -> bool {
    if std::env::var_os("STONETREAD_TEST_MYSQL_URL").is_some() {
        return true;
    }
    // Without the URL this makes no database: it says why and returns `None`.
    TestDatabase::create("st_agui").await.is_some()
}

/// Runs each named test, `async fn name(backend: Backend)`, on `MemoryStore` and on MySQL:
/// `name::memory` and `name::mysql` (skipped, with a printed note, without a server).
#[macro_export]
macro_rules! on_both_stores {
    ($($name:ident),* $(,)?) => {
        $(
            mod $name {
                #[tokio::test]
                async fn memory() {
                    super::$name(super::support::Backend::Memory).await;
                }

                #[tokio::test]
                #[cfg_attr(not(stonetread_test_mysql), ignore = "requires STONETREAD_TEST_MYSQL_URL")]
                async fn mysql() {
                    if super::support::mysql_runs().await {
                        super::$name(super::support::Backend::Mysql).await;
                    }
                }
            }
        )*
    };
}

/// Writes a thread's log through the store's own write methods, with this crate's `Translator`
/// as the plans, the way the engine does.
#[derive(Clone)]
pub struct Log {
    pub store: Arc<dyn Store>,
    /// A second handle on the same store, as a second process has: a clone of the
    /// `MemoryStore`, or a second pool on the MySQL database.
    pub second: Arc<dyn Store>,
    pub thread: ExecutionScope,
    pub clock: ClockOffset,
    translator: Translator,
    /// The MySQL database, dropped with the last clone.
    database: Option<Arc<TestDatabase>>,
}

impl Default for Log {
    fn default() -> Self {
        Self::new()
    }
}

impl Log {
    pub fn new() -> Self {
        let clock = ClockOffset::new();
        let memory = MemoryStore::with_clock(clock.clone());
        Self {
            store: Arc::new(memory.clone()),
            second: Arc::new(memory),
            thread: ExecutionScope::from(THREAD),
            clock,
            translator: Translator::new(),
            database: None,
        }
    }

    /// A log on a fresh MySQL database (`stonetread_store::testing`), or `None` without a
    /// server; `second` is a store on a pool of its own.
    pub async fn mysql() -> Option<Self> {
        let clock = ClockOffset::new();
        let database = TestDatabase::create_with_clock("st_agui", clock.clone()).await?;
        let second = database.second_store().await;
        Some(Self {
            store: Arc::new(database.store()),
            second: Arc::new(second),
            thread: ExecutionScope::from(THREAD),
            clock,
            translator: Translator::new(),
            database: Some(Arc::new(database)),
        })
    }

    /// Another thread of the same store.
    pub fn thread(&self, scope: &str) -> Self {
        Self {
            thread: ExecutionScope::from(scope),
            ..self.clone()
        }
    }

    /// The same log on another store handle (a probing wrapper of this one).
    pub fn on(&self, store: Arc<dyn Store>) -> Self {
        Self {
            store,
            ..self.clone()
        }
    }

    fn news(&self) -> impl Fn(&ThreadMoment) -> Vec<EventDraft> + Send + Sync + use<> {
        let translator = self.translator;
        move |moment: &ThreadMoment| translator.news(moment)
    }

    /// A person's message outside any run's request (`record_input` with a message).
    pub async fn person(&self, id: &str, text: &str, by: &str) -> StoredMessage {
        self.person_message(Message::user(text).id(id).author(by), by)
            .await
    }

    pub async fn person_message(&self, mut message: Message, by: &str) -> StoredMessage {
        // The engine signs a person's message with who sent it.
        if message.author.is_none() {
            message.author = Some(Author::new(by));
        }
        let input = ThreadInput::new(&self.thread)
            .by(Author::new(by))
            .messages([message]);
        let plan = self.news();
        let outcome = self.store.record_input(input, &plan).await.unwrap();
        outcome
            .messages
            .into_iter()
            .chain(outcome.answer_messages)
            .next()
            .expect("the message was stored")
    }

    /// Answers through `record_input`, as `receive` with `resume` does.
    pub async fn answer(&self, answers: Vec<Answer>, by: &str) -> stonetread_core::InputOutcome {
        let input = ThreadInput::new(&self.thread)
            .by(Author::new(by))
            .answers(answers)
            .closed(ClosedQuestions::Skip);
        let plan = self.news();
        self.store.record_input(input, &plan).await.unwrap()
    }

    /// Anything `receive` stores, as one `record_input`.
    pub async fn input(&self, mut input: ThreadInput) -> stonetread_core::InputOutcome {
        input.scope = self.thread.clone();
        input.closed = ClosedQuestions::Skip;
        let plan = self.news();
        self.store.record_input(input, &plan).await.unwrap()
    }

    /// A stop of every run of the thread (`cancel(Thread)`).
    pub async fn cancel_thread(&self) -> stonetread_core::CancelOutcome {
        let plan = self.news();
        self.store
            .cancel(
                stonetread_core::CancelTarget::Thread(self.thread.clone()),
                Duration::from_secs(60),
                &plan,
            )
            .await
            .unwrap()
    }

    /// Moves the clock past every question's expiry and expires `question`.
    pub async fn expire(&self, question: &str) {
        self.clock.advance(Duration::from_secs(3600));
        let plan = self.news();
        let expired = self
            .store
            .expire_question(
                &self.thread,
                &QuestionId::from(question),
                Duration::from_secs(60),
                &plan,
            )
            .await
            .unwrap();
        assert!(expired.is_some(), "question {question} did not expire");
    }

    /// Deletes the thread (`delete_thread`).
    pub async fn delete(&self) {
        let plan = self.news();
        self.store.delete_thread(&self.thread, &plan).await.unwrap();
    }

    /// Prunes every event older than `older_than`, without moving the clock.
    pub async fn prune_older_than(&self, older_than: Duration) -> u64 {
        self.store
            .prune_events(&self.thread, older_than, 100_000)
            .await
            .unwrap()
            .pruned_through
    }

    /// Asks for a run of `agent` (`request_run`), optionally with a person's message.
    pub async fn request(
        &self,
        run_id: &str,
        agent: &str,
        message: Option<(&str, &str)>,
    ) -> RunRecord {
        let by = Author::new("user:1");
        let messages =
            message.map_or_default(|(id, text)| vec![Message::user(text).id(id).author(&by)]);
        let plan = self.news();
        let request = NewRun {
            scope: self.thread.clone(),
            run_id: RunId::from(run_id),
            run_id_given: true,
            agent: agent.into(),
            requested_by: Some(by),
            messages,
            request: StoredRunRequest::default(),
            starts_after: None,
        };
        self.store.request_run(request, &plan).await.unwrap().run
    }

    /// Starts a queued run: `start_run` with its `RUN_STARTED`.
    pub async fn start_queued(&self, run_id: &str, agent: &str) -> Running {
        let author = Author::new(agent).name(display_name(agent));
        let run = RunRef::new(self.thread.clone(), RunId::from(run_id));
        let scope = RunScope {
            scope: &run.scope,
            run_id: &run.run_id,
            author: &author,
        };
        let run_started = self
            .translator
            .run_event(&scope, &RunEvent::RunStarted { continues: None });
        let start = RunStartWrite {
            lease_owner: "test-pod".into(),
            lease_duration: Duration::from_secs(3600),
            run_started,
        };
        match self.store.start_run(&run, start).await.unwrap() {
            StartOutcome::Started(record) => Running {
                run,
                fence: record.fence(),
                author,
            },
            StartOutcome::NotStartable(why) => panic!("run {run_id} did not start: {why:?}"),
        }
    }

    /// Asks for a run and starts it.
    pub async fn start(&self, run_id: &str, agent: &str) -> Running {
        self.request(run_id, agent, None).await;
        self.start_queued(run_id, agent).await
    }

    pub fn drafts(&self, run: &Running, events: &[RunEvent]) -> Vec<EventDraft> {
        let scope = RunScope {
            scope: &run.run.scope,
            run_id: &run.run.run_id,
            author: &run.author,
        };
        events
            .iter()
            .flat_map(|event| self.translator.run_event(&scope, event))
            .collect()
    }

    /// One write cycle of the run (`flush_events`).
    pub async fn emit(&self, run: &mut Running, events: &[RunEvent]) {
        let drafts = self.drafts(run, events);
        self.emit_drafts(run, drafts).await;
    }

    /// One write cycle of drafts written as they are (a payload no translator makes).
    pub async fn emit_drafts(&self, run: &mut Running, drafts: Vec<EventDraft>) {
        // A batch with no events is refused (core W6): the engine skips the call.
        if drafts.is_empty() {
            return;
        }
        let batch = EventBatch {
            run: run.run.clone(),
            fence: run.fence,
            events: drafts,
        };
        let result = self.store.flush_events(vec![batch]).await.unwrap();
        assert!(result[0].is_applied(), "{result:?}");
        run.fence = run.fence.next();
    }

    /// The step write (`write_step`): the step's messages and calls with its last events.
    pub async fn step(
        &self,
        run: &mut Running,
        messages: Vec<Message>,
        calls: Vec<NewToolCall>,
        events: &[RunEvent],
    ) {
        let messages = messages
            .into_iter()
            .map(|message| message.author(&run.author))
            .collect();
        let step = StepWrite {
            messages,
            tool_calls: calls,
            events: self.drafts(run, events),
            model_call: None,
        };
        let result = self
            .store
            .write_step(&run.run, run.fence, step)
            .await
            .unwrap();
        assert!(result.is_applied(), "{result:?}");
        run.fence = run.fence.next();
    }

    /// A tool's result (`update_tool_calls`) with its events.
    pub async fn result(&self, run: &mut Running, call: &str, message: &str, content: &str) {
        let update = stonetread_core::ToolCallUpdate {
            tool_call_id: ToolCallId::from(call),
            expect: vec![
                stonetread_core::ToolCallStatus::Pending,
                stonetread_core::ToolCallStatus::Running,
                stonetread_core::ToolCallStatus::Approved,
            ],
            status: stonetread_core::ToolCallStatus::Succeeded,
            account: None,
            error: None,
            result: Some(Message::tool(call, content).id(message).author(&run.author)),
            allowed_by: None,
        };
        let events = self.drafts(
            run,
            &[RunEvent::ToolResult {
                message: message.into(),
                call: call.into(),
                content: content.into(),
                allowed_by: None,
                approved_by: None,
            }],
        );
        let result = self
            .store
            .update_tool_calls(&run.run, run.fence, vec![update], events)
            .await
            .unwrap();
        assert!(result.is_applied(), "{result:?}");
        run.fence = run.fence.next();
    }

    /// A question that does not wait, with its card (`post_question`).
    pub async fn post_card(
        &self,
        run: &mut Running,
        question: &str,
        message: &str,
        choices: &[&str],
    ) {
        let question_id = QuestionId::from(question);
        let body = QuestionBody {
            message: message.into(),
            choices: choices.iter().map(|choice| (*choice).to_owned()).collect(),
            requested_by: Some(Author::new("user:1").name("민수")),
            ..QuestionBody::default()
        };
        let new = NewQuestion {
            question_id: question_id.clone(),
            kind: QuestionKind::Input,
            blocking: false,
            gates_call: false,
            tool_call_id: None,
            body: body.clone(),
            expires_in: Some(Duration::from_secs(600)),
        };
        let content = json!({ "question_id": question })
            .as_object()
            .unwrap()
            .clone();
        let card = Message::activity("stonetread.question", content)
            .id(format!("card-{question}"))
            .author(Author::new(run.author.id()));
        // The card's event is made from the question as the store will hold it.
        let pending = stonetread_core::PendingQuestion {
            id: question_id,
            kind: QuestionKind::Input,
            blocking: false,
            gates_call: false,
            agent: run.author.id().into(),
            run_id: run.run.run_id.clone(),
            requested_by: body.requested_by.clone(),
            message: body.message.clone(),
            choices: body.choices.clone(),
            response_schema: None,
            tool: None,
            arguments: None,
            tool_call_id: None,
            toolset: None,
            account: None,
            account_owner: None,
            remember: None,
            expires_at: None,
            subagent: None,
        };
        let events = self.drafts(
            run,
            &[RunEvent::QuestionCard {
                question: Box::new(pending),
                status: stonetread_core::QuestionStatus::Pending,
            }],
        );
        let post = PostQuestion {
            question: new,
            card,
            result: None,
            events,
        };
        let result = self
            .store
            .post_question(&run.run, run.fence, post)
            .await
            .unwrap();
        assert!(result.is_applied(), "{result:?}");
        run.fence = run.fence.next();
    }

    /// Finishes the run with the same terminal event as the engine. The event carries open
    /// interrupts if any remain, or the run outcome otherwise.
    pub async fn finish(
        &self,
        run: Running,
        status: RunStatus,
        questions: Vec<NewQuestion>,
    ) -> Vec<EventDraft> {
        self.finish_with(run, status, questions, |finish| finish)
            .await
    }

    pub async fn finish_with(
        &self,
        run: Running,
        status: RunStatus,
        questions: Vec<NewQuestion>,
        more: impl FnOnce(RunFinish) -> RunFinish,
    ) -> Vec<EventDraft> {
        let translator = self.translator;
        let thread = run.run.scope.clone();
        let run_id = run.run.run_id.clone();
        let author = run.author.clone();
        let written = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&written);
        let plan = move |moment: &ThreadMoment| {
            let scope = RunScope {
                scope: &thread,
                run_id: &run_id,
                author: &author,
            };
            let event = match status {
                RunStatus::Failed => RunEvent::RunFailed {
                    code: stonetread_core::ErrorCode::TooManySteps,
                    message: "the run took too many steps".into(),
                },
                _ if !moment.open_interrupts.is_empty() => RunEvent::RunFinished {
                    outcome: WireOutcome::Interrupt {
                        interrupts: moment.open_interrupts.clone(),
                    },
                },
                RunStatus::Cancelled => RunEvent::RunFinished {
                    outcome: WireOutcome::Cancelled,
                },
                _ => RunEvent::RunFinished {
                    outcome: WireOutcome::Success,
                },
            };
            let drafts = translator.run_event(&scope, &event);
            kept.lock().unwrap().extend(drafts.clone());
            drafts
        };
        let mut finish = RunFinish::new(status);
        finish.questions = questions;
        if status == RunStatus::Failed {
            finish.error = Some(stonetread_core::Error::new(
                stonetread_core::ErrorCode::TooManySteps,
                "the run took too many steps",
            ));
        }
        let finish = more(finish);
        let result = self
            .store
            .finish_run(&run.run, run.fence, finish, &plan)
            .await
            .unwrap();
        assert!(result.is_applied(), "{result:?}");
        written.lock().unwrap().clone()
    }

    /// Moves the store's clock 25 hours and prunes every event older than 24 hours.
    pub async fn prune(&self) -> u64 {
        self.clock.advance(Duration::from_hours(25));
        let outcome = self
            .store
            .prune_events(&self.thread, Duration::from_hours(24), 100_000)
            .await
            .unwrap();
        outcome.pruned_through
    }

    /// Every stored event of the thread, decoded.
    pub async fn log(&self) -> Vec<(u64, ag_ui::Event)> {
        self.store
            .events(&self.thread, 0, None, 100_000)
            .await
            .unwrap()
            .into_iter()
            .map(|event| (event.seq, serde_json::from_value(event.payload).unwrap()))
            .collect()
    }

    /// The thread's last event sequence number.
    pub async fn head(&self) -> u64 {
        self.store
            .thread(&self.thread)
            .await
            .unwrap()
            .map_or(0, |thread| thread.last_event_seq)
    }

    /// The thread's visible messages as AG-UI messages (what a seeded check starts from).
    pub async fn conversation(&self) -> Vec<ag_ui::Message> {
        let snapshot = stonetread_agui::snapshot(self.store.as_ref(), &self.thread)
            .await
            .unwrap();
        let json = serde_json::to_value(&snapshot).unwrap();
        serde_json::from_value(json["messages"].clone()).unwrap()
    }
}

/// An agent's display name in these tests: its key, capitalized.
pub fn display_name(agent: &str) -> String {
    let mut chars = agent.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// A blocking approval of a call (what a gate's approval stores).
pub fn approval(call: &str, tool: &str) -> NewQuestion {
    NewQuestion {
        question_id: QuestionId::from(call),
        kind: QuestionKind::Approval,
        blocking: true,
        gates_call: true,
        tool_call_id: Some(ToolCallId::from(call)),
        body: QuestionBody {
            message: format!("{tool}?"),
            tool: Some(tool.into()),
            arguments: Some("{}".into()),
            requested_by: Some(Author::new("user:1").name("민수")),
            ..QuestionBody::default()
        },
        expires_in: None,
    }
}

/// An assistant message with one call to `name`.
pub fn calling(
    id: &str,
    text: &str,
    call: &str,
    name: &str,
    arguments: &str,
    runs_on: stonetread_core::RunsOn,
) -> (Message, NewToolCall) {
    let mut message = Message::assistant(text).id(id);
    message.tool_calls =
        vec![stonetread_core::ToolCall::new(call, name, arguments).runs_on(runs_on)];
    let new = NewToolCall {
        tool_call_id: call.into(),
        name: name.into(),
        arguments: arguments.into(),
        runs_on,
    };
    (message, new)
}

// ---- the events of a run, as the engine emits them ----

pub fn text(id: &str, deltas: &[&str]) -> Vec<RunEvent> {
    let mut events = vec![RunEvent::TextStarted { message: id.into() }];
    events.extend(deltas.iter().map(|delta| RunEvent::TextDelta {
        message: id.into(),
        delta: (*delta).into(),
    }));
    events.push(RunEvent::TextFinished {
        message: id.into(),
        incomplete: false,
    });
    events
}

pub fn reasoning(id: &str, deltas: &[&str]) -> Vec<RunEvent> {
    let mut events = vec![RunEvent::ReasoningStarted { message: id.into() }];
    events.extend(deltas.iter().map(|delta| RunEvent::ReasoningDelta {
        message: id.into(),
        delta: (*delta).into(),
    }));
    events.push(RunEvent::ReasoningFinished {
        message: id.into(),
        incomplete: false,
    });
    events
}

pub fn call(id: &str, name: &str, parent: &str, args: &[&str]) -> Vec<RunEvent> {
    let mut events = vec![RunEvent::ToolCallStarted {
        call: id.into(),
        name: name.into(),
        parent: Some(parent.into()),
    }];
    events.extend(args.iter().map(|delta| RunEvent::ToolCallArgs {
        call: id.into(),
        delta: (*delta).into(),
    }));
    events.push(RunEvent::ToolCallFinished { call: id.into() });
    events
}

// ---- reading streams ----

/// What a screen that watched the thread from its first event holds: the whole log.
pub async fn watched(log: &Log) -> Vec<Frame> {
    let (_tailer, subscriptions) = subscriptions(&log.store);
    let mut subscription = subscriptions
        .subscribe(&log.thread, stonetread_core::Subscribe::beginning())
        .await
        .unwrap();
    until(&mut subscription, log.head().await).await
}

/// The events written after `seq`, as JSON.
pub async fn written_after(log: &Log, seq: u64) -> Vec<Value> {
    log.store
        .events(&log.thread, seq, None, 1_000)
        .await
        .unwrap()
        .into_iter()
        .map(|event| event.payload)
        .collect()
}

/// Frames until one carries `seq` (a catch-up's last frame, or a stored event), 5 s at most.
pub async fn until(subscription: &mut Subscription, seq: u64) -> Vec<Frame> {
    let mut frames = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let next = tokio::time::timeout_at(deadline, subscription.next())
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "no frame with seq {seq} within 5 s; got {:?}",
                    types(&frames)
                )
            });
        let frame = next
            .unwrap_or_else(|| {
                panic!(
                    "the subscription ended before seq {seq}; got {:?}",
                    types(&frames)
                )
            })
            .unwrap();
        let done = frame.seq == Some(seq);
        frames.push(frame);
        if done {
            return frames;
        }
    }
}

/// What comes within 100 ms, and whether the subscription ended.
pub async fn quiet(subscription: &mut Subscription) -> (Vec<Frame>, bool) {
    let mut frames = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_millis(100), subscription.next()).await {
            Ok(Some(frame)) => frames.push(frame.unwrap()),
            Ok(None) => return (frames, true),
            Err(_elapsed) => return (frames, false),
        }
    }
}

/// Every frame until the subscription ends, 5 s at most.
pub async fn to_end(subscription: &mut Subscription) -> Vec<Frame> {
    let mut frames = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        match tokio::time::timeout_at(deadline, subscription.next()).await {
            Ok(Some(frame)) => frames.push(frame.unwrap()),
            Ok(None) => return frames,
            Err(elapsed) => panic!(
                "the subscription did not end within 5 s ({elapsed}); got {:?}",
                types(&frames)
            ),
        }
    }
}

pub fn events(frames: &[Frame]) -> Vec<ag_ui::Event> {
    frames
        .iter()
        .map(|frame| frame.known_event().clone())
        .collect()
}

pub fn types(frames: &[Frame]) -> Vec<&'static str> {
    frames
        .iter()
        .map(|frame| frame.known_event().event_type().as_str())
        .collect()
}

pub fn event_types(events: &[ag_ui::Event]) -> Vec<&'static str> {
    events
        .iter()
        .map(|event| event.event_type().as_str())
        .collect()
}

/// A whole stream through `StreamCheck`, seeded with `history`.
pub fn check(history: &[ag_ui::Message], events: &[ag_ui::Event], open_ok: bool) {
    let mut check = StreamCheck::new(history);
    for event in events {
        check
            .observe(event)
            .unwrap_or_else(|error| panic!("{error}\nstream: {:?}", event_types(events)));
    }
    check.finish(open_ok).unwrap();
    if let Ok(applier) = apply(history, events) {
        export(history, events, &applier);
    }
}

/// What a screen holds after these events: the library's client
/// `Applier`, seeded with `before`, adding `CUSTOM stonetread.message` as the web's agent class
/// does (output.md "웹이 할 일" 7).
pub fn client(before: &[ag_ui::Message], events: &[ag_ui::Event]) -> ag_ui::client::Applier {
    let applier = apply(before, events).unwrap_or_else(|error| panic!("{error}"));
    export(before, events, &applier);
    applier
}

/// `client(..)`'s fold, refusing instead of panicking.
fn apply(
    before: &[ag_ui::Message],
    events: &[ag_ui::Event],
) -> Result<ag_ui::client::Applier, String> {
    let mut applier = ag_ui::client::Applier::new().with_messages(before.to_vec());
    for event in events {
        // The TypeScript client adds the echoed messages it does not hold; the Rust `Applier`
        // reads the echo for ownership only (ag-ui progress.rs, `Prelude::echo_input`).
        if let ag_ui::Event::RunStarted(started) = event
            && let Some(input) = &started.input
        {
            for message in &input.messages {
                if applier.message(message.id()).is_none() {
                    applier.push_message(message.clone());
                }
            }
        }
        if let ag_ui::Event::Custom(custom) = event
            && custom.name == "stonetread.message"
        {
            let message: ag_ui::Message =
                serde_json::from_value(custom.value.clone()).map_err(|error| error.to_string())?;
            if applier.message(message.id()).is_none() {
                applier.push_message(message);
            }
            continue;
        }
        applier
            .apply(event)
            .map_err(|error| format!("{event:?}: {error}"))?;
    }
    Ok(applier)
}

/// With `STONETREAD_EXPORT_STREAMS` naming a directory, a stream that a
/// test of group A, B or F (or rv20 to rv39, the closings among them) gives to `client(..)` is
/// written there as a case of
/// `tests/js/rust-replay.mjs`: the messages the screen held before, the events,
/// and what the Rust client held after them (the messages' digest, the state, and the
/// interrupts of the stream's last `RUN_FINISHED`, which the TypeScript client keeps).
fn export(before: &[ag_ui::Message], events: &[ag_ui::Event], held: &ag_ui::client::Applier) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static CASES: AtomicUsize = AtomicUsize::new(0);
    let Some(dir) = std::env::var_os("STONETREAD_EXPORT_STREAMS") else {
        return;
    };
    let test = std::thread::current()
        .name()
        .unwrap_or("unnamed")
        .to_owned();
    let group = test.as_bytes();
    let group_abf = group.len() > 1 && b"abf".contains(&group[0]) && group[1].is_ascii_digit();
    // Group R's tests of what a client gets at a close (rv28 to rv37).
    let closing = test.starts_with("rv2") || test.starts_with("rv3");
    if !(group_abf || closing) {
        return;
    }
    let interrupts: Vec<String> = events
        .iter()
        .rev()
        .find(|event| matches!(event, ag_ui::Event::RunFinished(_)))
        .map_or_else(Vec::new, |finished| {
            json(finished)["outcome"]["interrupts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|interrupt| interrupt["id"].as_str().map(str::to_owned))
                .collect()
        });
    let case = json!({
        "test": test,
        "initialMessages": before,
        "steps": [events],
        "expected": {
            "messages": digest(held.messages()),
            "state": held.state(),
            "interrupts": interrupts,
        },
    });
    let n = CASES.fetch_add(1, Ordering::SeqCst);
    let name = format!(
        "{}-{}-{n}.json",
        test.replace("::", "-"),
        std::process::id()
    );
    let path = std::path::Path::new(&dir).join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(path, serde_json::to_vec_pretty(&case).unwrap()).unwrap();
}

/// What a message shows, by id: role and text, tool call arguments and activity content
/// included. What two clients hold is compared with this.
pub fn digest(messages: &[ag_ui::Message]) -> BTreeMap<String, String> {
    use ag_ui::Message as M;
    messages
        .iter()
        .map(|message| {
            let shown = match message {
                M::Assistant(a) => {
                    let calls: Vec<String> = a
                        .tool_calls
                        .iter()
                        .flatten()
                        .map(|c| format!("{}({})", c.id.as_str(), c.function.arguments))
                        .collect();
                    format!(
                        "assistant:{}|{}",
                        a.content.clone().unwrap_or_default(),
                        calls.join(",")
                    )
                }
                M::User(u) => format!("user:{}", u.content.to_text()),
                M::Tool(t) => format!("tool:{}", t.content.to_text()),
                M::Reasoning(r) => format!("reasoning:{}", r.content),
                M::Activity(a) => format!("activity:{}", Value::Object(a.content.clone())),
                other => format!("{:?}", other.role()),
            };
            (message.id().as_str().to_owned(), shown)
        })
        .collect()
}

pub fn object(value: Value) -> stonetread_core::JsonObject {
    let Value::Object(object) = value else {
        panic!("expected a JSON object")
    };
    object
}

/// The JSON of an event.
pub fn json(event: &ag_ui::Event) -> Value {
    serde_json::to_value(event).unwrap()
}

// ---- capturing tracing events ----

/// Every tracing event at `ERROR` while the guard lives, as "message field=value ..." lines.
pub struct Captured {
    lines: Arc<Mutex<Vec<String>>>,
    _guard: tracing::subscriber::DefaultGuard,
}

impl Captured {
    pub fn errors(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }
}

pub fn capture_errors() -> Captured {
    capture_at(tracing::Level::ERROR)
}

/// Every tracing event at exactly `level` while the guard lives.
pub fn capture_at(level: tracing::Level) -> Captured {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let subscriber = Capture {
        lines: Arc::clone(&lines),
        level,
    };
    Captured {
        lines,
        _guard: tracing::subscriber::set_default(subscriber),
    }
}

struct Capture {
    lines: Arc<Mutex<Vec<String>>>,
    level: tracing::Level,
}

struct Fields(String);

impl tracing::field::Visit for Fields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write as _;
        let _ = write!(self.0, " {}={value:?}", field.name());
    }
}

impl tracing::Subscriber for Capture {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() == self.level {
            let mut fields = Fields(String::new());
            event.record(&mut fields);
            self.lines.lock().unwrap().push(fields.0);
        }
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}
