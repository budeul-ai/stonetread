//! Translates engine events into AG-UI events and reads recorded events during takeover.
//!
//! The translator builds event values so it can attach metadata to message and reasoning
//! starts and pass events between tasks without a `RunContext`.

use ag_ui::client::Applier;
use ag_ui::server::{StateManager, StatePublish};
use ag_ui::{
    ActivityMessage, Event, PatchOperation, ReasoningMessageStartEvent, RunAgentInput,
    RunErrorEvent, RunFinishedEvent, RunOutcome, RunStartedEvent, TextMessageEndEvent,
    TextMessageRole, TextMessageStartEvent, ToolCallResultEvent, ToolCallStartEvent,
    ToolResultRole,
};
use serde_json::{Value, json};
use stonetread_core::{
    EventDraft, EventTranslator, MessageId, ReadBackBase, RunEvent, RunId, RunScope, StoredEvent,
    ThreadMoment, ThreadNews, WireOutcome,
};

use crate::wire;

/// Turns internal events into AG-UI events and back. Keeps nothing between calls: every
/// process translates the same way, and a process that takes a run over needs nothing from
/// the one before.
#[derive(Debug, Clone, Copy, Default)]
pub struct Translator;

impl Translator {
    /// The translator.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl EventTranslator for Translator {
    fn run_event(&self, run: &RunScope<'_>, event: &RunEvent) -> Vec<EventDraft> {
        run_events(run, event).iter().map(wire::draft).collect()
    }

    fn news(&self, at: &ThreadMoment) -> Vec<EventDraft> {
        news_events(at).iter().map(wire::draft).collect()
    }

    fn read_back(&self, events: &[StoredEvent], base: &ReadBackBase) -> Vec<RunEvent> {
        read_back(events, base)
    }
}

/// `RUN_FINISHED` with the open interrupts, or success when there are none: an empty interrupt
/// list is refused by the client (docs/reference/agui-client-probes.md 10a; output.md "빈 interrupt 목록은 성공으로 보낸다").
fn finished(thread: &str, run: &str, interrupts: &[stonetread_core::Interrupt]) -> Event {
    let outcome = if interrupts.is_empty() {
        RunOutcome::Success
    } else {
        RunOutcome::interrupt(interrupts.iter().map(wire::interrupt).collect::<Vec<_>>())
    };
    RunFinishedEvent::new(thread, run)
        .with_outcome(outcome)
        .into()
}

