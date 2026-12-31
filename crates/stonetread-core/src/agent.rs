//! The agent, and the places where the application joins in (api.md "agent", "앱이 끼어드는
//! 자리"; memory.md; overview.md "앱이 채우는 자리").
//!
//! An agent is put together in code, either once (`Runtime::builder().agent(..)`) or for each
//! run by an [`AgentResolver`]. What a run actually used is kept with the run as an
//! [`AgentSnapshot`].

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt};
use serde::{Deserialize, Serialize};

use crate::error::{ContextError, Error, ObserverError, ResolveError, Result};
use crate::id::{AgentKey, Author, ExecutionScope, RunId, ThreadId};
use crate::limits::{check_model_name, check_tool_name};
use crate::message::Message;
use crate::model::{ModelParams, ToolSpec};
use crate::policy::{ContextPolicy, OutputSpeed};
use crate::run::{FinishedRun, SubagentParent};
use crate::skill::{Skill, SkillSnapshot};
use crate::tool::{DELEGATE_TOOL_NAME, IntoTool, RESERVED_TOOL_NAMES, Tool, ToolGroup, ToolMember};
use crate::toolset::{Toolset, ToolsetTool, check_toolset_name, split_toolset_tool};

mod effects;

/// How many steps a run may take unless the agent says otherwise (api.md's example).
const DEFAULT_MAX_STEPS: u32 = 20;

/// One layer of instructions. Layers go from the most general to the most specific, and the
/// model is told where each comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Instruction {
    /// Where the layer comes from, such as `agent`, `instance` or `project`.
    pub source: String,
    /// The text.
    pub text: String,
}

impl Instruction {
    /// A layer from `source`.
    pub fn new(source: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            text: text.into(),
        }
    }
}

/// An agent, ready to run. Built with [`Agent::builder`].
#[derive(Clone)]
pub struct Agent {
    tool_only: bool,
    definition_revision: Option<String>,
    key: AgentKey,
    name: Option<String>,
    model: String,
    params: ModelParams,
    instructions: Vec<Instruction>,
    tools: Vec<Tool>,
    skills: Vec<Skill>,
    skill_toolsets: Vec<SkillToolset>,
    toolsets: Vec<Arc<dyn Toolset>>,
    skill_tool_names: HashSet<String>,
    skill_toolset_sources: BTreeMap<String, BTreeSet<String>>,
    default_members: HashSet<String>,
    context_sources: Vec<Arc<dyn ContextSource>>,
    policy: Option<ContextPolicy>,
    speed: Option<OutputSpeed>,
    max_steps: u32,
    max_tool_calls: Option<u32>,
    tool_call_limits: BTreeMap<String, u32>,
    read_messages_while_running: bool,
    subagents: Vec<Subagent>,
    collaboration: Option<crate::Collaboration>,
    background_lead: Option<AgentKey>,
}

impl Agent {
    #[must_use]
    pub fn definition_revision(&self) -> Option<&str> {
        self.definition_revision.as_deref()
    }

    /// The only agent this conversation may launch as independent work.
    #[must_use]
    pub fn background_agent(&self) -> Option<&AgentKey> {
        self.background_lead.as_ref()
    }

    /// Settings for running this agent as a team lead.
    #[must_use]
    pub fn collaboration(&self) -> Option<&crate::Collaboration> {
        self.collaboration.as_ref()
    }
    /// Starts an agent with the key the application gives it.
    pub fn builder(key: impl Into<AgentKey>) -> AgentBuilder {
        AgentBuilder {
            agent: Self {
                tool_only: false,
                definition_revision: None,
                key: key.into(),
                name: None,
                model: String::new(),
                params: ModelParams::default(),
                instructions: Vec::new(),
                tools: Vec::new(),
                skills: Vec::new(),
                skill_toolsets: Vec::new(),
                toolsets: Vec::new(),
                skill_tool_names: HashSet::new(),
                skill_toolset_sources: BTreeMap::new(),
                default_members: HashSet::new(),
                context_sources: Vec::new(),
                policy: None,
                speed: None,
                max_steps: DEFAULT_MAX_STEPS,
                max_tool_calls: None,
                tool_call_limits: BTreeMap::new(),
                read_messages_while_running: true,
                subagents: Vec::new(),
                collaboration: None,
                background_lead: None,
            },
        }
    }

    /// The agents this one may hand a task to (subagents.md).
    #[must_use]
    pub fn subagents(&self) -> &[Subagent] {
        &self.subagents
    }

    /// The key.
    #[must_use]
    pub fn key(&self) -> &AgentKey {
        &self.key
    }

    /// The display name; the key until `.name(..)` is given.
    #[must_use]
    pub fn name(&self) -> &str {
        self.name.as_deref().unwrap_or(self.key.as_str())
    }

    /// The model, as the model providers name it.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Whether only a host-selected tool invocation may use this agent.
    #[must_use]
    pub fn is_tool_only(&self) -> bool {
        self.tool_only
    }

    /// The model settings.
    #[must_use]
    pub fn params(&self) -> &ModelParams {
        &self.params
    }

    /// The layers of instructions, in order.
    #[must_use]
    pub fn instructions(&self) -> &[Instruction] {
        &self.instructions
    }

    /// The server tools.
    #[must_use]
    pub fn tools(&self) -> &[Tool] {
        &self.tools
    }

    /// The skills.
    #[must_use]
    pub fn skills(&self) -> &[Skill] {
        &self.skills
    }

    /// Skill-specific bindings, including the tools registered by each binding.
    #[must_use]
    pub fn skill_toolsets(&self) -> &[SkillToolset] {
        &self.skill_toolsets
    }

    /// The toolsets.
    #[must_use]
    pub fn toolsets(&self) -> &[Arc<dyn Toolset>] {
        &self.toolsets
    }

    /// Whether an ordinary member also comes from a source used by skills.
    #[doc(hidden)]
    #[must_use]
    pub fn is_default_member(&self, name: &str) -> bool {
        self.default_members.contains(name)
    }

    /// Whether this implementation was registered solely as a candidate for named skill refs.
    /// For a remote member, `toolset` is the source namespace. For a local tool, pass `None`.
    #[must_use]
    pub fn is_skill_candidate(&self, name: &str, toolset: Option<&str>) -> bool {
        match toolset {
            Some(source) => {
                self.skill_toolset_sources.contains_key(source) && !self.is_default_member(name)
            }
            None => self.skill_tool_names.contains(name),
        }
    }

    /// The context sources, in order.
    #[must_use]
    pub fn context_sources(&self) -> &[Arc<dyn ContextSource>] {
        &self.context_sources
    }

    /// The agent's context policy. `None`: the Runtime's default.
    #[must_use]
    pub fn context_policy(&self) -> Option<&ContextPolicy> {
        self.policy.as_ref()
    }

    /// The agent's output speed. `None`: the model's, then the Runtime's.
    #[must_use]
    pub fn output_speed(&self) -> Option<OutputSpeed> {
        self.speed
    }

    /// The most steps a run takes.
    #[must_use]
    pub fn max_steps(&self) -> u32 {
        self.max_steps
    }

    fn check_model(&self) -> Result<()> {
        if self.tool_only {
            return if self.model.is_empty() {
                Ok(())
            } else {
                Err(Error::invalid_argument(
                    "a tool-only agent cannot have a model",
                ))
            };
        }
        if self.model.trim().is_empty() {
            return Err(Error::invalid_argument(format!(
                "agent `{}` needs a model",
                self.key
            )));
        }
        check_model_name(&self.model)
    }

    fn check_limits(&self) -> Result<()> {
        if self.max_steps == 0 {
            return Err(Error::invalid_argument(format!(
                "agent `{}` must be allowed at least one step",
                self.key
            )));
        }
        if self.max_tool_calls == Some(0) {
            return Err(Error::invalid_argument("max_tool_calls must be positive"));
        }
        for (name, limit) in &self.tool_call_limits {
            // Client and toolset names may only become known at run time.
            check_tool_name(name)?;
            if *limit == 0 {
                return Err(Error::invalid_argument(format!(
                    "tool call limit for `{name}` must be positive"
                )));
            }
        }
        Ok(())
    }

