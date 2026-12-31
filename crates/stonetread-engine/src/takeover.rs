//! The output repair when a run is taken over (runtime.md "담당과 인계": "고치는 것은 run
//! lifecycle의 일이다"; output.md "pod가 run을 인계받았을 때").
//!
//! The taker reads the run's events back through the translator, on the base its deltas apply
//! to; stores every text and reasoning message that went out without being stored, as far as
//! it went out and marked incomplete; finishes the earlier attempts' model call rows with an
//! estimate; and writes the events that close what was left open, innermost first. It does
//! not send `MESSAGES_SNAPSHOT`.

use std::time::Duration;

use serde_json::json;
use stonetread_core::{
    Author, EventTranslator, ExecutionScope, Message, MessageId, MessageQuery, ModelCallFinish,
    ModelCallPurpose, ReadBackBase, Result, Role, RunEvent, RunRecord, StoredEvent, ToolCallId,
    Usage,
};

use crate::body::{OutputSoFar, StoreReads};
use crate::lease::within_store_deadline;
use crate::settings::EVENT_PAGE;

/// What the repair writes, and what the body is told.
#[derive(Debug, Default)]
pub(crate) struct Repair {
    pub(crate) output: OutputSoFar,
    /// Messages that went out and were not stored, `incomplete`, in the order they opened.
    pub(crate) messages: Vec<Message>,
    /// The events that close what was open.
    pub(crate) closing: Vec<RunEvent>,
    /// The earlier attempts' model call rows, finished with an estimate.
    pub(crate) model_calls: Vec<ModelCallFinish>,
}

impl Repair {
    /// Whether a `write_step` is needed.
    pub(crate) fn writes_step(&self) -> bool {
        !self.messages.is_empty() || !self.closing.is_empty()
    }
}

/// A text or reasoning message the run opened on the wire.
struct Opened {
    reasoning: bool,
    id: MessageId,
    text: String,
    closed: bool,
}

/// The reads of the repair, and what they say must be written. Writes nothing.
pub(crate) async fn read(
    store: &StoreReads,
    translator: &dyn EventTranslator,
    record: &RunRecord,
    author: &Author,
    settings: &crate::EngineSettings,
) -> Result<Repair> {
    let timeout = settings.worker.store_write_timeout;
    let run = record.run_ref();
    // 1 to 3: the run's events, read back on the base its deltas apply to, and folded.
    let events = run_events(store, record, timeout).await?;
    let base = read_base(store, &run.scope, timeout).await?;
    let (mut output, opened) = fold(translator.read_back(&events, &base));

    // 4. Compare with what is stored.
    let stored: Vec<MessageId> = within_store_deadline(
        timeout,
        store.messages(&MessageQuery::new(&run.scope).run(run.run_id.clone())),
    )
    .await?
    .into_iter()
    .map(|stored| stored.message.id)
    .collect();
    let mut messages = Vec::new();
    for opened in opened
        .into_iter()
        .filter(|opened| !stored.contains(&opened.id))
    {
        if opened.closed {
            let unstored = (opened.id.clone(), opened.text.clone());
            if opened.reasoning {
                output.unstored_reasoning.push(unstored);
            } else {
                output.unstored_text.push(unstored);
            }
        }
        let mut message = if opened.reasoning {
            Message::reasoning(opened.text)
        } else {
            Message::assistant(opened.text)
        }
        .id(opened.id)
        .author(author.clone());
        message.incomplete = true;
        messages.push(message);
    }

    // Repair published fragments even if this worker cannot resume the model.
    // Assembly still enforces the pinned tokenizer before any subsequent step.
    let (messages, estimated) = repair_usage(settings, record, messages).await?;
    // Every model call row an earlier attempt left open: a step's, and a compaction's when the
    // owner died during one (storage.md "모델 호출과 압축").
    let model_calls = within_store_deadline(timeout, store.model_calls(&run))
        .await?
        .into_iter()
        .filter(|call| call.finished_at.is_none() && call.attempt < record.attempt)
        .map(|call| ModelCallFinish {
            id: call.id,
            usage: if call.purpose == ModelCallPurpose::Step {
                estimated
            } else {
                Usage::default()
            },
            usage_estimated: true,
            detail: Some(json!({ "cut_off": "takeover" })),
        })
        .collect();

    Ok(Repair {
        closing: closing(&output),
        output,
        messages,
        model_calls,
    })
}

