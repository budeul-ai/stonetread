//! One run: an agent answering one request.
//!
//! The loop is the usual one. Ask the model; if it called tools, run them and ask again;
//! stop when it answers without calling any. What is particular here is where a run can
//! stop short of that, and what it leaves behind each time:
//!
//! - A tool whose gate asks for a person ends the run on an interrupt. Everything needed
//!   to go on is in the store, so no task waits; the answer starts a new run.
//! - A tool the client runs ends the run with the call pending.
//! - A stop request ends it where it is, keeping what was written so far.
//!
//! Messages are stored as each one completes, so a run that dies keeps what it finished.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use futures::StreamExt;
use serde_json::{Value, json};
use stonetread_core::agent::{Agent, JournalRead};
use stonetread_core::error::Error;
use stonetread_core::event::{Interrupt, Outcome, RunEvent, reason};
use stonetread_core::id::{Author, InterruptId, MessageId, RunId, ToolCallId};
use stonetread_core::message::{Message, ToolCall};
use stonetread_core::model::{
    ChatMessage, FinishReason, ModelEvent, ModelParams, ModelRequest, ResolvedModel, Thinking,
    ToolSpec, Usage,
};
use stonetread_core::store::{
    InterruptRecord, InterruptStatus, JournalQuery, ModelCallPurpose, ModelCallRecord, NewCompaction,
    RunFinish, RunRecord, RunStatus, Store, ToolCallStatus, ToolCallUpdate,
};
use stonetread_core::tool::{Ask, Gate, Tool, ToolContext, ToolError, ToolOutput};
use stonetread_agui::RunEmitter;
use tokio_util::sync::CancellationToken;

use crate::context::{self, Names, Working};
use crate::digest;

const MEMORY_INDEX: &str = "MEMORY.md";
const COMPACTING: &str = "Compacting context";
const SUMMARIZE: &str = "Summarize the conversation below so that the work can go on from the \
    summary alone. Keep what was asked and decided, facts, numbers and names, what was done with \
    which tools and what came back, and what is still open. Write in the language of the \
    conversation. Add nothing that is not in it.";

/// How a run ended.
#[derive(Debug, Clone, PartialEq)]
pub struct RunResult {
    pub id: RunId,
    pub status: RunStatus,
    /// How it ended, when it did not fail.
    pub outcome: Option<Outcome>,
    /// A failed run's code and message.
    pub error: Option<(String, String)>,
    pub usage: Usage,
    /// How many model requests the run made.
    pub steps: u32,
    /// The text the run ended on.
    pub answer: String,
}

enum Ending {
    Success,
    PendingToolCalls(Vec<ToolCallId>),
    Interrupt(Vec<Interrupt>),
    Cancelled,
}

/// What the model produced in one request.
struct Turn {
    id: MessageId,
    text: String,
    reasoning: Option<(MessageId, String)>,
    calls: Vec<ToolCall>,
}

/// The parts of the stream that have been opened and not closed yet.
#[derive(Default)]
struct Open {
    reasoning: Option<MessageId>,
    text: Option<MessageId>,
    tool: Option<ToolCallId>,
}

pub(crate) struct RunTask {
    pub store: Arc<dyn Store>,
    pub emitter: RunEmitter,
    pub agent: Agent,
    pub model: ResolvedModel,
    pub record: RunRecord,
    pub client_tools: Vec<ToolSpec>,
    pub names: Names,
    /// The answers this run resumes with.
    pub answered: Vec<InterruptRecord>,
    pub cancel: CancellationToken,
    pub progress: Progress,
}

/// What a run has done so far.
#[derive(Default)]
pub(crate) struct Progress {
    usage: Usage,
    steps: u32,
    /// The thread's shared state, when a tool changed it.
    state: Arc<Mutex<Option<Value>>>,
    open: Open,
    /// What the run was asked, and what it last said.
    request: Option<String>,
    answer: String,
    tools_used: Vec<String>,
    /// The size of the last request, as the provider counted it.
    last_input_tokens: u64,
}

