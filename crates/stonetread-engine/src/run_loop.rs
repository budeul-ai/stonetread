//! `RunLoop`: what a run does once this process owns it (runtime.md "agent loop: run 하나가
//! 무엇을 하는가"): assemble the agent, carry on what an answer let through, then step after
//! step build the request, stream the model, write the step and run its tools, until it ends.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use stonetread_core::{
    Agent, AgentKey, AgentResolver, AgentSnapshot, AppGateFn, Author, ContextPolicy, DataMap,
    Error, ErrorCode, FinishReason, JsonObject, Message, MessageId, MessageQuery, ModelCallFinish,
    ModelCallPurpose, ModelCallStart, ModelEvent, ModelRegistry, ModelRequest, NewQuestion,
    NewToolCall, OutputSpeed, QuestionId, QuestionQuery, QuestionRecord, ResolvedModel, Role,
    RunEvent, RunFinish, RunStatus, RunTotals, StepStart, StepWrite, StoredMessage, ToolCall,
    ToolCallId, ToolCallQuery, ToolCallRecord, ToolCallStatus, ToolCallUpdate, Usage,
};

use crate::assemble::ToolTable;
use crate::body::{OwnedRun, Ownership, RunBody, RunEnd, RunLost};
use crate::context::{ContextInput, build_request, token_count};
use crate::limits;
use crate::settings::WRITE_RETRY_WAITS;
use crate::tools::{StepOutcome, StoredCall};
use crate::{assemble, compactor, summarizer, tools};

/// Every this many events of a response, the loop waits for room in the writer.
const ROOM_EVERY: usize = 64;

/// What the agent loop of an engine is built from.
pub(crate) struct LoopParts {
    pub(crate) models: ModelRegistry,
    pub(crate) agents: HashMap<AgentKey, Agent>,
    pub(crate) resolver: Option<Arc<dyn AgentResolver>>,
    pub(crate) gate: Option<Arc<AppGateFn>>,
    pub(crate) data: DataMap,
    pub(crate) policy: ContextPolicy,
    pub(crate) speed: OutputSpeed,
    /// How long a stop waits for a running tool.
    pub(crate) cancel_grace: Duration,
}

/// The engine's `RunBody`: the agent loop.
pub(crate) struct RunLoop {
    pub(crate) parts: Arc<LoopParts>,
}

tokio::task_local! {
    pub(crate) static RUN_DATA: DataMap;
}

/// Application data for the run currently invoking a resolver, source, skill, gate or tool.
#[must_use]
pub fn current_run_data() -> Option<DataMap> {
    RUN_DATA.try_with(Clone::clone).ok()
}

impl RunBody for RunLoop {
    fn run(&self, run: OwnedRun) -> BoxFuture<'static, RunEnd> {
        let parts = self.parts.clone();
        Box::pin(RUN_DATA.scope(parts.data.clone(), async move {
            let budget = match crate::budget::Budget::load(&run).await {
                Ok(budget) => budget,
                Err(exit) => return end_without_live(exit),
            };
            let deadline = budget.deadline;
            let signals = run.signals.clone();
            let mut work = Box::pin(async move {
                match assemble::assemble(parts, run, budget).await {
                    Ok(mut live) => {
                        let outcome = drive(&mut live).await;
                        finish(live, outcome).await
                    }
                    Err(exit) => end_without_live(exit),
                }
            });
            let Some(deadline) = deadline else {
                return work.await;
            };
            // Use the ordinary cancellation path to capture partial model output and the
            // uncertain outcomes of dispatched tools. Lease loss always takes precedence.
            tokio::select! {
                biased;
                () = tokio::time::sleep_until(deadline) => {
                    signals.fire_cancel();
                    match work.await {
                        RunEnd::Finished(mut finish) => {
                            finish.status = RunStatus::Failed;
                            finish.error = Some(crate::budget::exhausted("running time"));
                            finish.summary = None;
                            finish.questions.clear();
                            RunEnd::Finished(finish)
                        }
                        other => other,
                    }
                }
                result = &mut work => result
            }
        }))
    }
}

/// Why a run stops before it ends normally.
#[derive(Debug)]
pub(crate) enum Exit {
    /// The run is not this process's any more, or its writes or reads keep failing here.
    Lost,
    /// Shutdown: the step in progress is written; hand the run over.
    Released,
    /// A stop: finish `Cancelled`.
    Cancelled,
    /// Finish `Failed` with this error.
    Failed(Error),
}

impl From<RunLost> for Exit {
    fn from(_: RunLost) -> Self {
        Self::Lost
    }
}

/// An activity message this run made or changed.
#[derive(Debug, Clone)]
pub(crate) struct ActivitySoFar {
    pub(crate) kind: String,
    /// `None`: made by an earlier run, its content not read yet.
    pub(crate) content: Option<JsonObject>,
    /// Patches to apply to the stored content at the finish.
    pub(crate) pending_patches: Vec<Vec<Value>>,
    pub(crate) made_here: bool,
}

/// What a run's tools change while they run, from their own tasks.
#[derive(Debug, Default)]
pub(crate) struct Shared {
    /// The shared state as this run sees it.
    pub(crate) state: Option<Value>,
    /// A tool changed it in this run (or an earlier attempt did).
    pub(crate) state_changed: bool,
    pub(crate) activities: BTreeMap<MessageId, ActivitySoFar>,
    /// `read_skill` and `read_skill_file` misses, counted in memory.
    pub(crate) skill_misses: u32,
    /// A tool's state or activity was too large for the store, and that was logged (once a run).
    pub(crate) warned_too_large: bool,
}