    /// Maximum tool requests in one operation, including its continuations.
    #[must_use]
    pub fn max_tool_calls(&self) -> Option<u32> {
        self.max_tool_calls
    }

    /// Per-operation limits keyed by the names presented to the model.
    #[must_use]
    pub fn tool_call_limits(&self) -> &BTreeMap<String, u32> {
        &self.tool_call_limits
    }

    /// Whether a run reads, at its next step, messages the same person sent while it worked.
    #[must_use]
    pub fn read_messages_while_running(&self) -> bool {
        self.read_messages_while_running
    }
}

impl fmt::Debug for Agent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Agent")
            .field("key", &self.key)
            .field("name", &self.name())
            .field("model", &self.model)
            .field(
                "tools",
                &self.tools.iter().map(Tool::name).collect::<Vec<_>>(),
            )
            .field(
                "skills",
                &self.skills.iter().map(Skill::name).collect::<Vec<_>>(),
            )
            .field(
                "toolsets",
                &self.toolsets.iter().map(Toolset::name).collect::<Vec<_>>(),
            )
            .field(
                "subagents",
                &self
                    .subagents
                    .iter()
                    .map(|subagent| subagent.key.as_str())
                    .collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

/// An explicitly registered skill and the tools it exposes once active. The ordinary
/// agent-wide tool and toolset name uniqueness rules also apply inside bindings.
#[derive(Clone)]
pub struct SkillToolset {
    pub(crate) skill: Skill,
    tools: Vec<Tool>,
    toolsets: Vec<Arc<dyn Toolset>>,
}

impl SkillToolset {
    /// Binds tools to this skill. Picking, preloading or successfully reading it activates them.
    #[must_use]
    pub fn new(skill: Skill) -> Self {
        Self {
            skill,
            tools: Vec::new(),
            toolsets: Vec::new(),
        }
    }

    /// Adds a server tool.
    #[must_use]
    pub fn tool(mut self, tool: impl IntoTool) -> Self {
        self.tools.push(tool.into_tool());
        self
    }

    /// Adds server tools.
    #[must_use]
    pub fn tools<T: IntoTool>(mut self, tools: impl IntoIterator<Item = T>) -> Self {
        self.tools
            .extend(tools.into_iter().map(IntoTool::into_tool));
        self
    }

    /// Adds a toolset whose listed tools share this skill's activation.
    #[must_use]
    pub fn toolset(mut self, toolset: impl Toolset) -> Self {
        self.toolsets.push(Arc::new(toolset));
        self
    }

    /// Adds toolsets.
    #[must_use]
    pub fn toolsets<T: Toolset>(self, toolsets: impl IntoIterator<Item = T>) -> Self {
        toolsets.into_iter().fold(self, Self::toolset)
    }

    /// The skill that exposes these tools.
    #[must_use]
    pub fn skill(&self) -> &Skill {
        &self.skill
    }

    /// Exact model-facing names exposed by this binding, including individual remote members.
    pub fn tool_names(&self) -> impl Iterator<Item = &str> {
        self.tools
            .iter()
            .map(Tool::name)
            .chain(self.skill.tool_refs().iter().map(String::as_str))
    }

    /// The names of its toolsets.
    pub fn toolset_names(&self) -> impl Iterator<Item = &str> {
        self.toolsets.iter().map(Toolset::name)
    }
}

impl fmt::Debug for SkillToolset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SkillToolset")
            .field("skill", &self.skill.name())
            .field("tools", &self.tool_names().collect::<Vec<_>>())
            .field("toolsets", &self.toolset_names().collect::<Vec<_>>())
            .finish()
    }
}

/// Builds an [`Agent`]; [`build`](Self::build) checks it.
#[derive(Clone)]
pub struct AgentBuilder {
    agent: Agent,
}

impl AgentBuilder {
    pub(crate) fn add_sources(&mut self, sources: Vec<Arc<dyn ContextSource>>) {
        self.agent.context_sources.extend(sources);
    }
    /// Attach the version of the definition used to assemble this agent.
    #[must_use]
    pub fn definition_revision(mut self, revision: impl Into<String>) -> Self {
        self.agent.definition_revision = Some(revision.into());
        self
    }

    /// Offer `start_task`, `list_tasks`, `steer_task` and `cancel_task` in an ordinary
    /// conversation. The registered lead must enable collaboration. It may be
    /// this agent itself. Synchronous `delegate_task` remains available.
    #[must_use]
    pub fn background_agent(mut self, lead: impl Into<AgentKey>) -> Self {
        self.agent.background_lead = Some(lead.into());
        self
    }

