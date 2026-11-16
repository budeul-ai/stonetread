//! The wire shapes StoneTread puts on AG-UI (output.md "표준 클라이언트가 스트림에 요구하는 것",
//! "질문 카드", "승인 질문이 싣는 것", "run이 아닌 소식"; naming.md "틀린 결론에 닿게 하는 이름" 10).
//!
//! Every StoneTread-specific JSON shape is made here, one function per rule; the other modules
//! call these and build none of their own.

use ag_ui::Event;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use stonetread_core::{
    Author, EventDraft, JsonObject, Message, MessageId, PendingQuestion, QuestionId, QuestionKind,
    QuestionStatus, Role,
};

/// The one key StoneTread uses in an AG-UI `metadata` object: everything StoneTread puts in
/// `metadata` is under it (output.md, the paragraph after "표준 클라이언트가 스트림에 요구하는 것").
pub(crate) const STONETREAD: &str = "stonetread";

/// The activity kind of a question card (output.md "질문 카드").
pub(crate) const CARD_KIND: &str = "stonetread.question";

/// The custom event that carries a message stored outside the run in progress.
pub(crate) const MESSAGE_NEWS: &str = "stonetread.message";

/// The custom event that carries the thread's open interrupts after a change during a run.
pub(crate) const INTERRUPTS_NEWS: &str = "stonetread.interrupts";

/// `CUSTOM` name of a subscription that closes for a reason (brief 2.7; dogfooding D3/S14).
pub(crate) const CLOSING: &str = "stonetread.closing";

/// The prefix of StoneTread's own custom event names; `read_back` leaves such events out.
pub(crate) const NEWS_PREFIX: &str = "stonetread.";

/// What StoneTread says about a message on the wire.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct MessageMarks<'a> {
    /// `"author"`: the author's id.
    pub author: Option<&'a Author>,
    /// `"messageSeq"`: the message sequence number, once stored.
    pub message_seq: Option<u64>,
    /// `"incomplete": true`, only when true.
    pub incomplete: bool,
    /// `"questionId"`: a person's answer to a question that did not wait.
    pub question_id: Option<&'a QuestionId>,
}

impl MessageMarks<'_> {
    /// The `metadata.stonetread` object; keys in camelCase as output.md writes them.
    fn object(&self) -> JsonObject {
        let mut marks = JsonObject::new();
        if let Some(author) = self.author {
            marks.insert("author".into(), json!(author.id()));
        }
        if let Some(seq) = self.message_seq {
            marks.insert("messageSeq".into(), json!(seq));
        }
        if self.incomplete {
            marks.insert("incomplete".into(), json!(true));
        }
        if let Some(question) = self.question_id {
            marks.insert("questionId".into(), json!(question.as_str()));
        }
        marks
    }
}

/// The message's own `metadata` (the application's keys) with `"stonetread"` set to the marks;
/// an application's own `"stonetread"` key is replaced. `None` when the result would be empty:
/// `metadata` is never `null` or `{}` on the wire (REPORT.md 9c).
pub(crate) fn metadata(app: &JsonObject, marks: &MessageMarks<'_>) -> Option<JsonObject> {
    let mut metadata = app.clone();
    metadata.remove(STONETREAD);
    let marks = marks.object();
    if !marks.is_empty() {
        metadata.insert(STONETREAD.into(), Value::Object(marks));
    }
    (!metadata.is_empty()).then_some(metadata)
}

/// The `metadata` of an event that opens or closes a message of a run: `{"stonetread":
/// {"author", "incomplete"?}}`. Sent whole, because the client merges `metadata` one key deep
/// (REPORT.md 9, 9a).
pub(crate) fn signed(author: &Author, incomplete: bool) -> JsonObject {
    let marks = MessageMarks {
        author: Some(author),
        incomplete,
        ..MessageMarks::default()
    };
    metadata(&JsonObject::new(), &marks).unwrap_or_default()
}

/// A person or an agent inside an interrupt or a card: core's `Author` serde form, `{"id",
/// "name"?}` (output.md "승인 질문이 싣는 것").
pub(crate) fn person(author: &Author) -> Value {
    let mut person = JsonObject::new();
    person.insert("id".into(), json!(author.id()));
    if let Some(name) = author.display_name() {
        person.insert("name".into(), json!(name));
    }
    Value::Object(person)
}

