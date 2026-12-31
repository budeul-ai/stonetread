//! The transcript: what was said in a thread, and by whom.
//!
//! A message here is richer than what a model reads. It says who wrote it, holds reasoning
//! and activity that a person sees and a model does not, and can be meant for one agent
//! only. The engine reduces it to a model's roles, and the output part turns it into an
//! AG-UI message (storage.md "컬럼과 JSON" `st_messages`).

use serde::{Deserialize, Serialize};
use time::UtcDateTime;

use crate::id::{AgentKey, Author, MessageId, QuestionId, RunId, ToolCallId};
use crate::tool::{AllowedBy, ToolCall};
use crate::{ContentPart, Error, FileRef, JsonObject, Result};

/// Who a message is from, as SQL's `st_messages.role` spells it.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    strum::EnumString,
    strum::IntoStaticStr,
)]
#[strum(serialize_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// The system prompt.
    System,
    /// Something the application or the runtime tells the model, apart from the system prompt.
    Developer,
    /// A person.
    User,
    /// An agent.
    Assistant,
    /// The result of a tool call.
    Tool,
    /// A model's thinking. Shown to people; never sent back to a model.
    Reasoning,
    /// Structured progress, such as a plan that is ticked off, or a question card.
    Activity,
}

impl Role {
    /// The SQL spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// The role spelled as [`as_str`](Self::as_str) spells it, or `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        value.parse().ok()
    }
}

/// What an activity message shows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Activity {
    /// The activity's type, such as `plan` or `stonetread.question`. A client draws the types
    /// it knows.
    pub kind: String,
    /// What it shows.
    pub content: JsonObject,
}

impl Activity {
    /// An activity of this type (such as `plan`) showing this content.
    pub fn new(kind: impl Into<String>, content: JsonObject) -> Self {
        Self {
            kind: kind.into(),
            content,
        }
    }
}

/// One message in a thread. Fields are public; the constructors fill in the defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// Unique in the thread for each agent it is meant for (storage.md "키").
    pub id: MessageId,
    /// Who it is from.
    pub role: Role,
    /// Who wrote it. The display name travels in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<Author>,
    /// The concatenated text parts, or the original text of a plain message.
    #[serde(default)]
    pub content: String,
    /// Ordered text and files. When empty, read `content` as a single text part.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<ContentPart>,
    /// Private candidates for the final answer, written only by the engine on
    /// a tool result. These are separate from the files the model reads.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deliverables: Vec<FileRef>,
    /// An assistant message's tool calls, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// A tool message: the call it answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<ToolCallId>,
    /// An activity message: what it shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<Activity>,
    /// Whether a model reads it.
    #[serde(default = "yes")]
    pub in_context: bool,
    /// Whether a person sees it.
    #[serde(default = "yes")]
    pub visible: bool,
    /// When set, only this agent reads it (SQL `for_agent_key`; '' is everyone).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_agent: Option<AgentKey>,
    /// It was cut short (its run was stopped or taken over). A model never reads it. On the
    /// wire: `metadata.stonetread.incomplete`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
    /// This person's message answers that question, one that did not wait. On the wire:
    /// `metadata.stonetread.questionId`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_id: Option<QuestionId>,
    /// A tool message: how its call came to run. Set by the engine on the result of a call
    /// that ran and came back (succeeded, failed, or stopped by itself); a message from an
    /// application with this field set is refused (`INVALID_ARGUMENT`), and a result the
    /// framework wrote in place of one that did not come back carries none. On the wire:
    /// `metadata.stonetread.allowedBy`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_by: Option<AllowedBy>,
    /// A tool message: who approved the call: the person who answered, or who gave the
    /// remembered approval. Set by the engine on the result of a call that ran and came back
    /// (succeeded, failed, or stopped by itself); a message from an application with this field
    /// set is refused (`INVALID_ARGUMENT`), and a result the framework wrote in place of one
    /// that did not come back carries none. On the wire: `metadata.stonetread.approvedBy`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_by: Option<Author>,
    /// The application's own.
    #[serde(default, skip_serializing_if = "JsonObject::is_empty")]
    pub metadata: JsonObject,
}

fn yes() -> bool {
    true
}

/// Unannotated text is a user message with a generated ID.
impl From<&str> for Message {
    fn from(content: &str) -> Self {
        Self::user(content)
    }
}

impl From<String> for Message {
    fn from(content: String) -> Self {
        Self::user(content)
    }
}

