//! `Compactor`: before a step's request is sent, the start of a long thread
//! is replaced by a summary in what this agent reads.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use futures::{FutureExt, StreamExt};
use serde_json::json;
use stonetread_core::model::ModelToolContext;
use stonetread_core::{
    ChatMessage, CompactionInput, CustomCompaction, FinishReason, FrameworkMessage,
    ModelCallFinish, ModelCallPurpose, ModelCallStart, ModelEvent, ModelRequest, NewCompaction,
    ResolvedModel, Role, RunEvent, StoredMessage, ToolCallStatus, Usage,
};
use tracing::Instrument;

use crate::context::token_count;
use crate::limits;
use crate::run_loop::{CompactionMode, Exit, Live, Window, request_of};
use crate::sentences::{SUMMARIZE, skills_read};
use crate::skills::READ_SKILL;

/// Characters of each message the summary request shows (carried over).
const CLIP_CHARS: usize = 1_200;

/// Fewer messages than this to summarize: no compaction.
const FEWEST_TO_SUMMARIZE: usize = 4;

/// `text` cut to `chars` characters, with a mark when it was cut.
pub(crate) fn clip(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars {
        text.to_owned()
    } else {
        let mut cut: String = text.chars().take(chars).collect();
        cut.push('…');
        cut
    }
}

/// The count compaction decides by: the engine's, or the provider's last one when larger.
fn tokens(estimate: u64, last_input_tokens: Option<u64>) -> u64 {
    estimate.max(last_input_tokens.unwrap_or(0))
}

/// The messages of the window this agent reads, a call's results going with the call.
fn read_messages<'a>(live: &Live, window: &'a Window) -> Vec<&'a StoredMessage> {
    window
        .messages
        .iter()
        .filter(|stored| stored.message.is_read_by(live.key()) && stored.message.role != Role::Tool)
        .collect()
}

/// Whether a cut after `through` falls inside a block: an own assistant message at or below it
/// has a result above it (runtime.md "압축의 경계는 덩어리 안에 두지 않는다").
fn inside_block(live: &Live, window: &Window, through: u64) -> Option<u64> {
    window
        .messages
        .iter()
        .filter(|stored| {
            stored.seq <= through && stored.message.role == Role::Assistant && is_own(live, stored)
        })
        .find(|stored| {
            stored.message.tool_calls.iter().any(|call| {
                window
                    .calls
                    .get(&call.id)
                    .and_then(|record| record.result_seq)
                    .is_some_and(|result| result > through)
            })
        })
        .map(|stored| stored.seq)
}

/// The last result of the block whose call message is at `block`, when every call of it has a
/// result.
fn block_end(window: &Window, block: u64) -> Option<u64> {
    let message = window.messages.iter().find(|stored| stored.seq == block)?;
    message
        .message
        .tool_calls
        .iter()
        .map(|call| {
            window
                .calls
                .get(&call.id)
                .and_then(|record| record.result_seq)
        })
        .collect::<Option<Vec<u64>>>()?
        .into_iter()
        .max()
}

/// The agent's own message: its role is the agent's and its author is the agent; a person's message authored with the agent's key is a person's.
fn is_own(live: &Live, stored: &StoredMessage) -> bool {
    stored.message.is_read_by(live.key())
        && matches!(stored.message.role, Role::Assistant | Role::Reasoning)
        && stored
            .message
            .author
            .as_ref()
            .is_some_and(|author| author.id() == live.key().as_str())
}

/// The skills `read_skill` read in the range (skills-and-toolsets.md "압축").
fn skills_line(live: &Live, window: &Window, through: u64) -> Option<String> {
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for stored in window
        .messages
        .iter()
        .filter(|stored| stored.seq <= through && is_own(live, stored))
    {
        for call in &stored.message.tool_calls {
            let read = call.name == READ_SKILL
                && window
                    .calls
                    .get(&call.id)
                    .is_some_and(|record| record.status == ToolCallStatus::Succeeded);
            if !read {
                continue;
            }
            if let Some(name) = serde_json::from_str::<serde_json::Value>(&call.arguments)
                .ok()
                .and_then(|args| args["name"].as_str().map(str::to_owned))
                && seen.insert(name.clone())
            {
                names.push(name);
            }
        }
    }
    (!names.is_empty()).then(|| {
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        skills_read(&names)
    })
}