    /// Opt into background tasks with independent contexts and a durable mailbox.
    #[must_use]
    pub fn collaboration(mut self, settings: crate::Collaboration) -> Self {
        self.agent.collaboration = Some(settings);
        self
    }
    /// The display name, put on the agent's messages.
    #[must_use]
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.agent.name = Some(name.into());
        self
    }

    /// The model, as the model providers name it (`qwen3.7-plus`, `qwen:qwen3.7-plus`).
    #[must_use]
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.agent.model = model.into();
        self
    }

    /// Register tools for explicit host invocations without a model provider.
    /// Ordinary runs cannot use this definition.
    #[must_use]
    pub fn tool_only(mut self) -> Self {
        self.agent.tool_only = true;
        self
    }

    /// Model settings: temperature, thinking, the most output tokens.
    #[must_use]
    pub fn params(mut self, params: ModelParams) -> Self {
        self.agent.params = params;
        self
    }

    /// Adds a layer with source `agent`. Called again, the layers stack. Empty text adds
    /// nothing.
    #[must_use]
    pub fn instructions(mut self, text: impl Into<String>) -> Self {
        let text = text.into();
        if !text.trim().is_empty() {
            self.agent
                .instructions
                .push(Instruction::new("agent", text));
        }
        self
    }

    /// Adds a layer with its own source.
    #[must_use]
    pub fn instruction(mut self, layer: Instruction) -> Self {
        self.agent.instructions.push(layer);
        self
    }

    /// Adds a server tool: a [`Tool`], or what `#[tool]` generates.
    #[must_use]
    pub fn tool(mut self, tool: impl IntoTool) -> Self {
        self.agent.tools.push(tool.into_tool());
        self
    }

    /// Registers a local group in declaration order. Each member uses the usual server
    /// execution path, with its public group metadata retained for supporting providers.
    #[must_use]
    pub fn tool_group(self, group: ToolGroup) -> Self {
        self.tools(group.into_tools())
    }

    /// Registers a local tool that skills may select by name using [`crate::SkillBuilder::tool_refs`].
    /// It is exposed only while at least one skill selecting it is active.
    #[must_use]
    pub fn skill_tool(mut self, tool: impl IntoTool) -> Self {
        let tool = tool.into_tool();
        self.agent.skill_tool_names.insert(tool.name().to_owned());
        self.agent.tools.push(tool);
        self
    }

    /// Registers a source of skill-only tools. Skills select individual `source__member` names.
    #[must_use]
    pub fn skill_toolset_source(mut self, toolset: impl Toolset) -> Self {
        self.reserve_skill_source(toolset.name());
        self.toolset(toolset)
    }

    // A catalog validates references before it may select an account. Keep
    // the namespace reserved even if the provider returns no connection.
    pub(crate) fn reserve_skill_source(&mut self, name: &str) -> &mut BTreeSet<String> {
        self.agent
            .skill_toolset_sources
            .entry(name.to_owned())
            .or_default()
    }

    pub(crate) fn skill_sources(&self) -> &BTreeMap<String, BTreeSet<String>> {
        &self.agent.skill_toolset_sources
    }

    pub(crate) fn default_member(&mut self, name: String) {
        self.agent.default_members.insert(name);
    }

    pub(crate) fn has_toolset(&self, name: &str) -> bool {
        self.agent.toolsets.iter().any(|s| s.name() == name)
    }

    /// Adds server tools.
    #[must_use]
    pub fn tools<I, T>(mut self, tools: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: IntoTool,
    {
        self.agent
            .tools
            .extend(tools.into_iter().map(IntoTool::into_tool));
        self
    }

    /// Adds a skill.
    #[must_use]
    pub fn skill(mut self, skill: Skill) -> Self {
        if !skill.tool_refs().is_empty() {
            return self.skill_toolset(SkillToolset::new(skill));
        }
        self.agent.skills.push(skill);
        self
    }

    /// Adds skills.
    #[must_use]
    pub fn skills<I>(self, skills: I) -> Self
    where
        I: IntoIterator<Item = Skill>,
    {
        skills.into_iter().fold(self, Self::skill)
    }

    /// Registers a skill and its scoped server tools and toolsets.
    #[must_use]
    pub fn skill_toolset(mut self, binding: SkillToolset) -> Self {
        self.agent.skills.push(binding.skill.clone());
        self.agent.tools.extend(binding.tools.iter().cloned());
        self.agent.toolsets.extend(binding.toolsets.iter().cloned());
        self.agent.skill_toolsets.push(binding);
        self
    }

    /// Registers multiple skill-specific bindings.
    #[must_use]
    pub fn skill_toolsets(self, bindings: impl IntoIterator<Item = SkillToolset>) -> Self {
        bindings.into_iter().fold(self, Self::skill_toolset)
    }

    /// Adds a toolset.
    #[must_use]
    pub fn toolset(mut self, toolset: impl Toolset) -> Self {
        self.agent.toolsets.push(Arc::new(toolset));
        self
    }

    /// Adds toolsets.
    #[must_use]
    pub fn toolsets<I, T>(mut self, toolsets: I) -> Self
    where
        I: IntoIterator<Item = T>,
        T: Toolset,
    {
        self.agent.toolsets.extend(
            toolsets
                .into_iter()
                .map(|toolset| Arc::new(toolset) as Arc<dyn Toolset>),
        );
        self
    }

    /// Adds a context source; sources are asked in the order they were added.
    #[must_use]
    pub fn context_source(mut self, source: impl ContextSource) -> Self {
        self.agent.context_sources.push(Arc::new(source));
        self
    }

    /// The agent's context policy, over the Runtime's.
    #[must_use]
    pub fn context_policy(mut self, policy: ContextPolicy) -> Self {
        self.agent.policy = Some(policy);
        self
    }

    /// The agent's output speed, over the model's and the Runtime's.
    #[must_use]
    pub fn output_speed(mut self, speed: OutputSpeed) -> Self {
        self.agent.speed = Some(speed);
        self
    }

    /// The most steps a run takes. Default 20.
    #[must_use]
    pub fn max_steps(mut self, steps: u32) -> Self {
        self.agent.max_steps = steps;
        self
    }

    /// Limit tool calls requested by the model across an operation and its continuations.
    /// Counts each stored request once, including invalid and denied calls. Resuming a
    /// call after approval or retrying that same call consumes no additional slot.
    #[must_use]
    pub fn max_tool_calls(mut self, count: u32) -> Self {
        self.agent.max_tool_calls = Some(count);
        self
    }

    /// Limit calls to a single model-facing name, e.g. `"search"` or `"calendar__list"`.
    /// The total limit, if set, applies independently. The last setting for a name wins.
    #[must_use]
    pub fn tool_call_limit(mut self, name: impl Into<String>, count: u32) -> Self {
        self.agent.tool_call_limits.insert(name.into(), count);
        self
    }

    /// Whether a run reads, at its next step, messages the same person sent while it worked.
    /// Default true.
    #[must_use]
    pub fn read_messages_while_running(mut self, yes: bool) -> Self {
        self.agent.read_messages_while_running = yes;
        self
    }

    /// An agent this one may hand a task to with the `delegate_task` tool, which the framework adds
    /// once there is one (subagents.md "선언").
    #[must_use]
    pub fn subagent(mut self, subagent: Subagent) -> Self {
        self.agent.subagents.push(subagent);
        self
    }

    /// Checks the agent. `INVALID_ID` for a bad key; `INVALID_ARGUMENT` when the model is
    /// empty, a step or call limit is zero, a limited name is invalid, two tools, two skills or two toolsets share a name, a server
    /// tool is named like a reserved tool or has a name a model cannot take
    /// (`limits::check_tool_name`) or an input schema that is not an object schema, a toolset's
    /// name breaks `check_toolset_name`, a lazy skill is preloaded, or a skill or the compaction
    /// policy breaks its rules, or a sub-agent has a bad key, no description, one longer than
    /// 1,024 characters, a timeout outside 1 s to 24 h, or the key of another sub-agent.
    pub fn build(self) -> Result<Agent> {
        let agent = self.agent;
        agent.key.validate()?;
        agent.check_model()?;
        agent.check_limits()?;
        let mut tool_names = HashSet::new();
        for tool in &agent.tools {
            check_tool_name(tool.name())?;
            tool.check_target()?;
            // Model APIs take only an object schema for a function's parameters; one tool with
            // another would fail every request of the agent (review of stonetread-mcp, F6).
            if tool
                .input_schema()
                .get("type")
                .and_then(serde_json::Value::as_str)
                != Some("object")
            {
                return Err(Error::invalid_argument(format!(
                    "tool `{}` needs an object schema for its input (`\"type\": \"object\"`)",
                    tool.name()
                )));
            }
            tool.check_input_schema()?;
            tool.check_permission()?;
            if RESERVED_TOOL_NAMES.contains(&tool.name()) {
                return Err(Error::invalid_argument(format!(
                    "`{}` is reserved for skills and cannot be a tool's name",
                    tool.name()
                )));
            }
            if agent.is_default_member(tool.name()) || !tool_names.insert(tool.name()) {
                return Err(Error::invalid_argument(format!(
                    "agent `{}` has two tools named `{}`",
                    agent.key,
                    tool.name()
                )));
            }
        }
        ToolGroup::validate(&agent.tools)?;
        let mut skill_names = HashSet::new();
        for skill in &agent.skills {
            skill.validate()?;
            if skill.is_preloaded() && skill.is_lazy() {
                return Err(Error::invalid_argument(format!(
                    "skill `{}` is lazy and cannot be preloaded",
                    skill.name()
                )));
            }
            if !skill_names.insert(skill.name()) {
                return Err(Error::invalid_argument(format!(
                    "agent `{}` has two skills named `{}`",
                    agent.key,
                    skill.name()
                )));
            }
        }
        let mut toolset_names = HashSet::new();
        for toolset in &agent.toolsets {
            let name = toolset.name();
            check_toolset_name(name)?;
            toolset.check_policy()?;
            if !toolset_names.insert(name) {
                return Err(Error::invalid_argument(format!(
                    "agent `{}` has two toolsets named `{name}`",
                    agent.key
                )));
            }
        }
        for skill in &agent.skills {
            for name in skill.tool_refs() {
                // A registered local name may itself contain "__"; it must still be a candidate.
                let source = split_toolset_tool(name)
                    .filter(|_| !tool_names.contains(name.as_str()))
                    .map(|(source, _)| source);
                let registered = match source {
                    Some(set) => agent.skill_toolset_sources.contains_key(set),
                    None => agent.skill_tool_names.contains(name),
                };
                if !registered {
                    return Err(Error::invalid_argument(format!(
                        "skill `{}` references `{name}`, which is not registered as a skill tool or skill toolset source",
                        skill.name(),
                    )));
                }
            }
        }
        if let Some(policy) = &agent.policy {
            policy.validate()?;
        }
        if let Some(speed) = &agent.speed {
            speed.validate()?;
        }
        if let Some(policy) = &agent.collaboration {
            policy.validate()?;
        }
        check_subagents(&agent)?;
        Ok(agent)
    }
}

