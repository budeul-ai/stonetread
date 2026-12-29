//! Builders for test data, and the plans the suite hands to the store. Plain functions over
//! `dyn Store`: nothing here knows which store it runs on.

use std::sync::Mutex;
use std::time::Duration;

use serde_json::json;
use stonetread_core::{
    AgentKey, AgentSnapshot, Answer, Author, ClosedQuestions, ContextPolicy, EventBatch,
    EventDraft, EventRange, ExecutionScope, Fence, Fenced, Message, MessageQuery, ModelCallPurpose,
    ModelCallStart, ModelParams, NewQuestion, NewRun, NewToolCall, OutputSpeed, PostQuestion,
    PostedQuestion, Prepared, QuestionBody, QuestionId, QuestionKind, QuestionQuery,
    QuestionRecord, RememberOffer, RunFinish, RunFinished, RunPreparation, RunRecord, RunRef,
    RunStartWrite, RunStatus, RunsOn, StartOutcome, StepInput, StepStart, StepWrite, StepWritten,
    Store, StoredEvent, StoredMessage, StoredRunRequest, SubagentPark, SubagentResult, ThreadInput,
    ThreadMoment, ToolCallQuery, ToolCallRecord, ToolCallStart, ToolCallStarted, ToolCallStatus,
    ToolCallUpdate,
};

use super::Harness;

/// How long a lease lasts in the suite.
pub const LEASE: Duration = Duration::from_secs(15);
/// The client tool clock in the suite.
pub const CLIENT_TOOL_TIMEOUT: Duration = Duration::from_secs(300);
/// How long the finishing process keeps its observer rows to itself.
pub const OBSERVER_HOLD: Duration = Duration::from_secs(30);
/// The first process.
pub const POD_1: &str = "pod-1";
/// The second process.
pub const POD_2: &str = "pod-2";
/// The agent most tests use.
pub const AGENT: &str = "assistant";
/// A second agent.
pub const OTHER_AGENT: &str = "researcher";
/// The person most runs are asked for by.
pub const KIM: &str = "user:kim";
/// A second person.
pub const LEE: &str = "user:lee";

/// A thread id.
pub fn thread(id: &str) -> ExecutionScope {
    ExecutionScope::from(id)
}

/// A run, by thread and run id.
pub fn run_ref(thread: &str, run: &str) -> RunRef {
    RunRef::new(thread, run)
}

/// A request for a run with an application run id and no messages.
pub fn new_run(thread: &str, run: &str, agent: &str, requester: Option<&str>) -> NewRun {
    NewRun {
        scope: thread.into(),
        run_id: run.into(),
        run_id_given: true,
        agent: agent.into(),
        requested_by: requester.map(Author::new),
        messages: Vec::new(),
        request: StoredRunRequest::default(),
        starts_after: None,
    }
}

/// A person's message with this id.
pub fn said(id: &str, text: &str) -> Message {
    Message::user(text).id(id)
}

/// A recognisable event of this type.
pub fn draft(event_type: &str) -> EventDraft {
    EventDraft::new(event_type, json!({ "type": event_type }))
}

/// What `start_run` writes for `lease_owner`.
pub fn start_by(lease_owner: &str) -> RunStartWrite {
    RunStartWrite {
        lease_owner: lease_owner.into(),
        lease_duration: LEASE,
        run_started: vec![draft("RUN_STARTED")],
    }
}

/// A plan that writes nothing.
pub fn quiet(_: &ThreadMoment) -> Vec<EventDraft> {
    Vec::new()
}

/// Records every moment a plan is called with, and answers the way the output part would
/// (output.md "run이 아닌 소식"): a `CUSTOM` event inside the run in progress, or a wrapping
/// run when there is none. As a terminal plan it returns `RUN_FINISHED`.
#[derive(Default)]
pub struct Recorder {
    moments: Mutex<Vec<ThreadMoment>>,
}

impl Recorder {
    /// The moments, in the order the plan was called.
    pub fn moments(&self) -> Vec<ThreadMoment> {
        self.moments.lock().unwrap().clone()
    }