fn with_skills_line(live: &Live, window: &Window, through: u64, summary: &str) -> String {
    match skills_line(live, window, through) {
        Some(skills) => format!("{}\n\n{skills}", summary.trim_end()),
        None => summary.trim_end().to_owned(),
    }
}

/// Compacts when the policy says so; `true` when a summary was stored and the request is to be
/// built again.
pub(crate) async fn maybe_compact(
    live: &mut Live,
    window: &Window,
    estimate: u64,
) -> Result<bool, Exit> {
    let tokens = tokens(estimate, live.progress.last_input_tokens());
    match live.compaction.clone() {
        CompactionMode::Off => Ok(false),
        CompactionMode::Auto {
            trigger_at,
            keep_recent,
            summary_model,
        } => {
            let limit = f64::from(trigger_at) * f64::from(live.model().spec.context_window);
            #[allow(clippy::cast_precision_loss)]
            if (tokens as f64) < limit {
                return Ok(false);
            }
            let limit = compaction_limit(live, window).await?;
            let Some(through) = cut(live, window, keep_recent, limit) else {
                return Ok(false);
            };
            auto(live, window, through, tokens, summary_model.as_deref()).await
        }
        CompactionMode::Custom { name, code } => custom(live, window, tokens, &name, code).await,
    }
}

/// Keep the original selected questions and the calls behind pending files.
/// Results can be written by a later approval carrier. An unrelated run may
/// compact this same history normally, without inheriting any file references.
async fn compaction_limit(live: &Live, window: &Window) -> Result<u64, Exit> {
    let mut limit = window
        .first_unread
        .into_iter()
        .chain(live.owned.record.request.file_inputs.iter().copied())
        .min()
        .map_or(u64::MAX, |seq| seq.saturating_sub(1));
    if !window
        .results
        .values()
        .any(|row| !row.deliverables.is_empty() || row.attachments().next().is_some())
    {
        return Ok(limit);
    }
    let active = crate::files::chain(live).await?;
    for row in window.results.values() {
        if !row.incomplete
            && (!row.deliverables.is_empty() || row.attachments().next().is_some())
            && row.run_id.as_ref().is_some_and(|run| active.contains(run))
            && let Some(call) = row
                .tool_call_id
                .as_ref()
                .and_then(|id| window.calls.get(id))
            && call.status == ToolCallStatus::Succeeded
            && call.result_seq == Some(row.seq)
            && active.contains(&call.run_id)
        {
            limit = limit.min(call.message_seq.saturating_sub(1));
        }
    }
    Ok(limit)
}

/// The boundary of an automatic compaction: before the last `keep_recent` read messages, moved
/// earlier out of a block; `None` when fewer than four messages would be summarized.
fn cut(live: &Live, window: &Window, keep_recent: u32, limit: u64) -> Option<u64> {
    let read = read_messages(live, window);
    let keep = usize::try_from(keep_recent).unwrap_or(usize::MAX);
    if read.len() <= keep {
        return None;
    }
    let mut through = read[..read.len() - keep]
        .iter()
        .rfind(|message| message.seq <= limit)?
        .seq;
    // Never inside a block: forward to the block's last result when all its calls have one and
    // `keep_recent` messages still follow, else back before it. The cut may so
    // fall inside the run's own steps, on a tool message.
    for _ in 0..=read.len() {
        let Some(block) = inside_block(live, window, through) else {
            let summarized = read.iter().filter(|stored| stored.seq <= through).count();
            return (summarized >= FEWEST_TO_SUMMARIZE).then_some(through);
        };
        match block_end(window, block) {
            Some(end)
                if end <= limit
                    && read.iter().filter(|stored| stored.seq > end).count() >= keep =>
            {
                through = end;
            }
            _ => through = read.iter().rev().find(|stored| stored.seq < block)?.seq,
        }
    }
    None
}

