//! Stable data from initial assembly. Restoring a run must never infer
//! additional permissions or destinations from the current implementation.
use super::{Agent, Instruction, SubagentContext, effects};
use crate::id::AgentKey;
use crate::model::{ModelParams, ToolSpec};
use crate::policy::{ContextPolicy, OutputSpeed};
use crate::skill::SkillSnapshot;
use crate::tool::ToolMember;
use crate::toolset::ToolsetTool;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, time::Duration};

/// What an agent snapshot keeps of a sub-agent: what the run offers and how it parks a call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentSnapshot {
    /// The agent key.
    pub key: AgentKey,
    /// The description the model reads.
    pub description: String,
    /// The timeout in force, in milliseconds: the sub-agent's or the engine's.
    pub timeout_ms: u64,
    /// What the child starts from.
    #[serde(default)]
    pub context: SubagentContext,
    /// Effective refusal at preparation. Work prepared before 0.3 cannot start asking on takeover.
    #[serde(default = "legacy_refusal")]
    pub refuse_questions: bool,
}

fn legacy_refusal() -> bool {
    true
}

impl SubagentSnapshot {
    /// The timeout in force.
    #[must_use]
    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms)
    }
}

/// Limits at admission. Changes may narrow these limits during recovery.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolBudgetSnapshot {
    pub total: Option<u32>,
    pub by_name: BTreeMap<String, u32>,
}

impl From<&Agent> for ToolBudgetSnapshot {
    fn from(agent: &Agent) -> Self {
        Self {
            total: agent.max_tool_calls(),
            by_name: agent.tool_call_limits().clone(),
        }
    }
}

/// What a run's row keeps of the agent it started with (`st_runs.agent_snapshot`). A process
/// that takes the run over uses this for everything but the tools' code.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentSnapshot {
    /// The original definition, even after a worker rebinds code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition_revision: Option<String>,
    /// Absent on older snapshots. An empty pair means no limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_budget: Option<Box<ToolBudgetSnapshot>>,
    /// The key.
    pub key: AgentKey,
    /// The display name.
    pub name: String,
    /// The model, as the run resolved it.
    pub model: String,
    /// The model settings.
    pub params: ModelParams,
    /// The agent's layers, then what context sources added.
    pub instructions: Vec<Instruction>,
    /// The server tools: name, description, schema.
    #[serde(with = "effects")]
    pub tools: Vec<ToolSpec>,
    /// Public group metadata by registered local tool name. Older runs used flat tools.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub tool_members: std::collections::BTreeMap<String, ToolMember>,
    /// Local execution destinations, keyed by registered tool name. Older snapshots
    /// have no bindings and cannot authorize a newly targeted tool.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub tool_targets: std::collections::BTreeMap<String, String>,
    /// Local implementations can use a connection in addition to their destination.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub tool_connections: std::collections::BTreeMap<String, crate::ToolConnection>,
    /// The run's client tools as the engine resolved them at the start: the request's when it
    /// gave some (an empty list: none), else those of the run it continues. A run that
    /// continues this one and is given none reads them from here.
    pub client_tools: Vec<ToolSpec>,
    /// The skills, with their fingerprints.
    pub skills: Vec<SkillSnapshot>,
    /// The bodies of preloaded skills; the source is the skill's name.
    pub preloaded_skill_bodies: Vec<Instruction>,
    /// The bodies of the skills the person picked for this run.
    pub picked_skill_bodies: Vec<Instruction>,
    /// The toolsets, with their tools fixed for the run.
    pub toolsets: Vec<ToolsetSnapshot>,
    /// The policy in force: the agent's or the Runtime's.
    pub context_policy: ContextPolicy,
    /// The speed in force: the run's, the agent's, the model's or the Runtime's.
    pub output_speed: OutputSpeed,
    /// The most steps.
    pub max_steps: u32,
    /// Whether the run reads messages that arrive while it works.
    pub read_messages_while_running: bool,
    /// The agents it may hand a task to, as the run started with them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagents: Vec<SubagentSnapshot>,
    /// A foreground task launcher must not be redirected on worker takeover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_agent: Option<AgentKey>,
}

impl AgentSnapshot {
    /// Compare all fixed identity dimensions before accepting a stored call
    /// or replaying its contents. Absence is an exact value, never a wildcard.
    #[doc(hidden)]
    #[must_use]
    pub fn matches_destination(
        &self,
        name: &str,
        runs_on: crate::RunsOn,
        id: Option<&str>,
        owner: Option<&crate::Author>,
        target: Option<&crate::ToolTarget>,
    ) -> bool {
        match runs_on {
            crate::RunsOn::Server => {
                let connection = self.tool_connections.get(name);
                self.tool_targets.get(name).map(String::as_str)
                    == target.map(crate::ToolTarget::as_str)
                    && connection.map(crate::ToolConnection::id) == id
                    && connection.and_then(crate::ToolConnection::owner) == owner
            }
            crate::RunsOn::Toolset => crate::split_toolset_tool(name).is_some_and(|(set, _)| {
                self.toolsets.iter().any(|s| {
                    s.name == set
                        && s.account.as_deref() == id
                        && s.owner_id.as_deref() == owner.map(crate::Author::id)
                        && s.target.as_ref() == target
                })
            }),
            crate::RunsOn::Client => id.is_none() && owner.is_none() && target.is_none(),
        }
    }
}

/// What an agent snapshot keeps of a toolset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolsetSnapshot {
    /// The toolset's name.
    pub name: String,
    /// The label of its account.
    pub account: Option<String>,
    /// IDs are stable across display name changes.
    pub owner_id: Option<String>,
    /// Host-bound destination, when the server has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<crate::ToolTarget>,
    /// Validated declaration, selection and retry rules, independent of list order.
    pub policy_fingerprint: String,
    /// A listing recovered from the last usable cache after server failure.
    pub stale: bool,
    /// The MCP revision agreed with the server.
    pub revision: Option<String>,
    /// The tools, with their names and schemas fixed for the run.
    #[serde(with = "effects")]
    pub tools: Vec<ToolsetTool>,
    /// The list could not be read; the run started without the toolset.
    pub unavailable: bool,
}