    /// The only moment. Fails the test if the plan was not called exactly once.
    pub fn moment(&self) -> ThreadMoment {
        let moments = self.moments();
        assert_eq!(
            moments.len(),
            1,
            "the plan was called {} times",
            moments.len()
        );
        moments.into_iter().next().unwrap()
    }

    /// A plan for news.
    pub fn news(&self) -> impl Fn(&ThreadMoment) -> Vec<EventDraft> + Send + Sync + '_ {
        move |moment| {
            self.moments.lock().unwrap().push(moment.clone());
            if moment.running_run.is_some() {
                vec![draft("CUSTOM")]
            } else {
                vec![draft("RUN_STARTED"), draft("RUN_FINISHED")]
            }
        }
    }

    /// A plan for `finish_run`.
    pub fn terminal(&self) -> impl Fn(&ThreadMoment) -> Vec<EventDraft> + Send + Sync + '_ {
        move |moment| {
            self.moments.lock().unwrap().push(moment.clone());
            vec![draft("RUN_FINISHED")]
        }
    }
}

/// The plan `finish_run` gets when a test does not look at it.
pub fn run_finished(_: &ThreadMoment) -> Vec<EventDraft> {
    vec![draft("RUN_FINISHED")]
}

/// What the writer of a running run holds, and the writes it makes. Each write must be applied
/// and moves the fence on.
pub struct Writer {
    /// The run.
    pub run: RunRef,
    /// What the writer holds now.
    pub fence: Fence,
}

fn applied<T>(written: Fenced<T>, what: &str) -> T {
    match written {
        Fenced::Applied(value) => value,
        Fenced::AlreadyApplied => panic!("{what}: already applied"),
        Fenced::Lost => panic!("{what}: lost"),
        Fenced::OutOfStep => panic!("{what}: out of step"),
    }
}

impl Writer {
    /// The writer of a run it just started or took over.
    pub fn of(record: &RunRecord) -> Self {
        Self {
            run: record.run_ref(),
            fence: record.fence(),
        }
    }

    /// One batch of events.
    pub async fn flush(&mut self, store: &dyn Store, events: Vec<EventDraft>) -> EventRange {
        let batch = EventBatch {
            run: self.run.clone(),
            fence: self.fence,
            events,
        };
        let mut results = store.flush_events(vec![batch]).await.unwrap();
        assert_eq!(results.len(), 1);
        let range = applied(results.remove(0), "flush_events");
        self.fence = self.fence.next();
        range
    }

    /// `prepare_run` with these hidden messages.
    pub async fn prepare(&mut self, store: &dyn Store, hidden: Vec<Message>) -> Prepared {
        let preparation = RunPreparation {
            model: "qwen3.7-plus".into(),
            agent_snapshot: snapshot(AGENT),
            hidden_messages: hidden,
        };
        let written = store.prepare_run(&self.run, self.fence, preparation).await;
        self.fence = self.fence.next();
        applied(written.unwrap(), "prepare_run")
    }

    /// `begin_step` for step `step`.
    pub async fn begin_step(
        &mut self,
        store: &dyn Store,
        step: u32,
        merge_queued: bool,
    ) -> StepInput {
        let start = StepStart {
            merge_queued,
            model_call: model_call(step),
        };
        let written = store.begin_step(&self.run, self.fence, start).await;
        self.fence = self.fence.next();
        applied(written.unwrap(), "begin_step")
    }

    /// `write_step`.
    pub async fn write_step(&mut self, store: &dyn Store, step: StepWrite) -> StepWritten {
        let written = store.write_step(&self.run, self.fence, step).await;
        self.fence = self.fence.next();
        applied(written.unwrap(), "write_step")
    }

    /// A step whose assistant message `message` makes these server calls.
    pub async fn call(&mut self, store: &dyn Store, message: &str, calls: &[&str]) -> StepWritten {
        self.write_step(store, step_with_calls(message, calls, RunsOn::Server))
            .await
    }

    /// `start_tool_calls`.
    pub async fn start_calls(
        &mut self,
        store: &dyn Store,
        calls: Vec<ToolCallStart>,
    ) -> Vec<ToolCallStarted> {
        let written = store.start_tool_calls(&self.run, self.fence, calls).await;
        self.fence = self.fence.next();
        applied(written.unwrap(), "start_tool_calls")
    }