/// How this run compacts, with the code of a custom compaction when this process has it.
#[derive(Clone)]
pub(crate) enum CompactionMode {
    Off,
    Auto {
        trigger_at: f32,
        keep_recent: u32,
        summary_model: Option<String>,
    },
    Custom {
        name: String,
        code: Arc<dyn stonetread_core::CustomCompaction>,
    },
}

/// How this run is summarized at its finish.
#[derive(Clone)]
pub(crate) enum SummaryMode {
    Off,
    Cut {
        request_chars: u32,
        response_chars: u32,
    },
    Custom {
        name: String,
        code: Arc<dyn stonetread_core::CustomSummary>,
    },
}

/// One run on this process.
pub(crate) struct Live {
    pub(crate) tokenizer: crate::TokenCounter,
    pub(crate) owned: OwnedRun,
    pub(crate) parts: Arc<LoopParts>,
    /// The code: tools, toolsets, skills.
    pub(crate) agent: Agent,
    /// The instructions, model, policy: what the run uses.
    pub(crate) snapshot: AgentSnapshot,
    pub(crate) compaction: CompactionMode,
    pub(crate) summary: SummaryMode,
    pub(crate) model: ResolvedModel,
    pub(crate) author: Author,
    pub(crate) table: ToolTable,
    /// The run's boundary: the last `input_through_seq` `prepare` or `begin_step` gave.
    pub(crate) boundary: u64,
    pub(crate) budget: crate::budget::Budget,
    pub(crate) steps: u32,
    pub(crate) usage: Usage,
    /// The provider's count of the last step's request.
    pub(crate) last_input_tokens: Option<u64>,
    pub(crate) shared: Arc<Mutex<Shared>>,
    pub(crate) finish_questions: Vec<NewQuestion>,
    /// Incomplete messages to store with the finish.
    pub(crate) cut_short: Vec<Message>,
    /// A model call row a stop or a failure left open, finished with the finish.
    pub(crate) open_model_call: Option<ModelCallFinish>,
    /// On a stop: the calls still running, made `unknown` by the finish.
    pub(crate) unfinished_calls: Vec<ToolCallId>,
}

impl Live {
    pub(crate) fn store(&self) -> &crate::body::StoreReads {
        &self.owned.store
    }

    pub(crate) fn shared(&self) -> MutexGuard<'_, Shared> {
        // Nothing panics while the lock is held.
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn key(&self) -> &AgentKey {
        &self.snapshot.key
    }

    pub(crate) fn question_timeout(&self) -> Option<Duration> {
        self.owned.settings.question_timeout
    }
}

/// A store read of the body: made again while it fails with `STORE_FAILED`, with the waits of
/// the writer's retries; still failing, the run stops here. Another error fails the run.
pub(crate) async fn read<T, F, Fut>(call: F) -> Result<T, Exit>
where
    F: Fn() -> Fut,
    Fut: Future<Output = stonetread_core::Result<T>>,
{
    let mut waits = WRITE_RETRY_WAITS.iter();
    loop {
        match call().await {
            Ok(value) => return Ok(value),
            Err(error) if error.code() == ErrorCode::StoreFailed => {
                let Some(wait) = waits.next() else {
                    tracing::error!(%error, "a read of the run kept failing; the run stops here");
                    return Err(Exit::Lost);
                };
                tracing::warn!(%error, ?wait, "a read of the run failed; reading again");
                tokio::time::sleep(*wait).await;
            }
            Err(error) => return Err(Exit::Failed(error)),
        }
    }
}

/// The run after assembly: carrying on, then steps.
async fn drive(live: &mut Live) -> Result<RunStatus, Exit> {
    let carried = tools::carry_on(live).await?;
    match carried.outcome {
        StepOutcome::Interrupted => return Ok(RunStatus::Interrupted),
        StepOutcome::WaitsForClient => return Ok(RunStatus::Succeeded),
        StepOutcome::Next => {}
    }
    // runtime.md: "run이 마지막으로 저장한 메시지가 도구 호출 없는 답이면 끝내고".
    if matches!(live.owned.ownership, Ownership::TakenOver(_))
        && !carried.any
        && last_stored_is_own_answer(live).await?
    {
        return Ok(RunStatus::Succeeded);
    }
    // One cache per owned attempt. A new owner rebuilds it from the stored boundary.
    let mut history = Vec::new();
    loop {
        let signals = &live.owned.signals;
        if signals.is_cancelled() {
            return Err(Exit::Cancelled);
        }
        if signals.should_release() {
            return Err(Exit::Released);
        }
        if signals.is_lost() {
            return Err(Exit::Lost);
        }
        if live.steps >= live.snapshot.max_steps {
            return Err(Exit::Failed(Error::new(
                ErrorCode::TooManySteps,
                format!(
                    "the run reached its limit of {} steps",
                    live.snapshot.max_steps
                ),
            )));
        }
        if !signals.may_start_work() {
            return Err(Exit::Lost);
        }
        if let Some(status) = step(live, &mut history).await? {
            return Ok(status);
        }
    }
}