/// A summary can outlive the task. Keep only the text projection of files
/// and omit private host observations and their associated arguments.
fn compactable(live: &Live, window: &Window) -> Vec<StoredMessage> {
    let hidden: HashSet<_> = window
        .results
        .values()
        .filter(|row| !row.visible && row.role == Role::Tool)
        .filter_map(|row| row.tool_call_id.as_ref())
        .collect();
    window
        .messages
        .iter()
        .filter(|row| row.message.is_read_by(live.key()))
        .filter(|row| {
            row.tool_call_id
                .as_ref()
                .is_none_or(|id| !hidden.contains(id))
        })
        .cloned()
        .map(|mut row| {
            row.message.parts.retain(|part| part.as_file().is_none());
            row.message.deliverables.clear();
            row.message
                .tool_calls
                .retain(|call| !hidden.contains(&call.id));
            row
        })
        .collect()
}

/// The text of the summary request: the earlier summary and the messages up to `through` as
/// the agent reads them, each cut.
fn summary_text(live: &Live, window: &Window, through: u64) -> String {
    let part = Window {
        first_unread: window.first_unread,
        kept: Vec::new(),
        compaction: window.compaction.clone(),
        messages: compactable(live, window)
            .into_iter()
            .filter(|stored| stored.seq <= through)
            .collect(),
        results: window.results.clone(),
        calls: window.calls.clone(),
        questions: window.questions.clone(),
    };
    let mut messages = request_of(live, &part, &mut ModelToolContext::new())
        .0
        .messages;
    messages.remove(0);
    // The framework's own "continue" message is not part of the conversation (D25).
    if messages.last().and_then(ChatMessage::framework) == Some(FrameworkMessage::Continue) {
        messages.pop();
    }
    messages
        .iter()
        .map(|message| match message {
            ChatMessage::System { content } => format!("system: {}", clip(content, CLIP_CHARS)),
            ChatMessage::User { content, .. } => format!("user: {}", clip(content, CLIP_CHARS)),
            ChatMessage::Assistant {
                content,
                tool_calls,
            } => {
                let mut text = format!("assistant: {}", clip(content, CLIP_CHARS));
                for call in tool_calls {
                    let _ = write!(
                        text,
                        "\n(called {} with {})",
                        call.name,
                        clip(&call.arguments, CLIP_CHARS)
                    );
                }
                text
            }
            ChatMessage::Tool { content, .. } => {
                format!("tool result: {}", clip(content, CLIP_CHARS))
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

enum Summarized {
    Done {
        text: String,
        usage: Usage,
        estimated: bool,
    },
    Failed {
        error: String,
        usage: Usage,
        estimated: bool,
    },
    Lost,
}

/// Summary inference has its own reservation and must not inflate the step's usage.
async fn summary_call(
    live: &Live,
    model: &ResolvedModel,
    request: ModelRequest,
    tokenizer: &crate::TokenCounter,
    id: u64,
) -> Summarized {
    let span = crate::gen_ai::model(id, model, "compaction");
    let result = summarize(live, model, request, tokenizer)
        .instrument(span.clone())
        .await;
    match &result {
        Summarized::Lost => crate::gen_ai::outcome(&span, "lost", false),
        Summarized::Failed { usage, .. } => {
            let cancelled = live.owned.signals.is_cancelled();
            crate::gen_ai::outcome(
                &span,
                if cancelled { "cancelled" } else { "failed" },
                !cancelled,
            );
            crate::gen_ai::usage(&span, *usage);
        }
        Summarized::Done { usage, .. } => {
            crate::gen_ai::outcome(&span, "succeeded", false);
            crate::gen_ai::usage(&span, *usage);
        }
    }
    result
}

/// The summary request, streamed; a stop or a failure gives the estimate (2.2.1's rule).
async fn summarize(
    live: &Live,
    model: &ResolvedModel,
    request: ModelRequest,
    tokenizer: &crate::TokenCounter,
) -> Summarized {
    let signals = live.owned.signals.clone();
    let mut text = String::new();
    // Keep reasoning separate from the summary, solely to estimate missing usage.
    let mut reasoning = String::new();
    let mut reported = None;
    let mut dispatched = false;
    let error = 'response: {
        let mut events = tokio::select! {
            biased;
            () = signals.lost() => break 'response Some("stopped".into()),
            () = signals.cancelled() => break 'response Some("stopped".into()),
            started = async {
                dispatched = true;
                crate::gen_ai::dispatched(model);
                let context = ModelToolContext::for_compaction(live.model_start());
                model.provider.stream_with_tools(request.clone(), context).await
            } => match started {
                Ok(events) => events,
                Err(error) => break 'response Some(error.to_string()),
            }
        };
        let mut finish = None;
        loop {
            let event = tokio::select! {
                biased;
                () = signals.lost() => break 'response Some("stopped".into()),
                () = signals.cancelled() => break 'response Some("stopped".into()),
                event = events.next() => event,
            };
            let (buffer, piece) = match event {
                None => break,
                Some(Err(error)) => break 'response Some(error.to_string()),
                Some(Ok(ModelEvent::Text(piece))) => (&mut text, piece),
                Some(Ok(ModelEvent::Reasoning(piece))) => (&mut reasoning, piece),
                Some(Ok(ModelEvent::Usage(usage))) => {
                    reported = Some(usage);
                    continue;
                }
                Some(Ok(ModelEvent::Finish(reason))) => {
                    finish = Some(reason);
                    continue;
                }
                Some(Ok(_)) => continue,
            };
            // As in a regular step, count only the prefix we kept on overflow.
            if let Some(prefix) = limits::overflow(buffer.len(), &piece) {
                buffer.push_str(prefix);
                break 'response Some(limits::ANSWER_TOO_LARGE.into());
            }
            buffer.push_str(&piece);
        }
        match finish {
            Some(FinishReason::Stop) if text.trim().is_empty() => {
                Some("the summary is empty".into())
            }
            Some(FinishReason::Stop) => None,
            Some(reason) => Some(format!("the summary ended with {reason:?}")),
            None => Some("the model's response ended before it finished".into()),
        }
    };
    // A refused event flush stops the stream too, but leaves the fence valid.
    if signals.is_lost() && signals.refusal().is_none() {
        return Summarized::Lost;
    }
    let estimated = dispatched && reported.is_none();
    let (text, usage) = match reported {
        Some(usage) => (text, usage),
        None if !dispatched => (text, Usage::default()),
        None => match tokenizer
            .measure(move |counter| {
                let usage = counter.usage(
                    token_count(&request, counter),
                    [text.as_str()],
                    [reasoning.as_str()],
                );
                (text, usage)
            })
            .await
        {
            Ok(counted) => counted,
            Err(error) => {
                return Summarized::Failed {
                    error: error.to_string(),
                    usage: Usage::default(),
                    estimated: true,
                };
            }
        },
    };
    match error {
        Some(error) => Summarized::Failed {
            error,
            usage,
            estimated,
        },
        None => Summarized::Done {
            text,
            usage,
            estimated,
        },
    }
}

fn resolve_summary_model(live: &Live, name: Option<&str>) -> Option<ResolvedModel> {
    match name {
        Some(name) => live.parts.models.resolve(name)
            .inspect_err(|error| tracing::warn!(%error, "the summary model cannot be resolved; no compaction"))
            .ok(),
        None => Some(live.model().clone()),
    }
}

fn summary_request(
    live: &Live,
    window: &Window,
    through: u64,
    model: &ResolvedModel,
) -> ModelRequest {
    ModelRequest::new(
        model.model.clone(),
        [
            ChatMessage::system(SUMMARIZE),
            crate::context::framework_message(
                FrameworkMessage::CompactionInput,
                summary_text(live, window, through),
            ),
        ],
    )
}

/// `Compaction::auto()` at `through`.
async fn auto(
    live: &mut Live,
    window: &Window,
    through: u64,
    tokens_before: u64,
    summary_model: Option<&str>,
) -> Result<bool, Exit> {
    let Some(model) = resolve_summary_model(live, summary_model) else {
        return Ok(false);
    };
    let key = format!("{}:{}", model.provider.name(), model.model);
    let tokenizer = match live.owned.settings.pinned_counter(&live.snapshot, &key) {
        Ok(counter) => counter,
        Err(error) => {
            tracing::warn!(%error, "the summary tokenizer is unavailable; no compaction");
            return Ok(false);
        }
    };
    let messages = read_messages(live, window)
        .iter()
        .filter(|stored| stored.seq <= through)
        .count();
    let request = summary_request(live, window, through, &model);
    // Leave the already admitted step available when the optional summary would exceed the budget.
    if live.progress.admit().is_err() {
        return Ok(false);
    }
    // Before the compaction's model request.
    crate::run_loop::may_start(live)?;
    let port = live.owned.port.clone();
    port.emit(RunEvent::StepStarted {
        name: "compaction".into(),
    });
    let id = port
        .start_model_call(ModelCallStart {
            purpose: ModelCallPurpose::Compaction,
            step: live.progress.step(),
            provider: model.provider.name().to_owned(),
            model: model.model.clone(),
        })
        .await?;
    let result = summary_call(live, &model, request, &tokenizer, id).await;
    let (summary, usage, estimated) = match result {
        Summarized::Lost => return Err(Exit::Lost),
        Summarized::Failed {
            error,
            usage,
            estimated,
        } => (Err(error), usage, estimated),
        Summarized::Done {
            text,
            usage,
            estimated,
        } => {
            let summary = with_skills_line(live, window, through, &text);
            let checked =
                stonetread_core::limits::check_payload_text("a compaction summary", &summary)
                    .map(|()| summary)
                    .map_err(|error| error.message().to_owned());
            (checked, usage, estimated)
        }
    };
    let call = ModelCallFinish {
        id,
        usage,
        usage_estimated: estimated,
        detail: None,
    };
    let compacted = summary.is_ok();
    let written = match summary {
        Ok(summary) => {
            port.save_compaction(NewCompaction {
                agent: live.key().clone(),
                through_seq: through,
                summary,
                detail: json!({
                    "model": format!("{}:{}", model.provider.name(), model.model),
                    "tokens_before": tokens_before,
                    "messages": messages,
                }),
                model_call: Some(call.clone()),
            })
            .await
        }
        Err(error) => {
            tracing::warn!(%error, "a compaction failed; the step goes on without it");
            port.finish_model_call(ModelCallFinish {
                detail: Some(json!({ "error": error })),
                ..call
            })
            .await
        }
    };
    if written.is_err() && live.owned.signals.refusal().is_some() {
        // The failure finish closes the reserved step. Settle the separate summary
        // row first, without resubmitting its rejected summary or provider detail.
        port.settle_refused_compaction(call).await?;
    }
    live.progress.record_usage(usage);
    written?;
    port.emit(RunEvent::StepFinished {
        name: "compaction".into(),
    });
    Ok(compacted)
}

/// The window's messages as the step's request reads them: what this agent
/// reads, without another agent's calls, results or reasoning: its own answers and calls, the
/// results of its own calls, and others' answers that say something.
fn what_the_request_reads(live: &Live, window: &Window) -> Vec<StoredMessage> {
    let own_calls: HashSet<&stonetread_core::ToolCallId> = window
        .messages
        .iter()
        .filter(|stored| is_own(live, stored))
        .flat_map(|stored| stored.message.tool_calls.iter().map(|call| &call.id))
        .collect();
    compactable(live, window)
        .into_iter()
        .filter(|stored| {
            let message = &stored.message;
            match message.role {
                Role::Tool => message
                    .tool_call_id
                    .as_ref()
                    .is_some_and(|call| own_calls.contains(call)),
                Role::Reasoning | Role::Activity => false,
                Role::Assistant if is_own(live, stored) => {
                    !message.content.is_empty() || !message.tool_calls.is_empty()
                }
                Role::Assistant => message.tool_calls.is_empty() && !message.content.is_empty(),
                Role::User | Role::System | Role::Developer => true,
            }
        })
        .collect()
}

/// `Compaction::custom(..)`.
async fn custom(
    live: &mut Live,
    window: &Window,
    tokens_before: u64,
    name: &str,
    code: Arc<dyn CustomCompaction>,
) -> Result<bool, Exit> {
    let previous_through_seq = window.compaction.as_ref().map_or(0, |c| c.through_seq);
    let input = CompactionInput {
        scope: live.owned.record.scope.clone(),
        run_id: live.owned.record.run_id.clone(),
        agent: live.key().clone(),
        messages: what_the_request_reads(live, window),
        previous_summary: window.compaction.as_ref().map(|c| c.summary.clone()),
        previous_through_seq,
        estimated_tokens: tokens_before,
        context_window: live.model().spec.context_window,
    };
    // A custom compaction cannot hold a stop: cut, the step is not
    // compacted and the run goes on by what fired.
    let decided = crate::run_loop::hooked(
        &live.owned.signals,
        AssertUnwindSafe(async { code.compact(&input).await }).catch_unwind(),
    )
    .await?;
    let output = match decided {
        Ok(Ok(Some(output))) => output,
        Ok(Ok(None)) => return Ok(false),
        Ok(Err(error)) => {
            tracing::warn!(
                policy = name,
                error = error.message(),
                "a custom compaction failed; the step goes on without it"
            );
            return Ok(false);
        }
        Err(_) => {
            tracing::warn!(
                policy = name,
                "a custom compaction panicked; the step goes on without it"
            );
            return Ok(false);
        }
    };
    let through = output.through_seq;
    let given = input.messages.iter().any(|stored| stored.seq == through);
    if !given
        || through <= previous_through_seq
        || through > compaction_limit(live, window).await?
        || inside_block(live, window, through).is_some()
        || output.summary.trim().is_empty()
    {
        tracing::warn!(
            policy = name,
            through,
            "a custom compaction gave a boundary or summary that cannot be used; it is skipped"
        );
        return Ok(false);
    }
    let summary = with_skills_line(live, window, through, &output.summary);
    if let Err(error) =
        stonetread_core::limits::check_payload_text("a compaction summary", &summary)
    {
        // Too large to store: a failed compaction.
        tracing::warn!(policy = name, %error, "a custom compaction failed; the step goes on without it");
        return Ok(false);
    }
    let port = live.owned.port.clone();
    port.emit(RunEvent::StepStarted {
        name: "compaction".into(),
    });
    port.save_compaction(NewCompaction {
        agent: live.key().clone(),
        through_seq: through,
        summary,
        detail: json!({ "mode": "custom", "name": name, "tokens_before": tokens_before }),
        model_call: None,
    })
    .await?;
    port.emit(RunEvent::StepFinished {
        name: "compaction".into(),
    });
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_providers_larger_count_is_used() {
        let request = ModelRequest::new("m", [ChatMessage::user("abc")]);
        let tokenizer = crate::TokenCounter::default();
        let own = token_count(&request, &tokenizer);
        assert_eq!(tokens(own, None), own);
        assert_eq!(tokens(own, Some(own - 1)), own);
        assert_eq!(tokens(own, Some(own + 100)), own + 100);
    }

    #[test]
    fn clip_cuts_by_characters_with_a_mark() {
        assert_eq!(clip("가나다", 2), "가나…");
        assert_eq!(clip("가나", 2), "가나");
    }
}