    /// `update_tool_calls` without events.
    pub async fn update_calls(
        &mut self,
        store: &dyn Store,
        updates: Vec<ToolCallUpdate>,
    ) -> Vec<bool> {
        let written = store
            .update_tool_calls(&self.run, self.fence, updates, Vec::new())
            .await;
        self.fence = self.fence.next();
        applied(written.unwrap(), "update_tool_calls")
    }

    /// `post_question`.
    pub async fn post(&mut self, store: &dyn Store, post: PostQuestion) -> PostedQuestion {
        let written = store.post_question(&self.run, self.fence, post).await;
        self.fence = self.fence.next();
        applied(written.unwrap(), "post_question")
    }

    /// `park_subagents` with one `SUBAGENT_STARTED` event.
    pub async fn park(&mut self, store: &dyn Store, questions: Vec<NewQuestion>) {
        let park = SubagentPark {
            questions,
            events: vec![draft("SUBAGENT_STARTED")],
        };
        let written = store.park_subagents(&self.run, self.fence, park).await;
        self.fence = self.fence.next();
        applied(written.unwrap(), "park_subagents");
    }

    /// `finish_run` with the plan that writes `RUN_FINISHED`.
    pub async fn finish(&mut self, store: &dyn Store, finish: RunFinish) -> RunFinished {
        let written = store
            .finish_run(&self.run, self.fence, finish, &run_finished)
            .await;
        self.fence = self.fence.next();
        applied(written.unwrap(), "finish_run")
    }
}

/// An agent snapshot with defaults, and one resolved client tool, so every prepared run shows
/// that the snapshot keeps them (the engine reads a continued run's from there, D1b).
pub fn snapshot(agent: &str) -> AgentSnapshot {
    AgentSnapshot {
        definition_revision: None,
        tool_budget: None,
        key: agent.into(),
        name: "Assistant".into(),
        model: "qwen3.7-plus".into(),
        params: ModelParams::default(),
        instructions: Vec::new(),
        tools: Vec::new(),
        tool_targets: std::collections::BTreeMap::new(),
        tool_connections: std::collections::BTreeMap::new(),
        tool_members: std::collections::BTreeMap::new(),
        client_tools: vec![
            stonetread_core::ToolSpec::builder("location")
                .description("Where am I?")
                .parameters(serde_json::json!({ "type": "object" }))
                .build(),
        ],
        skills: Vec::new(),
        preloaded_skill_bodies: Vec::new(),
        picked_skill_bodies: Vec::new(),
        toolsets: Vec::new(),
        context_policy: ContextPolicy::default(),
        output_speed: OutputSpeed::default(),
        max_steps: 20,
        read_messages_while_running: true,
        background_agent: None,
        subagents: Vec::new(),
    }
}

/// A step's model call.
pub fn model_call(step: u32) -> ModelCallStart {
    ModelCallStart {
        purpose: ModelCallPurpose::Step,
        step,
        provider: "qwen".into(),
        model: "qwen3.7-plus".into(),
    }
}

/// A step: an assistant message `message` that makes these calls, and one event.
pub fn step_with_calls(message: &str, calls: &[&str], runs_on: RunsOn) -> StepWrite {
    StepWrite {
        messages: vec![Message::assistant("").id(message)],
        tool_calls: calls
            .iter()
            .map(|call| NewToolCall {
                tool_call_id: (*call).into(),
                name: "send_mail".into(),
                arguments: r#"{"to":"team@example.com"}"#.into(),
                runs_on,
            })
            .collect(),
        events: vec![draft("TOOL_CALL_START")],
        model_call: None,
    }
}

/// A run's end with nothing but its status.
pub fn finish(status: RunStatus) -> RunFinish {
    RunFinish {
        observer_hold: OBSERVER_HOLD,
        client_tool_timeout: CLIENT_TOOL_TIMEOUT,
        ..RunFinish::new(status)
    }
}

/// A run's end on these blocking questions: `Succeeded` when all are client tool calls,
/// `Interrupted` otherwise.
pub fn ending_on(questions: Vec<NewQuestion>) -> RunFinish {
    let client_only = questions
        .iter()
        .all(|question| question.kind == QuestionKind::ClientTool);
    RunFinish {
        questions,
        ..finish(if client_only {
            RunStatus::Succeeded
        } else {
            RunStatus::Interrupted
        })
    }
}

