//! `ScriptedBody` drives the lifecycle without a model. Scripts are queued per agent key, one
//! per run, with a separate queue for runs
//! taken over. Every act is logged.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use serde_json::json;
use stonetread_core::{
    AgentKey, AgentSnapshot, AllowedBy, Author, ContextPolicy, Message, MessageId,
    ModelCallPurpose, ModelCallStart, ModelParams, NewQuestion, NewToolCall, OutputSpeed,
    PostQuestion, RunEvent, RunFinish, RunId, RunPreparation, RunRecord, RunStatus, RunsOn,
    StepInput, StepStart, StepWrite, Store, ToolCall, ToolCallId, ToolCallStart, ToolCallStatus,
    ToolCallUpdate,
};
use stonetread_engine::{
    OutputSoFar, OwnedRun, Ownership, RunBody, RunEnd, RunLost, RunPort, RunSignals, StoreReads,
};

use super::hold::Hold;

/// What a closure act is given.
#[derive(Clone)]
pub struct Ctx {
    pub port: RunPort,
    pub store: StoreReads,
    pub record: RunRecord,
    pub signals: RunSignals,
}

pub type Step = Arc<dyn Fn(Ctx) -> BoxFuture<'static, Result<String, RunLost>> + Send + Sync>;

/// One thing the stand-in does.
#[derive(Clone)]
pub enum Act {
    /// The preparation, with these hidden messages (otherwise it is implicit and has none).
    Prepare(Vec<Message>),
    /// Waits before the preparation.
    HoldBeforePrepare(Hold),
    Speed(OutputSpeed),
    Author(Author),
    /// Begins a step. Before it, a run told to shut down returns `Released` (no new step).
    BeginStep {
        merge: bool,
    },
    Emit(Vec<RunEvent>),
    /// Started, delta and finished of a new message, then a step with it.
    Text(String),
    /// One delta of the open message (opened first if none is); writes nothing.
    Delta(String),
    /// A step with one tool call; started (allowed by a gate) when `start`.
    Call {
        id: ToolCallId,
        name: String,
        start: bool,
    },
    /// The last started call succeeds with this result.
    Result(String),
    Post(NewQuestion),
    StartModelCall(ModelCallStart),
    /// Waits; a stop ends `Cancelled`, a shutdown `Released`, a loss `Lost`.
    Hold(Hold),
    /// Waits for the hold only, whatever else happens (a model response being received).
    Work(Hold),
    /// Goes on at once; once the run is told to release (a shutdown has begun and closed its
    /// queue), something is at the hold.
    Told(Hold),
    Drained,
    Room,
    /// Ends `Lost` when not enough of the lease is left to start work.
    CheckLease,
    Do(Step),
    End(RunFinish),
    /// Ends with this status and the shared state the takeover read back.
    EndPassingState(RunStatus),
    Panic,
}

pub fn text(s: &str) -> Act {
    Act::Text(s.to_owned())
}

pub fn delta(s: &str) -> Act {
    Act::Delta(s.to_owned())
}

pub fn call(id: &str, name: &str, start: bool) -> Act {
    Act::Call {
        id: id.into(),
        name: name.to_owned(),
        start,
    }
}

pub fn end(status: RunStatus) -> Act {
    Act::End(RunFinish::new(status))
}

pub fn act<F, Fut>(f: F) -> Act
where
    F: Fn(Ctx) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<String, RunLost>> + Send + 'static,
{
    Act::Do(Arc::new(move |ctx| Box::pin(f(ctx))))
}

/// One logged act.
#[derive(Debug, Clone)]
pub struct Entry {
    pub run: RunId,
    pub attempt: u32,
    pub act: &'static str,
    pub outcome: String,
}

/// How a body began.
#[derive(Debug, Clone)]
pub struct Began {
    pub run: RunId,
    pub attempt: u32,
    pub taken_over: Option<OutputSoFar>,
    pub had_snapshot: bool,
}

#[derive(Default)]
pub struct BodyLog {
    pub entries: Mutex<Vec<Entry>>,
    pub began: Mutex<Vec<Began>>,
    pub steps: Mutex<Vec<(RunId, StepInput)>>,
    pub ends: Mutex<Vec<(RunId, u32, &'static str)>>,
}

impl BodyLog {
    pub fn entries(&self) -> Vec<Entry> {
        self.entries.lock().unwrap().clone()
    }
    pub fn began(&self) -> Vec<Began> {
        self.began.lock().unwrap().clone()
    }
    pub fn steps(&self) -> Vec<(RunId, StepInput)> {
        self.steps.lock().unwrap().clone()
    }
    pub fn ends(&self) -> Vec<(RunId, u32, &'static str)> {
        self.ends.lock().unwrap().clone()
    }
    pub fn ended(&self, run: &RunId) -> Vec<&'static str> {
        self.ends()
            .into_iter()
            .filter(|(id, ..)| id == run)
            .map(|(.., how)| how)
            .collect()
    }
    fn log(&self, record: &RunRecord, act: &'static str, outcome: impl Into<String>) {
        self.entries.lock().unwrap().push(Entry {
            run: record.run_id.clone(),
            attempt: record.attempt,
            act,
            outcome: outcome.into(),
        });
    }
}