/// Each sub-agent on its own, no key twice, and none of the agent's own tools under the name of
/// the tool that hands the tasks out: an agent with sub-agents gets that tool from the framework
/// (subagents.md "선언"). A toolset's and a client's tools are known only when a run is put
/// together, so those are refused there.
fn check_subagents(agent: &Agent) -> Result<()> {
    if let Some(key) = &agent.background_lead {
        key.validate()?;
        if let Some(tool) = agent.tools.iter().find(|t| {
            matches!(
                t.name(),
                "start_task" | "list_tasks" | "steer_task" | "cancel_task"
            )
        }) {
            return Err(Error::invalid_argument(format!(
                "tool `{}` is reserved for background work",
                tool.name()
            )));
        }
    }

    let mut keys = HashSet::new();
    for subagent in &agent.subagents {
        subagent.validate()?;
        if !keys.insert(&subagent.key) {
            return Err(Error::invalid_argument(format!(
                "agent `{}` registers the sub-agent `{}` twice",
                agent.key, subagent.key
            )));
        }
    }
    if !agent.subagents.is_empty()
        && agent
            .tools
            .iter()
            .any(|tool| tool.name() == DELEGATE_TOOL_NAME)
    {
        return Err(Error::invalid_argument(format!(
            "agent `{}` has sub-agents, so `{DELEGATE_TOOL_NAME}` is the framework's tool that \
             hands them tasks and cannot be the name of one of its own tools",
            agent.key
        )));
    }
    Ok(())
}

/// The longest description of a sub-agent, in characters.
pub const MAX_SUBAGENT_DESCRIPTION_CHARS: usize = 1_024;

/// The shortest and the longest time a sub-agent's task may take (subagents.md "설정").
pub const SUBAGENT_TIMEOUT_RANGE: (Duration, Duration) =
    (Duration::from_secs(1), Duration::from_hours(24));

/// What a sub-agent's run starts from (subagents.md "자식의 문맥"). The application chooses
/// it for each sub-agent; the model cannot change it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SubagentContext {
    /// The task alone.
    #[default]
    Task,
    /// A copy of the parent conversation as background, then the task.
    Conversation,
}

/// An agent another agent may hand a task to (subagents.md "선언"):
/// `Subagent::new("researcher").description("..")`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Subagent {
    /// The key of the agent that does the task, found like any run's agent.
    pub key: AgentKey,
    /// What the parent's model reads about it. Required.
    pub description: String,
    /// How long the task may take; `None`: `EngineSettings::subagent_timeout`.
    pub timeout: Option<Duration>,
    /// What the child starts from.
    pub context: SubagentContext,
    /// Never open an approval or input prompt on this delegation, including its descendants.
    pub refuse_questions: bool,
}

impl Subagent {
    /// A sub-agent with this agent key, no description yet, the engine's timeout and the task
    /// alone as its context.
    #[must_use]
    pub fn new(key: impl Into<AgentKey>) -> Self {
        Self {
            key: key.into(),
            description: String::new(),
            timeout: None,
            context: SubagentContext::Task,
            refuse_questions: false,
        }
    }

    /// What the parent's model reads about it: when to hand it a task.
    #[must_use]
    pub fn description(mut self, text: impl Into<String>) -> Self {
        self.description = text.into();
        self
    }

    /// Suppress new prompts for this target. Previously granted permissions still apply.
    #[must_use]
    pub fn refuse_questions(mut self, refuse: bool) -> Self {
        self.refuse_questions = refuse;
        self
    }

    /// How long its task may take before the parent goes on without the result.
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// What its run starts from.
    #[must_use]
    pub fn context(mut self, context: SubagentContext) -> Self {
        self.context = context;
        self
    }

    fn validate(&self) -> Result<()> {
        self.key.validate()?;
        if self.description.trim().is_empty() {
            return Err(Error::invalid_argument(format!(
                "sub-agent `{}` needs a description",
                self.key
            )));
        }
        if self.description.chars().count() > MAX_SUBAGENT_DESCRIPTION_CHARS {
            return Err(Error::invalid_argument(format!(
                "the description of sub-agent `{}` is longer than {MAX_SUBAGENT_DESCRIPTION_CHARS} characters",
                self.key
            )));
        }
        if let Some(timeout) = self.timeout {
            let (least, most) = SUBAGENT_TIMEOUT_RANGE;
            if timeout < least || timeout > most {
                return Err(Error::invalid_argument(format!(
                    "the timeout of sub-agent `{}` ({timeout:?}) must be from {least:?} to {most:?}",
                    self.key
                )));
            }
        }
        Ok(())
    }
}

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

impl fmt::Debug for AgentBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentBuilder")
            .field("agent", &self.agent)
            .finish()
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

// A provider can retain a RunStart to recheck access on a later tool call.
// The assembly clears the slot when it ends. Clones hold only weak references.
type AssemblyValue = Arc<dyn std::any::Any + Send + Sync>;

#[derive(Default)]
struct AssemblySlot {
    frozen: bool,
    value: Option<AssemblyValue>,
}

#[doc(hidden)]
pub struct AssemblyScope(Arc<Mutex<AssemblySlot>>);

impl AssemblyScope {
    pub fn freeze(&self) {
        if let Ok(mut slot) = self.0.lock() {
            slot.frozen = true;
        }
    }
}

impl Drop for AssemblyScope {
    fn drop(&mut self) {
        // A concurrent reader may already have upgraded its weak reference.
        // Clear the slot before returning and run host destructors without the lock.
        let value = {
            let mut slot = self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slot.frozen = true;
            slot.value.take()
        };
        drop(value);
    }
}

/// What a resolver and a context source are told about the run that is starting.
#[derive(Debug, Clone)]
pub struct RunStart {
    assembly: Weak<Mutex<AssemblySlot>>,
    invocation: Option<Arc<crate::ToolInvocation>>,
    restored_model: Option<Arc<str>>,
    scope: ExecutionScope,
    run_id: RunId,
    agent: AgentKey,
    requested_by: Option<Author>,
    attempt: u32,
    subagent_parent: Option<SubagentParent>,
    team: Option<Arc<crate::TeamLink>>,
}

impl RunStart {
    #[doc(hidden)]
    #[must_use]
    pub fn begin_assembly(&self) -> (Self, AssemblyScope) {
        let scope = AssemblyScope(Arc::default());
        let mut start = self.clone();
        start.assembly = Arc::downgrade(&scope.0);
        (start, scope)
    }