/// One internal event of a run, as AG-UI events.
#[allow(clippy::too_many_lines)] // One arm per row of the table; splitting it would hide it.
fn run_events(run: &RunScope<'_>, event: &RunEvent) -> Vec<Event> {
    let author = run.author;
    match event {
        // AG-UI parentRunId records which run spawned another run. Approval continuation
        // stays in the StoneTread execution record.
        RunEvent::RunStarted { continues: _ } => run
            .scope
            .conversation_id()
            .map(|id| RunStartedEvent::new(id.as_str(), run.run_id.as_str()).into())
            .into_iter()
            .collect(),
        RunEvent::RunFinished { outcome } => {
            let Some(id) = run.scope.conversation_id() else {
                return Vec::new();
            };
            let thread = id.as_str();
            vec![match outcome {
                WireOutcome::Success => finished(thread, run.run_id.as_str(), &[]),
                WireOutcome::Interrupt { interrupts } => {
                    finished(thread, run.run_id.as_str(), interrupts)
                }
                WireOutcome::Cancelled => RunFinishedEvent::new(thread, run.run_id.as_str())
                    .with_outcome(RunOutcome::Cancelled)
                    .into(),
            }]
        }
        // A failure is RUN_ERROR, never a new outcome (output.md).
        RunEvent::RunFailed { .. } if run.scope.standalone_root().is_some() => Vec::new(),
        RunEvent::RunFailed { code, message } => {
            vec![
                RunErrorEvent::new(message.clone())
                    .with_code(code.as_str())
                    .into(),
            ]
        }
        RunEvent::StepStarted { name } => vec![Event::step_started(name.as_str())],
        RunEvent::StepFinished { name } => vec![Event::step_finished(name.as_str())],
        RunEvent::TextStarted { message } => {
            let mut start =
                TextMessageStartEvent::new(message.as_str(), TextMessageRole::Assistant);
            start.name = author.display_name().map(str::to_owned);
            vec![Event::from(start).with_metadata(wire::signed(author, false))]
        }
        RunEvent::TextDelta { message, delta } => {
            if delta.is_empty() {
                return Vec::new();
            }
            vec![Event::text_message_content(
                message.as_str(),
                delta.as_str(),
            )]
        }
        // An END that cuts a message sends `metadata.stonetread` whole again, author included:
        // the client merges it onto the message one key deep (docs/reference/agui-client-probes.md 9a).
        RunEvent::TextFinished {
            message,
            incomplete,
        } => {
            let end = Event::from(TextMessageEndEvent::new(message.as_str()));
            vec![if *incomplete {
                end.with_metadata(wire::signed(author, true))
            } else {
                end
            }]
        }
        RunEvent::ReasoningStarted { message } => vec![
            Event::reasoning_start(message.as_str()),
            Event::from(ReasoningMessageStartEvent::new(message.as_str()))
                .with_metadata(wire::signed(author, false)),
        ],
        RunEvent::ReasoningDelta { message, delta } => {
            if delta.is_empty() {
                return Vec::new();
            }
            vec![Event::reasoning_message_content(
                message.as_str(),
                delta.as_str(),
            )]
        }
        RunEvent::ReasoningFinished {
            message,
            incomplete,
        } => {
            let end = Event::reasoning_message_end(message.as_str());
            vec![
                if *incomplete {
                    end.with_metadata(wire::signed(author, true))
                } else {
                    end
                },
                Event::reasoning_end(message.as_str()),
            ]
        }
        // No StoneTread metadata on a tool call's start: the client puts it on the call, not
        // the message (output.md; docs/reference/agui-client-probes.md 9).
        RunEvent::ToolCallStarted { call, name, parent } => {
            let mut start = ToolCallStartEvent::new(call.as_str(), name.as_str());
            if let Some(parent) = parent {
                start = start.with_parent_message_id(parent.as_str());
            }
            vec![start.into()]
        }
        RunEvent::ToolCallArgs { call, delta } => {
            if delta.is_empty() {
                return Vec::new();
            }
            vec![Event::tool_call_args(call.as_str(), delta.as_str())]
        }
        RunEvent::ToolCallFinished { call } => vec![Event::tool_call_end(call.as_str())],
        // How the call came to run and who approved it go in the metadata, never in the content
        // (decisions.md 12): the content is the tool's own output.
        RunEvent::ToolResult {
            message,
            call,
            content,
            allowed_by,
            approved_by,
        } => {
            let mut result =
                ToolCallResultEvent::new(message.as_str(), call.as_str(), content.as_str());
            result.role = Some(ToolResultRole::Tool);
            let marks = wire::result_marks(author, *allowed_by, approved_by.as_ref());
            vec![Event::from(result).with_metadata(marks)]
        }
        RunEvent::State { state, previous } => state_events(state, previous.as_ref()),
        RunEvent::Activity {
            message,
            kind,
            content,
        } => vec![
            Event::activity_snapshot(message.as_str(), kind.as_str(), content.clone())
                .with_metadata(wire::signed(author, false)),
        ],
        RunEvent::ActivityPatch {
            message,
            kind,
            patch,
        } => match serde_json::from_value::<Vec<PatchOperation>>(Value::Array(patch.clone())) {
            Ok(patch) => vec![Event::activity_delta(
                message.as_str(),
                kind.as_str(),
                patch,
            )],
            Err(error) => {
                tracing::warn!(scope = %run.scope, run = %run.run_id, %message, %error, "an activity patch is not a JSON Patch and is not sent");
                Vec::new()
            }
        },
        RunEvent::QuestionCard { question, status } => {
            let content = wire::card_content(question, *status, None);
            vec![wire::card_event(question, content)]
        }
        // The application's names are its own: an open slot, not prefixed (output.md).
        RunEvent::Custom { name, value } => vec![Event::custom(name.as_str(), value.clone())],
    }
}

/// A state change as `STATE_SNAPSHOT` or `STATE_DELTA`: a `StateManager` that has published
/// `previous` publishes `state`.
fn state_events(state: &Value, previous: Option<&Value>) -> Vec<Event> {
    let Some(previous) = previous else {
        return vec![Event::state_snapshot(state.clone())];
    };
    let mut manager = StateManager::new();
    let published = manager
        .publish(previous.clone())
        .and_then(|_| manager.publish(state.clone()));
    match published {
        Ok(StatePublish::Unchanged) => Vec::new(),
        Ok(StatePublish::Delta(patch)) => vec![Event::state_delta(patch)],
        // A snapshot, and any variant a later library adds (`StatePublish` is
        // non-exhaustive): the whole state is always right.
        Ok(_) => vec![Event::state_snapshot(state.clone())],
        Err(error) => {
            tracing::warn!(%error, "a state change could not be compared; it is sent whole");
            vec![Event::state_snapshot(state.clone())]
        }
    }
}