async fn repair_usage(
    settings: &crate::EngineSettings,
    record: &RunRecord,
    messages: Vec<Message>,
) -> Result<(Vec<Message>, Usage)> {
    if messages.is_empty() {
        return Ok((messages, Usage::default()));
    }
    let tokenizer = record.agent_snapshot.as_ref()
        .map(|snapshot| settings.pinned_counter(snapshot, &snapshot.model))
        .transpose()
        .unwrap_or_else(|error| {
            tracing::warn!(%error, run = %record.run_id, "estimating interrupted output by byte length during repair");
            None
        })
        .unwrap_or_default();
    tokenizer
        .measure(move |counter| {
            let text = messages
                .iter()
                .filter(|m| m.role == Role::Assistant)
                .map(Message::text);
            let reasoning = messages
                .iter()
                .filter(|m| m.role == Role::Reasoning)
                .map(Message::text);
            let usage = counter.usage(0, text, reasoning);
            (messages, usage)
        })
        .await
}

/// The run's own events: while a run runs, every event of its thread from its first on is the
/// run's (news inside it is a `CUSTOM` of it). Read in pages.
async fn run_events(
    store: &StoreReads,
    record: &RunRecord,
    timeout: Duration,
) -> Result<Vec<StoredEvent>> {
    let mut events = Vec::new();
    let mut after = record.first_event_seq.unwrap_or(1).saturating_sub(1);
    loop {
        let page = within_store_deadline(
            timeout,
            store.event_page(&record.scope, after, None, EVENT_PAGE, 1024 * 1024),
        )
        .await?;
        // The byte budget may end a page well before EVENT_PAGE events.
        let Some(last) = page.last() else {
            return Ok(events);
        };
        if last.seq <= after {
            return Err(stonetread_core::Error::store(
                "event cursor did not advance",
            ));
        }
        after = last.seq;
        events.extend(
            page.into_iter()
                .filter(|event| event.run_id.as_ref() == Some(&record.run_id)),
        );
    }
}

/// The base the run's deltas apply to: the thread's state as the last finished run left it,
/// and the stored content of its activity messages, in one read.
async fn read_base(
    store: &StoreReads,
    scope: &ExecutionScope,
    timeout: Duration,
) -> Result<ReadBackBase> {
    let state = within_store_deadline(timeout, store.scope_state(scope)).await?;
    let activities = within_store_deadline(
        timeout,
        store.messages(&MessageQuery::new(scope).roles([Role::Activity])),
    )
    .await?
    .into_iter()
    .filter_map(|stored| {
        let id = stored.message.id.clone();
        stored
            .message
            .activity
            .map(|activity| (id, activity.content))
    })
    .collect();
    Ok(ReadBackBase { state, activities })
}

/// The events that close what was open, in the library's order for a continued run: the text,
/// the tool calls, the reasoning, the steps. Only what was open is closed,
/// and a message closed here was cut short.
fn closing(output: &OutputSoFar) -> Vec<RunEvent> {
    let mut closing = Vec::new();
    if let Some((message, _)) = &output.open_text {
        closing.push(RunEvent::TextFinished {
            message: message.clone(),
            incomplete: true,
        });
    }
    for call in output.open_tool_calls.iter().rev() {
        closing.push(RunEvent::ToolCallFinished { call: call.clone() });
    }
    // A sub-agent the run announced works on: it is suspended, as at a finish (subagents.md
    // "AG-UI").
    for (run, agent) in output.open_subagents.iter().rev() {
        closing.push(RunEvent::SubagentFinished {
            run: run.clone(),
            agent: agent.clone(),
            end: stonetread_core::SubagentEnd::Suspended,
        });
    }
    if let Some((message, _)) = &output.open_reasoning {
        closing.push(RunEvent::ReasoningFinished {
            message: message.clone(),
            incomplete: true,
        });
    }
    for name in output.open_steps.iter().rev() {
        closing.push(RunEvent::StepFinished { name: name.clone() });
    }
    closing
}

