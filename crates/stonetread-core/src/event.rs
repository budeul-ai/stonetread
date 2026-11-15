//! What a run produces, as the runtime says it.
//!
//! The runtime does not know the wire protocol. It emits these, and the output layer
//! turns each into AG-UI events, gives it a place in the thread's order, and sends it to
//! every client watching. Each variant has a counterpart in AG-UI, so nothing is lost on
//! the way out.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::JsonObject;
use crate::id::{InterruptId, MessageId, RunId, SubagentId, ToolCallId};
use crate::message::Message;
use crate::model::Usage;

/// One thing that happened in a thread.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RunEvent {
    /// A run began. `parent` is the run it resumes or continues, if any.
    RunStarted {
        parent: Option<RunId>,
    },
    /// A run ended without failing.
    RunFinished {
        outcome: Outcome,
        usage: Usage,
    },
    /// A run could not finish.
    RunFailed {
        code: String,
        message: String,
        usage: Usage,
    },

    /// A named phase of the run began or ended. Shown beside "working".
    StepStarted {
        name: String,
    },
    StepFinished {
        name: String,
    },

    /// The answer: a message opens, text arrives in pieces, the message closes.
    TextStarted {
        message: MessageId,
    },
    TextDelta {
        message: MessageId,
        delta: String,
    },
    TextFinished {
        message: MessageId,
    },

    /// The model's thinking, in the same three parts.
    ReasoningStarted {
        message: MessageId,
    },
    ReasoningDelta {
        message: MessageId,
        delta: String,
    },
    ReasoningFinished {
        message: MessageId,
    },

    /// A tool call opens, its arguments arrive in pieces, the call closes. `parent` is
    /// the assistant message the call belongs to.
    ToolCallStarted {
        call: ToolCallId,
        name: String,
        parent: Option<MessageId>,
        title: Option<String>,
    },
    ToolCallArgs {
        call: ToolCallId,
        delta: String,
    },
    ToolCallFinished {
        call: ToolCallId,
    },
    /// What a tool call came back with. It can come after other calls have started.
    ToolResult {
        message: MessageId,
        call: ToolCallId,
        content: String,
    },

    /// The thread's shared state, whole. The output layer sends the difference.
    State {
        state: Value,
    },

    /// An activity message appears, or is replaced.
    Activity {
        message: MessageId,
        kind: String,
        content: JsonObject,
    },
    /// An activity message changes. `patch` is a JSON Patch (RFC 6902) on its content.
    ActivityPatch {
        message: MessageId,
        kind: String,
        patch: Vec<Value>,
    },

    /// A helper the agent started for part of the work begins or ends. What the helper
    /// produces is emitted with its id.
    SubagentStarted {
        subagent: SubagentId,
        name: String,
        description: Option<String>,
    },
    SubagentFinished {
        subagent: SubagentId,
    },

    /// A whole message that arrived outside a run: what a person wrote.
    Message {
        message: Message,
    },

    /// Anything else an application wants its clients to hear.
    Custom {
        name: String,
        value: Value,
    },
}

impl RunEvent {
    /// Whether this ends a run.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::RunFinished { .. } | Self::RunFailed { .. })
    }
}

/// How a run that did not fail ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Outcome {
    /// The agent is done.
    Success,
    /// The agent called tools that the client runs. The client answers with their
    /// results, which starts the next run.
    PendingToolCalls { calls: Vec<ToolCallId> },
    /// The agent asked a person something and cannot go on without the answer.
    Interrupt { interrupts: Vec<Interrupt> },
    /// The run was stopped.
    Cancelled,
}

/// A question a run left for a person: an approval, or anything it cannot decide alone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Interrupt {
    pub id: InterruptId,
    /// What kind of question it is. `tool_call` is an approval of that call; `input` asks
    /// the person for something only they can give.
    pub reason: String,
    /// The tool call that is waiting on the answer.
    pub tool_call: Option<ToolCallId>,
    /// The question, for a person to read.
    pub message: Option<String>,
    /// A JSON Schema the answer's payload follows.
    pub response_schema: Option<JsonObject>,
    #[serde(default, skip_serializing_if = "JsonObject::is_empty")]
    pub metadata: JsonObject,
    pub expires_at: Option<DateTime<Utc>>,
}

/// Reasons StoneTread itself gives an interrupt.
pub mod reason {
    /// The tool call needs a person's approval before it runs.
    pub const TOOL_CALL: &str = "tool_call";
    /// The agent asked a person a question; the answer is the tool call's result.
    pub const INPUT: &str = "input";
}

/// A person's answer to an [`Interrupt`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub interrupt: InterruptId,
    pub status: AnswerStatus,
    /// The answer. For an approval: `{"approved": true}` or `{"approved": false}`.
    pub payload: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerStatus {
    /// The person answered. A refusal is an answer too.
    Resolved,
    /// The question can no longer be answered, and is closed.
    Cancelled,
}

impl Answer {
    /// An approval, or a refusal.
    pub fn approval(interrupt: impl Into<InterruptId>, approved: bool) -> Self {
        Self {
            interrupt: interrupt.into(),
            status: AnswerStatus::Resolved,
            payload: Some(serde_json::json!({ "approved": approved })),
        }
    }

    /// Whether this answer approves: it is resolved and says `approved: true`.
    #[must_use]
    pub fn approves(&self) -> bool {
        self.status == AnswerStatus::Resolved
            && self
                .payload
                .as_ref()
                .and_then(|payload| payload.get("approved"))
                .and_then(Value::as_bool)
                .unwrap_or(false)
    }
}
