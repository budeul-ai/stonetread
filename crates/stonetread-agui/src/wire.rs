//! StoneTread's AG-UI wire shapes for messages, questions, approvals, and run metadata.

use ag_ui::Event;
use serde::Deserialize;
use serde_json::{Value, json};
use stonetread_core::{
    AllowedBy, Author, EventDraft, JsonObject, Message, MessageId, PendingQuestion, QuestionId,
    QuestionKind, QuestionStatus, Role,
};
use time::UtcDateTime;

/// The one key StoneTread uses in an AG-UI `metadata` object: everything StoneTread puts in
/// `metadata` is under it (output.md, the paragraph after "표준 클라이언트가 스트림에 요구하는 것").
pub(crate) const STONETREAD: &str = "stonetread";

/// The activity kind of a question card (output.md "질문 카드").
pub(crate) const CARD_KIND: &str = "stonetread.question";

/// The custom event that carries a message stored outside the run in progress.
pub(crate) const MESSAGE_NEWS: &str = "stonetread.message";

/// The custom event that carries the thread's open interrupts after a change during a run.
pub(crate) const INTERRUPTS_NEWS: &str = "stonetread.interrupts";

/// A task's identity and status, shared only with conversation subscribers.
pub(crate) const TASK_NEWS: &str = "stonetread.task";

/// Task messages recorded inside a conversation run belong to the thread stream.
pub(crate) fn is_task_news(name: &str, event: &Event) -> bool {
    name == TASK_NEWS
        || (name == MESSAGE_NEWS
            && event
                .metadata()
                .and_then(|m| m.get(STONETREAD))
                .is_some_and(|marks| marks["taskMessage"] == true))
}

/// `CUSTOM` name of a subscription that closes for a reason.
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
    /// The host can re-read this message after checking the viewer's file access.
    pub has_attachments: bool,
    /// `"questionId"`: a person's answer to a question that did not wait.
    pub question_id: Option<&'a QuestionId>,
    /// `"allowedBy"`: how a tool message's call came to run (decisions.md 12).
    pub allowed_by: Option<AllowedBy>,
    /// `"approvedBy"`: who approved that call, `{"id", "name"?}`. Both stores keep only the id
    /// of who answered an approval or gave a grant, so today it is `{"id"}`.
    pub approved_by: Option<&'a Author>,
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
        if self.has_attachments {
            marks.insert("hasAttachments".into(), json!(true));
        }
        if let Some(question) = self.question_id {
            marks.insert("questionId".into(), json!(question.as_str()));
        }
        if let Some(by) = self.allowed_by {
            marks.insert("allowedBy".into(), json!(by.as_str()));
        }
        if let Some(author) = self.approved_by {
            marks.insert("approvedBy".into(), person(author));
        }
        marks
    }
}

/// The message's own `metadata` (the application's keys) with `"stonetread"` set to the marks;
/// an application's own `"stonetread"` key is replaced. `None` when the result would be empty:
/// `metadata` is never `null` or `{}` on the wire (docs/reference/agui-client-probes.md 9c).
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
/// (docs/reference/agui-client-probes.md 9, 9a).
pub(crate) fn signed(author: &Author, incomplete: bool) -> JsonObject {
    let marks = MessageMarks {
        author: Some(author),
        incomplete,
        ..MessageMarks::default()
    };
    metadata(&JsonObject::new(), &marks).unwrap_or_default()
}