impl Message {
    fn new(role: Role, content: String) -> Self {
        Self {
            id: MessageId::generate(),
            role,
            author: None,
            content,
            parts: Vec::new(),
            deliverables: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            activity: None,
            in_context: true,
            visible: true,
            for_agent: None,
            incomplete: false,
            question_id: None,
            allowed_by: None,
            approved_by: None,
            metadata: JsonObject::new(),
        }
    }

    /// Something a person said. The id is generated; `.id(..)` sets it.
    pub fn user(content: impl Into<String>) -> Self {
        Self::new(Role::User, content.into())
    }

    /// A system prompt, as a message (role `system`).
    pub fn system(content: impl Into<String>) -> Self {
        Self::new(Role::System, content.into())
    }

    /// Something the application tells the model, apart from the system prompt (role
    /// `developer`).
    pub fn developer(content: impl Into<String>) -> Self {
        Self::new(Role::Developer, content.into())
    }

    /// Something an agent said.
    pub fn assistant(content: impl Into<String>) -> Self {
        Self::new(Role::Assistant, content.into())
    }

    /// Append a file after the existing text and files. The host still
    /// authorizes access to the selected edition.
    #[must_use]
    pub fn attachment(mut self, file: FileRef) -> Self {
        self.push_attachment(file);
        self
    }

    /// Append a file to this message in place, retaining the message ID.
    pub fn push_attachment(&mut self, file: FileRef) {
        if self.parts.is_empty() && !self.content.is_empty() {
            self.parts.push(ContentPart::Text(self.content.clone()));
        }
        self.parts.push(ContentPart::File(file));
    }

    /// Replace the body with ordered parts and concatenate their text verbatim.
    /// An empty list keeps the current text as a plain message.
    #[must_use]
    pub fn with_parts(mut self, parts: Vec<ContentPart>) -> Self {
        if !parts.is_empty() {
            self.content = parts.iter().filter_map(ContentPart::as_text).collect();
        }
        self.parts = parts;
        self
    }

    /// Files in the message body, in order. On a tool result these are for the
    /// model, independently of candidates for the final answer.
    pub fn attachments(&self) -> impl Iterator<Item = &FileRef> {
        self.parts.iter().filter_map(ContentPart::as_file)
    }

    /// Whether the body contains nonblank text or a file.
    #[must_use]
    pub fn has_content(&self) -> bool {
        !self.content.trim().is_empty() || self.attachments().next().is_some()
    }

    /// Check text, file metadata and payload bounds before using a message.
    pub fn validate_parts(&self) -> Result<()> {
        ContentPart::validate(&self.parts, &self.content)?;
        if !self.deliverables.is_empty() {
            if self.role != Role::Tool || self.tool_call_id.is_none() {
                return Err(Error::invalid_argument(
                    "only a tool result can carry files for the final answer",
                ));
            }
            crate::validate_files(&self.deliverables)?;
            crate::limits::check_json_size("a tool result's deliverables", &self.deliverables)?;
        }
        Ok(())
    }

    /// Check a caller-supplied message. Only complete, visible user input
    /// included in the model's context can carry files.
    /// Nonblocking replies are consumed as text by an already running reader
    /// and cannot add files to its input.
    pub fn validate_input_parts(&self) -> Result<()> {
        if !self.deliverables.is_empty() {
            return Err(Error::invalid_argument(
                "only the engine can set a message's `deliverables`",
            ));
        }
        if (self.role != Role::User
            || self.question_id.is_some()
            || !self.visible
            || !self.in_context
            || self.incomplete)
            && self.attachments().next().is_some()
        {
            return Err(Error::invalid_argument(
                "input files require a complete, visible user message in context without `question_id`",
            ));
        }
        self.validate_parts()
    }

    /// The result of a tool call.
    pub fn tool(tool_call_id: impl Into<ToolCallId>, content: impl Into<String>) -> Self {
        Self {
            tool_call_id: Some(tool_call_id.into()),
            ..Self::new(Role::Tool, content.into())
        }
    }

    /// A model's thinking: shown, and not read back.
    pub fn reasoning(content: impl Into<String>) -> Self {
        Self {
            in_context: false,
            ..Self::new(Role::Reasoning, content.into())
        }
    }

    /// Structured progress: shown, and not read back.
    pub fn activity(kind: impl Into<String>, content: JsonObject) -> Self {
        Self {
            activity: Some(Activity {
                kind: kind.into(),
                content,
            }),
            in_context: false,
            ..Self::new(Role::Activity, String::new())
        }
    }

    /// Sets the id.
    #[must_use]
    pub fn id(mut self, id: impl Into<MessageId>) -> Self {
        self.id = id.into();
        self
    }

    /// Sets who wrote it.
    #[must_use]
    pub fn author(mut self, author: impl Into<Author>) -> Self {
        self.author = Some(author.into());
        self
    }