/// What happened outside the caller's run (output.md "run이 아닌 소식").
fn news_events(at: &ThreadMoment) -> Vec<Event> {
    let Some(named) = at.scope.conversation_id() else {
        return Vec::new();
    };
    let thread = named.as_str();
    let mut messages = Vec::new();
    let mut cards = Vec::new();
    let mut interrupts_changed = false;
    for news in &at.news {
        match news {
            // A message that answered a question comes only in its `Answered` (core A10): one
            // here is an ordinary message, sent without `questionId`.
            ThreadNews::Messages { messages: stored } => {
                messages.extend(stored.iter().filter_map(|stored| {
                    let mut ordinary = stored.message.clone();
                    ordinary.question_id = None;
                    wire::message(&ordinary, Some(stored.seq))
                }));
            }
            ThreadNews::Answered {
                question,
                answer_message,
            } => {
                if let Some(answer) = answer_message
                    && let Some(message) = wire::message(answer, Some(answer.seq))
                {
                    messages.push(message);
                }
                if question.blocking {
                    interrupts_changed |= is_interrupt_kind(question);
                } else {
                    let by = answer_message.as_ref().and_then(|m| m.author.as_ref());
                    let content =
                        wire::card_content(question, stonetread_core::QuestionStatus::Answered, by);
                    cards.push(wire::card_event(question, content));
                }
            }
            ThreadNews::ClientToolResult { call: _, message } => {
                if let Some(message) = wire::message(message, Some(message.seq)) {
                    messages.push(message);
                }
            }
            // A closed client tool question adds nothing: the run that carries on writes its
            // result (output.md "만료되거나 닫힌 클라이언트 도구의 질문은 이벤트를 쓰지 않는다").
            ThreadNews::Closed { question, status } => {
                if question.blocking {
                    interrupts_changed |= is_interrupt_kind(question);
                } else {
                    let content = wire::card_content(question, *status, None);
                    cards.push(wire::card_event(question, content));
                }
            }
        }
    }

    // A run is in progress: the news goes inside it, written with its id (core A10).
    if at.running_run.is_some() {
        let mut events: Vec<Event> = messages
            .iter()
            .map(|message| Event::custom(wire::MESSAGE_NEWS, message_value(message)))
            .collect();
        events.extend(cards);
        if interrupts_changed {
            let interrupts: Vec<ag_ui::Interrupt> =
                at.open_interrupts.iter().map(wire::interrupt).collect();
            events.push(Event::custom(
                wire::INTERRUPTS_NEWS,
                json!({ "interrupts": interrupts }),
            ));
        }
        return events;
    }

    if messages.is_empty() && cards.is_empty() && !interrupts_changed {
        return Vec::new();
    }
    // A wrapping run: a run on the wire only, never a stored run. Its id has a space, which
    // no stored run's id can have.
    let wrapping = RunId::from(format!("news {}", uuid::Uuid::now_v7()));
    let mut started = RunStartedEvent::new(thread, wrapping.as_str());
    let mut input = RunAgentInput::new(thread, wrapping.as_str());
    input.messages = messages;
    started.input = Some(Box::new(input));
    let mut events = vec![Event::from(started)];
    events.extend(cards);
    // Every RUN_FINISHED while an interrupt is open carries it again (output.md "기다리는 질문이
    // 열려 있는 동안").
    events.push(finished(thread, wrapping.as_str(), &at.open_interrupts));
    events
}

fn is_interrupt_kind(question: &stonetread_core::PendingQuestion) -> bool {
    use stonetread_core::QuestionKind;
    matches!(
        question.kind,
        QuestionKind::Approval | QuestionKind::Input | QuestionKind::Retry
    )
}

fn message_value(message: &ag_ui::Message) -> Value {
    // An AG-UI message is plain data with string keys only: serializing it cannot fail.
    serde_json::to_value(message).expect("an AG-UI message always serializes")
}