fn question(id: &str, kind: QuestionKind, call: Option<&str>, gates_call: bool) -> NewQuestion {
    NewQuestion {
        question_id: id.into(),
        kind,
        blocking: true,
        gates_call,
        tool_call_id: call.map(Into::into),
        body: QuestionBody {
            message: format!("{} {id}?", kind.as_str()),
            ..QuestionBody::default()
        },
        expires_in: None,
    }
}

/// The approval of a call: its id is the call's.
pub fn approval(call: &str) -> NewQuestion {
    question(call, QuestionKind::Approval, Some(call), true)
}

/// The approval of a call, offering to remember it under `key`.
pub fn approval_remembering(call: &str, key: &str, any_requester: bool) -> NewQuestion {
    let mut asked = approval(call);
    let offer = RememberOffer::new(key);
    asked.body.remember = Some(if any_requester {
        offer
            .any_requester()
            .upto(stonetread_core::Remember::Always)
    } else {
        offer
    });
    asked
}

/// A gate's input for a call.
pub fn gate_input(call: &str) -> NewQuestion {
    question(call, QuestionKind::Input, Some(call), true)
}

/// A blocking `ask_user` on a call: it does not gate the call.
pub fn ask_user(call: &str) -> NewQuestion {
    question(call, QuestionKind::Input, Some(call), false)
}

/// A client tool call waiting for its result.
pub fn client_tool(call: &str) -> NewQuestion {
    question(call, QuestionKind::ClientTool, Some(call), false)
}

/// How long a parked call's sub-agent may work in the suite.
pub const SUBAGENT_TIMEOUT: Duration = Duration::from_mins(30);

/// A `delegate_task` call parked while its sub-agent works: blocking, not gating, with a time.
pub fn subagent(call: &str) -> NewQuestion {
    NewQuestion {
        expires_in: Some(SUBAGENT_TIMEOUT),
        ..question(call, QuestionKind::Subagent, Some(call), false)
    }
}

/// A sub-agent's result for `call`: a tool message `result-{call}` by the asking agent.
pub fn delegated(call: &str, status: ToolCallStatus, content: &str) -> SubagentResult {
    SubagentResult {
        tool_call_id: call.into(),
        status,
        message: Message::tool(call, content)
            .id(format!("st-msg-sub-{call}"))
            .author(Author::new(AGENT)),
        error: (status != ToolCallStatus::Succeeded).then(|| content.to_owned()),
    }
}

/// The engine's input that carries sub-agents' results, as the child `by` gives them.
pub fn delivering(thread: &str, results: Vec<SubagentResult>) -> ThreadInput {
    input(thread, OTHER_AGENT).subagent_results(results)
}

/// A run that made these calls in one step, parked them for sub-agents and succeeded.
pub async fn parked(
    h: &Harness,
    thread: &str,
    run: &str,
    requester: Option<&str>,
    calls: &[&str],
) -> RunRecord {
    let mut writer = running(h, thread, run, AGENT, requester).await;
    writer.call(&*h.store, &format!("m-{run}"), calls).await;
    writer
        .park(&*h.store, calls.iter().map(|call| subagent(call)).collect())
        .await;
    writer
        .finish(&*h.store, finish(RunStatus::Succeeded))
        .await
        .run
}

/// "Run it again?" for a call whose result is unknown.
pub fn retry(call: &str) -> NewQuestion {
    question(
        &format!("{call}:retry"),
        QuestionKind::Retry,
        Some(call),
        true,
    )
}

/// A question a tool posts without waiting: the `n`-th of `call`, with its card.
pub fn posted(call: &str, n: u32) -> PostQuestion {
    let id = format!("{call}:q{n}");
    let mut asked = question(&id, QuestionKind::Input, Some(call), false);
    asked.blocking = false;
    let mut card = json!({ "questionId": id });
    let card = Message::activity("stonetread.question", card.as_object_mut().unwrap().clone())
        .id(format!("card-{id}"));
    PostQuestion {
        question: asked,
        card,
        result: None,
        events: vec![draft("ACTIVITY_SNAPSHOT")],
    }
}