#[derive(Default)]
pub struct ScriptedBody {
    scripts: Mutex<HashMap<AgentKey, VecDeque<Vec<Act>>>>,
    takeovers: Mutex<HashMap<AgentKey, VecDeque<Vec<Act>>>>,
    pub log: Arc<BodyLog>,
}

impl ScriptedBody {
    /// The script of the next run of `agent` started here.
    pub fn script(&self, agent: &str, acts: Vec<Act>) {
        self.scripts
            .lock()
            .unwrap()
            .entry(agent.into())
            .or_default()
            .push_back(acts);
    }

    /// The script of the next run of `agent` taken over.
    pub fn on_takeover(&self, agent: &str, acts: Vec<Act>) {
        self.takeovers
            .lock()
            .unwrap()
            .entry(agent.into())
            .or_default()
            .push_back(acts);
    }
}

/// The display name of the test agent `key`.
pub fn display_name(key: &AgentKey) -> String {
    format!("Agent {}", key.as_str().to_uppercase())
}

/// A minimal snapshot of the test agent `key`.
pub fn snapshot(key: &AgentKey) -> AgentSnapshot {
    AgentSnapshot {
        definition_revision: None,
        tool_budget: None,
        key: key.clone(),
        name: display_name(key),
        model: "test-model".into(),
        params: ModelParams::default(),
        instructions: Vec::new(),
        tools: Vec::new(),
        tool_targets: std::collections::BTreeMap::new(),
        tool_connections: std::collections::BTreeMap::new(),
        tool_members: std::collections::BTreeMap::new(),
        skills: Vec::new(),
        preloaded_skill_bodies: Vec::new(),
        picked_skill_bodies: Vec::new(),
        toolsets: Vec::new(),
        context_policy: ContextPolicy::default(),
        output_speed: OutputSpeed::default(),
        max_steps: 20,
        read_messages_while_running: true,
        client_tools: Vec::new(),
        background_agent: None,
        subagents: Vec::new(),
    }
}

impl RunBody for ScriptedBody {
    fn run(&self, run: OwnedRun) -> BoxFuture<'static, RunEnd> {
        let taken_over = matches!(run.ownership, Ownership::TakenOver(_));
        let queue = if taken_over {
            &self.takeovers
        } else {
            &self.scripts
        };
        let script = queue
            .lock()
            .unwrap()
            .get_mut(&run.record.agent)
            .and_then(VecDeque::pop_front)
            .unwrap_or_else(|| vec![end(RunStatus::Succeeded)]);
        let log = self.log.clone();
        Box::pin(async move {
            let record = run.record.clone();
            let end = play(run, script, &log).await;
            let how = match &end {
                RunEnd::Finished(_) => "finished",
                RunEnd::Released => "released",
                RunEnd::Lost => "lost",
            };
            log.ends
                .lock()
                .unwrap()
                .push((record.run_id.clone(), record.attempt, how));
            end
        })
    }
}

struct Open {
    message: Option<MessageId>,
    last_call: Option<ToolCallId>,
    step: u32,
    state: Option<serde_json::Value>,
}