/// A run's stored events as internal events, for the takeover repair. State and activity deltas are folded with the library's client `Applier`, seeded
/// with `base`, the one implementation of that fold.
#[allow(clippy::too_many_lines)] // One arm per row of the table; splitting it would hide it.
fn read_back(events: &[StoredEvent], base: &ReadBackBase) -> Vec<RunEvent> {
    let seeded: Vec<ag_ui::Message> = base
        .activities
        .iter()
        .map(|(id, content)| {
            ag_ui::Message::Activity(ActivityMessage {
                id: id.as_str().into(),
                content: content.clone(),
                ..ActivityMessage::default()
            })
        })
        .collect();
    let mut fold = Applier::new()
        .with_messages(seeded)
        .with_state(base.state.clone().unwrap_or_else(|| json!({})));
    let mut state = base.state.clone();
    let mut known: std::collections::HashSet<MessageId> =
        base.activities.iter().map(|(id, _)| id.clone()).collect();

    let mut out = Vec::new();
    for stored in events {
        // A payload that does not decode is left out, as core's contract says.
        let event = match wire::decode(&stored.payload) {
            Ok(event) => event,
            Err(error) => {
                tracing::warn!(seq = stored.seq, event_type = %stored.event_type, %error, "a stored event does not decode; read_back leaves it out");
                continue;
            }
        };
        match &event {
            Event::RunStarted(_) => out.push(RunEvent::RunStarted { continues: None }),
            Event::StepStarted(e) => out.push(RunEvent::StepStarted {
                name: e.step_name.as_str().to_owned(),
            }),
            Event::StepFinished(e) => out.push(RunEvent::StepFinished {
                name: e.step_name.as_str().to_owned(),
            }),
            Event::TextMessageStart(e) => out.push(RunEvent::TextStarted {
                message: e.message_id.as_str().into(),
            }),
            Event::TextMessageContent(e) => out.push(RunEvent::TextDelta {
                message: e.message_id.as_str().into(),
                delta: e.delta.clone(),
            }),
            Event::TextMessageEnd(e) => out.push(RunEvent::TextFinished {
                message: e.message_id.as_str().into(),
                incomplete: wire::is_incomplete(&event),
            }),
            Event::ReasoningMessageStart(e) => out.push(RunEvent::ReasoningStarted {
                message: e.message_id.as_str().into(),
            }),
            Event::ReasoningMessageContent(e) => out.push(RunEvent::ReasoningDelta {
                message: e.message_id.as_str().into(),
                delta: e.delta.clone(),
            }),
            Event::ReasoningMessageEnd(e) => out.push(RunEvent::ReasoningFinished {
                message: e.message_id.as_str().into(),
                incomplete: wire::is_incomplete(&event),
            }),
            Event::ToolCallStart(e) => out.push(RunEvent::ToolCallStarted {
                call: e.tool_call_id.as_str().into(),
                name: e.tool_call_name.clone(),
                parent: e.parent_message_id.as_ref().map(|id| id.as_str().into()),
            }),
            Event::ToolCallArgs(e) => out.push(RunEvent::ToolCallArgs {
                call: e.tool_call_id.as_str().into(),
                delta: e.delta.clone(),
            }),
            Event::ToolCallEnd(e) => out.push(RunEvent::ToolCallFinished {
                call: e.tool_call_id.as_str().into(),
            }),
            Event::ToolCallResult(e) => {
                let (allowed_by, approved_by) = wire::allowed(&event);
                out.push(RunEvent::ToolResult {
                    message: e.message_id.as_str().into(),
                    call: e.tool_call_id.as_str().into(),
                    content: e.content.to_text(),
                    allowed_by,
                    approved_by,
                });
            }
            Event::StateSnapshot(_) | Event::StateDelta(_) => {
                if let Err(error) = fold.apply(&event) {
                    tracing::warn!(seq = stored.seq, %error, "a stored state change does not apply; it is left out");
                    continue;
                }
                let now = fold.state().clone();
                out.push(RunEvent::State {
                    state: now.clone(),
                    previous: state.replace(now),
                });
            }
            // Cards are rows of their own: one read back as an activity would be rewritten by
            // the run's finish.
            Event::ActivitySnapshot(e) if e.activity_type == wire::CARD_KIND => {}
            Event::ActivitySnapshot(e) => {
                // `apply` only fails on patches; a snapshot always lands.
                let _ = fold.apply(&event);
                known.insert(e.message_id.as_str().into());
                if let Some(content) = activity_content(&fold, e.message_id.as_str()) {
                    out.push(RunEvent::Activity {
                        message: e.message_id.as_str().into(),
                        kind: e.activity_type.clone(),
                        content,
                    });
                }
            }
            Event::ActivityDelta(e) => {
                if !known.contains(e.message_id.as_str()) {
                    tracing::warn!(seq = stored.seq, message = %e.message_id, "an activity delta has nothing to patch; it is left out");
                    continue;
                }
                if let Err(error) = fold.apply(&event) {
                    tracing::warn!(seq = stored.seq, %error, "a stored activity delta does not apply; it is left out");
                    continue;
                }
                if let Some(content) = activity_content(&fold, e.message_id.as_str()) {
                    out.push(RunEvent::Activity {
                        message: e.message_id.as_str().into(),
                        kind: e.activity_type.clone(),
                        content,
                    });
                }
            }
            Event::Custom(e) if e.name.starts_with(wire::NEWS_PREFIX) => {}
            Event::Custom(e) => out.push(RunEvent::Custom {
                name: e.name.clone(),
                value: e.value.clone(),
            }),
            // REASONING_START and REASONING_END each pair with a message event; a run that is
            // taken over has neither terminal event; the rest StoneTread never writes.
            _ => {}
        }
    }
    out
}

fn activity_content(fold: &Applier, id: &str) -> Option<stonetread_core::JsonObject> {
    match fold.message(&id.into()) {
        Some(ag_ui::Message::Activity(activity)) => Some(activity.content.clone()),
        _ => None,
    }
}