/// RFC 3339 in UTC with milliseconds and `Z`.
pub(crate) fn time(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// A stored message as an AG-UI message (output.md row `MESSAGES_SNAPSHOT`). `None` for a
/// message that cannot be put on the wire (a tool message without its call, an activity
/// without content); logged with a warning. Only visible messages are given to it.
pub(crate) fn message(message: &Message, seq: Option<u64>) -> Option<ag_ui::Message> {
    let mut wire = JsonObject::new();
    wire.insert("id".into(), json!(message.id.as_str()));
    wire.insert("role".into(), json!(message.role.as_str()));
    let name = || message.author.as_ref().and_then(Author::display_name);
    match message.role {
        Role::User => {
            wire.insert("content".into(), json!(message.content));
            if let Some(name) = name() {
                wire.insert("name".into(), json!(name));
            }
        }
        Role::Assistant => {
            if !message.content.is_empty() {
                wire.insert("content".into(), json!(message.content));
            }
            if let Some(name) = name() {
                wire.insert("name".into(), json!(name));
            }
            if !message.tool_calls.is_empty() {
                let calls: Vec<Value> = message
                    .tool_calls
                    .iter()
                    .map(|call| {
                        json!({
                            "id": call.id.as_str(),
                            "type": "function",
                            "function": { "name": call.name, "arguments": call.arguments },
                        })
                    })
                    .collect();
                wire.insert("toolCalls".into(), Value::Array(calls));
            }
        }
        Role::Tool => {
            let Some(call) = &message.tool_call_id else {
                tracing::warn!(message = %message.id, "a tool message without its call is not sent");
                return None;
            };
            wire.insert("toolCallId".into(), json!(call.as_str()));
            wire.insert("content".into(), json!(message.content));
        }
        Role::Activity => {
            let Some(activity) = &message.activity else {
                tracing::warn!(message = %message.id, "an activity message without content is not sent");
                return None;
            };
            wire.insert("activityType".into(), json!(activity.kind));
            wire.insert("content".into(), Value::Object(activity.content.clone()));
        }
        Role::Reasoning | Role::System | Role::Developer => {
            wire.insert("content".into(), json!(message.content));
        }
    }
    let marks = MessageMarks {
        author: message.author.as_ref(),
        message_seq: seq,
        incomplete: message.incomplete,
        question_id: message.question_id.as_ref(),
    };
    if let Some(metadata) = metadata(&message.metadata, &marks) {
        wire.insert("metadata".into(), Value::Object(metadata));
    }
    match ag_ui::Message::deserialize(&Value::Object(wire)) {
        Ok(message) => Some(message),
        Err(error) => {
            tracing::warn!(message = %message.id, %error, "a stored message is not a valid AG-UI message");
            None
        }
    }
}

/// An open blocking question as an AG-UI interrupt (output.md "승인 질문이 싣는 것"; api.md "권한"
/// `PendingQuestion`).
pub(crate) fn interrupt(question: &PendingQuestion) -> ag_ui::Interrupt {
    let mut interrupt = ag_ui::Interrupt::new(question.id.as_str(), question.kind.as_str());
    if !question.message.is_empty() {
        interrupt.message = Some(question.message.clone());
    }
    interrupt.tool_call_id = question
        .tool_call_id
        .as_ref()
        .map(|call| call.as_str().into());
    if let Some(Value::Object(schema)) = &question.response_schema {
        interrupt.response_schema = Some(schema.clone());
    }
    interrupt.expires_at = question.expires_at.map(time);

    let mut marks = JsonObject::new();
    marks.insert("agent".into(), json!(question.agent.as_str()));
    marks.insert("runId".into(), json!(question.run_id.as_str()));
    if let Some(by) = &question.requested_by {
        marks.insert("requestedBy".into(), person(by));
    }
    if let Some(tool) = &question.tool {
        marks.insert("tool".into(), json!(tool));
    }
    // The stored argument text as it is (output.md: "`st_tool_calls`에 저장된 인자 그대로").
    if let Some(arguments) = &question.arguments {
        marks.insert("arguments".into(), json!(arguments));
    }
    if let Some(toolset) = &question.toolset {
        marks.insert("toolset".into(), json!(toolset));
    }
    if let Some(account) = &question.account {
        marks.insert("account".into(), json!(account));
    }
    if let Some(owner) = &question.account_owner {
        marks.insert("accountOwner".into(), person(owner));
    }
    // A retry does not offer remembering (output.md: "기억할 수 있다는 것은 싣지 않는다"); an
    // offer with an empty key is nothing offered (core A4). Its lifetime is not sent.
    if let Some(offer) = &question.remember
        && !offer.key.is_empty()
        && question.kind != QuestionKind::Retry
    {
        marks.insert(
            "remember".into(),
            json!({ "key": offer.key, "anyRequester": offer.any_requester }),
        );
    }
    if !question.choices.is_empty() {
        marks.insert("choices".into(), json!(question.choices));
    }
    let mut metadata = JsonObject::new();
    metadata.insert(STONETREAD.into(), Value::Object(marks));
    interrupt.metadata = Some(metadata);
    interrupt
}

/// The card's message id: `"card-"` and the question's id (phase 4 7A.43).
pub(crate) fn card_id(question: &QuestionId) -> MessageId {
    MessageId::from(format!("card-{question}"))
}

/// The question a card message stands for: its stored content's `question_id` (phase 4 2.8),
/// else the id after `card-`.
pub(crate) fn card_question(message: &Message) -> Option<QuestionId> {
    let activity = message.activity.as_ref()?;
    if activity.kind != CARD_KIND {
        return None;
    }
    match activity.content.get("question_id").and_then(Value::as_str) {
        Some(id) => Some(QuestionId::from(id)),
        None => message
            .id
            .as_str()
            .strip_prefix("card-")
            .map(QuestionId::from),
    }
}

/// The card's content, made from the stored question (output.md: "내용은 저장된 질문에서 읽어
/// 만든다").
pub(crate) fn card_content(
    question: &PendingQuestion,
    status: QuestionStatus,
    answered_by: Option<&Author>,
) -> JsonObject {
    let mut content = JsonObject::new();
    content.insert("questionId".into(), json!(question.id.as_str()));
    content.insert("message".into(), json!(question.message));
    content.insert("choices".into(), json!(question.choices));
    if let Some(schema) = &question.response_schema {
        content.insert("responseSchema".into(), schema.clone());
    }
    content.insert("status".into(), json!(status.as_str()));
    content.insert("agent".into(), json!(question.agent.as_str()));
    content.insert("runId".into(), json!(question.run_id.as_str()));
    if let Some(by) = &question.requested_by {
        content.insert("requestedBy".into(), person(by));
    }
    if let Some(at) = question.expires_at {
        content.insert("expiresAt".into(), json!(time(at)));
    }
    if let Some(by) = answered_by {
        content.insert("answeredBy".into(), person(by));
    }
    content
}

/// The `ACTIVITY_SNAPSHOT` that shows a card, signed by the asking agent.
pub(crate) fn card_event(question: &PendingQuestion, content: JsonObject) -> Event {
    let author = Author::new(question.agent.as_str());
    Event::activity_snapshot(card_id(&question.id).as_str(), CARD_KIND, content)
        .with_metadata(signed(&author, false))
}

/// The draft of an event: its type and the event as JSON, as it is stored and sent.
pub(crate) fn draft(event: &Event) -> EventDraft {
    EventDraft::new(
        event.event_type().as_str(),
        // An AG-UI event is plain data with string keys only: serializing it cannot fail.
        serde_json::to_value(event).expect("an AG-UI event always serializes"),
    )
}

/// An event as compact JSON, for a catch-up frame that has no stored payload.
pub(crate) fn text(event: &Event) -> String {
    // An AG-UI event is plain data with string keys only: serializing it cannot fail.
    serde_json::to_string(event).expect("an AG-UI event always serializes")
}

/// A stored payload as an event, for folding and for the typed `Frame::event`; `None` when it
/// does not decode (the caller logs it with where it was). Decoding drops fields the library
/// does not know; what is sent is the stored text, never the re-encoded event (review T4).
pub(crate) fn decode(payload: &Value) -> Result<Event, serde_json::Error> {
    Event::deserialize(payload)
}

/// A stored payload's compact text as an event.
pub(crate) fn decode_text(text: &str) -> Result<Event, serde_json::Error> {
    serde_json::from_str(text)
}

/// `metadata.stonetread.incomplete == true` on an event.
pub(crate) fn is_incomplete(event: &Event) -> bool {
    event
        .metadata()
        .and_then(|metadata| metadata.get(STONETREAD))
        .and_then(|marks| marks.get("incomplete"))
        .and_then(Value::as_bool)
        == Some(true)
}
