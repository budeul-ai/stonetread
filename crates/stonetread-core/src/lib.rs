//! StoneTread's shared vocabulary.
//!
//! StoneTread has three layers. The runtime runs an agent. The output layer streams what
//! the agent produces to every client watching. The storage layer keeps the conversation
//! and what was learned from it. This crate is what the three agree on:
//!
//! - [`id`]: identifiers, all strings the outside world may have chosen.
//! - [`message`]: the transcript.
//! - [`event`]: what a run produces, before it is put on the wire.
//! - [`agent`] and [`tool`]: who answers, and what it can do.
//! - [`model`]: talking to a model provider.
//! - [`streaming`]: how fast text reaches a client.
//! - [`store`]: the storage port.
//!
//! It holds no I/O and knows no wire protocol.

pub mod agent;
pub mod error;
pub mod event;
pub mod id;
pub mod message;
pub mod model;
pub mod store;
pub mod streaming;
pub mod tool;

/// A JSON object.
pub type JsonObject = serde_json::Map<String, serde_json::Value>;

pub use agent::{Agent, AgentBuilder, ContextPolicy, Instruction, JournalRead, Limits};
pub use error::{Error, StoreError};
pub use event::{Answer, AnswerStatus, Interrupt, Outcome, RunEvent};
pub use id::{
    AgentKey, Author, InterruptId, MessageId, RunId, ScopeKey, SubagentId, ThreadId, ToolCallId,
};
pub use message::{Activity, Message, Role, ToolCall};
pub use model::{
    ChatMessage, FinishReason, ModelError, ModelEvent, ModelInfo, ModelParams, ModelProvider,
    ModelRegistry, ModelRequest, ModelStream, Thinking, ToolCallRequest, ToolSpec, Usage,
};
pub use store::Store;
pub use streaming::{Pace, StreamingConfig};
pub use tool::{Ask, FnTool, Gate, Tool, ToolContext, ToolError, ToolOutput};