fn approval_schema() -> stonetread_core::JsonObject {
    json!({
        "type": "object",
        "properties": { "approved": { "type": "boolean" } },
        "required": ["approved"],
    })
    .as_object()
    .cloned()
    .unwrap_or_default()
}

/// Runs a tool so that neither a stop request nor a panic in the tool takes the run with it.
async fn call_tool(tool: Arc<dyn Tool>, arguments: Value, ctx: ToolContext) -> Result<ToolOutput, ToolError> {
    let cancel = ctx.cancel.clone();
    let call = tokio::spawn(async move { tool.call(arguments, &ctx).await });
    let abort = call.abort_handle();
    tokio::select! {
        joined = call => joined.unwrap_or_else(|_| Err(ToolError::new("the tool crashed"))),
        () = cancel.cancelled() => {
            abort.abort();
            Err(ToolError::new("the run was stopped before the tool finished"))
        }
    }
}

fn failure(error: &ToolError) -> String {
    format!("Error: {error}")
}

impl RunTask {
    fn emit(&self, event: RunEvent) {
        self.emitter.emit(event);
    }

    fn author(&self) -> Author {
        self.agent.author.clone()
    }

    fn close_reasoning(&mut self) {
        if let Some(message) = self.progress.open.reasoning.take() {
            self.emit(RunEvent::ReasoningFinished { message });
        }
    }

    fn close_text(&mut self) {
        if let Some(message) = self.progress.open.text.take() {
            self.emit(RunEvent::TextFinished { message });
        }
    }

    fn close_tool(&mut self) {
        if let Some(call) = self.progress.open.tool.take() {
            self.emit(RunEvent::ToolCallFinished { call });
        }
    }

    /// Closes whatever is open, innermost first, so the stream is well formed however the
    /// run ends.
    fn close_all(&mut self) {
        self.close_tool();
        self.close_text();
        self.close_reasoning();
    }

    pub(crate) async fn execute(mut self) -> RunResult {
        let ending = self.drive().await;
        self.finish(ending).await
    }

    async fn drive(&mut self) -> Result<Ending, Error> {
        let mut working = self.load().await?;
        self.progress.request = context::last_request(&self.agent, &working.messages);
        self.apply_answers(&mut working).await?;
        self.deliver_journal(&mut working).await?;
        let memory =
            self.store.memory_read(&self.record.scope, MEMORY_INDEX).await?.map(|document| document.content);
        loop {
            if self.cancel.is_cancelled() {
                return Ok(Ending::Cancelled);
            }
            if self.progress.steps >= self.agent.limits.max_steps {
                return Err(Error::StepLimit(self.agent.limits.max_steps));
            }
            self.progress.steps += 1;
            self.compact_if_needed(&mut working, memory.as_deref()).await;
            let request = self.request(&working, memory.as_deref());
            let Some(turn) = self.model_turn(request, &mut working).await? else {
                return Ok(Ending::Cancelled);
            };
            if turn.calls.is_empty() {
                self.progress.answer = turn.text;
                return Ok(Ending::Success);
            }
            if !turn.text.is_empty() {
                self.progress.answer.clone_from(&turn.text);
            }
            if let Some(ending) = self.run_tools(&turn.calls, &mut working).await? {
                return Ok(ending);
            }
        }
    }

    /// The thread as this run starts from it: the latest summary and what came after.
    async fn load(&self) -> Result<Working, Error> {
        let compaction = self.store.latest_compaction(&self.record.thread).await?;
        let after = compaction.as_ref().map_or(0, |compaction| compaction.through_seq);
        let messages = self.store.messages(&self.record.thread, after).await?;
        Ok(Working { summary: compaction.map(|compaction| compaction.summary), messages })
    }