    /// Share one immutable host value from `AgentSource::get_for_run` with the
    /// policy, layer and toolset providers building this agent. Returns an
    /// error outside source resolution or if the slot has already been filled.
    /// Use this for original request details, never for a permission decision or a credential.
    pub fn set_assembly_data<T: Send + Sync + 'static>(
        &self,
        value: T,
    ) -> Result<(), ResolveError> {
        let slot = self
            .assembly
            .upgrade()
            .ok_or_else(|| ResolveError::new("outside agent assembly"))?;
        let mut slot = slot
            .lock()
            .map_err(|_| ResolveError::new("assembly data unavailable"))?;
        if slot.frozen || slot.value.is_some() {
            return Err(ResolveError::new("assembly data is sealed"));
        }
        slot.value = Some(Arc::new(value));
        Ok(())
    }

    /// Read the host value for this assembly attempt. The SDK never persists it.
    /// Returns `None` for another type, an empty slot or a finished assembly,
    /// including when a callback kept a clone of this start.
    #[must_use]
    pub fn assembly_data<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.assembly
            .upgrade()?
            .lock()
            .ok()?
            .value
            .clone()?
            .downcast()
            .ok()
    }

    /// The conversation ID, or `None` for an independent execution.
    #[must_use]
    pub fn conversation_id(&self) -> Option<&crate::ThreadId> {
        self.scope.conversation_id()
    }

    /// The root run of the independent operation, if any.
    #[must_use]
    pub fn standalone_root(&self) -> Option<&RunId> {
        self.scope.standalone_root()
    }

    /// Built by the engine, and by `stonetread::testing::run_start`.
    #[must_use]
    pub fn new(
        scope: ExecutionScope,
        run_id: RunId,
        agent: AgentKey,
        requested_by: Option<Author>,
        attempt: u32,
    ) -> Self {
        Self {
            scope,
            run_id,
            agent,
            requested_by,
            attempt,
            assembly: Weak::new(),
            invocation: None,
            restored_model: None,
            subagent_parent: None,
            team: None,
        }
    }

    /// Canonical provider and model pinned by a prior worker, if preparation committed.
    #[must_use]
    pub fn restored_model(&self) -> Option<&str> {
        self.restored_model.as_deref()
    }

    /// The fixed host request, including when an approval resumes on a new worker.
    /// No client message or ordinary model call can populate this field.
    #[must_use]
    pub fn tool_invocation(&self) -> Option<&crate::ToolInvocation> {
        self.invocation.as_deref()
    }

    #[doc(hidden)]
    #[must_use]
    pub fn with_tool_invocation(mut self, invocation: Arc<crate::ToolInvocation>) -> Self {
        self.invocation = Some(invocation);
        self
    }

    #[doc(hidden)]
    #[must_use]
    pub fn with_restored_model(mut self, model: Option<&str>) -> Self {
        self.restored_model = model.map(Arc::from);
        self
    }

    /// The scheduler's task link when preparing one turn of a team task.
    /// The thread, root task, target task and instance are independent of
    /// model input. Ordinary conversations and unrelated standalone runs have
    /// no link. Applications still check the requester and current permissions.
    #[must_use]
    pub fn team(&self) -> Option<&crate::TeamLink> {
        self.team.as_deref()
    }

    #[doc(hidden)]
    #[must_use]
    pub fn with_team(mut self, team: Option<crate::TeamLink>) -> Self {
        self.team = team.map(Arc::new);
        self
    }

    /// The same start, for a sub-agent's run with this parent.
    #[must_use]
    pub fn with_subagent_parent(mut self, parent: Option<SubagentParent>) -> Self {
        self.subagent_parent = parent;
        self
    }

    /// The parent when the run does a sub-agent's task (subagents.md "부모의 표시"); `None`
    /// for every other run.
    #[must_use]
    pub fn subagent_parent(&self) -> Option<&SubagentParent> {
        self.subagent_parent.as_ref()
    }

    /// The named conversation or independent operation for this run.
    #[must_use]
    pub fn scope(&self) -> &ExecutionScope {
        &self.scope
    }

    /// The run.
    #[must_use]
    pub fn run_id(&self) -> &RunId {
        &self.run_id
    }

    /// The agent asked for.
    #[must_use]
    pub fn agent(&self) -> &AgentKey {
        &self.agent
    }

    /// Who asked for the run.
    #[must_use]
    pub fn requested_by(&self) -> Option<&Author> {
        self.requested_by.as_ref()
    }

    /// How many times the run has been taken on, this time included: 1 when it starts, more
    /// when another process took it over.
    #[must_use]
    pub fn attempt(&self) -> u32 {
        self.attempt
    }
}

/// Puts an agent together for each run. Called when a run starts, and when another process
/// takes a run over (then only for the tools' code).
pub trait AgentResolver: Send + Sync + 'static {
    /// The agent for this run.
    fn resolve<'a>(
        &'a self,
        start: &'a RunStart,
    ) -> BoxFuture<'a, std::result::Result<Agent, ResolveError>>;
}

/// What a context source adds to a run as it starts.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct ContextAddition {
    /// Layers of instructions, after the agent's.
    pub instructions: Vec<Instruction>,
    /// Messages only this agent reads; a person does not see them. A message whose id is
    /// already stored for the agent is not stored again.
    pub messages: Vec<Message>,
}

impl ContextAddition {
    /// Nothing to add.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Layers of instructions, after the agent's; added to those given before.
    #[must_use]
    pub fn instructions<I>(mut self, instructions: I) -> Self
    where
        I: IntoIterator<Item = Instruction>,
    {
        self.instructions.extend(instructions);
        self
    }

    /// Messages only this agent reads; added to those given before.
    #[must_use]
    pub fn messages<I>(mut self, messages: I) -> Self
    where
        I: IntoIterator<Item = Message>,
    {
        self.messages.extend(messages);
        self
    }
}

/// Adds instructions and hidden messages to a run when it starts.
pub trait ContextSource: Send + Sync + 'static {
    /// When a run starts. Returns the instructions and hidden messages to add.
    fn before_run<'a>(
        &'a self,
        start: &'a RunStart,
    ) -> BoxFuture<'a, std::result::Result<ContextAddition, ContextError>>;

    /// `Some` for a source the framework itself carries out, because it needs the store.
    /// Sealed: outside this crate the token cannot be named, so an application's source cannot
    /// claim to be built in (and so have its `before_run` skipped). Read it with
    /// `<dyn ContextSource>::builtin`.
    #[doc(hidden)]
    fn sealed_builtin(&self, _token: sealed::Token) -> Option<BuiltinContextSource> {
        None
    }
}

/// What seals [`ContextSource::sealed_builtin`].
mod sealed {
    /// Only this crate can name it.
    #[derive(Debug, Clone, Copy)]
    pub struct Token;
}

impl dyn ContextSource {
    /// `Some` for a source the framework itself carries out, because it needs the store
    /// ([`RecentRuns`]).
    #[must_use]
    pub fn builtin(&self) -> Option<BuiltinContextSource> {
        self.sealed_builtin(sealed::Token)
    }
}

impl<T: ContextSource + ?Sized> ContextSource for Arc<T> {
    fn before_run<'a>(
        &'a self,
        start: &'a RunStart,
    ) -> BoxFuture<'a, std::result::Result<ContextAddition, ContextError>> {
        (**self).before_run(start)
    }

    fn sealed_builtin(&self, token: sealed::Token) -> Option<BuiltinContextSource> {
        (**self).sealed_builtin(token)
    }
}

impl<T: ContextSource + ?Sized> ContextSource for Box<T> {
    fn before_run<'a>(
        &'a self,
        start: &'a RunStart,
    ) -> BoxFuture<'a, std::result::Result<ContextAddition, ContextError>> {
        (**self).before_run(start)
    }

    fn sealed_builtin(&self, token: sealed::Token) -> Option<BuiltinContextSource> {
        (**self).sealed_builtin(token)
    }
}

/// How many run summaries [`RecentRuns`] gives at once unless told otherwise.
const DEFAULT_RECENT_RUNS: u32 = 20;

/// Summaries of the same agent's finished runs in other named conversations, as hidden
/// messages (memory.md). An empty list gives nothing. Standalone runs skip this source.
#[derive(Debug, Clone, PartialEq)]
pub struct RecentRuns {
    threads: Vec<ThreadId>,
    limit: u32,
}

impl RecentRuns {
    /// The summaries of runs in these threads, at most 20 at once; no thread, no summary.
    /// Thread ids may be given as strings.
    pub fn in_threads<I>(threads: I) -> Self
    where
        I: IntoIterator,
        I::Item: Into<ThreadId>,
    {
        Self {
            threads: threads.into_iter().map(Into::into).collect(),
            limit: DEFAULT_RECENT_RUNS,
        }
    }

    /// How many summaries are given at once.
    #[must_use]
    pub fn limit(mut self, limit: u32) -> Self {
        self.limit = limit;
        self
    }
}

impl ContextSource for RecentRuns {
    /// Adds nothing itself: the engine reads the summaries from the store.
    fn before_run<'a>(
        &'a self,
        _start: &'a RunStart,
    ) -> BoxFuture<'a, std::result::Result<ContextAddition, ContextError>> {
        futures::future::ready(Ok(ContextAddition::default())).boxed()
    }

    fn sealed_builtin(&self, _token: sealed::Token) -> Option<BuiltinContextSource> {
        Some(BuiltinContextSource::RecentRuns {
            threads: self.threads.clone(),
            limit: self.limit,
        })
    }
}

/// A context source the engine carries out itself.
#[derive(Debug, Clone, PartialEq)]
pub enum BuiltinContextSource {
    /// [`RecentRuns`].
    RecentRuns {
        /// The threads whose runs are summarized: these only, and none when it is empty.
        threads: Vec<ThreadId>,
        /// The most summaries at once.
        limit: u32,
    },
}

