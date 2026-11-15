//! Between StoneTread's own vocabulary and AG-UI.
//!
//! This is the only place that knows the wire protocol. The runtime emits
//! [`RunEvent`]s and the storage layer keeps [`Message`]s; here they become AG-UI events
//! and messages, and what a client sends becomes StoneTread's types again.

use ag_ui::server::StateManager;
use ag_ui::{
    ActivityDeltaEvent, ActivitySnapshotEvent, CustomEvent, Event, PatchOperation,
    ReasoningEndEvent, ReasoningMessageContentEvent, ReasoningMessageEndEvent,
    ReasoningMessageStartEvent, ReasoningStartEvent, ResumeEntry, ResumeStatus, RunErrorEvent,
    RunFinishedEvent, RunOutcome, RunStartedEvent, StepFinishedEvent, StepStartedEvent,
    SubagentFinishedEvent, SubagentOutcome, SubagentStartedEvent, TextMessageContentEvent,
    TextMessageEndEvent, TextMessageRole, TextMessageStartEvent, TokenUsage, ToolCallArgsEvent,
    ToolCallEndEvent, ToolCallResultEvent, ToolCallStartEvent,
};
use serde_json::{Value, json};
use stonetread_core::JsonObject;
use stonetread_core::event::{Answer, AnswerStatus, Interrupt, Outcome, RunEvent};
use stonetread_core::id::{Author, InterruptId, RunId, SubagentId, ThreadId};
use stonetread_core::message::{Activity, Message, Role, ToolCall};
use stonetread_core::model::{ToolSpec, Usage};

/// The metadata key that says who wrote a message.
pub const AUTHOR: &str = "author";
/// The metadata key that holds a tool call's label for people.
pub const TITLE: &str = "title";

fn signed(author: Option<&Author>) -> JsonObject {
    let mut metadata = JsonObject::new();
    if let Some(author) = author {
        metadata.insert(AUTHOR.into(), json!(author));
    }
    metadata
}

fn with_metadata(event: Event, metadata: JsonObject) -> Event {
    if metadata.is_empty() { event } else { event.with_metadata(metadata) }
}

/// Turns one run's [`RunEvent`]s into AG-UI events.
///
/// It holds what the translation needs to remember across a run: who the run's agent is,
/// which model answered, and the shared state last sent, so that a change goes out as a
/// difference.
#[derive(Debug)]
pub struct Translator {
    thread: ThreadId,
    run: RunId,
    author: Option<Author>,
    model: Option<String>,
    state: StateManager,
}

impl Translator {
    #[must_use]
    pub fn new(thread: ThreadId, run: RunId, author: Option<Author>, model: Option<String>) -> Self {
        Self { thread, run, author, model, state: StateManager::new() }
    }

    /// The AG-UI events for one [`RunEvent`]. Most map to one; reasoning opens and closes
    /// with two, and a state that did not change maps to none.
    pub fn translate(&mut self, subagent: Option<&SubagentId>, event: RunEvent) -> Vec<Event> {
        let events = self.events_for(event);
        match subagent {
            Some(subagent) => events
                .into_iter()
                .map(|mut event| {
                    // Events that cannot be attributed (the run's own start and end) say so
                    // by returning false, and are left as they are.
                    event.set_subagent_run_id(subagent.as_str());
                    event
                })
                .collect(),
            None => events,
        }
    }

    fn usage(&self, usage: Usage) -> Option<Vec<TokenUsage>> {
        (usage != Usage::default()).then(|| {
            vec![TokenUsage {
                model: self.model.clone(),
                input_tokens: Some(usage.input_tokens),
                output_tokens: Some(usage.output_tokens),
                total_tokens: Some(usage.input_tokens + usage.output_tokens),
                reasoning_tokens: Some(usage.reasoning_tokens),
                cached_input_tokens: Some(usage.cached_tokens),
                ..TokenUsage::default()
            }]
        })
    }