/// What the read-back events say: the state, the activities, and what was opened and closed.
fn fold(events: Vec<RunEvent>) -> (OutputSoFar, Vec<Opened>) {
    let mut output = OutputSoFar::default();
    let mut opened: Vec<Opened> = Vec::new();
    let mut open_calls: Vec<ToolCallId> = Vec::new();
    let mut open_steps: Vec<String> = Vec::new();
    let find = |opened: &mut Vec<Opened>, reasoning: bool, id: &MessageId| -> Option<usize> {
        opened
            .iter()
            .rposition(|o| o.reasoning == reasoning && &o.id == id)
    };
    for event in events {
        match event {
            RunEvent::State { state, .. } => output.state = Some(state),
            RunEvent::Activity {
                message,
                kind,
                content,
            } => {
                if let Some(entry) = output.activities.iter_mut().find(|(id, ..)| id == &message) {
                    entry.1 = kind;
                    entry.2 = content;
                } else {
                    output.activities.push((message, kind, content));
                }
            }
            RunEvent::TextStarted { message } => {
                // A tool call closes the text stream, but later text in the same
                // response reopens the same assistant message.
                if let Some(index) = find(&mut opened, false, &message) {
                    opened[index].closed = false;
                } else {
                    opened.push(Opened {
                        reasoning: false,
                        id: message,
                        text: String::new(),
                        closed: false,
                    });
                }
            }
            RunEvent::ReasoningStarted { message } => opened.push(Opened {
                reasoning: true,
                id: message,
                text: String::new(),
                closed: false,
            }),
            RunEvent::TextDelta { message, delta } => {
                if let Some(index) = find(&mut opened, false, &message) {
                    opened[index].text.push_str(&delta);
                }
            }
            RunEvent::ReasoningDelta { message, delta } => {
                if let Some(index) = find(&mut opened, true, &message) {
                    opened[index].text.push_str(&delta);
                }
            }
            RunEvent::TextFinished { message, .. } => {
                if let Some(index) = find(&mut opened, false, &message) {
                    opened[index].closed = true;
                }
            }
            RunEvent::ReasoningFinished { message, .. } => {
                if let Some(index) = find(&mut opened, true, &message) {
                    opened[index].closed = true;
                }
            }
            RunEvent::SubagentStarted { run, agent, .. } => {
                output.told_subagents.push(run.clone());
                output.open_subagents.push((run, agent));
            }
            RunEvent::SubagentFinished { run, .. } => {
                output.open_subagents.retain(|(open, _)| open != &run);
            }
            RunEvent::ToolCallStarted { call, .. } => open_calls.push(call),
            RunEvent::ToolCallFinished { call } => open_calls.retain(|open| open != &call),
            RunEvent::StepStarted { name } => open_steps.push(name),
            RunEvent::StepFinished { name } => {
                if let Some(index) = open_steps.iter().rposition(|open| open == &name) {
                    open_steps.remove(index);
                }
            }
            _ => {}
        }
    }
    output.open_text = opened
        .iter()
        .rev()
        .find(|o| !o.reasoning && !o.closed)
        .map(|o| (o.id.clone(), o.text.clone()));
    output.open_reasoning = opened
        .iter()
        .rev()
        .find(|o| o.reasoning && !o.closed)
        .map(|o| (o.id.clone(), o.text.clone()));
    output.open_tool_calls = open_calls;
    output.open_steps = open_steps;
    (output, opened)
}
