//! One step owns the model-call reservation from `begin_step` until the atomic write of
//! its messages and tool calls. If the run ends first, `finish_run` closes the reservation.

use std::collections::HashMap;

use serde_json::{Value, json};
use stonetread_core::model::ModelToolContext;
use stonetread_core::{
    ErrorCode, FinishReason, Message, MessageQuery, ModelCallFinish, ModelCallPurpose,
    ModelCallStart, ModelRequest, NewToolCall, QuestionId, QuestionQuery, QuestionRecord, Role,
    StepStart, StepWrite, StoredMessage, ToolCall, ToolCallId, ToolCallQuery, ToolCallRecord,
    Usage,
};

use super::stream::{self, Response};
use super::{CompactionMode, Exit, Live, ToolHistory, may_start, read};
use crate::compactor;
use crate::context::{ContextInput, build_request};
use crate::tools::{self, StoredCall};

/// Return the tool calls only after the step and its usage are durable.
pub(super) async fn run(
    live: &mut Live,
    history: &mut Vec<StoredMessage>,
    tool_history: &mut ToolHistory,
) -> Result<Vec<StoredCall>, Exit> {
    let mut pending = Pending::begin(live).await?;
    let result = pending.execute(live, history, tool_history).await;
    if let Err(exit) = &result {
        pending.abort(live, exit);
    }
    result
}

/// A reservation is made before the window and optional summary are ready. Only the
/// actual provider call counts as a dispatch, even if waiting for its stream is cancelled.
pub(super) struct Pending {
    finish: ModelCallFinish,
    dispatched: bool,
}

impl Pending {
    async fn begin(live: &mut Live) -> Result<Self, Exit> {
        live.progress.admit()?;
        let input = live
            .owned
            .port
            .begin_step(StepStart {
                merge_queued: live.snapshot.read_messages_while_running,
                model_call: ModelCallStart {
                    purpose: ModelCallPurpose::Step,
                    step: live.progress.step() + 1,
                    provider: live.model().provider.name().to_owned(),
                    model: live.model().model.clone(),
                },
            })
            .await?;
        live.progress.totals.steps += 1;
        // After a lost reply only these two are known.
        let boundary = input.input_through_seq;
        live.progress.boundary = boundary;
        live.table.begin_step(boundary);
        Ok(Self {
            finish: ModelCallFinish {
                id: input.model_call_id,
                usage: Usage::default(),
                usage_estimated: false,
                detail: None,
            },
            dispatched: false,
        })
    }

    pub(super) fn id(&self) -> u64 {
        self.finish.id
    }

    pub(super) fn was_dispatched(&self) -> bool {
        self.dispatched
    }

    pub(super) fn mark_dispatched(&mut self) {
        self.dispatched = true;
        // If counting the tokens itself fails, the zero usage is also an estimate.
        self.finish.usage_estimated = true;
    }

    pub(super) fn record_usage(&mut self, usage: Usage, estimated: bool) {
        self.finish.usage = usage;
        self.finish.usage_estimated = estimated;
    }

    pub(super) fn cut_short(&mut self, detail: Value) {
        self.finish.detail = Some(detail);
    }

    fn abort(mut self, live: &mut Live, exit: &Exit) {
        let reason = match exit {
            // On an explicit refusal we still hold the fence. Only counters are
            // carried over to the failure finish, never the rejected payload.
            Exit::Lost if live.owned.signals.refusal().is_some() => None,
            // The next owner repairs the previous attempt's open calls.
            Exit::Lost | Exit::Released => return,
            Exit::Cancelled => Some("cancelled"),
            Exit::Failed(error) if error.code() == ErrorCode::BudgetExceeded => {
                Some("operation_token_budget")
            }
            Exit::Failed(_) => Some("failed"),
        };
        if let Some(reason) = reason
            && self.finish.detail.is_none()
        {
            self.finish.detail = Some(json!({ "dispatched": self.dispatched, "reason": reason }));
        }
        live.progress.record_usage(self.finish.usage);
        live.pending.open_model_call = Some(self.finish);
    }

