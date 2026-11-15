//! Tools: what an agent can do besides write.
//!
//! A tool runs in one of two places. A server tool implements [`Tool`] and runs in the
//! runtime. A client tool is only a [`ToolSpec`] that a client sent with its request: when
//! the model calls it, the run ends and the client runs it.
//!
//! Whether a call needs a person first is decided by the tool's [`gate`](Tool::gate), in
//! code, from the arguments. Neither the model nor an agent's instructions can change it.

use std::sync::Arc;

use futures::future::BoxFuture;
use serde::Serialize;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::JsonObject;
use crate::event::RunEvent;
use crate::id::{AgentKey, Author, RunId, ScopeKey, SubagentId, ThreadId, ToolCallId};
use crate::model::ToolSpec;
use crate::store::Store;

/// What stands between a model's call and the tool running.
#[derive(Debug, Clone, PartialEq)]
pub enum Gate {
    /// Nothing. The tool runs.
    Open,
    /// A person has to approve. Approved, the tool runs; refused, it does not, and the
    /// model is told so.
    Approval(Ask),
    /// A person has to answer, and the answer is the result. The tool itself never runs.
    Input(Ask),
}

/// What a person is asked.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ask {
    /// The question, for a person to read.
    pub message: String,
    /// A JSON Schema for the answer. An approval has one already.
    pub response_schema: Option<JsonObject>,
    /// More for the client to show, such as what exactly will be sent and where.
    pub metadata: JsonObject,
}

impl Ask {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.metadata
            .insert("detail".into(), Value::String(detail.into()));
        self
    }

    #[must_use]
    pub fn response_schema(mut self, schema: JsonObject) -> Self {
        self.response_schema = Some(schema);
        self
    }
}

/// What a tool call came back with.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolOutput {
    /// What the model reads, and what a person sees on the tool's card.
    pub content: String,
    /// The thread's shared state after the call, when the tool changed it.
    pub state: Option<Value>,
}

impl ToolOutput {
    pub fn text(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            state: None,
        }
    }

    /// A result that is data: serialized as JSON for the model to read.
    pub fn json(value: &impl Serialize) -> Result<Self, ToolError> {
        serde_json::to_string(value)
            .map(Self::text)
            .map_err(|error| ToolError(format!("the result could not be written as JSON: {error}")))
    }

    #[must_use]
    pub fn with_state(mut self, state: Value) -> Self {
        self.state = Some(state);
        self
    }
}

impl From<String> for ToolOutput {
    fn from(content: String) -> Self {
        Self::text(content)
    }
}

impl From<&str> for ToolOutput {
    fn from(content: &str) -> Self {
        Self::text(content)
    }
}

/// A tool call failed. The message is given to the model as the call's result, so it can
/// try something else; write it for the model to read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ToolError(pub String);

impl ToolError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// What a tool knows about the call it is serving.
#[derive(Clone)]
pub struct ToolContext {
    pub thread: ThreadId,
    pub run: RunId,
    pub scope: ScopeKey,
    /// The agent that made the call.
    pub agent: AgentKey,
    /// Who asked for the work in the first place. A tool that acts for someone, such as a
    /// connector, checks its permission against this, not against the agent.
    pub initiator: Option<Author>,
    pub call: ToolCallId,
    pub subagent: Option<SubagentId>,
    /// Trips when the run is stopped. A tool that waits on something should wait on this too.
    pub cancel: CancellationToken,
    /// The storage layer, for tools that read or write a scope's memory.
    pub store: Arc<dyn Store>,
    emit: Arc<dyn Fn(RunEvent) + Send + Sync>,
}

impl ToolContext {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        thread: ThreadId,
        run: RunId,
        scope: ScopeKey,
        agent: AgentKey,
        initiator: Option<Author>,
        call: ToolCallId,
        subagent: Option<SubagentId>,
        cancel: CancellationToken,
        store: Arc<dyn Store>,
        emit: Arc<dyn Fn(RunEvent) + Send + Sync>,
    ) -> Self {
        Self {
            thread,
            run,
            scope,
            agent,
            initiator,
            call,
            subagent,
            cancel,
            store,
            emit,
        }
    }

    /// Sends something to the clients watching the thread while the tool works: progress
    /// as an activity, a change to the shared state, or an application's own event.
    pub fn emit(&self, event: RunEvent) {
        (self.emit)(event);
    }
}