    /// Adds messages this run produced to the thread, and to what the run works with.
    async fn keep(&self, working: &mut Working, messages: Vec<Message>) -> Result<Vec<u64>, Error> {
        if messages.is_empty() {
            return Ok(Vec::new());
        }
        let stored =
            self.store.append_messages(&self.record.thread, Some(&self.record.id), messages).await?;
        let seqs = stored.iter().map(|message| message.seq).collect();
        working.messages.extend(stored);
        Ok(seqs)
    }

    /// Gives the agent what it finished in the scope's other threads since it was last in
    /// this one, as a message only it reads. The message stays in the thread, so later
    /// runs here read it as part of the conversation and are not told twice.
    async fn deliver_journal(&self, working: &mut Working) -> Result<(), Error> {
        let policy = &self.agent.context;
        let agent = match policy.journal {
            JournalRead::None => return Ok(()),
            JournalRead::Own => Some(self.agent.key.clone()),
            JournalRead::Scope => None,
        };
        let query = JournalQuery {
            after_seq: self.record.journal_seq_seen,
            through_seq: self.record.journal_seq_read,
            agent,
            exclude_thread: Some(self.record.thread.clone()),
            limit: policy.journal_max_entries,
        };
        let entries = self.store.journal(&self.record.scope, query).await?;
        if entries.is_empty() {
            return Ok(());
        }
        let delivery =
            Message::context(MessageId::generate(), self.agent.key.clone(), context::journal_delivery(&entries));
        self.keep(working, vec![delivery]).await?;
        Ok(())
    }