/// Whether the run's last stored message that is not incomplete is its own answer without
/// tool calls.
async fn last_stored_is_own_answer(live: &Live) -> Result<bool, Exit> {
    let query = MessageQuery::new(&live.owned.record.scope).run(live.owned.record.run_id.clone());
    let messages = read(|| live.store().messages(&query)).await?;
    Ok(messages
        .iter()
        .rev()
        .find(|stored| !stored.message.incomplete && stored.message.role != Role::Activity)
        .is_some_and(|stored| {
            stored.message.role == Role::Assistant
                && stored.message.tool_calls.is_empty()
                && stored
                    .message
                    .author
                    .as_ref()
                    .is_some_and(|author| author.id() == live.key().as_str())
        }))
}

/// One step: begin it, build the request (compacting first when it should), stream the
/// model, write the step, run its tools. `Some(status)`: the run ends.
async fn step(
    live: &mut Live,
    history: &mut Vec<StoredMessage>,
) -> Result<Option<RunStatus>, Exit> {
    live.budget.admit(live.usage)?;
    let input = live
        .owned
        .port
        .begin_step(StepStart {
            merge_queued: live.snapshot.read_messages_while_running,
            model_call: ModelCallStart {
                purpose: ModelCallPurpose::Step,
                step: live.steps + 1,
                provider: live.model.provider.name().to_owned(),
                model: live.model.model.clone(),
            },
        })
        .await?;
    live.steps += 1;
    // After a lost reply only these two are known.
    let boundary = input.input_through_seq;
    live.boundary = boundary;
    live.table.begin_step(boundary);
    let model_call_id = input.model_call_id;
    let mut window = read_window(live, boundary, std::mem::take(history)).await?;
    let (mut request, mut marks) = request_of(live, &window);
    let mut input_estimate = None;
    if !matches!(live.compaction, CompactionMode::Off) {
        let (measured, tokens) = live
            .tokenizer
            .preflight(request)
            .await
            .map_err(Exit::Failed)?;
        if compactor::maybe_compact(live, &window, tokens).await? {
            window = read_window(live, boundary, window.into_history()).await?;
            (request, marks) = request_of(live, &window);
        } else {
            request = measured;
            input_estimate = Some(tokens);
        }
    }
    *history = window.into_history();
    may_start(live)?;
    // The optional compaction can consume the remaining tokens after begin_step reserved
    // the normal call. Close that reservation without dispatching another model request.
    if let Err(exit) = live.budget.check_tokens(live.usage) {
        live.open_model_call = Some(ModelCallFinish {
            id: model_call_id,
            usage: Usage::default(),
            usage_estimated: false,
            detail: Some(json!({ "dispatched": false, "reason": "operation_token_budget" })),
        });
        return Err(exit);
    }
    let response = stream(live, request, marks, model_call_id, input_estimate).await?;
    let calls = write_response(live, response, model_call_id).await?;
    // An answer without tool calls ends the run, also during a shutdown: the leaving process
    // finishes it rather than handing it over.
    if calls.is_empty() {
        return Ok(Some(RunStatus::Succeeded));
    }
    // Shutdown while the model answered: the step is written; its tools are the taker's.
    if live.owned.signals.should_release() {
        return Err(Exit::Released);
    }
    Ok(match tools::run_step(live, calls).await? {
        StepOutcome::Next => None,
        StepOutcome::Interrupted => Some(RunStatus::Interrupted),
        StepOutcome::WaitsForClient => Some(RunStatus::Succeeded),
    })
}

/// What a step's request is built from.
pub(crate) struct Window {
    pub(crate) compaction: Option<stonetread_core::CompactionRecord>,
    /// After the latest compaction: up to the boundary, and the run's own.
    pub(crate) messages: Vec<StoredMessage>,
    /// A compaction cannot cover this as-yet unread message or anything after it.
    pub(crate) first_unread: Option<u64>,
    /// The newest person message the run answers, when the compaction covers it.
    pub(crate) kept: Option<StoredMessage>,
    /// Tool messages by seq.
    pub(crate) results: HashMap<u64, StoredMessage>,
    pub(crate) calls: HashMap<ToolCallId, ToolCallRecord>,
    pub(crate) questions: HashMap<QuestionId, QuestionRecord>,
}

impl Window {
    /// Transcript messages are append-only. An own step can be beyond an unread input.
    /// Retain only the contiguous prefix so a later merge still sees that intervening input.
    /// Mutable call and question records are read again on every step.
    fn into_history(mut self) -> Vec<StoredMessage> {
        if let Some(unread) = self.first_unread {
            self.messages.truncate(
                self.messages
                    .partition_point(|message| message.seq < unread),
            );
        }
        self.messages
    }
}

/// Refresh call records for the agent's own messages, including cached history.
async fn read_own_calls(
    live: &Live,
    messages: &[StoredMessage],
) -> Result<HashMap<ToolCallId, ToolCallRecord>, Exit> {
    let own_calls: Vec<ToolCallId> = messages
        .iter()
        .filter(|stored| {
            stored.message.is_read_by(live.key())
                && stored.message.role == Role::Assistant
                && stored
                    .message
                    .author
                    .as_ref()
                    .is_some_and(|author| author.id() == live.key().as_str())
        })
        .flat_map(|stored| stored.message.tool_calls.iter().map(|call| call.id.clone()))
        .collect();
    if own_calls.is_empty() {
        return Ok(HashMap::new());
    }

    let query = ToolCallQuery::new(&live.owned.record.scope).ids(own_calls);
    Ok(read(|| live.store().tool_calls(&query))
        .await?
        .into_iter()
        .map(|call| (call.tool_call_id.clone(), call))
        .collect())
}