    async fn execute(
        &mut self,
        live: &mut Live,
        history: &mut Vec<StoredMessage>,
        tool_history: &mut ToolHistory,
    ) -> Result<Vec<StoredCall>, Exit> {
        let boundary = live.progress.boundary();
        let mut window = read_window(live, boundary, std::mem::take(history)).await?;
        let capture = ModelToolContext::for_step(live.model_start());
        let mut context = capture.clone();
        let (mut request, mut marks, mut parts) = request_of(live, &window, &mut context);
        let mut input_estimate = None;
        if !matches!(live.compaction, CompactionMode::Off) {
            let (measured, tokens) = live
                .tokenizer
                .preflight(request)
                .await
                .map_err(Exit::Failed)?;
            if compactor::maybe_compact(live, &window, tokens).await? {
                window = read_window(live, boundary, window.into_history()).await?;
                (request, marks, parts) = request_of(live, &window, &mut context);
            } else {
                request = measured;
                input_estimate = Some(tokens);
            }
        }
        let context = tool_history
            .context(live, &window, &request, context)
            .await?;
        let (context, deliverables) =
            crate::files::prepare(live, &window, &request, context, &mut parts, self.id()).await?;
        *history = window.into_history();
        may_start(live)?;
        // Compaction may have consumed the remaining token budget.
        live.progress.check_tokens()?;
        let response = stream::read(live, request, marks, self, input_estimate, context).await?;
        let (mut messages, calls, reason) = messages_for(live, response);
        if let Some(answer) = messages.last_mut() {
            crate::files::complete(live, answer, deliverables).await?;
        }
        self.finish.detail = Some(tool_history.finish(live, &reason, calls.first(), &capture)?);
        self.commit(live, messages, &calls).await?;
        Ok(calls)
    }

    async fn commit(
        &mut self,
        live: &mut Live,
        messages: Vec<Message>,
        calls: &[StoredCall],
    ) -> Result<(), Exit> {
        let usage = self.finish.usage;
        let estimated = self.finish.usage_estimated;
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
                // Keep the counters (not the possibly large detail) until the store accepts.
                model_call: Some(ModelCallFinish {
                    detail: self.finish.detail.take(),
                    ..self.finish
                }),
            })
            .await?;
        live.progress.record_usage(usage);
        // The provider's count only from a step it reported; an estimated step clears it.
        live.progress.last_input_tokens = (!estimated).then_some(usage.input_tokens);
        Ok(())
    }
}

/// What a step's request is built from.
pub(crate) struct Window {
    pub(crate) compaction: Option<stonetread_core::CompactionRecord>,
    /// After the latest compaction: up to the boundary, and the run's own.
    pub(crate) messages: Vec<StoredMessage>,
    /// A compaction cannot cover this as-yet unread message or anything after it.
    pub(crate) first_unread: Option<u64>,
    /// The usual retained question and any pinned inputs under an earlier summary.
    pub(crate) kept: Vec<StoredMessage>,
    /// Tool messages by seq.
    pub(crate) results: HashMap<u64, StoredMessage>,
    pub(crate) calls: HashMap<ToolCallId, ToolCallRecord>,
    pub(crate) questions: HashMap<QuestionId, QuestionRecord>,
}

impl Window {
    /// Another queued turn can summarize these rows before this run starts.
    /// Restore only the admitted sequences, in order, not the intervening history.
    async fn restore_inputs(
        live: &Live,
        boundary: u64,
        through: u64,
        messages: &[StoredMessage],
    ) -> Result<Vec<StoredMessage>, Exit> {
        let mut kept: Vec<_> = kept_input(live, messages, boundary, through)
            .await?
            .into_iter()
            .collect();
        let record = &live.owned.record;
        for &seq in &record.request.file_inputs {
            if seq > through || kept.iter().any(|row| row.seq == seq) {
                continue;
            }
            let query = MessageQuery::new(&record.scope)
                .after_seq(seq.saturating_sub(1))
                .through_seq(seq)
                .context_for(live.key())
                .roles([Role::User])
                .visible_only();
            if let Some(row) = read(|| live.store().messages(&query))
                .await?
                .into_iter()
                .find(|row| {
                    row.seq == seq
                        && row.role == Role::User
                        && row.visible
                        && row.is_read_by(live.key())
                })
            {
                kept.push(row);
            }
        }
        kept.sort_unstable_by_key(|row| row.seq);
        Ok(kept)
    }