/// Input from `by` with nothing in it yet; closed questions are skipped.
pub fn input(thread: &str, by: &str) -> ThreadInput {
    ThreadInput::new(thread)
        .by(Author::new(by))
        .closed(ClosedQuestions::Skip)
        .client_tool_timeout(CLIENT_TOOL_TIMEOUT)
}

/// Input that answers.
pub fn answering(thread: &str, by: &str, answers: Vec<Answer>) -> ThreadInput {
    input(thread, by).answers(answers)
}

/// Starting a call a gate let through.
pub fn by_gate(call: &str) -> ToolCallStart {
    ToolCallStart {
        tool_call_id: call.into(),
        allowed_by: stonetread_core::AllowedBy::Gate,
        grant_id: None,
        account: None,
        account_owner: None,
        target: None,
        retry: false,
    }
}

/// Starting an approved call.
pub fn by_approval(call: &str) -> ToolCallStart {
    ToolCallStart {
        allowed_by: stonetread_core::AllowedBy::Approval,
        ..by_gate(call)
    }
}

/// A call's result: `expect` statuses, the new status, and a tool message.
pub fn result(
    call: &str,
    expect: &[stonetread_core::ToolCallStatus],
    status: stonetread_core::ToolCallStatus,
) -> ToolCallUpdate {
    ToolCallUpdate {
        tool_call_id: call.into(),
        expect: expect.to_vec(),
        status,
        account: None,
        account_owner: None,
        target: None,
        error: None,
        result: Some(Message::tool(call, "done").id(format!("result-{call}"))),
        allowed_by: None,
    }
}

// ---- scenarios ----

/// A queued run, made by a request without messages.
pub async fn queued(
    h: &Harness,
    thread: &str,
    run: &str,
    agent: &str,
    requester: Option<&str>,
) -> RunRecord {
    h.store
        .request_run(new_run(thread, run, agent, requester), &quiet)
        .await
        .unwrap()
        .run
}

/// Starts a queued run as `POD_1`.
pub async fn start(h: &Harness, thread: &str, run: &str) -> Writer {
    match h
        .store
        .start_run(&run_ref(thread, run), start_by(POD_1))
        .await
        .unwrap()
    {
        StartOutcome::Started(record) => Writer::of(&record),
        StartOutcome::NotStartable(why) => panic!("run {run} did not start: {why:?}"),
    }
}

/// A queued run, started as `POD_1`.
pub async fn running(
    h: &Harness,
    thread: &str,
    run: &str,
    agent: &str,
    requester: Option<&str>,
) -> Writer {
    queued(h, thread, run, agent, requester).await;
    start(h, thread, run).await
}

/// A run that made call `call` in a step and ended on `asked` (blocking, about that call).
pub async fn ended_on(
    h: &Harness,
    thread: &str,
    run: &str,
    requester: Option<&str>,
    call: &str,
    asked: NewQuestion,
) -> RunRecord {
    let mut writer = running(h, thread, run, AGENT, requester).await;
    writer.call(&*h.store, &format!("m-{run}"), &[call]).await;
    writer.finish(&*h.store, ending_on(vec![asked])).await.run
}

/// A run that posted `call:q1` without waiting and finished.
pub async fn posted_and_finished(
    h: &Harness,
    thread: &str,
    run: &str,
    requester: Option<&str>,
    call: &str,
) -> RunRecord {
    let mut writer = running(h, thread, run, AGENT, requester).await;
    writer.call(&*h.store, &format!("m-{run}"), &[call]).await;
    writer.post(&*h.store, posted(call, 1)).await;
    writer
        .finish(&*h.store, finish(RunStatus::Succeeded))
        .await
        .run
}

/// A person's message that answers a question that did not wait.
pub fn answer_message(id: &str, question: &str, text: &str) -> Message {
    let mut message = said(id, text);
    message.question_id = Some(QuestionId::from(question));
    message
}