async fn read_window(
    live: &Live,
    boundary: u64,
    mut history: Vec<StoredMessage>,
) -> Result<Window, Exit> {
    let thread = &live.owned.record.scope;
    let run = &live.owned.record.run_id;
    let compaction = read(|| live.store().latest_compaction(thread, live.key())).await?;
    let after = compaction
        .as_ref()
        .map_or(0, |compaction| compaction.through_seq);
    // To the end: a run's own steps and their results lie past its boundary, which rises only
    // with new input (core B2).
    let covered = history.partition_point(|message| message.seq <= after);
    history.drain(..covered);
    let cursor = history.last().map_or(after, |last| last.seq);
    let query = MessageQuery::new(thread)
        .after_seq(cursor)
        .context_for(live.key().clone());
    history.extend(read(|| live.store().messages(&query)).await?);
    let mut results = HashMap::new();
    let mut first_unread = None;
    history.retain(|stored| {
        // Custom stores can return a superset. Never cache or forward unreadable content.
        if !stored.message.is_read_by(live.key()) {
            return false;
        }
        if stored.message.role == Role::Tool {
            results.insert(stored.seq, stored.clone());
        }
        if stored.seq <= boundary || stored.run_id.as_ref() == Some(run) {
            true
        } else {
            first_unread.get_or_insert(stored.seq);
            false
        }
    });
    let messages = history;
    let calls = read_own_calls(live, &messages).await?;
    let mut question_ids: Vec<QuestionId> = messages
        .iter()
        .filter_map(|stored| stored.message.question_id.clone())
        .collect();
    // A call without a result is stood in for from its two blocking questions (the lead's U1).
    question_ids.extend(
        calls
            .values()
            .filter(|call| call.result_seq.is_none())
            .flat_map(|call| {
                [
                    QuestionId::for_call(&call.tool_call_id),
                    QuestionId::retry_of(&call.tool_call_id),
                ]
            }),
    );
    let questions = if question_ids.is_empty() {
        HashMap::new()
    } else {
        let query = QuestionQuery::new(thread).ids(question_ids);
        read(|| live.store().questions(&query))
            .await?
            .into_iter()
            .map(|question| (question.question_id.clone(), question))
            .collect()
    };
    // The newest person message the run answers is always kept as written: when no person message up to the boundary is left after the
    // compaction, the newest one before it is read.
    let kept = match &compaction {
        Some(compaction)
            if !messages.iter().any(|stored| {
                stored.seq <= boundary
                    && stored.message.role == Role::User
                    && stored.message.visible
                    && stored.message.is_read_by(live.key())
            }) =>
        {
            let query = MessageQuery::new(thread)
                .through_seq(compaction.through_seq.min(boundary))
                .context_for(live.key().clone())
                .roles([Role::User])
                .visible_only();
            read(|| live.store().messages(&query))
                .await?
                .into_iter()
                .rfind(|stored| stored.message.is_read_by(live.key()))
        }
        _ => None,
    };
    Ok(Window {
        compaction,
        messages,
        first_unread,
        kept,
        results,
        calls,
        questions,
    })
}

/// The step's request, with the name marks it put on others' messages (D34).
pub(crate) fn request_of(live: &Live, window: &Window) -> (ModelRequest, Vec<String>) {
    build_request(&ContextInput {
        snapshot: &live.snapshot,
        agent: live.key(),
        compaction: window.compaction.as_ref(),
        messages: &window.messages,
        kept: window.kept.as_ref(),
        results: &window.results,
        calls: &window.calls,
        questions: &window.questions,
        tools: live.table.offered().cloned().collect(),
        approval_line: live.table.approval_line(),
        model: &live.model.model,
        params: live.snapshot.params.clone(),
    })
}

/// A tool call as the model streamed it.
struct Streamed {
    key: ToolCallId,
    name: String,
    arguments: String,
}

/// What one response was.
struct Response {
    reasoning: Vec<(MessageId, String)>,
    text_id: MessageId,
    text: String,
    calls: Vec<Streamed>,
    usage: Usage,
    estimated: bool,
    finish: FinishReason,
}

/// The parts of a response that are open on the wire.
struct Open {
    reported_usage: Option<Usage>,
    input_estimate: Option<u64>,
    text_id: MessageId,
    text: String,
    in_text: bool,
    text_started: bool,
    reasoning: Vec<(MessageId, String)>,
    in_reasoning: bool,
    calls: Vec<Streamed>,
    current_call: Option<usize>,
    /// Each call's position in `calls`, by the provider's `index`.
    by_index: HashMap<u32, usize>,
    /// Pieces of arguments that came before their call's start, by index.
    early: HashMap<u32, String>,
    /// The marks the request put on others' messages ("[name] "): the framework's own, which it
    /// drops from the start of the agent's text. Emptied once the text's start
    /// is decided.
    marks: Vec<String>,
    /// The text's first characters, held back while they can still be a mark.
    held: String,
}