    /// An assistant message's tool calls, in order; added to those given before.
    #[must_use]
    pub fn tool_calls<I>(mut self, calls: I) -> Self
    where
        I: IntoIterator<Item = ToolCall>,
    {
        self.tool_calls.extend(calls);
        self
    }

    /// Whether a model reads it.
    #[must_use]
    pub fn in_context(mut self, yes: bool) -> Self {
        self.in_context = yes;
        self
    }

    /// Whether a person sees it.
    #[must_use]
    pub fn visible(mut self, yes: bool) -> Self {
        self.visible = yes;
        self
    }

    /// Only this agent reads it.
    #[must_use]
    pub fn for_agent(mut self, agent: impl Into<AgentKey>) -> Self {
        self.for_agent = Some(agent.into());
        self
    }

    /// It was cut short; a model never reads it.
    #[must_use]
    pub fn incomplete(mut self, yes: bool) -> Self {
        self.incomplete = yes;
        self
    }

    /// This person's message answers that question, one that did not wait.
    #[must_use]
    pub fn question_id(mut self, question_id: impl Into<QuestionId>) -> Self {
        self.question_id = Some(question_id.into());
        self
    }

    /// A tool message: how its call came to run.
    #[must_use]
    pub fn allowed_by(mut self, by: AllowedBy) -> Self {
        self.allowed_by = Some(by);
        self
    }

    /// A tool message: who approved the call.
    #[must_use]
    pub fn approved_by(mut self, author: impl Into<Author>) -> Self {
        self.approved_by = Some(author.into());
        self
    }

    /// One entry of the application's own metadata. A second one with the same key replaces
    /// the first.
    #[must_use]
    pub fn metadata(mut self, key: impl Into<String>, value: impl Into<serde_json::Value>) -> Self {
        self.metadata.insert(key.into(), value.into());
        self
    }

    /// The text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.content
    }

    /// A public text or file turn eligible for task context. A tool result, a reply
    /// to an input request or an activity is never an original task question.
    /// The caller still checks the conversation, author and sequence boundary.
    #[must_use]
    pub fn is_public_task_text(&self) -> bool {
        matches!(self.role, Role::User | Role::Assistant)
            && self.visible
            && self.in_context
            && !self.incomplete
            && self.for_agent.is_none()
            && self.tool_calls.is_empty()
            && self.tool_call_id.is_none()
            && self.question_id.is_none()
            && self.activity.is_none()
            && self.approved_by.is_none()
            && self.allowed_by.is_none()
            && self.deliverables.is_empty()
            && self.has_content()
    }

    /// Whether `agent` reads it when a model request is built: it is in context, it is not
    /// incomplete, and it is for everyone or for that agent.
    #[must_use]
    pub fn is_read_by(&self, agent: &AgentKey) -> bool {
        self.in_context
            && !self.incomplete
            && self.for_agent.as_ref().is_none_or(|only| only == agent)
    }
}

/// A message with its place in the thread (api.md `stored_messages`).
#[derive(Debug, Clone, PartialEq)]
pub struct StoredMessage {
    /// The message sequence number: 1 for the thread's first, then counting up without gaps.
    pub seq: u64,
    /// The run that produced it. `None` for what arrived from outside a run.
    pub run_id: Option<RunId>,
    /// When it was stored, by the store's clock.
    pub created_at: UtcDateTime,
    /// The message.
    pub message: Message,
}

impl std::ops::Deref for StoredMessage {
    type Target = Message;

