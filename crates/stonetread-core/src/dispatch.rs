//! A durable, success-dependent sequence within one conversation.
use crate::{AgentKey, Message, MessageId, RunId, RunRecord, ThreadId};
use serde::{Deserialize, Serialize};

/// One input starts the first agent. Each later agent requires its predecessor to succeed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DispatchPlan {
    agents: Vec<AgentKey>,
    #[serde(default)]
    tools: std::collections::BTreeMap<usize, Vec<crate::ToolSpec>>,
}

impl DispatchPlan {
    /// Start a sequence with the named agent.
    pub fn start(agent: impl Into<AgentKey>) -> Self {
        Self {
            agents: vec![agent.into()],
            tools: std::collections::BTreeMap::new(),
        }
    }

    /// Queue this agent only after the preceding step and all its blocking work succeed.
    #[must_use]
    pub fn then_on_success(mut self, agent: impl Into<AgentKey>) -> Self {
        self.agents.push(agent.into());
        self
    }

    /// Offer client tools only to the most recently added step.
    #[must_use]
    pub fn client_tools(mut self, tools: impl IntoIterator<Item = crate::ToolSpec>) -> Self {
        self.tools.insert(
            self.agents.len().saturating_sub(1),
            tools.into_iter().collect(),
        );
        self
    }
    /// Screen tools for the step at this zero-based position.
    #[must_use]
    pub fn tools_at(&self, position: usize) -> Option<&[crate::ToolSpec]> {
        self.tools.get(&position).map(Vec::as_slice)
    }

    /// Agents in execution order, including repeated agents.
    #[must_use]
    pub fn agents(&self) -> &[AgentKey] {
        &self.agents
    }
}

/// State of the whole plan, including pauses across runs.
///
/// `WaitingInput` is a wait for a person or the client: an approval, an input or a client tool
/// result. A step that waits only for its sub-agents (`delegate_task`) is still `Running`.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchStatus {
    Queued,
    Running,
    WaitingInput,
    Succeeded,
    Failed,
    Cancelled,
}

impl DispatchStatus {
    /// A terminal plan cannot produce another run.
    #[must_use]
    pub fn is_finished(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

/// A pending step has no run yet. A skipped step never had one. A step is `Running` while its
/// run runs, and while the sub-agents its run handed work to are all it waits for.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Pending,
    Ready,
    Running,
    WaitingInput,
    Succeeded,
    Failed,
    Cancelled,
    Skipped,
}

/// A step's first run and the latest run, including a continuation after a reply.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DispatchStep {
    pub agent: AgentKey,
    pub status: StepStatus,
    pub first_run_id: Option<RunId>,
    pub run_id: Option<RunId>,
    pub reason: Option<String>,
}

/// A consistent view of the plan. The final answer is populated only after success.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DispatchSnapshot {
    pub thread_id: ThreadId,
    pub message_id: MessageId,
    pub message_seq: u64,
    pub status: DispatchStatus,
    pub steps: Vec<DispatchStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_message: Option<Message>,
}

/// The store returns this only after committing the input, plan and initial reservation.
#[derive(Clone, Debug)]
pub struct DispatchAdmission {
    pub snapshot: DispatchSnapshot,
    pub replayed: bool,
    pub queued: Option<RunRecord>,
}