async fn play(run: OwnedRun, script: Vec<Act>, log: &BodyLog) -> RunEnd {
    let OwnedRun {
        record,
        ownership,
        port,
        signals,
        store,
        ..
    } = run;
    log.began.lock().unwrap().push(Began {
        run: record.run_id.clone(),
        attempt: record.attempt,
        taken_over: match &ownership {
            Ownership::TakenOver(output) => Some(output.clone()),
            Ownership::Started => None,
        },
        had_snapshot: record.agent_snapshot.is_some(),
    });
    let author = Author::new(record.agent.as_str()).name(display_name(&record.agent));
    let mut acts: VecDeque<Act> = script.into();
    if let Some(Act::HoldBeforePrepare(hold)) = acts.front().cloned() {
        acts.pop_front();
        log.log(&record, "hold_before_prepare", "waiting");
        tokio::select! {
            () = hold.wait() => {}
            () = signals.lost() => return RunEnd::Lost,
        }
    }
    let hidden = match acts.front() {
        Some(Act::Prepare(hidden)) => {
            let hidden = hidden.clone();
            acts.pop_front();
            hidden
        }
        _ => Vec::new(),
    };
    if record.agent_snapshot.is_none() {
        let preparation = RunPreparation {
            model: "test-model".into(),
            agent_snapshot: snapshot(&record.agent),
            hidden_messages: hidden,
        };
        let Ok(prepared) = port.prepare(preparation).await else {
            log.log(&record, "prepare", "lost");
            return RunEnd::Lost;
        };
        log.log(&record, "prepare", format!("{prepared:?}"));
    }
    let mut open = Open {
        message: None,
        last_call: None,
        step: 0,
        state: match &ownership {
            Ownership::TakenOver(output) => output.state.clone(),
            Ownership::Started => None,
        },
    };
    let ctx = Ctx {
        port: port.clone(),
        store: store.clone(),
        record: record.clone(),
        signals: signals.clone(),
    };
    for act in acts {
        if matches!(act, Act::BeginStep { .. }) && signals.should_release() {
            log.log(&record, "begin_step", "released");
            return RunEnd::Released;
        }
        match perform(act, &ctx, &author, &mut open, log).await {
            Ok(None) => {}
            Ok(Some(end)) => return end,
            Err(RunLost) => return RunEnd::Lost,
        }
    }
    RunEnd::Finished(RunFinish::new(RunStatus::Succeeded))
}