impl std::fmt::Debug for ToolContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolContext")
            .field("thread", &self.thread)
            .field("run", &self.run)
            .field("scope", &self.scope)
            .field("agent", &self.agent)
            .field("initiator", &self.initiator)
            .field("call", &self.call)
            .finish_non_exhaustive()
    }
}

/// A tool that runs in the runtime.
pub trait Tool: Send + Sync {
    /// What the model is told about the tool.
    fn spec(&self) -> ToolSpec;

    /// A label for people, such as "웹 검색". Shown on the tool's card in place of its name.
    fn title(&self) -> Option<String> {
        None
    }

    /// What stands between this call and the tool running.
    fn gate(&self, _arguments: &Value, _ctx: &ToolContext) -> Gate {
        Gate::Open
    }

    /// Runs the tool. `arguments` is what the model wrote, parsed.
    fn call<'a>(
        &'a self,
        arguments: Value,
        ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<ToolOutput, ToolError>>;
}

type CallFn =
    dyn Fn(Value, ToolContext) -> BoxFuture<'static, Result<ToolOutput, ToolError>> + Send + Sync;
type GateFn = dyn Fn(&Value, &ToolContext) -> Gate + Send + Sync;

/// A tool made from a function.
///
/// ```
/// use serde_json::json;
/// use stonetread_core::tool::{Ask, FnTool, Gate, ToolOutput};
///
/// let send = FnTool::new(
///     "send_email",
///     "Send an email.",
///     json!({ "type": "object", "properties": { "to": { "type": "string" } }, "required": ["to"] }),
///     |arguments, _ctx| async move { Ok(ToolOutput::text(format!("sent to {}", arguments["to"]))) },
/// )
/// .title("외부 전송")
/// .gate(|arguments, _ctx| Gate::Approval(Ask::new(format!("{}에게 메일을 보냅니다.", arguments["to"]))));
/// ```
#[derive(Clone)]
pub struct FnTool {
    spec: ToolSpec,
    call: Arc<CallFn>,
    gate: Option<Arc<GateFn>>,
    title: Option<String>,
}

impl FnTool {
    pub fn new<F, Fut>(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: Value,
        call: F,
    ) -> Self
    where
        F: Fn(Value, ToolContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<ToolOutput, ToolError>> + Send + 'static,
    {
        Self {
            spec: ToolSpec::new(name, description, parameters),
            call: Arc::new(move |arguments, ctx| Box::pin(call(arguments, ctx))),
            gate: None,
            title: None,
        }
    }

    /// Decides, from a call's arguments, whether a person comes first.
    #[must_use]
    pub fn gate(
        mut self,
        gate: impl Fn(&Value, &ToolContext) -> Gate + Send + Sync + 'static,
    ) -> Self {
        self.gate = Some(Arc::new(gate));
        self
    }

    /// Every call needs approval, asked with `message`.
    #[must_use]
    pub fn needs_approval(self, message: impl Into<String>) -> Self {
        let message = message.into();
        self.gate(move |_, _| Gate::Approval(Ask::new(message.clone())))
    }

    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }
}

impl Tool for FnTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn title(&self) -> Option<String> {
        self.title.clone()
    }

    fn gate(&self, arguments: &Value, ctx: &ToolContext) -> Gate {
        self.gate
            .as_ref()
            .map_or(Gate::Open, |gate| gate(arguments, ctx))
    }

    fn call<'a>(
        &'a self,
        arguments: Value,
        ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<ToolOutput, ToolError>> {
        (self.call)(arguments, ctx.clone())
    }
}

impl std::fmt::Debug for FnTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FnTool")
            .field("name", &self.spec.name)
            .finish_non_exhaustive()
    }
}