/// What the engine's observer dispatcher calls for a finished run. The application's
/// `RunObserver` (which also receives the `Runtime`) is defined in the facade crate and
/// wrapped in one of these.
pub trait RunFinishedHandler: Send + Sync + 'static {
    /// Also receive explicit stops before a run starts or while it waits on a
    /// blocking question. The cancellation has no messages and may arrive before
    /// the interruption notification. Deduplicate by run and outcome. Opt-in
    /// observer names, including the reserved `stonetread.stop.` prefix, must fit
    /// the store's 64-byte observer name limit. Requires a store that supports
    /// transactional cancellation delivery.
    fn observe_stops(&self) -> bool {
        false
    }

    /// After the run finished. Called at least once.
    fn run_finished<'a>(
        &'a self,
        run: &'a FinishedRun,
    ) -> BoxFuture<'a, std::result::Result<(), ObserverError>>;
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::error::{ErrorCode, ToolError};
    use crate::policy::{Compaction, SummaryPolicy};
    use crate::tool::ToolContext;
    use crate::toolset::{ToolsetCall, ToolsetCallError, ToolsetListing, ToolsetOutput};

    fn named(name: &str) -> Tool {
        Tool::builder(name)
            .description("A tool.")
            .input_schema(json!({ "type": "object" }))
            .function(|_cx, _arguments| async { Ok::<_, ToolError>("done") })
    }

    fn assistant() -> AgentBuilder {
        Agent::builder("assistant").model("qwen3.7-plus")
    }

    struct Named(&'static str);

    impl Toolset for Named {
        fn name(&self) -> &str {
            self.0
        }

        fn list_tools<'a>(
            &'a self,
            _start: &'a RunStart,
        ) -> BoxFuture<'a, std::result::Result<ToolsetListing, ToolsetCallError>> {
            futures::future::ready(Ok(ToolsetListing {
                tools: Vec::new(),
                revision: None,
                stale: false,
            }))
            .boxed()
        }

        fn call<'a>(
            &'a self,
            _call: ToolsetCall,
            _cx: &'a ToolContext,
        ) -> BoxFuture<'a, std::result::Result<ToolsetOutput, ToolsetCallError>> {
            futures::future::ready(Err(ToolsetCallError::NotSent("no server".into()))).boxed()
        }
    }

    fn refused(builder: AgentBuilder) -> ErrorCode {
        builder.build().unwrap_err().code()
    }

    #[test]
    fn builder_defaults() {
        let agent = assistant().build().unwrap();
        assert_eq!(agent.key(), &AgentKey::from("assistant"));
        assert_eq!(agent.name(), "assistant");
        assert_eq!(agent.model(), "qwen3.7-plus");
        assert_eq!(agent.max_steps(), 20);
        assert!(agent.read_messages_while_running());
        assert_eq!(agent.context_policy(), None);
        assert_eq!(agent.output_speed(), None);
        assert_eq!(agent.instructions(), []);
        assert_eq!(assistant().name("조수").build().unwrap().name(), "조수");
    }

    #[test]
    fn an_agent_needs_a_model() {
        assert_eq!(
            refused(Agent::builder("assistant")),
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            refused(Agent::builder("assistant").model("  ")),
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn a_bad_key_is_invalid_id() {
        assert_eq!(
            refused(Agent::builder("조수").model("qwen3.7-plus")),
            ErrorCode::InvalidId
        );
    }

    #[test]
    fn max_steps_must_be_at_least_one() {
        assert_eq!(
            refused(assistant().max_steps(0)),
            ErrorCode::InvalidArgument
        );
        assert_eq!(assistant().max_steps(3).build().unwrap().max_steps(), 3);
    }

    #[test]
    fn instructions_stack_in_the_order_given() {
        let agent = assistant()
            .instructions("너는 조수다.")
            .instruction(Instruction::new("project", "이 프로젝트는 봄 행사다."))
            .instructions("짧게 답한다.")
            .build()
            .unwrap();
        assert_eq!(
            agent.instructions(),
            [
                Instruction::new("agent", "너는 조수다."),
                Instruction::new("project", "이 프로젝트는 봄 행사다."),
                Instruction::new("agent", "짧게 답한다."),
            ]
        );
    }

    #[test]
    fn empty_instructions_add_no_layer() {
        let agent = assistant()
            .instructions("")
            .instructions(" \n")
            .build()
            .unwrap();
        assert_eq!(agent.instructions(), []);
    }

    #[test]
    fn two_tools_with_one_name_are_refused() {
        assert_eq!(
            refused(assistant().tool(named("search")).tool(named("search"))),
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn two_skills_with_one_name_are_refused() {
        assert_eq!(
            refused(
                assistant()
                    .skill(
                        Skill::builder("tone")
                            .description("말투")
                            .body("존댓말")
                            .build()
                    )
                    .skills([Skill::builder("tone")
                        .description("말투")
                        .body("반말")
                        .build()])
            ),
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn two_toolsets_with_one_name_are_refused() {
        assert_eq!(
            refused(
                assistant()
                    .toolset(Named("notion"))
                    .toolsets([Named("notion")])
            ),
            ErrorCode::InvalidArgument
        );
        let agent = assistant()
            .toolsets([Named("notion"), Named("github")])
            .build()
            .unwrap();
        assert_eq!(agent.toolsets().len(), 2);
    }

    #[test]
    fn skills_and_bindings_share_the_agents_unique_names() {
        let skill = |name| {
            Skill::builder(name)
                .description("instructions")
                .body("Read.")
                .build()
        };
        let first = SkillToolset::new(skill("notes"))
            .tool(named("find"))
            .toolset(Named("kb"));
        for agent in [
            assistant()
                .skill_toolset(first.clone())
                .skill(skill("notes")),
            assistant().skill_toolset(first.clone()).tool(named("find")),
            assistant()
                .skill_toolset(first.clone())
                .toolset(Named("kb")),
            assistant()
                .skill_toolsets([first, SkillToolset::new(skill("other")).tool(named("find"))]),
        ] {
            assert_eq!(refused(agent), ErrorCode::InvalidArgument);
        }
    }

    #[test]
    fn two_skills_can_select_different_members_of_the_same_candidate_pool() {
        let skill = |name, names| {
            Skill::builder(name)
                .description("Calendar")
                .body("Use the calendar.")
                .tool_refs(names)
                .build()
        };
        let agent = assistant()
            .skills([
                skill("check", vec!["room_code", "calendar__next_slot"]),
                skill(
                    "book",
                    vec!["room_code", "calendar__next_slot", "calendar__book"],
                ),
            ])
            .skill_tool(named("room_code"))
            .skill_toolset_source(Named("calendar"))
            .build()
            .unwrap();
        assert_eq!(agent.tools().len(), 1);
        assert_eq!(agent.toolsets().len(), 1);
        assert_eq!(
            agent.skill_toolsets()[0].tool_names().collect::<Vec<_>>(),
            ["room_code", "calendar__next_slot"]
        );
        assert_eq!(
            agent.skill_toolsets()[1].tool_names().collect::<Vec<_>>(),
            ["room_code", "calendar__next_slot", "calendar__book"]
        );
    }

    #[test]
    fn skills_can_only_select_explicitly_registered_candidates() {
        let skill = |name: &str| {
            Skill::builder("room")
                .description("Calendar")
                .body("Use the calendar.")
                .tool_refs([name])
                .build()
        };
        for (agent, name) in [
            (assistant(), "typo"),
            (assistant().tool(named("global")), "global"),
            (assistant().toolset(Named("calendar")), "calendar__book"),
            (
                assistant()
                    .tool(named("calendar__book"))
                    .skill_toolset_source(Named("calendar")),
                "calendar__book",
            ),
        ] {
            let error = agent.skill(skill(name)).build().unwrap_err();
            assert_eq!(error.code(), ErrorCode::InvalidArgument);
            assert!(error.message().contains(name));
        }
    }

    #[test]
    fn a_toolset_name_with_two_underscores_is_refused() {
        assert_eq!(
            refused(assistant().toolset(Named("my__notion"))),
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            refused(assistant().toolset(Named(""))),
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            refused(assistant().toolset(Named("gh_"))),
            ErrorCode::InvalidArgument
        );
        assistant().toolset(Named("my_notion")).build().unwrap();
        assistant().toolset(Named("_notion")).build().unwrap();
    }

    #[test]
    fn a_tool_whose_input_is_not_an_object_schema_is_refused() {
        for schema in [json!({}), json!({ "type": "string" }), json!(true)] {
            let tool = Tool::builder("lookup")
                .description("Look up.")
                .input_schema(schema.clone())
                .function(|_cx, _a| async { Ok::<_, ToolError>("x") });
            assert_eq!(
                refused(assistant().tool(tool)),
                ErrorCode::InvalidArgument,
                "{schema}"
            );
        }
        assistant().tool(named("lookup")).build().unwrap();
        assistant()
            .tool(crate::tool::tools::ask_user())
            .build()
            .unwrap();
    }

    #[test]
    fn a_tool_name_a_model_cannot_take_is_refused() {
        for name in ["files.read", "search pages", "1search"] {
            assert_eq!(
                refused(assistant().tool(named(name))),
                ErrorCode::InvalidArgument,
                "{name}"
            );
        }
    }

    #[test]
    fn names_beyond_the_store_s_limits_are_refused_at_build() {
        assert_eq!(
            refused(Agent::builder("assistant").model("m".repeat(129))),
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            refused(assistant().tool(named(&"t".repeat(129)))),
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            refused(assistant().toolset(Named(Box::leak("n".repeat(126).into_boxed_str())))),
            ErrorCode::InvalidArgument
        );
        let policy =
            ContextPolicy::new().compaction(Compaction::auto().summary_model("s".repeat(129)));
        assert_eq!(
            refused(assistant().context_policy(policy)),
            ErrorCode::InvalidArgument
        );
        Agent::builder("assistant")
            .model("m".repeat(128))
            .tool(named(&"t".repeat(64)))
            .build()
            .unwrap();
    }

    #[test]
    fn a_tool_named_like_a_reserved_tool_is_refused() {
        for name in RESERVED_TOOL_NAMES {
            assert_eq!(
                refused(assistant().tool(named(name))),
                ErrorCode::InvalidArgument
            );
        }
    }

    #[test]
    fn an_agent_with_sub_agents_cannot_name_a_tool_like_the_one_that_delegates() {
        let researcher = || Subagent::new("researcher").description("Finds sources.");
        let own = || named(DELEGATE_TOOL_NAME);
        let error = assistant()
            .subagent(researcher())
            .tool(own())
            .build()
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
        assert!(error.message().contains(DELEGATE_TOOL_NAME), "{error}");
        // In either order of the builder's calls.
        assert_eq!(
            refused(assistant().tool(own()).subagent(researcher())),
            ErrorCode::InvalidArgument
        );
        // The name is the agent's to use while it has no sub-agent, and other names are free.
        assistant().tool(own()).build().unwrap();
        assistant()
            .subagent(researcher())
            .tool(named("delegate"))
            .build()
            .unwrap();
    }

    #[test]
    fn a_preloaded_lazy_skill_is_refused() {
        let lazy = Skill::builder("release")
            .description("릴리스")
            .loader(|| async { Ok::<_, std::io::Error>(String::new()) })
            .build();
        assert_eq!(
            refused(assistant().skill(lazy.clone().preload())),
            ErrorCode::InvalidArgument
        );
        assistant().skill(lazy).build().unwrap();
        assistant()
            .skill(
                Skill::builder("tone")
                    .description("말투")
                    .body("존댓말")
                    .build()
                    .preload(),
            )
            .build()
            .unwrap();
    }

    #[test]
    fn a_skill_that_breaks_its_rules_is_refused() {
        assert_eq!(
            refused(
                assistant().skill(
                    Skill::builder("Tone")
                        .description("말투")
                        .body("존댓말")
                        .build()
                )
            ),
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn a_compaction_policy_that_breaks_its_rules_is_refused() {
        let policy = ContextPolicy::new().compaction(Compaction::auto().trigger_at(1.5));
        assert_eq!(
            refused(assistant().context_policy(policy)),
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn a_tool_result_limit_outside_1_kib_to_1_mib_is_refused() {
        assert_eq!(
            refused(assistant().context_policy(ContextPolicy::default().tool_result_limit(512))),
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            refused(
                assistant().context_policy(ContextPolicy::default().tool_result_limit(2 << 20))
            ),
            ErrorCode::InvalidArgument
        );
        let agent = assistant()
            .context_policy(ContextPolicy::default().tool_result_limit(4096))
            .build()
            .unwrap();
        assert_eq!(
            agent
                .context_policy()
                .map(|policy| policy.tool_result_limit),
            Some(4096)
        );
    }

    #[test]
    fn a_summary_policy_that_breaks_its_rules_is_refused() {
        struct Brief;
        impl crate::policy::CustomSummary for Brief {
            fn summarize(
                &self,
                _input: &crate::policy::SummaryInput,
            ) -> Option<crate::policy::SummaryOutput> {
                None
            }
        }
        let policy = ContextPolicy::new().run_summary(SummaryPolicy::custom("has space", Brief));
        assert_eq!(
            refused(assistant().context_policy(policy)),
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn an_output_speed_that_breaks_its_rules_is_refused() {
        assert_eq!(
            refused(assistant().output_speed(OutputSpeed::chars_per_sec(0))),
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn assembly_end_clears_the_slot_even_while_a_reader_holds_it() {
        struct CheckLock(Weak<Mutex<AssemblySlot>>);
        impl Drop for CheckLock {
            fn drop(&mut self) {
                if let Some(slot) = self.0.upgrade() {
                    assert!(
                        slot.try_lock().is_ok(),
                        "host destructor ran under the lock"
                    );
                }
            }
        }

        let input = RunStart::new("t".into(), "r".into(), "desk".into(), None, 1);
        let (start, scope) = input.begin_assembly();
        let reader = start.assembly.upgrade().expect("live slot");
        let retained = start.clone();
        start
            .set_assembly_data(CheckLock(Arc::downgrade(&reader)))
            .expect("source");
        assert!(retained.assembly_data::<CheckLock>().is_some());
        // Cancellation can drop the scope before the source has returned.
        drop(scope);
        assert!(retained.assembly_data::<CheckLock>().is_none());
        assert!(retained.set_assembly_data(0_u8).is_err());
        assert!(reader.lock().expect("slot").value.is_none());
    }

    #[test]
    fn recent_runs_is_a_builtin_source_and_adds_nothing_itself() {
        let source = RecentRuns::in_threads(["t-1", "t-2"]);
        assert_eq!(
            (&source as &dyn ContextSource).builtin(),
            Some(BuiltinContextSource::RecentRuns {
                threads: vec!["t-1".into(), "t-2".into()],
                limit: 20,
            })
        );
        let start = RunStart::new("t-3".into(), "r-1".into(), "assistant".into(), None, 1);
        let addition = futures::executor::block_on(source.limit(5).before_run(&start)).unwrap();
        assert_eq!(addition, ContextAddition::default());
        let agent = assistant()
            .context_source(RecentRuns::in_threads([ThreadId::from("t-1")]).limit(5))
            .build()
            .unwrap();
        assert_eq!(
            agent.context_sources()[0].builtin(),
            Some(BuiltinContextSource::RecentRuns {
                threads: vec!["t-1".into()],
                limit: 5,
            })
        );
    }

    #[test]
    fn an_application_source_is_not_built_in_and_wrappers_keep_what_they_wrap() {
        struct Notices;
        impl ContextSource for Notices {
            fn before_run<'a>(
                &'a self,
                _start: &'a RunStart,
            ) -> BoxFuture<'a, std::result::Result<ContextAddition, ContextError>> {
                futures::future::ready(Ok(ContextAddition::default())).boxed()
            }
        }
        let shared: Arc<dyn ContextSource> = Arc::new(Notices);
        let recent: Arc<dyn ContextSource> = Arc::new(RecentRuns::in_threads(["t-1"]));
        let boxed: Box<dyn ContextSource> = Box::new(RecentRuns::in_threads(["t-2"]));
        let agent = assistant()
            .context_source(shared)
            .context_source(recent)
            .context_source(boxed)
            .build()
            .unwrap();
        let sources = agent.context_sources();
        assert_eq!(sources[0].builtin(), None);
        assert!(sources[1].builtin().is_some());
        assert!(sources[2].builtin().is_some());
    }

    #[test]
    fn a_toolset_can_be_given_as_a_shared_trait_object() {
        let toolsets: Vec<Arc<dyn Toolset>> =
            vec![Arc::new(Named("notion")), Arc::new(Named("github"))];
        let agent = assistant()
            .toolsets(toolsets)
            .toolset(Named("slack"))
            .build()
            .unwrap();
        let names: Vec<&str> = agent.toolsets().iter().map(Toolset::name).collect();
        assert_eq!(names, ["notion", "github", "slack"]);
    }

    #[test]
    fn an_agent_snapshot_round_trips_through_json() {
        let snapshot = AgentSnapshot {
            definition_revision: None,
            tool_budget: None,
            key: "assistant".into(),
            name: "조수".into(),
            model: "qwen3.7-plus".into(),
            params: ModelParams {
                temperature: Some(0.5),
                thinking: Some(false),
                ..ModelParams::default()
            },
            instructions: vec![Instruction::new("agent", "너는 조수다.")],
            tools: vec![named("search").spec()],
            tool_targets: std::collections::BTreeMap::new(),
            tool_connections: std::collections::BTreeMap::new(),
            tool_members: std::collections::BTreeMap::new(),
            client_tools: vec![
                ToolSpec::builder("open_project")
                    .description("Open a project.")
                    .parameters(json!({ "type": "object" }))
                    .build(),
            ],
            skills: vec![SkillSnapshot {
                name: "tone".into(),
                description: "말투".into(),
                fingerprint: Some("ab".repeat(32)),
                approval_fingerprint: None,
                revision: None,
                lazy: false,
                runtime_gate: false,
                preloaded: true,
                tools: Vec::new(),
                toolsets: Vec::new(),
                active_from: None,
                inherited_from: None,
            }],
            preloaded_skill_bodies: vec![Instruction::new("tone", "존댓말")],
            picked_skill_bodies: Vec::new(),
            toolsets: vec![ToolsetSnapshot {
                name: "notion".into(),
                account: Some("jiyoung@example.com".into()),
                owner_id: None,
                target: None,
                policy_fingerprint: "v1".into(),
                stale: false,
                revision: Some("2026-07-28".into()),
                tools: vec![
                    ToolsetTool::builder("search")
                        .description("Search.")
                        .input_schema(json!({ "type": "object" }))
                        .build(),
                ],
                unavailable: false,
            }],
            context_policy: ContextPolicy::default(),
            output_speed: OutputSpeed::chars_per_sec(40),
            max_steps: 20,
            read_messages_while_running: true,
            background_agent: None,
            subagents: vec![SubagentSnapshot {
                key: "researcher".into(),
                description: "Finds sources.".into(),
                timeout_ms: 300_000,
                context: SubagentContext::Conversation,
                refuse_questions: false,
            }],
        };
        let json = serde_json::to_value(&snapshot).unwrap();
        assert!(json.get("tool_targets").is_none());
        assert!(json.get("tool_members").is_none());
        assert_eq!(json["subagents"][0]["context"], "conversation");
        assert_eq!(
            serde_json::from_value::<AgentSnapshot>(json).unwrap(),
            snapshot
        );

        // A host may forbid replay independently of the server's listing.
        let mut listing = snapshot.toolsets[0].clone();
        let initial = serde_json::to_value(&listing).unwrap();
        assert!(initial["tools"][0].get("no_retry").is_none());
        listing.forbid_unknown_retry();
        let stored = serde_json::to_value(&listing).unwrap();
        assert_eq!(stored["tools"][0]["no_retry"], true);
        let restored: ToolsetSnapshot = serde_json::from_value(stored).unwrap();
        assert!(restored.forbids_unknown_retry("search"));
        assert!(!restored.forbids_unknown_retry("other"));
        assert_eq!(restored.tools[0].for_gate(), snapshot.toolsets[0].tools[0]);
        assert_eq!(
            serde_json::to_value(&restored.tools[0]).unwrap(),
            initial["tools"][0]
        );
    }

    #[test]
    fn only_a_private_listing_can_enable_unknown_observation() {
        let member = ToolsetTool::builder("receive")
            .observe_only_on_unknown()
            .build();
        let mut wire = serde_json::to_value(&member).unwrap();
        assert!(wire.get("observe_only").is_none());
        wire["observe_only"] = json!(true);
        wire["no_retry"] = json!(true);
        let remote: ToolsetTool = serde_json::from_value(wire).unwrap();
        assert_eq!(remote, ToolsetTool::builder("receive").build());
        let mut listing = ToolsetSnapshot {
            name: "returns".into(),
            account: None,
            owner_id: None,
            target: None,
            policy_fingerprint: String::new(),
            revision: None,
            stale: false,
            tools: vec![member, ToolsetTool::builder("lookup").build()],
            unavailable: false,
        };
        assert!(!listing.observes_unknown("receive"));
        listing.forbid_unknown_retry();
        let saved = serde_json::to_value(&listing).unwrap();
        assert_eq!(saved["tools"][0]["observe_only"], true);
        assert!(saved["tools"][1].get("observe_only").is_none());
        let mut restored: ToolsetSnapshot = serde_json::from_value(saved).unwrap();
        assert!(restored.observes_unknown("receive"));
        assert!(restored.forbids_unknown_retry("receive"));
        assert!(!restored.observes_unknown("lookup"));
        restored.stale = true;
        assert!(!restored.observes_unknown("receive"));
        assert!(restored.forbids_unknown_retry("receive"));
    }

    #[test]
    fn an_older_subagent_snapshot_cannot_open_new_prompts() {
        let prior: SubagentSnapshot = serde_json::from_value(serde_json::json!({
            "key": "mail", "description": "Send mail", "timeout_ms": 300_000
        }))
        .unwrap();
        assert!(prior.refuse_questions);
        assert!(!Subagent::new("mail").refuse_questions);
        assert!(
            Subagent::new("mail")
                .refuse_questions(true)
                .refuse_questions
        );
    }

    #[test]
    fn a_context_addition_built_with_setters_equals_the_literal() {
        let instruction = Instruction::new("memory", "이 사람은 존댓말을 쓴다.");
        let message = Message::user("지난주 회의 요약");
        assert_eq!(
            ContextAddition::new()
                .instructions([instruction.clone()])
                .messages([message.clone()]),
            ContextAddition {
                instructions: vec![instruction],
                messages: vec![message],
            }
        );
    }

    #[test]
    fn a_tool_built_with_the_defaults_is_accepted_by_an_agent() {
        let tool =
            Tool::builder("ping").function(|_cx, _arguments| async { Ok::<_, ToolError>("pong") });
        let agent = assistant().tool(tool).build().unwrap();
        assert_eq!(agent.tools()[0].name(), "ping");
    }

    #[test]
    fn a_subagent_needs_a_description_a_key_of_its_own_and_a_timeout_in_range() {
        let researcher = || Subagent::new("researcher").description("Finds sources.");
        let agent = assistant().subagent(researcher()).build().unwrap();
        assert_eq!(agent.subagents()[0].key, AgentKey::from("researcher"));
        assert_eq!(agent.subagents()[0].context, SubagentContext::Task);
        assert_eq!(agent.subagents()[0].timeout, None);
        for (bad, why) in [
            (Subagent::new("researcher"), "no description"),
            (
                Subagent::new("researcher").description("  "),
                "a blank description",
            ),
            (
                Subagent::new("researcher").description("x".repeat(1_025)),
                "a description over 1,024 characters",
            ),
            (
                researcher().timeout(Duration::from_millis(999)),
                "a timeout under a second",
            ),
            (
                researcher().timeout(Duration::from_secs(24 * 3600 + 1)),
                "a timeout over a day",
            ),
        ] {
            assert_eq!(
                refused(assistant().subagent(bad)),
                ErrorCode::InvalidArgument,
                "{why}"
            );
        }
        assert_eq!(
            refused(assistant().subagent(researcher()).subagent(researcher())),
            ErrorCode::InvalidArgument,
            "the same key twice"
        );
        assert_eq!(
            refused(assistant().subagent(Subagent::new("bad key").description("d"))),
            ErrorCode::InvalidId
        );
        let longest = researcher()
            .description("가".repeat(1_024))
            .timeout(Duration::from_hours(24))
            .context(SubagentContext::Conversation);
        assistant().subagent(longest).build().unwrap();
    }
}