/// In t-1: r-1 posted a question that does not wait and finished; r-2 made `call-2` and ended
/// on its approval; r-1's answer made a reader (C3), and `answer` to r-2's question picked that
/// queued reader as r-2's carrier (C1). r-1 has no owed step, so the reader now continues r-2.
/// The reader.
pub async fn picked_up_by_a_reader(h: &Harness, answer: Answer) -> RunRecord {
    posted_and_finished(h, "t-1", "r-1", Some(KIM), "call-1").await;
    ended_on(h, "t-1", "r-2", Some(KIM), "call-2", approval("call-2")).await;
    let mut answered = input("t-1", KIM);
    answered
        .messages
        .push(answer_message("m-a", "call-1:q1", "네"));
    let reader = h
        .store
        .record_input(answered, &quiet)
        .await
        .unwrap()
        .continued[0]
        .clone();
    let picked = h
        .store
        .record_input(answering("t-1", KIM, vec![answer]), &quiet)
        .await
        .unwrap()
        .continued;
    assert_eq!(picked, vec![run(h, "t-1", reader.run_id.as_str()).await]);
    picked[0].clone()
}

// ---- reads ----

/// A run as it is.
pub async fn run(h: &Harness, thread: &str, run: &str) -> RunRecord {
    h.store.run(&run_ref(thread, run)).await.unwrap().unwrap()
}

/// A question as it is.
pub async fn question_of(h: &Harness, thread: &str, id: &str) -> QuestionRecord {
    let query = QuestionQuery::new(thread).ids([id]);
    let mut found = h.store.questions(&query).await.unwrap();
    assert_eq!(found.len(), 1, "question {id}");
    found.remove(0)
}

/// The questions of a thread.
pub async fn questions(h: &Harness, thread: &str) -> Vec<QuestionRecord> {
    let query = QuestionQuery::new(thread);
    h.store.questions(&query).await.unwrap()
}

/// A tool call as it is.
pub async fn call_of(h: &Harness, thread: &str, id: &str) -> ToolCallRecord {
    let mut found = h
        .store
        .tool_calls(&calls_query(thread, &[id]))
        .await
        .unwrap();
    assert_eq!(found.len(), 1, "tool call {id}");
    found.remove(0)
}

/// These tool calls of a thread (an empty list reads none).
pub fn calls_query(thread: &str, ids: &[&str]) -> ToolCallQuery {
    ToolCallQuery::new(thread).ids(ids.iter().copied())
}

/// Every message of a thread.
pub async fn messages(h: &Harness, thread: &str) -> Vec<StoredMessage> {
    h.store.messages(&all_messages(thread)).await.unwrap()
}

/// Which messages: all of them.
pub fn all_messages(thread: &str) -> MessageQuery {
    MessageQuery::new(thread)
}

/// Every event of a thread that is kept.
pub async fn events(h: &Harness, thread: &str) -> Vec<StoredEvent> {
    h.store
        .events(&thread.into(), 0, None, 10_000)
        .await
        .unwrap()
}

/// The runs of a thread, in the order they were made.
pub async fn runs(h: &Harness, thread: &str) -> Vec<RunRecord> {
    let query = stonetread_core::RunQuery::new(thread);
    h.store.runs(&query).await.unwrap()
}

/// The queued runs of a thread.
pub async fn queued_runs(h: &Harness, thread: &str) -> Vec<RunRecord> {
    runs(h, thread)
        .await
        .into_iter()
        .filter(|run| run.status == RunStatus::Queued)
        .collect()
}

/// Purges a deleted thread `max_rows` rows at a time until nothing is left, and gives how many
/// calls said that more was left. Fails the test after 1,000 calls instead of looping forever
/// on a store that never says it is done.
pub async fn purge_all(h: &Harness, thread: &str, max_rows: u32) -> u32 {
    let scope = ExecutionScope::from(thread);
    for rounds in 0..1000 {
        if !h.store.purge_thread(&scope, max_rows).await.unwrap() {
            return rounds;
        }
    }
    panic!("purge_thread of {thread} still had more left after 1,000 calls");
}

/// Fails the test, showing what there is, unless there is nothing.
#[track_caller]
pub fn none<T: std::fmt::Debug>(items: &[T]) {
    assert!(items.is_empty(), "expected nothing, found {items:?}");
}

/// The agent key.
pub fn agent(key: &str) -> AgentKey {
    AgentKey::from(key)
}