    fn deref(&self) -> &Message {
        &self.message
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_plain_text_messages_keep_their_wire_shape() {
        let wire = serde_json::json!({
            "id": "m", "role": "user", "content": "그대로",
            "in_context": true, "visible": true
        });
        let message: Message = serde_json::from_value(wire.clone()).unwrap();
        message.validate_input_parts().unwrap();
        assert!(message.parts.is_empty() && message.deliverables.is_empty());
        assert_eq!(message, Message::user("그대로").id("m"));
        assert_eq!(serde_json::to_value(&message).unwrap(), wire);
        assert_eq!(message.with_parts(vec![]).text(), "그대로");
    }

    #[test]
    fn ordered_parts_keep_exact_text_file_positions_and_identity() {
        let pdf = FileRef::new("paper", 1, "관측.pdf", "application/pdf", 48).unwrap();
        let image = FileRef::new("plot", 2, "추이.png", "image/png", 61).unwrap();
        let message = Message::user("처음").id("original").attachment(pdf.clone());
        assert_eq!(
            message.parts,
            [
                ContentPart::Text("처음".into()),
                ContentPart::File(pdf.clone())
            ]
        );
        let mut message = message.with_parts(vec![
            ContentPart::File(pdf.clone()),
            ContentPart::Text("첫 줄\n".into()),
            ContentPart::File(image.clone()),
            ContentPart::Text("둘째".into()),
            ContentPart::Text(" 줄".into()),
        ]);
        message.push_attachment(pdf.clone());
        message.validate_input_parts().unwrap();
        assert_eq!(message.id, "original");
        assert_eq!(message.text(), "첫 줄\n둘째 줄");
        assert_eq!(
            message.attachments().collect::<Vec<_>>(),
            [&pdf, &image, &pdf]
        );
        let wire = serde_json::to_value(&message).unwrap();
        assert_eq!(
            wire["parts"][2],
            serde_json::json!({"type":"file", "value":image})
        );
        assert_eq!(serde_json::from_value::<Message>(wire).unwrap(), message);
    }

    #[test]
    fn a_file_alone_is_a_public_task_turn_under_the_same_visibility_rules() {
        let file = FileRef::new("file", 3, "name", "image/png", 2).unwrap();
        assert!(!Message::user("\t ").has_content());
        for message in [Message::user(""), Message::assistant("")] {
            let turn = message.attachment(file.clone());
            assert!(turn.has_content() && turn.is_public_task_text());
            assert_eq!(turn.parts, [ContentPart::File(file.clone())]);
            assert!(!turn.clone().visible(false).is_public_task_text());
            assert!(!turn.clone().incomplete(true).is_public_task_text());
            assert!(!turn.clone().for_agent("private").is_public_task_text());
            let reply = turn.question_id("q");
            assert!(!reply.is_public_task_text());
            assert!(reply.validate_input_parts().is_err());
        }
        Message::user("text")
            .question_id("q")
            .validate_input_parts()
            .unwrap();
    }

    #[test]
    fn tool_result_files_are_separate_from_private_delivery_candidates() {
        let shown = FileRef::new("sheet", 1, "report.csv", "text/csv", 2).unwrap();
        let read = FileRef::new("screen", 1, "private.png", "image/png", 6).unwrap();
        let mut message = Message::tool("export", "").attachment(read.clone());
        message.deliverables.push(shown);
        message.validate_parts().unwrap();
        assert!(message.validate_input_parts().is_err());
        assert!(!message.is_public_task_text());
        assert_eq!(message.attachments().collect::<Vec<_>>(), [&read]);
        let wire = serde_json::to_value(&message).unwrap();
        assert_eq!(serde_json::from_value::<Message>(wire).unwrap(), message);
        message.role = Role::Assistant;
        assert!(message.validate_parts().is_err());
        message.role = Role::Tool;
        message.deliverables[0].name = "../file".into();
        assert!(message.validate_parts().is_err());
    }

    #[test]
    fn callers_cannot_insert_files_as_an_assistant_tool_or_instruction() {
        let file = FileRef::new("sample", 1, "name", "image/png", 2).unwrap();
        for message in [
            Message::user("text").visible(false),
            Message::user("text").in_context(false),
            Message::user("text").incomplete(true),
            Message::assistant(""),
            Message::tool("call", ""),
            Message::system(""),
            Message::developer(""),
            Message::reasoning(""),
            Message::activity("preview", JsonObject::new()),
        ] {
            message.validate_input_parts().unwrap();
            assert!(
                message
                    .attachment(file.clone())
                    .validate_input_parts()
                    .is_err()
            );
        }
    }

    #[test]
    fn a_user_message_gets_a_generated_id() {
        let first = Message::user("안녕");
        let second = Message::user("안녕");
        first.id.validate().unwrap();
        assert_ne!(first.id, second.id);
        assert_eq!(Message::user("안녕").id("m-1").id, "m-1");
        assert_eq!(first.role, Role::User);
        assert!(first.in_context && first.visible && !first.incomplete);
    }

    #[test]
    fn author_accepts_a_string_or_an_author() {
        let me = Author::new("user:1").name("민수");
        let named = Message::user("...").author(me.clone());
        assert_eq!(named.author.as_ref().unwrap().display_name(), Some("민수"));
        let bare = Message::user("...").author("user:1");
        assert_eq!(bare.author.as_ref().unwrap().display_name(), None);
        assert_eq!(bare.author, Some(me.clone()));
        let borrowed = Message::user("...").author(&me);
        assert_eq!(borrowed.author, Some(me));
    }

    #[test]
    fn reasoning_and_activity_are_not_read_by_models() {
        let agent = AgentKey::from("assistant");
        assert!(!Message::reasoning("생각").is_read_by(&agent));
        assert!(!Message::activity("plan", JsonObject::new()).is_read_by(&agent));
        assert!(Message::assistant("답").is_read_by(&agent));
        assert!(Message::tool("call-1", "결과").is_read_by(&agent));
    }

    #[test]
    fn a_message_for_one_agent_is_read_only_by_it() {
        let mut message = Message::user("숨은 맥락");
        message.for_agent = Some(AgentKey::from("researcher"));
        message.visible = false;
        assert!(message.is_read_by(&AgentKey::from("researcher")));
        assert!(!message.is_read_by(&AgentKey::from("assistant")));
    }

    #[test]
    fn an_incomplete_message_is_not_read() {
        let mut message = Message::assistant("쓰다 만");
        message.incomplete = true;
        assert!(!message.is_read_by(&AgentKey::from("assistant")));
    }

    #[test]
    fn a_stored_message_reads_like_a_message() {
        let stored = StoredMessage {
            seq: 3,
            run_id: None,
            created_at: UtcDateTime::now(),
            message: Message::user("안녕"),
        };
        assert!(stored.visible);
        assert_eq!(stored.text(), "안녕");
        assert_eq!(stored.role, Role::User);
    }

    #[test]
    fn a_message_round_trips_through_json() {
        let mut message = Message::user("답입니다")
            .id("m-1")
            .author(Author::new("user:1").name("민수"));
        message.question_id = Some(QuestionId::from("call-1:q1"));
        message.for_agent = Some(AgentKey::from("assistant"));
        message.incomplete = true;
        message
            .metadata
            .insert("source".into(), serde_json::json!("mobile"));
        let json = serde_json::to_value(&message).unwrap();
        let back: Message = serde_json::from_value(json).unwrap();
        assert_eq!(back, message);
        assert_eq!(back.author.unwrap().display_name(), Some("민수"));

        let plain = Message::tool("call-1", "결과");
        let json = serde_json::to_value(&plain).unwrap();
        assert!(json.get("incomplete").is_none());
        assert_eq!(serde_json::from_value::<Message>(json).unwrap(), plain);
    }

    #[test]
    fn an_activity_built_with_new_equals_the_literal() {
        let mut content = JsonObject::new();
        content.insert("steps".into(), serde_json::json!([]));
        assert_eq!(
            Activity::new("plan", content.clone()),
            Activity {
                kind: "plan".into(),
                content,
            }
        );
    }

    #[test]
    fn a_message_built_with_setters_equals_the_literal() {
        let call = ToolCall::new("c-1", "search", "{}");
        let mut metadata = JsonObject::new();
        metadata.insert("source".into(), serde_json::json!("crm"));
        let built = Message::assistant("찾아볼게요")
            .id("m-1")
            .tool_calls([call.clone()])
            .in_context(false)
            .visible(false)
            .for_agent("assistant")
            .incomplete(true)
            .question_id("q-1")
            .metadata("source", "crm");
        assert_eq!(
            built,
            Message {
                id: MessageId::from("m-1"),
                role: Role::Assistant,
                author: None,
                content: "찾아볼게요".into(),
                parts: Vec::new(),
                deliverables: Vec::new(),
                tool_calls: vec![call],
                tool_call_id: None,
                activity: None,
                in_context: false,
                visible: false,
                for_agent: Some(AgentKey::from("assistant")),
                incomplete: true,
                question_id: Some(QuestionId::from("q-1")),
                allowed_by: None,
                approved_by: None,
                metadata,
            }
        );
    }

    #[test]
    fn every_role_a_person_or_application_writes_has_a_constructor() {
        assert_eq!(Message::system("규칙").role, Role::System);
        assert_eq!(Message::developer("메모").role, Role::Developer);
        let system = Message::system("규칙");
        assert!(system.in_context && system.visible);
    }

    #[test]
    fn a_tool_message_says_how_its_call_came_to_run() {
        let marked = Message::tool("c-1", "sent")
            .id("m-1")
            .allowed_by(AllowedBy::Approval)
            .approved_by("user:1");
        let json = serde_json::to_value(&marked).unwrap();
        assert_eq!(json["allowed_by"], "approval");
        assert_eq!(json["approved_by"], serde_json::json!({ "id": "user:1" }));
        assert_eq!(serde_json::from_value::<Message>(json).unwrap(), marked);

        let plain = Message::tool("c-1", "sent").id("m-1");
        let json = serde_json::to_value(&plain).unwrap();
        assert!(json.get("allowed_by").is_none() && json.get("approved_by").is_none());
        let back: Message = serde_json::from_value(json).unwrap();
        assert_eq!((back.allowed_by, back.approved_by), (None, None));
    }
}