    #[allow(clippy::too_many_lines)] // One arm per event; splitting it would hide the table.
    fn events_for(&mut self, event: RunEvent) -> Vec<Event> {
        let author = self.author.as_ref();
        match event {
            RunEvent::RunStarted { parent } => {
                let mut started = RunStartedEvent::new(self.thread.as_str(), self.run.as_str());
                started.parent_run_id = parent.map(|parent| parent.as_str().into());
                vec![started.into()]
            }
            RunEvent::RunFinished { outcome, usage } => {
                let mut finished = RunFinishedEvent::new(self.thread.as_str(), self.run.as_str())
                    .with_outcome(outcome_to_agui(outcome));
                finished.usage = self.usage(usage);
                vec![finished.into()]
            }
            RunEvent::RunFailed { code, message, usage } => {
                let mut failed = RunErrorEvent::new(message).with_code(code);
                failed.usage = self.usage(usage);
                vec![failed.into()]
            }
            RunEvent::StepStarted { name } => vec![StepStartedEvent::new(name).into()],
            RunEvent::StepFinished { name } => vec![StepFinishedEvent::new(name).into()],
            RunEvent::TextStarted { message } => vec![with_metadata(
                TextMessageStartEvent::new(message.as_str(), TextMessageRole::Assistant).into(),
                signed(author),
            )],
            RunEvent::TextDelta { message, delta } => {
                vec![TextMessageContentEvent::new(message.as_str(), delta).into()]
            }
            RunEvent::TextFinished { message } => {
                vec![TextMessageEndEvent::new(message.as_str()).into()]
            }
            RunEvent::ReasoningStarted { message } => vec![
                ReasoningStartEvent::new(message.as_str()).into(),
                with_metadata(
                    ReasoningMessageStartEvent::new(message.as_str()).into(),
                    signed(author),
                ),
            ],
            RunEvent::ReasoningDelta { message, delta } => {
                vec![ReasoningMessageContentEvent::new(message.as_str(), delta).into()]
            }
            RunEvent::ReasoningFinished { message } => vec![
                ReasoningMessageEndEvent::new(message.as_str()).into(),
                ReasoningEndEvent::new(message.as_str()).into(),
            ],
            RunEvent::ToolCallStarted { call, name, parent, title } => {
                let mut started = ToolCallStartEvent::new(call.as_str(), name);
                started.parent_message_id = parent.map(|parent| parent.as_str().into());
                let mut metadata = signed(author);
                if let Some(title) = title {
                    metadata.insert(TITLE.into(), json!(title));
                }
                vec![with_metadata(started.into(), metadata)]
            }
            RunEvent::ToolCallArgs { call, delta } => {
                vec![ToolCallArgsEvent::new(call.as_str(), delta).into()]
            }
            RunEvent::ToolCallFinished { call } => vec![ToolCallEndEvent::new(call.as_str()).into()],
            RunEvent::ToolResult { message, call, content } => vec![with_metadata(
                ToolCallResultEvent::new(message.as_str(), call.as_str(), content).into(),
                signed(author),
            )],
            RunEvent::State { state } => match self.state.publish(state) {
                Ok(publish) => publish.into_event().into_iter().collect(),
                Err(error) => {
                    tracing::warn!(run = %self.run, %error, "a state change could not be sent");
                    Vec::new()
                }
            },
            RunEvent::Activity { message, kind, content } => vec![with_metadata(
                ActivitySnapshotEvent::new(message.as_str(), kind, content).into(),
                signed(author),
            )],
            RunEvent::ActivityPatch { message, kind, patch } => {
                match serde_json::from_value::<Vec<PatchOperation>>(Value::Array(patch)) {
                    Ok(patch) => {
                        vec![ActivityDeltaEvent::new(message.as_str(), kind, patch).into()]
                    }
                    Err(error) => {
                        tracing::warn!(run = %self.run, %error, "an activity patch is not a JSON Patch");
                        Vec::new()
                    }
                }
            }
            RunEvent::SubagentStarted { subagent, name, description } => {
                let mut started = SubagentStartedEvent::new(subagent.as_str(), name);
                started.description = description;
                vec![started.into()]
            }
            RunEvent::SubagentFinished { subagent } => vec![
                SubagentFinishedEvent::new(subagent.as_str())
                    .with_outcome(SubagentOutcome::Success)
                    .into(),
            ],
            RunEvent::Message { message } => message_events(&message),
            RunEvent::Custom { name, value } => vec![CustomEvent::new(name, value).into()],
        }
    }
}