impl Open {
    /// What of a text piece goes out now (D34). While the text's first characters can still be
    /// a mark they are held back; a mark followed by more text is dropped; anything else goes
    /// out as it came. `None`: held.
    fn unmarked(&mut self, piece: String) -> Option<String> {
        if self.marks.is_empty() {
            return Some(piece);
        }
        self.held.push_str(&piece);
        let held = self.held.as_str();
        let found = self
            .marks
            .iter()
            .find(|mark| held.len() > mark.len() && held.starts_with(mark.as_str()))
            .map(String::len);
        if found.is_none() && self.marks.iter().any(|mark| mark.starts_with(held)) {
            return None;
        }
        self.marks.clear();
        let mut held = std::mem::take(&mut self.held);
        Some(match found {
            Some(length) => held.split_off(length),
            None => held,
        })
    }

    fn close_reasoning(&mut self, live: &Live, incomplete: bool) {
        if self.in_reasoning
            && let Some((id, _)) = self.reasoning.last()
        {
            live.owned.port.emit(RunEvent::ReasoningFinished {
                message: id.clone(),
                incomplete,
            });
            self.in_reasoning = false;
        }
    }

    fn close_text(&mut self, live: &Live, incomplete: bool) {
        if self.in_text {
            // What was held back as a possible mark is the whole text: it goes out as it came
            // (D34). It is shorter than a mark, so it is far below the payload limit.
            self.marks.clear();
            let held = std::mem::take(&mut self.held);
            if !held.is_empty() {
                self.text.push_str(&held);
                live.owned.port.emit(RunEvent::TextDelta {
                    message: self.text_id.clone(),
                    delta: held,
                });
            }
            live.owned.port.emit(RunEvent::TextFinished {
                message: self.text_id.clone(),
                incomplete,
            });
            self.in_text = false;
        }
    }

    fn close_call(&mut self, live: &Live) {
        if let Some(index) = self.current_call.take() {
            live.owned.port.emit(RunEvent::ToolCallFinished {
                call: self.calls[index].key.clone(),
            });
        }
    }

    /// Closes what is open in the library's order: the text, the tool call, the reasoning.
    fn close_all(&mut self, live: &Live, incomplete: bool) {
        self.close_text(live, incomplete);
        self.close_call(live);
        self.close_reasoning(live, incomplete);
    }
}

/// Streams the model's response into the run's events.
// One table of model events, as the brief gives it.
#[allow(clippy::too_many_lines)]
#[tracing::instrument(name = "stonetread.model", skip_all, fields(model_call_id))]
async fn stream(
    live: &mut Live,
    request: ModelRequest,
    marks: Vec<String>,
    model_call_id: u64,
    input_estimate: Option<u64>,
) -> Result<Response, Exit> {
    let signals = live.owned.signals.clone();
    let mut open = Open {
        reported_usage: None,
        input_estimate,
        text_id: MessageId::for_server(),
        text: String::new(),
        in_text: false,
        text_started: false,
        reasoning: Vec::new(),
        in_reasoning: false,
        calls: Vec::new(),
        current_call: None,
        by_index: HashMap::new(),
        early: HashMap::new(),
        marks,
        held: String::new(),
    };
    let provider = live.model.provider.clone();
    let started = tokio::select! {
        biased;
        () = signals.lost() => return Err(Exit::Lost),
        () = signals.cancelled() => {
            return Err(cut(live, &mut open, &request, model_call_id, Cut::Stopped));
        }
        started = provider.stream(request.clone()) => started,
    };
    let mut events = match started {
        Ok(events) => events,
        Err(error) => {
            return Err(cut(
                live,
                &mut open,
                &request,
                model_call_id,
                Cut::Failed(error.to_string()),
            ));
        }
    };
    let mut finish = None;
    let mut seen = 0usize;
    loop {
        let event = tokio::select! {
            biased;
            () = signals.lost() => return Err(Exit::Lost),
            () = signals.cancelled() => {
                return Err(cut(live, &mut open, &request, model_call_id, Cut::Stopped));
            }
            event = events.next() => event,
        };
        let event = match event {
            None => break,
            Some(Err(error)) => {
                return Err(cut(
                    live,
                    &mut open,
                    &request,
                    model_call_id,
                    Cut::Failed(error.to_string()),
                ));
            }
            Some(Ok(event)) => event,
        };
        seen += 1;
        if seen.is_multiple_of(ROOM_EVERY) {
            live.owned.port.room().await?;
        }
        let port = &live.owned.port;
        match event {
            ModelEvent::Reasoning(piece) => {
                if !open.in_reasoning {
                    let id = MessageId::for_server();
                    port.emit(RunEvent::ReasoningStarted {
                        message: id.clone(),
                    });
                    open.reasoning.push((id, String::new()));
                    open.in_reasoning = true;
                }
                if let Some((id, text)) = open.reasoning.last_mut() {
                    let over = limits::overflow(text.len(), &piece).map(str::to_owned);
                    let piece = over.clone().unwrap_or(piece);
                    text.push_str(&piece);
                    port.emit(RunEvent::ReasoningDelta {
                        message: id.clone(),
                        delta: piece,
                    });
                    if over.is_some() {
                        return Err(too_large(live, &mut open, &request, model_call_id));
                    }
                }
            }
            ModelEvent::Text(piece) => {
                open.close_reasoning(live, false);
                if !open.in_text {
                    port.emit(RunEvent::TextStarted {
                        message: open.text_id.clone(),
                    });
                    open.in_text = true;
                    open.text_started = true;
                }
                let Some(piece) = open.unmarked(piece) else {
                    continue;
                };
                let over = limits::overflow(open.text.len(), &piece).map(str::to_owned);
                let piece = over.clone().unwrap_or(piece);
                open.text.push_str(&piece);
                port.emit(RunEvent::TextDelta {
                    message: open.text_id.clone(),
                    delta: piece,
                });
                if over.is_some() {
                    return Err(too_large(live, &mut open, &request, model_call_id));
                }
            }
            ModelEvent::ToolCallStart { index, name, .. } => {
                // A repeated start for one index is ignored.
                if open.by_index.contains_key(&index) {
                    continue;
                }
                if let Err(error) = stonetread_core::limits::check_stored_tool_name(&name) {
                    return Err(cut(
                        live,
                        &mut open,
                        &request,
                        model_call_id,
                        Cut::Failed(error.message().to_owned()),
                    ));
                }
                open.close_reasoning(live, false);
                open.close_text(live, false);
                open.close_call(live);
                // The framework makes its own key: providers repeat theirs (storage.md "키").
                let key = ToolCallId::generate();
                port.emit(RunEvent::ToolCallStarted {
                    call: key.clone(),
                    name: name.clone(),
                    parent: Some(open.text_id.clone()),
                });
                // Pieces that came before the start are its own.
                let arguments = open.early.remove(&index).unwrap_or_default();
                if !arguments.is_empty() {
                    port.emit(RunEvent::ToolCallArgs {
                        call: key.clone(),
                        delta: arguments.clone(),
                    });
                }
                open.calls.push(Streamed {
                    key,
                    name,
                    arguments,
                });
                open.by_index.insert(index, open.calls.len() - 1);
                open.current_call = Some(open.calls.len() - 1);
            }
            ModelEvent::ToolCallArgs { index, delta } => {
                // Pieces go to the call with that index, matched by value, not position; only the open call's are streamed.
                match open.by_index.get(&index).copied() {
                    Some(position) => {
                        let call = &mut open.calls[position];
                        call.arguments.push_str(&delta);
                        if open.current_call == Some(position) {
                            port.emit(RunEvent::ToolCallArgs {
                                call: call.key.clone(),
                                delta,
                            });
                        }
                    }
                    None => open.early.entry(index).or_default().push_str(&delta),
                }
            }
            ModelEvent::Usage(reported) => open.reported_usage = Some(reported),
            ModelEvent::Finish(reason) => finish = Some(reason),
        }
    }
    let Some(finish) = finish else {
        return Err(cut(
            live,
            &mut open,
            &request,
            model_call_id,
            Cut::Failed("the model's response ended before it finished".to_owned()),
        ));
    };
    if matches!(finish, FinishReason::Length | FinishReason::ContentFilter) {
        let reason = if finish == FinishReason::Length {
            "length"
        } else {
            "content_filter"
        };
        return Err(cut(
            live,
            &mut open,
            &request,
            model_call_id,
            Cut::Incomplete { reason },
        ));
    }
    if !open.early.is_empty() {
        tracing::warn!(
            calls = open.early.len(),
            "the model sent arguments for a tool call it never started; they are dropped"
        );
    }
    open.close_all(live, false);
    let (usage, estimated) = match open.reported_usage {
        Some(usage) => (usage, false),
        None => (estimate(&request, &open, &live.tokenizer), true),
    };
    Ok(Response {
        reasoning: open.reasoning,
        text_id: open.text_id,
        text: open.text,
        calls: open.calls,
        usage,
        estimated,
        finish,
    })
}