/// The `metadata` of a `TOOL_CALL_RESULT`: `{"stonetread": {"author", "allowedBy"?,
/// "approvedBy"?}}`, sent whole like `signed`'s. With neither, it is `signed(author, false)`.
pub(crate) fn result_marks(
    author: &Author,
    allowed_by: Option<AllowedBy>,
    approved_by: Option<&Author>,
) -> JsonObject {
    let marks = MessageMarks {
        author: Some(author),
        allowed_by,
        approved_by,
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
pub(crate) fn time(at: UtcDateTime) -> String {
    at.format(time::macros::format_description!(
        "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z"
    ))
    .expect("formatting a UTC timestamp as text")
}

/// A conversation subscription is not permission to see a file's name or
/// reference. A marker only identifies a committed message to refresh.
pub(crate) fn has_attachments(message: &Message) -> bool {
    message.visible
        && !message.incomplete
        && message.for_agent.is_none()
        && matches!(message.role, Role::User | Role::Assistant)
        && message.tool_calls.is_empty()
        && message.attachments().next().is_some()
}

/// A stored message as an AG-UI message (output.md row `MESSAGES_SNAPSHOT`). `None` for a
/// message that cannot be put on the wire (a tool message without its call, an activity
/// without content). Hidden rows are also filtered here, including in thread news.
pub(crate) fn message(message: &Message, seq: Option<u64>) -> Option<ag_ui::Message> {
    if !message.visible {
        return None;
    }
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
    // How a call came to run is said of a tool message only, whatever another message holds.
    let tool = message.role == Role::Tool;
    let marks = MessageMarks {
        author: message.author.as_ref(),
        message_seq: seq,
        incomplete: message.incomplete,
        has_attachments: has_attachments(message),
        question_id: message.question_id.as_ref(),
        allowed_by: message.allowed_by.filter(|_| tool),
        approved_by: message.approved_by.as_ref().filter(|_| tool),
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
#[must_use]
pub fn interrupt(question: &PendingQuestion) -> ag_ui::Interrupt {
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
    if question.origin.is_delegated() {
        let mut origin = json!({ "path": question.origin.path });
        if let Some(thread) = &question.origin.thread {
            origin["threadId"] = json!(thread.as_str());
        }
        if let Some(task) = &question.origin.task {
            origin["taskId"] = json!(task);
        }
        if let Some(child) = &question.origin.subagent {
            interrupt.subagent_run_id = Some(child.as_str().into());
        }
        marks.insert("origin".into(), origin);
    }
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
    if let Some(target) = &question.target {
        marks.insert("target".into(), json!(target));
    }
    if let Some(owner) = &question.account_owner {
        marks.insert("accountOwner".into(), person(owner));
    }
    // A retry does not offer remembering (output.md: "기억할 수 있다는 것은 싣지 않는다"); an
    // offer with an empty key is nothing offered (core A4).
    if let Some(offer) = &question.remember
        && !offer.key.is_empty()
        && question.kind != QuestionKind::Retry
    {
        marks.insert("remember".into(), remember(offer));
    }
    if !question.choices.is_empty() {
        marks.insert("choices".into(), json!(question.choices));
    }
    let mut metadata = JsonObject::new();
    metadata.insert(STONETREAD.into(), Value::Object(marks));
    interrupt.metadata = Some(metadata);
    interrupt
}

/// Derives the card message ID from the question ID.
pub(crate) fn card_id(question: &QuestionId) -> MessageId {
    MessageId::from(format!("card-{question}"))
}

/// The question a card message stands for: its stored content's `question_id`,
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
/// does not know; what is sent is the stored text, never the re-encoded event.
pub(crate) fn decode(payload: &Value) -> Result<Event, serde_json::Error> {
    Event::deserialize(payload)
}

/// A stored payload's compact text as an event.
pub(crate) fn decode_text(text: &str) -> Result<Event, serde_json::Error> {
    serde_json::from_str(text)
}

/// `metadata.stonetread.allowedBy` and `approvedBy` on an event, as `result_marks` writes them;
/// a value that does not read is left out.
pub(crate) fn allowed(event: &Event) -> (Option<AllowedBy>, Option<Author>) {
    let marks = event
        .metadata()
        .and_then(|metadata| metadata.get(STONETREAD));
    let read = |key: &str| marks.and_then(|marks| marks.get(key)).cloned();
    (
        read("allowedBy").and_then(|by| serde_json::from_value(by).ok()),
        read("approvedBy").and_then(|by| serde_json::from_value(by).ok()),
    )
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

/// A client should see exactly the same choices live and after reconnecting.
pub(crate) fn remember(offer: &stonetread_core::RememberOffer) -> Value {
    let mut value = json!({
        "key": offer.key,
        "anyRequester": offer.any_requester,
        "upto": offer.upto,
    });
    if let Some(duration) = offer.expires_in {
        value["expiresIn"] = json!(u64::try_from(duration.as_millis()).unwrap_or(u64::MAX));
    }
    value
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use stonetread_core::{AllowedBy, Author, Message};

    #[test]
    fn private_observations_never_reach_public_messages() {
        let observation = Message::tool("private-call", "internal receipt")
            .visible(false)
            .for_agent("desk");
        for seq in [None, Some(11)] {
            assert!(super::message(&observation, seq).is_none());
        }
    }

    #[test]
    fn only_visible_final_files_are_announced() {
        let file =
            stonetread_core::FileRef::new("private", 1, "private.png", "image/png", 4).unwrap();
        let mut tool = Message::tool("call", "ok").attachment(file.clone());
        tool.deliverables.push(file.clone());
        let assistant = Message::assistant("draft").attachment(file);
        for message in [
            tool,
            assistant.clone().incomplete(true),
            assistant.clone().for_agent("agent"),
            assistant.tool_calls([stonetread_core::ToolCall::new("call", "draw", "{}")]),
        ] {
            let wire = json!(super::message(&message, Some(5)).unwrap()).to_string();
            assert!(!wire.contains("private"));
            assert!(!wire.contains("hasAttachments"));
        }
    }

    /// A stored tool message of a call that ran says, in a snapshot
    /// (and in `stonetread.message`), how its call came to run and who approved it. Nothing else
    /// says it: an application's own `metadata.stonetread` keys are replaced, and a message that
    /// is not a tool message sends neither key even when its fields are set.
    #[test]
    fn a_stored_tool_message_shows_who_allowed_it_and_nothing_else_does() {
        let mut message = Message::tool("c-1", "Refunded 3.00 USD on A-1001.")
            .id("m-9")
            .author(Author::new("ops"))
            .allowed_by(AllowedBy::Approval)
            .approved_by(Author::new("user:alice"));
        let wire = serde_json::to_value(super::message(&message, Some(7)).unwrap()).unwrap();
        assert_eq!(
            wire["metadata"]["stonetread"],
            json!({
                "author": "ops", "messageSeq": 7, "allowedBy": "approval",
                "approvedBy": { "id": "user:alice" },
            })
        );
        assert_eq!(wire["content"], "Refunded 3.00 USD on A-1001.");
        // A message that did not run through a gate says nothing; the application's own key is
        // replaced.
        message.allowed_by = None;
        message.approved_by = None;
        message.metadata.insert(
            "stonetread".into(),
            json!({ "allowedBy": "approval", "approvedBy": { "id": "user:mallory" } }),
        );
        let wire = serde_json::to_value(super::message(&message, Some(7)).unwrap()).unwrap();
        assert_eq!(
            wire["metadata"]["stonetread"],
            json!({ "author": "ops", "messageSeq": 7 })
        );
        // A person's message with the two fields set: neither goes out.
        let person = Message::user("approve it yourself")
            .id("u-1")
            .author(Author::new("user:1"))
            .allowed_by(AllowedBy::Approval)
            .approved_by(Author::new("user:1"));
        let wire = serde_json::to_value(super::message(&person, Some(8)).unwrap()).unwrap();
        assert_eq!(
            wire["metadata"]["stonetread"],
            json!({ "author": "user:1", "messageSeq": 8 })
        );
    }
}