    /// A hidden host result is scoped to its task. Recheck on every step,
    /// including a cached transcript and a resumed continuation.
    async fn check_observations(&mut self, live: &Live) -> Result<(), Exit> {
        let mut removed = std::collections::HashSet::new();
        for call in self.calls.values() {
            if call.status != stonetread_core::ToolCallStatus::Unknown {
                continue;
            }
            let Some(seq) = call.result_seq else { continue };
            // A run can itself have written a final "reply unknown" message.
            // Only an independent host observation needs the extra lookup.
            if let Some(row) = self.results.get(&seq)
                && (!stonetread_core::store::ToolObservation::needs_verification(row)
                    || Box::pin(read(|| crate::team::may_read_observation(live, call, row)))
                        .await?)
            {
                continue;
            }
            removed.insert(call.tool_call_id.clone());
            self.results.remove(&seq);
        }
        if !removed.is_empty() {
            self.calls.retain(|id, _| !removed.contains(id));
            self.messages.retain_mut(|message| {
                message
                    .message
                    .tool_calls
                    .retain(|call| !removed.contains(&call.id));
                message
                    .tool_call_id
                    .as_ref()
                    .is_none_or(|id| !removed.contains(id))
            });
        }
        Ok(())
    }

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
    live: &mut Live,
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
    if let Some(target) = &live.owned.record.request.dispatch_id
        && live.progress.turns.is_none()
    {
        live.progress.turns = Some(super::turns::Turns::load(live, target, &history).await?);
    }
    if let Some(turns) = &live.progress.turns {
        history.retain(|row| {
            if turns.deferred(row) {
                first_unread = Some(first_unread.map_or(row.seq, |seq| seq.min(row.seq)));
                false
            } else {
                true
            }
        });
    }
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
    crate::files::restore_root(live, &messages).await?;
    let kept = match &compaction {
        Some(summary) => {
            Window::restore_inputs(live, boundary, summary.through_seq.min(boundary), &messages)
                .await?
        }
        None => Vec::new(),
    };
    let mut window = Window {
        compaction,
        messages,
        first_unread,
        kept,
        results,
        calls,
        questions,
    };
    window.check_observations(live).await?;
    Ok(window)
}

/// Restore exactly the plan's input after compaction. Without a plan the newest
/// visible person message is retained when none remain in the current window.
async fn kept_input(
    live: &Live,
    messages: &[StoredMessage],
    boundary: u64,
    through: u64,
) -> Result<Option<StoredMessage>, Exit> {
    if let Some(turns) = &live.progress.turns {
        return turns.restore(live, through).await;
    }
    let readable =
        |row: &StoredMessage| row.role == Role::User && row.visible && row.is_read_by(live.key());
    if messages
        .iter()
        .any(|row| row.seq <= boundary && readable(row))
    {
        return Ok(None);
    }
    let query = MessageQuery::new(&live.owned.record.scope)
        .through_seq(through)
        .context_for(live.key())
        .roles([Role::User])
        .visible_only();
    Ok(read(|| live.store().messages(&query))
        .await?
        .into_iter()
        .rfind(|row| row.seq <= through && readable(row)))
}

/// The step's request, with the name marks it put on others' messages (D34).
pub(crate) fn request_of(
    live: &Live,
    window: &Window,
    context: &mut ModelToolContext,
) -> (ModelRequest, Vec<String>, crate::files::Parts) {
    let mut messages: Vec<_> = window.kept.iter().chain(&window.messages).collect();
    if let Some(turns) = &live.progress.turns {
        turns.order(&mut messages);
    }
    build_request(
        &ContextInput {
            snapshot: &live.snapshot,
            agent: live.key(),
            run_id: &live.owned.record.run_id,
            compaction: window.compaction.as_ref(),
            file_inputs: &live.owned.record.request.file_inputs,
            messages: &messages,
            results: &window.results,
            calls: &window.calls,
            questions: &window.questions,
            tools: live.table.offered().cloned().collect(),
            table: &live.table,
            subagent: live.owned.record.request.subagent_parent.is_some(),
            can_ask: !live.approval.origin.is_delegated() || live.approval.ask,
            model: &live.model().model,
            params: live.snapshot.params.clone(),
        },
        &mut context.input_positions,
    )
}

/// The assistant message and tool calls must share the same server-assigned IDs.
fn messages_for(live: &Live, response: Response) -> (Vec<Message>, Vec<StoredCall>, String) {
    let mut messages: Vec<Message> = response
        .reasoning
        .into_iter()
        .map(|(id, text)| Message::reasoning(text).id(id).author(live.author.clone()))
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
        .with_parts(response.parts)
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
    let finish_reason = match response.finish {
        FinishReason::Stop => "stop".to_owned(),
        FinishReason::ToolCalls => "tool_calls".to_owned(),
        FinishReason::Length => "length".to_owned(),
        FinishReason::ContentFilter => "content_filter".to_owned(),
        FinishReason::Other(other) => other,
    };
    (messages, calls, finish_reason)
}