/// The AG-UI events for a whole message that arrived outside a run: a person's message is
/// a text message that opens, holds its text and closes at once; a tool result is one
/// event. A client that applies them ends up with the message.
#[must_use]
pub fn message_events(message: &Message) -> Vec<Event> {
    let metadata = message_metadata(message);
    let id = message.id.as_str();
    match message.role {
        Role::Tool => match &message.tool_call_id {
            Some(call) => vec![with_metadata(
                ToolCallResultEvent::new(id, call.as_str(), message.content.clone()).into(),
                metadata,
            )],
            None => Vec::new(),
        },
        Role::Activity => match &message.activity {
            Some(activity) => vec![with_metadata(
                ActivitySnapshotEvent::new(id, activity.kind.clone(), activity.content.clone()).into(),
                metadata,
            )],
            None => Vec::new(),
        },
        Role::Reasoning => Vec::new(),
        Role::User | Role::Assistant | Role::System | Role::Developer => {
            let role = match message.role {
                Role::Assistant => TextMessageRole::Assistant,
                Role::System => TextMessageRole::System,
                Role::Developer => TextMessageRole::Developer,
                _ => TextMessageRole::User,
            };
            let mut events = vec![with_metadata(TextMessageStartEvent::new(id, role).into(), metadata)];
            if !message.content.is_empty() {
                events.push(TextMessageContentEvent::new(id, message.content.clone()).into());
            }
            events.push(TextMessageEndEvent::new(id).into());
            events
        }
    }
}

fn message_metadata(message: &Message) -> JsonObject {
    let mut metadata = message.metadata.clone();
    if let Some(author) = &message.author {
        metadata.insert(AUTHOR.into(), json!(author));
    }
    metadata
}

#[must_use]
pub fn outcome_to_agui(outcome: Outcome) -> RunOutcome {
    match outcome {
        Outcome::Success => RunOutcome::Success,
        Outcome::PendingToolCalls { calls } => RunOutcome::success_with_pending_tool_calls(
            calls.iter().map(|call| ag_ui::ToolCallId::from(call.as_str())).collect::<Vec<_>>(),
        ),
        Outcome::Interrupt { interrupts } => {
            RunOutcome::interrupt(interrupts.iter().map(interrupt_to_agui).collect::<Vec<_>>())
        }
        Outcome::Cancelled => RunOutcome::Cancelled,
    }
}

#[must_use]
pub fn interrupt_to_agui(interrupt: &Interrupt) -> ag_ui::Interrupt {
    let mut wire = ag_ui::Interrupt::new(interrupt.id.as_str(), interrupt.reason.clone());
    wire.message.clone_from(&interrupt.message);
    wire.tool_call_id = interrupt.tool_call.as_ref().map(|call| call.as_str().into());
    wire.response_schema.clone_from(&interrupt.response_schema);
    wire.expires_at = interrupt.expires_at.map(|at| at.to_rfc3339());
    wire.metadata = (!interrupt.metadata.is_empty()).then(|| interrupt.metadata.clone());
    wire
}

/// The answers a client sent with a run that resumes.
#[must_use]
pub fn answers_from_agui(resume: &[ResumeEntry]) -> Vec<Answer> {
    resume
        .iter()
        .map(|entry| Answer {
            interrupt: InterruptId::new(entry.interrupt_id.clone()),
            status: match entry.status {
                ResumeStatus::Resolved => AnswerStatus::Resolved,
                ResumeStatus::Cancelled => AnswerStatus::Cancelled,
            },
            payload: entry.payload.clone(),
        })
        .collect()
}

/// The tools a client offers to run itself.
#[must_use]
pub fn tools_from_agui(tools: &[ag_ui::Tool]) -> Vec<ToolSpec> {
    tools
        .iter()
        .map(|tool| ToolSpec::new(tool.name.clone(), tool.description.clone(), tool.parameters.clone()))
        .collect()
}