// One arm per act: the whole stand-in reads in one place.
#[allow(clippy::too_many_lines)]
async fn perform(
    act: Act,
    ctx: &Ctx,
    author: &Author,
    open: &mut Open,
    log: &BodyLog,
) -> Result<Option<RunEnd>, RunLost> {
    let Ctx {
        port,
        record,
        signals,
        ..
    } = ctx;
    let lost = |name: &'static str| {
        log.log(record, name, "lost");
        RunLost
    };
    match act {
        Act::Prepare(_) | Act::HoldBeforePrepare(_) => {}
        Act::Speed(speed) => port.set_output_speed(speed),
        Act::Author(author) => port.set_author(author),
        Act::BeginStep { merge } => {
            open.step += 1;
            let input = port
                .begin_step(StepStart {
                    merge_queued: merge,
                    model_call: ModelCallStart {
                        purpose: ModelCallPurpose::Step,
                        step: open.step,
                        provider: "test".into(),
                        model: "test-model".into(),
                    },
                })
                .await
                .map_err(|_| lost("begin_step"))?;
            log.log(record, "begin_step", format!("{input:?}"));
            log.steps
                .lock()
                .unwrap()
                .push((record.run_id.clone(), input));
        }
        Act::Emit(events) => {
            for event in events {
                port.emit(event);
            }
            log.log(record, "emit", "");
        }
        Act::Text(content) => {
            let id = MessageId::generate();
            port.emit(RunEvent::TextStarted {
                message: id.clone(),
            });
            port.emit(RunEvent::TextDelta {
                message: id.clone(),
                delta: content.clone(),
            });
            port.emit(RunEvent::TextFinished {
                message: id.clone(),
                incomplete: false,
            });
            let message = Message::assistant(content).id(id).author(author.clone());
            let written = port
                .write_step(StepWrite {
                    messages: vec![message],
                    tool_calls: Vec::new(),
                    events: Vec::new(),
                    model_call: None,
                })
                .await
                .map_err(|_| lost("text"))?;
            log.log(record, "text", format!("{written:?}"));
        }
        Act::Delta(piece) => {
            let id = if let Some(id) = &open.message {
                id.clone()
            } else {
                let id = MessageId::generate();
                port.emit(RunEvent::TextStarted {
                    message: id.clone(),
                });
                open.message = Some(id.clone());
                id
            };
            port.emit(RunEvent::TextDelta {
                message: id,
                delta: piece,
            });
            log.log(record, "delta", "");
        }
        Act::Call {
            id: call,
            name,
            start,
        } => {
            let id = MessageId::generate();
            port.emit(RunEvent::ToolCallStarted {
                call: call.clone(),
                name: name.clone(),
                parent: Some(id.clone()),
            });
            port.emit(RunEvent::ToolCallArgs {
                call: call.clone(),
                delta: "{}".into(),
            });
            port.emit(RunEvent::ToolCallFinished { call: call.clone() });
            let mut message = Message::assistant("").id(id).author(author.clone());
            message.tool_calls = vec![ToolCall::new(call.clone(), name.clone(), "{}")];
            port.write_step(StepWrite {
                messages: vec![message],
                tool_calls: vec![NewToolCall {
                    tool_call_id: call.clone(),
                    name,
                    arguments: "{}".into(),
                    runs_on: RunsOn::Server,
                }],
                events: Vec::new(),
                model_call: None,
            })
            .await
            .map_err(|_| lost("call"))?;
            if start {
                let started = port
                    .start_tool_calls(vec![ToolCallStart {
                        tool_call_id: call.clone(),
                        allowed_by: AllowedBy::Gate,
                        grant_id: None,
                        account: None,
                        account_owner: None,
                        target: None,
                        retry: false,
                    }])
                    .await
                    .map_err(|_| lost("call"))?;
                log.log(record, "call", format!("{started:?}"));
            } else {
                log.log(record, "call", "pending");
            }
            open.last_call = Some(call);
        }
        Act::Result(content) => {
            let call = open
                .last_call
                .clone()
                .expect("a call came before its result");
            let result = Message::tool(call.clone(), content.clone());
            let message = result.id.clone();
            let changed = port
                .update_tool_calls(
                    vec![ToolCallUpdate {
                        tool_call_id: call.clone(),
                        expect: vec![ToolCallStatus::Running],
                        status: ToolCallStatus::Succeeded,
                        account: None,
                        account_owner: None,
                        target: None,
                        error: None,
                        result: Some(result),
                        allowed_by: None,
                    }],
                    vec![RunEvent::ToolResult {
                        message,
                        call,
                        content,
                        allowed_by: None,
                        approved_by: None,
                    }],
                )
                .await
                .map_err(|_| lost("result"))?;
            log.log(record, "result", format!("{changed:?}"));
        }
        Act::Post(question) => {
            let id = question.question_id.clone();
            let mut content = stonetread_core::JsonObject::new();
            content.insert("question".into(), json!(id));
            let posted = port
                .post_question(
                    PostQuestion {
                        question,
                        card: Message::activity("stonetread.question", content),
                        result: None,
                        events: Vec::new(),
                    },
                    Vec::new(),
                )
                .await
                .map_err(|_| lost("post"))?;
            log.log(record, "post", format!("{posted:?}"));
        }
        Act::StartModelCall(start) => {
            let id = port
                .start_model_call(start)
                .await
                .map_err(|_| lost("start_model_call"))?;
            log.log(record, "start_model_call", id.to_string());
        }
        Act::Hold(hold) => {
            log.log(record, "hold", "waiting");
            tokio::select! {
                () = hold.wait() => log.log(record, "hold", "released"),
                () = signals.cancelled() => {
                    log.log(record, "hold", "cancelled");
                    return Ok(Some(RunEnd::Finished(RunFinish::new(RunStatus::Cancelled))));
                }
                () = signals.released() => {
                    log.log(record, "hold", "shutdown");
                    return Ok(Some(RunEnd::Released));
                }
                () = signals.lost() => {
                    log.log(record, "hold", "lost");
                    return Ok(Some(RunEnd::Lost));
                }
            }
        }
        Act::Told(hold) => {
            let signals = signals.clone();
            tokio::spawn(async move {
                signals.released().await;
                hold.wait().await;
            });
        }
        Act::Work(hold) => {
            log.log(record, "work", "waiting");
            hold.wait().await;
            log.log(record, "work", "done");
        }
        Act::Drained => {
            port.drained().await.map_err(|_| lost("drained"))?;
            log.log(record, "drained", "");
        }
        Act::Room => {
            port.room().await.map_err(|_| lost("room"))?;
            log.log(record, "room", "");
        }
        Act::CheckLease => {
            if !signals.may_start_work() {
                log.log(record, "check_lease", "too little left");
                return Ok(Some(RunEnd::Lost));
            }
            log.log(record, "check_lease", "ok");
        }
        Act::Do(step) => {
            let outcome = step(ctx.clone()).await.map_err(|_| lost("do"))?;
            log.log(record, "do", outcome);
        }
        Act::End(finish) => {
            log.log(record, "end", format!("{:?}", finish.status));
            return Ok(Some(RunEnd::Finished(finish)));
        }
        Act::EndPassingState(status) => {
            let mut finish = RunFinish::new(status);
            finish.state.clone_from(&open.state);
            log.log(record, "end", format!("{status:?} with state"));
            return Ok(Some(RunEnd::Finished(finish)));
        }
        Act::Panic => panic!("the scripted body panics, as asked"),
    }
    Ok(None)
}
