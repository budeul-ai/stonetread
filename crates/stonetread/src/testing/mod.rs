//! What an application's tests use (api.md "테스트용"; examples/testing.md): a scripted model,
//! a scripted toolset, a `RunStart` for a resolver, a `ToolContext` for calling a tool, and a
//! wait for the observers. Always compiled; with feature `testing`, `TestControl` moves time
//! and kills a process.

#[cfg(feature = "testing")]
mod control;
mod toolset;

use stonetread_core::{
    AgentKey, Author, DataMap, Result, RunId, RunStart, ThreadId, ToolCallId, ToolContext,
    ToolContextParts,
};

pub use stonetread_model_provider::scripted::{Pause, Reply, ScriptedProvider, ScriptedRequest};

#[cfg(feature = "testing")]
pub use control::TestControl;
pub use toolset::ScriptedToolset;

use crate::Runtime;

/// A `RunStart` for testing a resolver: a new run id, attempt 1, nobody who asked (api.md
/// "테스트용").
#[must_use]
pub fn run_start(agent: impl Into<AgentKey>, thread: &ThreadId) -> RunStart {
    RunStart::new(thread.into(), RunId::generate(), agent.into(), None, 1)
}

/// Waits until no observer row is left undelivered (rows given up on do not count). After
/// `shutdown()` nothing is delivered by this Runtime any more, and it returns at once: `Ok(())`
/// when no row is left.
///
/// # Errors
///
/// - `OBSERVER_FAILED`, at once, when rows are left and an observer's last delivery here failed
///   (an `Err` or a panic of the observer): the message names the observer and its error,
///   instead of waiting through the retries' back-off.
/// - `SHUT_DOWN`, at once, when rows are left after `shutdown()`: another process, or this one
///   after a restart, delivers them.
/// - A store error as it is.
pub async fn observers_delivered(runtime: &Runtime) -> Result<()> {
    runtime.observers_delivered().await
}

/// A `ToolContext` for calling a tool directly in a test (FINDINGS U1): new thread, run and
/// call ids, nobody who asked or approved, no input, no data, not cancelled, and no host, so
/// `post_question` fails. A tool made by `#[tool]` is called as
/// `send_mail().call(tool_context("assistant").data(mailer).build(), json!({..})).await`.
pub fn tool_context(agent: impl Into<AgentKey>) -> TestToolContext {
    TestToolContext {
        parts: ToolContextParts::new(
            ThreadId::generate().into(),
            RunId::generate(),
            agent.into(),
            ToolCallId::generate(),
        ),
    }
}

/// Builds the `ToolContext` of [`tool_context`].
#[must_use]
#[derive(Debug, Clone)]
pub struct TestToolContext {
    parts: ToolContextParts,
}

impl TestToolContext {
    /// Reproduce the original thread and private execution scope of a delegated tool.
    pub fn origin(mut self, origin: crate::CallOrigin) -> Self {
        if origin.is_delegated() {
            self.parts.scope = crate::ExecutionScope::standalone(
                origin.subagent.as_ref().unwrap_or(&self.parts.run_id),
            );
        } else if let Some(thread) = &origin.thread {
            self.parts.scope = crate::ExecutionScope::from(thread);
        }
        self.parts.origin = origin;
        self
    }

    /// The thread the call is in.
    pub fn thread(mut self, thread: impl Into<ThreadId>) -> Self {
        self.parts.scope = crate::ExecutionScope::from(thread.into());
        self.parts.origin = crate::CallOrigin::direct(&self.parts.scope, &self.parts.agent);
        self
    }

    /// The run that makes the call.
    pub fn run(mut self, run: impl Into<RunId>) -> Self {
        self.parts.run_id = run.into();
        self
    }

    /// The call's id.
    pub fn tool_call(mut self, call: impl Into<ToolCallId>) -> Self {
        self.parts.tool_call_id = call.into();
        self
    }

    /// Who asked for the run (`cx.requested_by()`).
    pub fn requested_by(mut self, author: impl Into<Author>) -> Self {
        self.parts.requested_by = Some(author.into());
        self
    }

    /// Who approved the call (`cx.approved_by()`).
    pub fn approved_by(mut self, author: impl Into<Author>) -> Self {
        self.parts.approved_by = Some(author.into());
        self
    }

    /// The person's answer to the tool's `PermissionDecision::input` (`cx.input()`).
    pub fn input(mut self, value: serde_json::Value) -> Self {
        self.parts.input = Some(value);
        self
    }

    /// A value the tool reads with `cx.data::<T>()`. A second value of a type replaces the
    /// first.
    pub fn data<T: Send + Sync + 'static>(mut self, value: T) -> Self {
        self.parts.data = std::mem::replace(&mut self.parts.data, DataMap::new()).with(value);
        self
    }

    /// The context.
    #[must_use]
    pub fn build(self) -> ToolContext {
        ToolContext::new(self.parts)
    }
}