/// A stored message as an AG-UI message. `None` for one that cannot be put on the wire: a
/// tool message that names no call.
#[must_use]
pub fn message_to_agui(message: &Message) -> Option<ag_ui::Message> {
    let mut wire = JsonObject::new();
    wire.insert("id".into(), json!(message.id));
    wire.insert("role".into(), json!(message.role.as_str()));
    let metadata = message_metadata(message);
    if !metadata.is_empty() {
        wire.insert("metadata".into(), Value::Object(metadata));
    }
    if let Some(subagent) = &message.subagent {
        wire.insert("subagentRunId".into(), json!(subagent));
    }
    match message.role {
        Role::Assistant => {
            if !message.content.is_empty() {
                wire.insert("content".into(), json!(message.content));
            }
            if !message.tool_calls.is_empty() {
                let calls: Vec<Value> = message.tool_calls.iter().map(tool_call_to_agui).collect();
                wire.insert("toolCalls".into(), Value::Array(calls));
            }
        }
        Role::Tool => {
            wire.insert("toolCallId".into(), json!(message.tool_call_id.as_ref()?));
            wire.insert("content".into(), json!(message.content));
        }
        Role::Activity => {
            let activity = message.activity.as_ref()?;
            wire.insert("activityType".into(), json!(activity.kind));
            wire.insert("content".into(), Value::Object(activity.content.clone()));
        }
        Role::User | Role::System | Role::Developer | Role::Reasoning => {
            wire.insert("content".into(), json!(message.content));
        }
    }
    match serde_json::from_value(Value::Object(wire)) {
        Ok(message) => Some(message),
        Err(error) => {
            tracing::warn!(message = %message.id, %error, "a stored message is not a valid AG-UI message");
            None
        }
    }
}

fn tool_call_to_agui(call: &ToolCall) -> Value {
    let mut wire = json!({
        "id": call.id,
        "type": "function",
        "function": { "name": call.name, "arguments": call.arguments },
    });
    if let Some(title) = &call.title {
        wire["metadata"] = json!({ TITLE: title });
    }
    wire
}

/// An AG-UI message a client sent, as a message to store. The author is read from
/// `metadata.author`, and a tool call's label from its `metadata.title`.
#[must_use]
pub fn message_from_agui(message: &ag_ui::Message) -> Message {
    let wire = serde_json::to_value(message).unwrap_or(Value::Null);
    let text = |key: &str| wire.get(key).and_then(Value::as_str).map(str::to_owned);
    let id = text("id").unwrap_or_default();
    let role = text("role").as_deref().and_then(Role::parse).unwrap_or(Role::User);
    let content = match wire.get("content") {
        Some(Value::String(content)) => content.clone(),
        // Content in parts: keep the text. Images and files are not kept yet.
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    };
    let mut metadata = wire.get("metadata").and_then(Value::as_object).cloned().unwrap_or_default();
    let author = metadata.remove(AUTHOR).and_then(|author| author.as_str().map(Author::from));
    let tool_calls = wire
        .get("toolCalls")
        .and_then(Value::as_array)
        .map(|calls| calls.iter().filter_map(tool_call_from_agui).collect())
        .unwrap_or_default();
    let activity = (role == Role::Activity).then(|| Activity {
        kind: text("activityType").unwrap_or_default(),
        content: wire.get("content").and_then(Value::as_object).cloned().unwrap_or_default(),
    });
    Message {
        id: id.into(),
        role,
        author,
        content: if role == Role::Activity { String::new() } else { content },
        tool_calls,
        tool_call_id: text("toolCallId").map(Into::into),
        activity,
        subagent: text("subagentRunId").map(Into::into),
        in_context: !matches!(role, Role::Reasoning | Role::Activity),
        visible: true,
        audience: None,
        metadata,
    }
}