enum Cut {
    Stopped,
    Failed(String),
    Incomplete { reason: &'static str },
}

/// A stop or a model failure while streaming: what went out is let out at once, closed as
/// cut short, and kept with any usage the model already reported, or an estimate.
fn cut(
    live: &mut Live,
    open: &mut Open,
    request: &ModelRequest,
    model_call_id: u64,
    how: Cut,
) -> Exit {
    live.owned.port.hurry();
    open.close_all(live, true);
    for (id, text) in &open.reasoning {
        let mut message = Message::reasoning(text.clone())
            .id(id.clone())
            .author(live.author.clone());
        message.incomplete = true;
        live.cut_short.push(message);
    }
    if open.text_started {
        let mut message = Message::assistant(open.text.clone())
            .id(open.text_id.clone())
            .author(live.author.clone());
        message.incomplete = true;
        live.cut_short.push(message);
    }
    let detail = match &how {
        Cut::Stopped => json!({ "cut_off": "stop" }),
        Cut::Failed(message) => json!({ "error": message }),
        Cut::Incomplete { reason } => json!({ "finish_reason": reason }),
    };
    let reported = open.reported_usage;
    let usage = reported.unwrap_or_else(|| estimate(request, open, &live.tokenizer));
    live.usage.add(usage);
    live.open_model_call = Some(ModelCallFinish {
        id: model_call_id,
        usage,
        usage_estimated: reported.is_none(),
        detail: Some(detail),
    });
    match how {
        Cut::Stopped => Exit::Cancelled,
        Cut::Failed(message) => Exit::Failed(Error::new(ErrorCode::ModelFailed, message)),
        Cut::Incomplete { reason } => Exit::Failed(Error::new(
            ErrorCode::ModelFailed,
            format!("the model returned an incomplete response ({reason})"),
        )),
    }
}

/// A step whose text or reasoning reached the store's payload limit: closed `incomplete` there,
/// and the run fails.
fn too_large(live: &mut Live, open: &mut Open, request: &ModelRequest, model_call_id: u64) -> Exit {
    cut(
        live,
        open,
        request,
        model_call_id,
        Cut::Failed(limits::ANSWER_TOO_LARGE.to_owned()),
    )
}

/// An application hook awaited inside a run, raced with the tools' token, which fires on a stop,
/// when the run is lost here, and at the shutdown deadline. A configured hook timeout
/// also ends the wait; synchronous work already running on a blocking thread can outlive it.
pub(crate) async fn hooked<T>(
    signals: &crate::body::RunSignals,
    hook: impl std::future::Future<Output = T>,
) -> Result<T, Exit> {
    let token = signals.cancel_token();
    let bounded = async {
        if let Some(timeout) = signals.hook_timeout() {
            tokio::time::timeout(timeout, hook).await.map_err(|_| {
                Exit::Failed(Error::new(
                    ErrorCode::AgentSetupFailed,
                    "the application hook timed out",
                ))
            })
        } else {
            Ok(hook.await)
        }
    };
    tokio::select! {
        biased;
        out = bounded => out,
        () = token.cancelled() => Err(if signals.is_lost() {
            Exit::Lost
        } else if signals.is_cancelled() {
            Exit::Cancelled
        } else {
            // The shutdown deadline: the taker does this part again.
            Exit::Released
        }),
    }
}

/// Nothing starts in a run that is stopped or near the end of its lease (runtime.md "run을 맡은
/// 쪽도 자기 기한을 본다"): before a model request and before tools start.
pub(crate) fn may_start(live: &Live) -> Result<(), Exit> {
    if live.owned.signals.is_cancelled() {
        return Err(Exit::Cancelled);
    }
    if !live.owned.signals.may_start_work() {
        return Err(Exit::Lost);
    }
    Ok(())
}

/// The usage of a response the provider did not report: the token count of the request for
/// the input and of the text produced for the output.
fn estimate(request: &ModelRequest, open: &Open, tokenizer: &crate::TokenCounter) -> Usage {
    let content = std::iter::once(open.text.as_str()).chain(
        open.calls
            .iter()
            .flat_map(|call| [call.name.as_str(), call.arguments.as_str()]),
    );
    tokenizer.usage(
        open.input_estimate
            .unwrap_or_else(|| token_count(request, tokenizer)),
        content,
        open.reasoning.iter().map(|(_, text)| text.as_str()),
    )
}

/// The step's messages, calls and model call usage, in one write. Returns the calls as stored.
async fn write_response(
    live: &mut Live,
    response: Response,
    model_call_id: u64,
) -> Result<Vec<StoredCall>, Exit> {
    let mut messages: Vec<Message> = response
        .reasoning
        .iter()
        .map(|(id, text)| {
            Message::reasoning(text.clone())
                .id(id.clone())
                .author(live.author.clone())
        })
        .collect();
    let calls: Vec<StoredCall> = response
        .calls
        .into_iter()
        .map(|call| {
            let (runs_on, toolset) = live.table.runs_on(&call.name);
            StoredCall {
                message_seq: u64::MAX,
                key: call.key,
                name: call.name,
                arguments: tools::stored_arguments(call.arguments),
                runs_on,
                toolset,
            }
        })
        .collect();
    let mut assistant = Message::assistant(response.text)
        .id(response.text_id)
        .author(live.author.clone());
    assistant.tool_calls = calls
        .iter()
        .map(|call| {
            let mut made =
                ToolCall::new(call.key.clone(), call.name.clone(), call.arguments.clone())
                    .runs_on(call.runs_on);
            made.toolset.clone_from(&call.toolset);
            made
        })
        .collect();
    messages.push(assistant);
    let finish_reason = match &response.finish {
        FinishReason::Stop => "stop".to_owned(),
        FinishReason::ToolCalls => "tool_calls".to_owned(),
        FinishReason::Length => "length".to_owned(),
        FinishReason::ContentFilter => "content_filter".to_owned(),
        FinishReason::Other(other) => other.clone(),
    };
    live.owned
        .port
        .commit_step(StepWrite {
            messages,
            tool_calls: calls
                .iter()
                .map(|call| NewToolCall {
                    tool_call_id: call.key.clone(),
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                    runs_on: call.runs_on,
                })
                .collect(),
            events: Vec::new(),
            model_call: Some(ModelCallFinish {
                id: model_call_id,
                usage: response.usage,
                usage_estimated: response.estimated,
                detail: Some(json!({ "finish_reason": finish_reason })),
            }),
        })
        .await?;
    live.usage.add(response.usage);
    // The provider's count only from a step it reported; an estimated step clears it.
    live.last_input_tokens = (!response.estimated).then_some(response.usage.input_tokens);
    Ok(calls)
}

/// A run that ended before its agent was assembled.
fn end_without_live(exit: Exit) -> RunEnd {
    match exit {
        Exit::Lost => RunEnd::Lost,
        Exit::Released => RunEnd::Released,
        Exit::Cancelled => RunEnd::Finished(RunFinish::new(RunStatus::Cancelled)),
        Exit::Failed(error) => {
            let mut finish = RunFinish::new(RunStatus::Failed);
            finish.error = Some(error);
            RunEnd::Finished(finish)
        }
    }
}

/// The finish. The lifecycle fills the observers, their hold and the client tool
/// clock.
async fn finish(mut live: Live, outcome: Result<RunStatus, Exit>) -> RunEnd {
    let (status, error) = match outcome {
        Ok(status) => (status, None),
        Err(Exit::Lost) => return RunEnd::Lost,
        Err(Exit::Released) => return RunEnd::Released,
        Err(Exit::Cancelled) => (RunStatus::Cancelled, None),
        Err(Exit::Failed(error)) => (RunStatus::Failed, Some(error)),
    };
    let mut finish = RunFinish::new(status);
    finish.error = error;
    finish.totals = RunTotals {
        steps: live.steps,
        usage: live.usage,
    };
    finish.model_call = live.open_model_call.take();
    if matches!(status, RunStatus::Succeeded | RunStatus::Interrupted) {
        finish.questions = std::mem::take(&mut live.finish_questions);
    }
    // A stop leaves the calls still running `unknown` (runtime.md "멈출 수 없는 도구는...
    // `unknown`으로 적는다"), with their result: a stop is final for them.
    finish.tool_call_updates = live
        .unfinished_calls
        .iter()
        .map(|call| {
            let (message, event) = tools::unknown_result(&live, call);
            live.owned.port.emit(event);
            ToolCallUpdate {
                tool_call_id: call.clone(),
                expect: vec![ToolCallStatus::Running],
                status: ToolCallStatus::Unknown,
                account: None,
                error: None,
                result: Some(message),
                allowed_by: None,
            }
        })
        .collect();
    // A read here that fails with another code than STORE_FAILED does not drop the finish: the
    // finish keeps the data it can and records the error. If retries still return STORE_FAILED,
    // the worker gives up ownership of the run.
    let mut failed: Option<Error> = None;
    if status == RunStatus::Cancelled {
        // This run's calls that never started become `cancelled` too, so a stop leaves the same
        // calls whether the body or the lifecycle saw it.
        match never_started(&live).await {
            Ok(pending) => finish.tool_call_updates.extend(pending),
            Err(Exit::Failed(error)) => failed = Some(error),
            Err(exit) => return end_without_live(exit),
        }
    }
    let mut messages = std::mem::take(&mut live.cut_short);
    match activities(&live).await {
        Ok((made, rewritten)) => {
            messages.extend(made);
            finish.activities = rewritten;
        }
        Err(Exit::Failed(error)) => failed = failed.or(Some(error)),
        Err(exit) => return end_without_live(exit),
    }
    finish.messages = messages;
    {
        let shared = live.shared();
        if shared.state_changed {
            finish.state.clone_from(&shared.state);
        }
    }
    if status == RunStatus::Succeeded && failed.is_none() {
        match summarizer::summarize(&live).await {
            Ok(summary) => finish.summary = summary,
            Err(Exit::Failed(error)) => failed = Some(error),
            Err(exit) => return end_without_live(exit),
        }
    }
    if let Some(error) = failed {
        finish.status = RunStatus::Failed;
        finish.error = Some(error);
        finish.questions.clear();
        finish.summary = None;
    }
    RunEnd::Finished(finish)
}

/// `pending` → `cancelled` for every call of this run still `pending` (written by a step, never
/// gated or started).
async fn never_started(live: &Live) -> Result<Vec<ToolCallUpdate>, Exit> {
    let query = ToolCallQuery::new(&live.owned.record.scope)
        .run(live.owned.record.run_id.clone())
        .statuses([ToolCallStatus::Pending]);
    let calls = read(|| live.store().tool_calls(&query)).await?;
    Ok(calls
        .into_iter()
        .map(|call| ToolCallUpdate {
            tool_call_id: call.tool_call_id,
            expect: vec![ToolCallStatus::Pending],
            status: ToolCallStatus::Cancelled,
            account: None,
            error: None,
            result: None,
            allowed_by: None,
        })
        .collect())
}

/// The activities this run made (new messages) and the ones an earlier run made that it changed
/// (rewritten on their stored content).
async fn activities(live: &Live) -> Result<(Vec<Message>, Vec<(MessageId, JsonObject)>), Exit> {
    let entries: Vec<(MessageId, ActivitySoFar)> = live
        .shared()
        .activities
        .iter()
        .map(|(id, entry)| (id.clone(), entry.clone()))
        .collect();
    if entries.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    // The stored content of the activities an earlier run made, read once.
    let unread = entries
        .iter()
        .any(|(_, entry)| !entry.made_here && entry.content.is_none());
    let stored: HashMap<MessageId, JsonObject> = if unread {
        let query = MessageQuery::new(&live.owned.record.scope).roles([Role::Activity]);
        read(|| live.store().messages(&query))
            .await?
            .into_iter()
            .filter_map(|stored| {
                let id = stored.message.id.clone();
                stored
                    .message
                    .activity
                    .map(|activity| (id, activity.content))
            })
            .collect()
    } else {
        HashMap::new()
    };
    let mut made = Vec::new();
    let mut rewritten = Vec::new();
    for (id, entry) in entries {
        let mut content = entry
            .content
            .clone()
            .or_else(|| stored.get(&id).cloned())
            .unwrap_or_default();
        for patch in &entry.pending_patches {
            content = crate::tool_host::apply_patch(&content, patch).unwrap_or_else(|| {
                tracing::warn!(message = %id, "an activity patch does not apply; it is dropped");
                content.clone()
            });
        }
        if entry.made_here {
            made.push(
                Message::activity(entry.kind.clone(), content)
                    .id(id)
                    .author(live.author.clone()),
            );
        } else {
            rewritten.push((id, content));
        }
    }
    Ok((made, rewritten))
}