    fn tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.agent.tools.iter().find(|tool| tool.spec().name == name).cloned()
    }

    fn tool_context(&self, call: &ToolCallId) -> ToolContext {
        let emitter = self.emitter.clone();
        let state = Arc::clone(&self.progress.state);
        ToolContext::new(
            self.record.thread.clone(),
            self.record.id.clone(),
            self.record.scope.clone(),
            self.agent.key.clone(),
            self.record.initiator.clone(),
            call.clone(),
            None,
            self.cancel.clone(),
            Arc::clone(&self.store),
            Arc::new(move |event| {
                // A tool that changes the shared state says so with an event; keep the
                // latest so it is stored with the run.
                if let RunEvent::State { state: value } = &event {
                    *state.lock().unwrap_or_else(PoisonError::into_inner) = Some(value.clone());
                }
                emitter.emit(event);
            }),
        )
    }

    /// The request for the next step: the system prompt, the thread as the agent reads
    /// it, and the tools it may call.
    fn request(&self, working: &Working, memory: Option<&str>) -> ModelRequest {
        let projected = context::project(&self.agent, working, &self.names);
        let several_voices = projected.iter().any(|message| {
            matches!(message, ChatMessage::User { content } if content.starts_with('['))
        });
        let system = context::system_prompt(&self.agent, memory, several_voices);
        let mut messages = Vec::with_capacity(projected.len() + 1);
        if !system.is_empty() {
            messages.push(ChatMessage::system(system));
        }
        messages.extend(projected);

        let mut tools: Vec<ToolSpec> = self.agent.tools.iter().map(|tool| tool.spec()).collect();
        // A client's tool does not replace a server tool of the same name.
        for tool in &self.client_tools {
            if !tools.iter().any(|known| known.name == tool.name) {
                tools.push(tool.clone());
            }
        }
        ModelRequest { model: self.model.model.clone(), messages, tools, params: self.params() }
    }

    /// The model's own settings with the agent's over them.
    fn params(&self) -> ModelParams {
        let (base, agent) = (&self.model.info.params, &self.agent.params);
        let mut extra = base.extra.clone();
        extra.extend(agent.extra.clone());
        ModelParams {
            temperature: agent.temperature.or(base.temperature),
            top_p: agent.top_p.or(base.top_p),
            max_tokens: agent.max_tokens.or(base.max_tokens),
            thinking: match self.model.info.thinking {
                Thinking::Optional => agent.thinking.or(base.thinking),
                // A model that cannot be told is not told.
                Thinking::Always | Thinking::Never => None,
            },
            extra,
        }
    }

    /// Replaces the start of the thread with a summary when the next request would fill
    /// too much of the model's context window. A failure leaves the thread as it is.
    async fn compact_if_needed(&mut self, working: &mut Working, memory: Option<&str>) {
        let request = self.request(working, memory);
        let estimate =
            u64::from(context::estimate_tokens(&request.messages)).max(self.progress.last_input_tokens);
        let window = f64::from(self.model.info.context_window);
        #[allow(clippy::cast_precision_loss)] // Token counts are far below 2^52.
        if (estimate as f64) < window * f64::from(self.agent.context.compact_at) {
            return;
        }
        let Some(cut) = context::compaction_cut(&working.messages, self.agent.context.keep_recent) else {
            return;
        };
        self.emit(RunEvent::StepStarted { name: COMPACTING.into() });
        if let Err(error) = self.compact(working, cut, estimate).await {
            tracing::warn!(run = %self.record.id, %error, "the thread could not be compacted; going on as it is");
        }
        self.emit(RunEvent::StepFinished { name: COMPACTING.into() });
    }

    async fn compact(&mut self, working: &mut Working, cut: usize, tokens_before: u64) -> Result<(), Error> {
        let text = context::render_for_summary(working.summary.as_deref(), &working.messages[..cut], &self.names);
        let request = ModelRequest {
            model: self.model.model.clone(),
            messages: vec![ChatMessage::system(SUMMARIZE), ChatMessage::user(text)],
            tools: Vec::new(),
            params: ModelParams {
                thinking: (self.model.info.thinking == Thinking::Optional).then_some(false),
                ..ModelParams::default()
            },
        };
        let started = Instant::now();
        let mut stream = self.model.provider.stream(request).await?;
        let (mut summary, mut usage) = (String::new(), Usage::default());
        while let Some(event) = stream.next().await {
            match event? {
                ModelEvent::Text(piece) => summary.push_str(&piece),
                ModelEvent::Usage(reported) => usage = reported,
                _ => {}
            }
        }
        if summary.trim().is_empty() {
            return Err(Error::Invalid("the model returned an empty summary".into()));
        }
        self.record_call(ModelCallPurpose::Compaction, usage, started, None, None).await;
        self.progress.usage.add(usage);
        self.store
            .save_compaction(
                &self.record.thread,
                NewCompaction {
                    through_seq: working.messages[cut - 1].seq,
                    summary: summary.clone(),
                    model: Some(self.model.model.clone()),
                    run: Some(self.record.id.clone()),
                    tokens_before: u32::try_from(tokens_before).ok(),
                    tokens_after: None,
                },
            )
            .await?;
        working.summary = Some(summary);
        working.messages.drain(..cut);
        // The next request is smaller than the last one the provider counted.
        self.progress.last_input_tokens = 0;
        Ok(())
    }

    async fn record_call(
        &self,
        purpose: ModelCallPurpose,
        usage: Usage,
        started: Instant,
        first_token: Option<u32>,
        finish: Option<&FinishReason>,
    ) {
        let record = ModelCallRecord {
            run: self.record.id.clone(),
            step: self.progress.steps,
            purpose,
            provider: self.model.provider.name().to_owned(),
            model: self.model.model.clone(),
            usage,
            first_token_ms: first_token,
            duration_ms: u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX),
            finish_reason: finish.map(|reason| format!("{reason:?}").to_lowercase()),
            error_code: None,
        };
        if let Err(error) = self.store.record_model_call(record).await {
            tracing::warn!(run = %self.record.id, %error, "a model call could not be recorded");
        }
    }

    /// Sends one request and streams what comes back. `None` when the run was stopped
    /// while the model was answering; what it had written by then is kept.
    async fn model_turn(&mut self, request: ModelRequest, working: &mut Working) -> Result<Option<Turn>, Error> {
        let started = Instant::now();
        let cancel = self.cancel.clone();
        let mut stream = tokio::select! {
            stream = self.model.provider.stream(request) => stream?,
            () = cancel.cancelled() => return Ok(None),
        };
        let id = MessageId::generate();
        let (mut text, mut reasoning) = (String::new(), String::new());
        let mut reasoning_id = None;
        // The calls of this turn by the model's index for them, in the order they began.
        let mut calls: Vec<(u32, ToolCall)> = Vec::new();
        let (mut usage, mut finish, mut first_token) = (Usage::default(), None, None);
        let mut stopped = false;
        loop {
            let event = tokio::select! {
                event = stream.next() => event,
                () = cancel.cancelled() => { stopped = true; break; }
            };
            let Some(event) = event else { break };
            first_token.get_or_insert_with(|| u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX));
            match event? {
                ModelEvent::Reasoning(piece) => {
                    let message = match &self.progress.open.reasoning {
                        Some(message) => message.clone(),
                        None => {
                            let message = MessageId::generate();
                            self.emit(RunEvent::ReasoningStarted { message: message.clone() });
                            self.progress.open.reasoning = Some(message.clone());
                            reasoning_id = Some(message.clone());
                            message
                        }
                    };
                    reasoning.push_str(&piece);
                    self.emit(RunEvent::ReasoningDelta { message, delta: piece });
                }
                ModelEvent::Text(piece) => {
                    self.close_reasoning();
                    if self.progress.open.text.is_none() {
                        self.emit(RunEvent::TextStarted { message: id.clone() });
                        self.progress.open.text = Some(id.clone());
                    }
                    text.push_str(&piece);
                    self.emit(RunEvent::TextDelta { message: id.clone(), delta: piece });
                }
                ModelEvent::ToolCallStart { index, id: call, name } => {
                    self.close_reasoning();
                    self.close_text();
                    self.close_tool();
                    let call = ToolCallId::new(call);
                    let title = self.tool(&name).and_then(|tool| tool.title());
                    self.emit(RunEvent::ToolCallStarted {
                        call: call.clone(),
                        name: name.clone(),
                        parent: Some(id.clone()),
                        title: title.clone(),
                    });
                    self.progress.open.tool = Some(call.clone());
                    calls.push((index, ToolCall { id: call, name, arguments: String::new(), title }));
                }
                ModelEvent::ToolCallArgs { index, delta } => {
                    if let Some((_, call)) = calls.iter_mut().find(|(known, _)| *known == index) {
                        call.arguments.push_str(&delta);
                        // Pieces for a call that is no longer the open one are kept but
                        // not streamed: the call's events have already been closed.
                        if self.progress.open.tool.as_ref() == Some(&call.id) {
                            let call = call.id.clone();
                            self.emit(RunEvent::ToolCallArgs { call, delta });
                        }
                    }
                }
                ModelEvent::Usage(reported) => usage = reported,
                ModelEvent::Finish(reason) => finish = Some(reason),
            }
        }
        self.close_all();
        self.record_call(ModelCallPurpose::Turn, usage, started, first_token, finish.as_ref()).await;
        self.progress.usage.add(usage);
        self.progress.last_input_tokens = usage.input_tokens;

        let author = self.author();
        let mut produced = Vec::new();
        let reasoning = reasoning_id.filter(|_| !reasoning.is_empty()).map(|message| (message, reasoning));
        if let Some((message, thought)) = &reasoning {
            produced.push(Message::reasoning(message.clone(), thought.clone()).by(author.clone()));
        }
        // A stopped turn keeps its text. Its tool calls did not finish arriving and are dropped.
        let calls: Vec<ToolCall> = if stopped { Vec::new() } else { calls.into_iter().map(|(_, call)| call).collect() };
        if !text.is_empty() || !calls.is_empty() {
            produced.push(Message::assistant(id.clone(), text.clone(), calls.clone()).by(author));
        }
        self.keep(working, produced).await?;
        if stopped {
            self.progress.answer = text;
            return Ok(None);
        }
        Ok(Some(Turn { id, text, reasoning, calls }))
    }

    fn interrupt(&self, kind: &str, call: &ToolCall, ask: Ask) -> Interrupt {
        let mut metadata = ask.metadata;
        metadata.entry("tool").or_insert_with(|| json!(call.name));
        Interrupt {
            id: InterruptId::generate(),
            reason: kind.into(),
            tool_call: Some(call.id.clone()),
            message: Some(ask.message),
            response_schema: ask.response_schema.or_else(|| (kind == reason::TOOL_CALL).then(approval_schema)),
            metadata,
            expires_at: None,
        }
    }

    async fn mark(&self, call: &ToolCallId, status: ToolCallStatus, client: bool, result_seq: Option<u64>) {
        let update = ToolCallUpdate { status, client, result_seq, error: None };
        if let Err(error) = self.store.update_tool_call(&self.record.thread, call, update).await {
            tracing::warn!(run = %self.record.id, %call, %error, "a tool call's status could not be recorded");
        }
    }

    /// Emits and keeps a tool call's result.
    fn result_message(&self, call: &ToolCallId, content: String) -> Message {
        let message = MessageId::generate();
        self.emit(RunEvent::ToolResult { message: message.clone(), call: call.clone(), content: content.clone() });
        Message::tool(message, call.clone(), content).by(self.author())
    }

    fn take_state(&self, output: &ToolOutput) {
        if let Some(state) = &output.state {
            *self.progress.state.lock().unwrap_or_else(PoisonError::into_inner) = Some(state.clone());
            self.emit(RunEvent::State { state: state.clone() });
        }
    }

    /// Runs the tool calls of a turn. Returns how the run ends when it cannot go on to
    /// the next step: a call waits for a person, or for the client.
    async fn run_tools(&mut self, calls: &[ToolCall], working: &mut Working) -> Result<Option<Ending>, Error> {
        let mut results: Vec<Option<Message>> = calls.iter().map(|_| None).collect();
        let mut failed: Vec<bool> = vec![false; calls.len()];
        let mut interrupts = Vec::new();
        let mut for_client = Vec::new();
        let mut to_run = Vec::new();
        for (index, call) in calls.iter().enumerate() {
            let Some(tool) = self.tool(&call.name) else {
                if self.client_tools.iter().any(|tool| tool.name == call.name) {
                    self.mark(&call.id, ToolCallStatus::Pending, true, None).await;
                    for_client.push(call.id.clone());
                } else {
                    let content = format!("Error: there is no tool named `{}`.", call.name);
                    results[index] = Some(self.result_message(&call.id, content));
                    failed[index] = true;
                }
                continue;
            };
            let raw = if call.arguments.trim().is_empty() { "{}" } else { call.arguments.as_str() };
            let arguments: Value = match serde_json::from_str(raw) {
                Ok(arguments) => arguments,
                Err(error) => {
                    let content = format!(
                        "Error: the arguments are not valid JSON ({error}). Call the tool again with valid JSON."
                    );
                    results[index] = Some(self.result_message(&call.id, content));
                    failed[index] = true;
                    continue;
                }
            };
            let ctx = self.tool_context(&call.id);
            match tool.gate(&arguments, &ctx) {
                Gate::Open => to_run.push((index, tool, arguments, ctx)),
                Gate::Approval(ask) => {
                    self.mark(&call.id, ToolCallStatus::AwaitingApproval, false, None).await;
                    interrupts.push(self.interrupt(reason::TOOL_CALL, call, ask));
                }
                Gate::Input(ask) => {
                    self.mark(&call.id, ToolCallStatus::AwaitingApproval, false, None).await;
                    interrupts.push(self.interrupt(reason::INPUT, call, ask));
                }
            }
        }

        // The calls that may run do, side by side. Each result goes out as it comes back.
        let limit = self.agent.limits.max_parallel_tools;
        let mut running = futures::stream::iter(to_run)
            .map(|(index, tool, arguments, ctx)| async move { (index, call_tool(tool, arguments, ctx).await) })
            .buffer_unordered(limit);
        while let Some((index, output)) = running.next().await {
            let call = &calls[index];
            self.progress.tools_used.push(call.name.clone());
            let content = match output {
                Ok(output) => {
                    self.take_state(&output);
                    output.content
                }
                Err(error) => {
                    failed[index] = true;
                    failure(&error)
                }
            };
            results[index] = Some(self.result_message(&call.id, content));
        }
        drop(running);

        // Results are kept in the order of their calls, whatever order they came back in.
        let answered: Vec<usize> = (0..calls.len()).filter(|index| results[*index].is_some()).collect();
        let seqs = self.keep(working, results.into_iter().flatten().collect()).await?;
        for (index, seq) in answered.into_iter().zip(seqs) {
            let status = if failed[index] { ToolCallStatus::Failed } else { ToolCallStatus::Succeeded };
            self.mark(&calls[index].id, status, false, Some(seq)).await;
        }

        if self.cancel.is_cancelled() {
            return Ok(Some(Ending::Cancelled));
        }
        if !interrupts.is_empty() {
            return Ok(Some(Ending::Interrupt(interrupts)));
        }
        if !for_client.is_empty() {
            return Ok(Some(Ending::PendingToolCalls(for_client)));
        }
        Ok(None)
    }

    /// Turns the answers this run resumes with into the results of the calls that were
    /// waiting on them. An approved call runs now; a refused one does not.
    async fn apply_answers(&mut self, working: &mut Working) -> Result<(), Error> {
        let answered = std::mem::take(&mut self.answered);
        if answered.is_empty() {
            return Ok(());
        }
        let known: HashMap<ToolCallId, ToolCall> = working
            .messages
            .iter()
            .flat_map(|stored| stored.message.tool_calls.iter())
            .map(|call| (call.id.clone(), call.clone()))
            .collect();
        let mut produced = Vec::new();
        let mut statuses = Vec::new();
        for record in &answered {
            let Some(call) = record.interrupt.tool_call.as_ref().and_then(|id| known.get(id)) else {
                continue;
            };
            let resolved = record.status == InterruptStatus::Resolved;
            let (content, status) = if record.interrupt.reason == reason::INPUT {
                let content = match (&record.response, resolved) {
                    (Some(Value::String(text)), true) => text.clone(),
                    (Some(payload), true) => payload.to_string(),
                    _ => json!({ "cancelled": true }).to_string(),
                };
                (content, ToolCallStatus::Succeeded)
            } else if resolved && approved(record.response.as_ref()) {
                self.run_approved(call).await
            } else if resolved {
                (json!({ "approved": false }).to_string(), ToolCallStatus::Rejected)
            } else {
                (json!({ "approved": false, "cancelled": true }).to_string(), ToolCallStatus::Cancelled)
            };
            produced.push(self.result_message(&call.id, content));
            statuses.push((call.id.clone(), status));
        }
        let seqs = self.keep(working, produced).await?;
        for ((call, status), seq) in statuses.into_iter().zip(seqs) {
            self.mark(&call, status, false, Some(seq)).await;
        }
        Ok(())
    }

    /// Runs a call a person approved. The result says it was approved, so a client can
    /// show the approval, and carries what the tool returned for the model to read.
    async fn run_approved(&mut self, call: &ToolCall) -> (String, ToolCallStatus) {
        let Some(tool) = self.tool(&call.name) else {
            let error = format!("the tool `{}` is no longer available", call.name);
            return (json!({ "approved": true, "error": error }).to_string(), ToolCallStatus::Failed);
        };
        let raw = if call.arguments.trim().is_empty() { "{}" } else { call.arguments.as_str() };
        let arguments = serde_json::from_str(raw).unwrap_or(Value::Null);
        self.progress.tools_used.push(call.name.clone());
        match call_tool(tool, arguments, self.tool_context(&call.id)).await {
            Ok(output) => {
                self.take_state(&output);
                (json!({ "approved": true, "result": output.content }).to_string(), ToolCallStatus::Succeeded)
            }
            Err(error) => {
                (json!({ "approved": true, "error": error.to_string() }).to_string(), ToolCallStatus::Failed)
            }
        }
    }

    /// Ends the run: closes the stream, writes how it ended to the store, and only then
    /// tells the clients. A client that sees the run finished can rely on everything the
    /// run leaves behind being there.
    async fn finish(mut self, ending: Result<Ending, Error>) -> RunResult {
        self.close_all();
        let usage = self.progress.usage;
        let (status, outcome, error, interrupts) = match ending {
            Ok(Ending::Success) => (RunStatus::Succeeded, Some(Outcome::Success), None, Vec::new()),
            Ok(Ending::PendingToolCalls(calls)) => {
                (RunStatus::Succeeded, Some(Outcome::PendingToolCalls { calls }), None, Vec::new())
            }
            Ok(Ending::Interrupt(interrupts)) => (
                RunStatus::Interrupted,
                Some(Outcome::Interrupt { interrupts: interrupts.clone() }),
                None,
                interrupts,
            ),
            Ok(Ending::Cancelled) | Err(Error::Cancelled) => {
                self.emitter.hurry();
                (RunStatus::Cancelled, Some(Outcome::Cancelled), None, Vec::new())
            }
            Err(error) => {
                tracing::warn!(run = %self.record.id, %error, "the run failed");
                (RunStatus::Failed, None, Some((error.code().to_owned(), error.to_string())), Vec::new())
            }
        };
        // Only a run that finished its work leaves a digest for the runs after it.
        let finished = matches!(outcome, Some(Outcome::Success));
        let said_or_did = !self.progress.answer.trim().is_empty() || !self.progress.tools_used.is_empty();
        let digest = (finished && self.agent.context.digest && said_or_did).then(|| {
            digest::run_digest(
                self.progress.request.as_deref(),
                &self.progress.answer,
                &self.progress.tools_used,
                self.agent.context.digest_max_chars,
            )
        });
        let state = self.progress.state.lock().unwrap_or_else(PoisonError::into_inner).take();

        self.emitter.drained().await;
        let finish = RunFinish { status, error: error.clone(), usage, steps: self.progress.steps, state, digest, interrupts };
        let (status, outcome, error) = match self.store.finish_run(&self.record.id, finish).await {
            Ok(_) => (status, outcome, error),
            Err(store_error) => {
                tracing::error!(run = %self.record.id, error = %store_error, "the run's end could not be stored");
                (RunStatus::Failed, None, Some((store_error.code().to_owned(), store_error.to_string())))
            }
        };
        self.emit(match (&outcome, &error) {
            (Some(outcome), _) => RunEvent::RunFinished { outcome: outcome.clone(), usage },
            (None, Some((code, message))) => {
                RunEvent::RunFailed { code: code.clone(), message: message.clone(), usage }
            }
            (None, None) => RunEvent::RunFailed { code: "internal_error".into(), message: String::new(), usage },
        });
        self.emitter.drained().await;
        RunResult {
            id: self.record.id.clone(),
            status,
            outcome,
            error,
            usage,
            steps: self.progress.steps,
            answer: std::mem::take(&mut self.progress.answer),
        }
    }
}

/// Whether an answer's payload approves: `{"approved": true}`.
fn approved(payload: Option<&Value>) -> bool {
    payload.and_then(|payload| payload.get("approved")).and_then(Value::as_bool).unwrap_or(false)
}