fn tool_call_from_agui(call: &Value) -> Option<ToolCall> {
    let function = call.get("function")?;
    Some(ToolCall {
        id: call.get("id")?.as_str()?.into(),
        name: function.get("name")?.as_str()?.to_owned(),
        arguments: function.get("arguments").and_then(Value::as_str).unwrap_or_default().to_owned(),
        title: call
            .get("metadata")
            .and_then(|metadata| metadata.get(TITLE))
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use stonetread_core::id::{AgentKey, MessageId, ToolCallId};

    use super::*;

    fn wire(events: &[Event]) -> Vec<Value> {
        events.iter().map(|event| serde_json::to_value(event).unwrap()).collect()
    }

    fn translator() -> Translator {
        Translator::new(
            "t-1".into(),
            "r-1".into(),
            Some(Author::from("instance:aa")),
            Some("qwen3.7-plus".into()),
        )
    }

    #[test]
    fn signs_what_opens_a_message() {
        let mut translator = translator();
        let events = wire(&translator.translate(None, RunEvent::TextStarted { message: "m-1".into() }));
        assert_eq!(
            events,
            [json!({
                "type": "TEXT_MESSAGE_START", "messageId": "m-1", "role": "assistant",
                "metadata": { "author": "instance:aa" },
            })]
        );
        let events = wire(&translator.translate(
            None,
            RunEvent::ToolCallStarted {
                call: "c-1".into(),
                name: "web_search".into(),
                parent: Some("m-1".into()),
                title: Some("웹 검색".into()),
            },
        ));
        assert_eq!(
            events,
            [json!({
                "type": "TOOL_CALL_START", "toolCallId": "c-1", "toolCallName": "web_search",
                "parentMessageId": "m-1",
                "metadata": { "author": "instance:aa", "title": "웹 검색" },
            })]
        );
    }

    #[test]
    fn reasoning_opens_and_closes_with_two_events() {
        let mut translator = translator();
        let types = |events: Vec<Event>| -> Vec<String> {
            events.iter().map(|event| event.event_type().as_str().to_owned()).collect()
        };
        assert_eq!(
            types(translator.translate(None, RunEvent::ReasoningStarted { message: "m".into() })),
            ["REASONING_START", "REASONING_MESSAGE_START"]
        );
        assert_eq!(
            types(translator.translate(None, RunEvent::ReasoningFinished { message: "m".into() })),
            ["REASONING_MESSAGE_END", "REASONING_END"]
        );
    }

    #[test]
    fn a_run_ends_on_its_outcome() {
        let mut translator = translator();
        let interrupt = Interrupt {
            id: "int-1".into(),
            reason: "tool_call".into(),
            tool_call: Some(ToolCallId::from("c-1")),
            message: Some("배포".into()),
            response_schema: None,
            metadata: json!({ "detail": "요청: 배포해줘" }).as_object().cloned().unwrap(),
            expires_at: None,
        };
        let events = wire(&translator.translate(
            None,
            RunEvent::RunFinished {
                outcome: Outcome::Interrupt { interrupts: vec![interrupt] },
                usage: Usage { input_tokens: 10, output_tokens: 4, reasoning_tokens: 1, cached_tokens: 0 },
            },
        ));
        assert_eq!(
            events,
            [json!({
                "type": "RUN_FINISHED", "threadId": "t-1", "runId": "r-1",
                "outcome": { "type": "interrupt", "interrupts": [{
                    "id": "int-1", "reason": "tool_call", "toolCallId": "c-1", "message": "배포",
                    "metadata": { "detail": "요청: 배포해줘" },
                }] },
                "usage": [{
                    "model": "qwen3.7-plus", "inputTokens": 10, "outputTokens": 4, "totalTokens": 14,
                    "reasoningTokens": 1, "cachedInputTokens": 0,
                }],
            })]
        );
        let pending = wire(&translator.translate(
            None,
            RunEvent::RunFinished {
                outcome: Outcome::PendingToolCalls { calls: vec!["c-9".into()] },
                usage: Usage::default(),
            },
        ));
        assert_eq!(pending[0]["outcome"], json!({ "type": "success", "pendingToolCallIds": ["c-9"] }));
        assert!(pending[0].get("usage").is_none());
    }

    #[test]
    fn state_goes_out_whole_first_and_as_a_difference_after() {
        let mut translator = translator();
        let long = "가".repeat(200);
        let first = translator.translate(None, RunEvent::State { state: json!({ "draft": { "title": long, "body": "" } }) });
        assert_eq!(first[0].event_type().as_str(), "STATE_SNAPSHOT");
        let second = wire(&translator.translate(None, RunEvent::State { state: json!({ "draft": { "title": long, "body": "한 줄" } }) }));
        assert_eq!(second, [json!({ "type": "STATE_DELTA", "delta": [{ "op": "replace", "path": "/draft/body", "value": "한 줄" }] })]);
        let same = translator.translate(None, RunEvent::State { state: json!({ "draft": { "title": long, "body": "한 줄" } }) });
        assert!(same.is_empty());
    }

    #[test]
    fn a_helpers_output_carries_its_id() {
        let mut translator = translator();
        let subagent = SubagentId::from("sub-1");
        let events = wire(&translator.translate(
            Some(&subagent),
            RunEvent::TextDelta { message: "m".into(), delta: "세 건".into() },
        ));
        assert_eq!(events[0]["subagentRunId"], "sub-1");
        let started = wire(&translator.translate(
            None,
            RunEvent::SubagentStarted {
                subagent: subagent.clone(),
                name: "비교표 정리".into(),
                description: Some("요금제를 비교합니다.".into()),
            },
        ));
        assert_eq!(
            started,
            [json!({ "type": "SUBAGENT_STARTED", "subagentRunId": "sub-1", "name": "비교표 정리", "description": "요금제를 비교합니다." })]
        );
    }

    #[test]
    fn messages_round_trip_through_the_wire_shape() {
        let call = ToolCall {
            id: "c-1".into(),
            name: "send".into(),
            arguments: "{\"to\":\"a@b.c\"}".into(),
            title: Some("외부 전송".into()),
        };
        let mut plan = JsonObject::new();
        plan.insert("title".into(), json!("계획"));
        let messages = [
            Message::user("m-1", "안녕").by("user:u1"),
            Message::assistant("m-2", "보낼게요.", vec![call]).by("instance:aa"),
            Message::tool("m-3", "c-1", "{\"approved\":true}").by("instance:aa"),
            Message::reasoning("m-4", "생각").by("instance:aa"),
            Message::activity("m-5", "plan", plan).by("instance:aa"),
        ];
        for message in &messages {
            let wire = message_to_agui(message).unwrap();
            assert_eq!(&message_from_agui(&wire), message, "{}", message.id);
        }
        let wire = serde_json::to_value(message_to_agui(&messages[1]).unwrap()).unwrap();
        assert_eq!(wire["metadata"]["author"], "instance:aa");
        assert_eq!(wire["toolCalls"][0]["metadata"]["title"], "외부 전송");
        assert_eq!(wire["toolCalls"][0]["function"]["arguments"], "{\"to\":\"a@b.c\"}");
    }

    #[test]
    fn a_persons_message_is_a_text_message_that_opens_and_closes() {
        let events = wire(&message_events(&Message::user("m-1", "@Researcher 조사해줘").by("user:u2")));
        assert_eq!(
            events,
            [
                json!({ "type": "TEXT_MESSAGE_START", "messageId": "m-1", "role": "user", "metadata": { "author": "user:u2" } }),
                json!({ "type": "TEXT_MESSAGE_CONTENT", "messageId": "m-1", "delta": "@Researcher 조사해줘" }),
                json!({ "type": "TEXT_MESSAGE_END", "messageId": "m-1" }),
            ]
        );
        // Context given to one agent is not a message for clients, but it converts like any other.
        let hidden = Message::context(MessageId::from("m-9"), AgentKey::from("instance:aa"), "다른 대화");
        assert!(!hidden.visible);
    }

    #[test]
    fn reads_what_a_client_sends_to_resume() {
        let resume = [ResumeEntry::resolved("int-1", json!({ "approved": true })), ResumeEntry::cancelled("int-2")];
        let answers = answers_from_agui(&resume);
        assert!(answers[0].approves());
        assert_eq!(answers[1].status, AnswerStatus::Cancelled);
        assert!(!answers[1].approves());
    }
}
