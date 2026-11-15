//! The transcript: what was said in a thread, and by whom.
//!
//! A message here is richer than what a model reads. It says who wrote it, holds
//! reasoning and activity that a person sees and a model does not, and can be addressed
//! to one agent only. The context builder reduces it to a model's four roles, and the
//! output layer turns it into an AG-UI message.

use serde::{Deserialize, Serialize};

use crate::JsonObject;
use crate::id::{AgentKey, Author, MessageId, SubagentId, ToolCallId};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    /// Something the application or the runtime tells the model, apart from the system
    /// prompt. Context delivered from the scope journal is a developer message.
    Developer,
    User,
    Assistant,
    /// The result of a tool call.
    Tool,
    /// A model's thinking. Shown to people; never sent back to a model.
    Reasoning,
    /// Structured progress, such as a plan that is ticked off. Shown to people.
    Activity,
}

impl Role {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Developer => "developer",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
            Self::Reasoning => "reasoning",
            Self::Activity => "activity",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "system" => Self::System,
            "developer" => Self::Developer,
            "user" => Self::User,
            "assistant" => Self::Assistant,
            "tool" => Self::Tool,
            "reasoning" => Self::Reasoning,
            "activity" => Self::Activity,
            _ => return None,
        })
    }
}

/// A tool call an assistant message made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: ToolCallId,
    pub name: String,
    /// Exactly what the model wrote. Usually JSON; a model can get it wrong, and it goes
    /// back to the model unchanged.
    pub arguments: String,
    /// A label for people, such as "웹 검색". On the wire: `metadata.title`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// What an activity message shows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Activity {
    /// The activity's type, such as `plan`. A client draws the types it knows.
    pub kind: String,
    pub content: JsonObject,
}

/// One message in a thread.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: MessageId,
    pub role: Role,
    /// Who wrote it. An agent's messages carry the agent's author name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<Author>,
    /// The text. For a tool message, the result.
    #[serde(default)]
    pub content: String,
    /// The tool calls an assistant message made, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// For a tool message: the call it answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<ToolCallId>,
    /// For an activity message: what it shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<Activity>,
    /// The helper that produced it, when an agent handed part of its run to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<SubagentId>,
    /// Whether a model reads it.
    #[serde(default = "yes")]
    pub in_context: bool,
    /// Whether a person sees it.
    #[serde(default = "yes")]
    pub visible: bool,
    /// When set, only this agent reads it. Otherwise every agent in the thread does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audience: Option<AgentKey>,
    /// Anything else to keep with the message. Sent to clients as part of `metadata`.
    #[serde(default, skip_serializing_if = "JsonObject::is_empty")]
    pub metadata: JsonObject,
}

fn yes() -> bool {
    true
}

impl Message {
    fn new(id: MessageId, role: Role, content: String) -> Self {
        Self {
            id,
            role,
            author: None,
            content,
            tool_calls: Vec::new(),
            tool_call_id: None,
            activity: None,
            subagent: None,
            in_context: true,
            visible: true,
            audience: None,
            metadata: JsonObject::new(),
        }
    }

    /// Something a person said.
    pub fn user(id: impl Into<MessageId>, content: impl Into<String>) -> Self {
        Self::new(id.into(), Role::User, content.into())
    }

    /// Something an agent said, with the tool calls it made.
    pub fn assistant(
        id: impl Into<MessageId>,
        content: impl Into<String>,
        tool_calls: Vec<ToolCall>,
    ) -> Self {
        Self {
            tool_calls,
            ..Self::new(id.into(), Role::Assistant, content.into())
        }
    }

    /// The result of a tool call.
    pub fn tool(
        id: impl Into<MessageId>,
        tool_call_id: impl Into<ToolCallId>,
        content: impl Into<String>,
    ) -> Self {
        Self {
            tool_call_id: Some(tool_call_id.into()),
            ..Self::new(id.into(), Role::Tool, content.into())
        }
    }

    /// A model's thinking: shown, and not read back.
    pub fn reasoning(id: impl Into<MessageId>, content: impl Into<String>) -> Self {
        Self {
            in_context: false,
            ..Self::new(id.into(), Role::Reasoning, content.into())
        }
    }

    /// Structured progress: shown, and not read back.
    pub fn activity(
        id: impl Into<MessageId>,
        kind: impl Into<String>,
        content: JsonObject,
    ) -> Self {
        Self {
            activity: Some(Activity {
                kind: kind.into(),
                content,
            }),
            in_context: false,
            ..Self::new(id.into(), Role::Activity, String::new())
        }
    }

    /// Context the runtime gives one agent: read by that agent, and not shown.
    pub fn context(
        id: impl Into<MessageId>,
        audience: AgentKey,
        content: impl Into<String>,
    ) -> Self {
        Self {
            visible: false,
            audience: Some(audience),
            ..Self::new(id.into(), Role::Developer, content.into())
        }
    }

    #[must_use]
    pub fn by(mut self, author: impl Into<Author>) -> Self {
        self.author = Some(author.into());
        self
    }

    #[must_use]
    pub fn in_subagent(mut self, subagent: Option<SubagentId>) -> Self {
        self.subagent = subagent;
        self
    }

    /// Whether `agent` reads this message when it builds a model request.
    #[must_use]
    pub fn is_read_by(&self, agent: &AgentKey) -> bool {
        self.in_context
            && self
                .audience
                .as_ref()
                .is_none_or(|audience| audience == agent)
    }
}
