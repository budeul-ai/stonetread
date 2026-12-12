//! Putting the agent together for a run: the resolver or the fixed agent, the model,
//! the context sources with the built-in `RecentRuns`, skills, toolset listings, name conflicts,
//! the agent snapshot; and, at a takeover with a snapshot, the tools' code only.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use sha2::{Digest, Sha256};
use stonetread_core::{
    Agent, AgentSnapshot, Author, BuiltinContextSource, Compaction, ContextPolicy, ContextSource,
    DataMap, Error, ErrorCode, Instruction, Message, MessageQuery, ModelCallPurpose,
    RESERVED_TOOL_NAMES, Role, RunRef, RunStart, RunSummaryQuery, RunsOn, SkillSnapshot,
    SummaryPolicy, Tool, ToolCallQuery, ToolCallStatus, ToolSpec, Toolset, ToolsetSnapshot,
    ToolsetTool,
};

use crate::body::{OwnedRun, Ownership};
use crate::run_loop::{
    ActivitySoFar, CompactionMode, Exit, Live, LoopParts, Shared, SummaryMode, hooked, read,
};
use crate::sentences::recent_run;
use crate::skills;

/// What a tool name stands for in this run.
#[derive(Clone)]
pub(crate) enum CallKind {
    Server(Tool),
    Toolset {
        toolset: Arc<dyn Toolset>,
        tool: ToolsetTool,
    },
    Client,
    AskUser {
        wait: Option<bool>,
    },
    ReadSkill,
    ReadSkillFile,
    /// `delegate_task`: a task for one of the snapshot's sub-agents (subagents.md).
    Delegate,
    Team(ToolSpec),
    Missing,
}

impl CallKind {
    /// May be run again once on its own when its result is unknown.
    pub(crate) fn is_idempotent(&self) -> bool {
        match self {
            Self::Server(tool) => tool.is_idempotent(),
            Self::Toolset { tool, .. } => tool.is_idempotent(),
            Self::Team(_) | Self::AskUser { .. } | Self::ReadSkill | Self::ReadSkillFile => true,
            Self::Client | Self::Delegate | Self::Missing => false,
        }
    }
}

/// Name -> what it is, the tools offered, and the approval line.
pub(crate) struct ToolTable {
    kinds: HashMap<String, CallKind>,
    offered: Vec<ToolSpec>,
    /// A scoped tool is available through any one of these pinned skills.
    required_skills: HashMap<String, HashSet<String>>,
    /// Earliest activation in thread sequence order, including inherited activations.
    active_from: HashMap<String, u64>,
    /// Reads committed while processing a model response become visible on the next step.
    pending_activation: HashSet<String>,
    runs_on: HashMap<String, (RunsOn, Option<String>)>,
    app_gate: bool,
    /// The agent's toolsets by name, for calling and gating.
    toolsets: HashMap<String, Arc<dyn Toolset>>,
    /// This run's listing of each toolset, from the snapshot.
    listings: HashMap<String, ToolsetSnapshot>,
}

impl ToolTable {
    fn pin_skill_bindings(&mut self, agent: &Agent, snapshot: &AgentSnapshot) {
        let local: HashSet<_> = agent.tools().iter().map(Tool::name).collect();
        self.offered.retain(|spec| {
            let set = self
                .runs_on
                .get(&spec.name)
                .and_then(|(_, name)| name.as_deref());
            let mut current_scoped = false;
            let mut owners = HashSet::new();
            // Only a binding present on both sides of a takeover can authorize a call.
            for binding in agent.skill_toolsets() {
                let whole_set =
                    set.is_some_and(|set| binding.toolset_names().any(|name| name == set));
                if !whole_set && !binding.tool_names().any(|name| name == spec.name) {
                    continue;
                }
                current_scoped = true;
                // A local name may contain "__". Its registration wins when resolving an
                // exact reference, so it cannot authorize a pinned MCP member or vice versa.
                if !whole_set && (set.is_none() != local.contains(spec.name.as_str())) {
                    continue;
                }
                let skill = binding.skill();
                if snapshot.skills.iter().any(|prior| {
                    prior.name == skill.name()
                        && owns_tool(prior, &spec.name, set)
                        && skill
                            .fingerprint()
                            .is_none_or(|fp| prior.fingerprint.as_deref() == Some(fp))
                }) {
                    owners.insert(skill.name().to_owned());
                }
            }

            let keep = if owners.is_empty() {
                let pinned_scope = snapshot
                    .skills
                    .iter()
                    .any(|s| owns_tool(s, &spec.name, set));
                let client_shadow = matches!(self.kinds.get(&spec.name), Some(CallKind::Client))
                    && shadows_skill_candidate(agent, &spec.name);
                !(pinned_scope
                    || current_scoped
                    || agent.is_skill_candidate(&spec.name, set)
                    || client_shadow)
            } else {
                let compatible = match self.kinds.get(&spec.name) {
                    Some(CallKind::Server(tool)) => tool.input_schema() == &spec.parameters,
                    Some(CallKind::Toolset { toolset, .. }) => self
                        .listings
                        .get(toolset.name())
                        .is_some_and(|listed| listed.account.as_deref() == toolset.account()),
                    Some(CallKind::AskUser { .. }) => true,
                    _ => false,
                };
                if compatible {
                    self.required_skills.insert(spec.name.clone(), owners);
                }
                compatible
            };
            if !keep {
                self.kinds.remove(&spec.name);
            }
            keep
        });
    }

    fn visible(&self, name: &str, seq: u64) -> bool {
        self.required_skills.get(name).is_none_or(|owners| {
            owners.iter().any(|skill| {
                self.active_from
                    .get(skill)
                    .is_some_and(|start| *start <= seq)
            })
        })
    }

    /// Is this particular skill still an eligible path to the tool after takeover?
    pub(crate) fn has_binding(&self, tool: &str, skill: &str) -> bool {
        self.required_skills
            .get(tool)
            .is_some_and(|owners| owners.contains(skill))
    }

    pub(crate) fn kind_at(&self, name: &str, seq: u64) -> CallKind {
        if self.visible(name, seq) {
            self.kinds.get(name).cloned().unwrap_or(CallKind::Missing)
        } else {
            CallKind::Missing
        }
    }

    pub(crate) fn offered(&self) -> impl Iterator<Item = &ToolSpec> {
        self.offered
            .iter()
            .filter(|spec| self.visible(&spec.name, u64::MAX))
    }

    pub(crate) fn read_succeeded(&mut self, name: &str) {
        if !self.active_from.contains_key(name)
            && self
                .required_skills
                .values()
                .any(|owners| owners.contains(name))
        {
            self.pending_activation.insert(name.to_owned());
        }
    }

    pub(crate) fn begin_step(&mut self, boundary: u64) {
        for name in self.pending_activation.drain() {
            self.active_from.entry(name).or_insert(boundary);
        }
    }

    pub(crate) fn approval_line(&self) -> bool {
        self.kinds.iter().any(|(name, kind)| {
            self.visible(name, u64::MAX)
                && match kind {
                    CallKind::Server(tool) => self.app_gate || tool.has_gate(),
                    CallKind::Toolset { .. } => true,
                    _ => false,
                }
        })
    }

    /// Where a call of `name` runs.
    pub(crate) fn runs_on(&self, name: &str) -> (RunsOn, Option<String>) {
        if !self.visible(name, u64::MAX) || !self.kinds.contains_key(name) {
            return (RunsOn::Server, None);
        }
        self.runs_on
            .get(name)
            .cloned()
            .unwrap_or((RunsOn::Server, None))
    }

    pub(crate) fn toolset(&self, name: &str) -> Option<&Arc<dyn Toolset>> {
        self.toolsets.get(name)
    }

    pub(crate) fn listing(&self, name: &str) -> Option<&ToolsetSnapshot> {
        self.listings.get(name)
    }
}

fn conflict(message: String) -> Exit {
    Exit::Failed(Error::new(ErrorCode::ToolNameConflict, message))
}

/// A takeover can attach fresh code but cannot redirect a local call. Even
/// pending calls that have never reached a gate are pinned by the snapshot.
fn matches_local_binding(tool: &Tool, spec: &ToolSpec, snapshot: &AgentSnapshot) -> bool {
    let target = tool.target().map(stonetread_core::tool::ToolTarget::as_str);
    let member = tool.member();
    target == snapshot.tool_targets.get(&spec.name).map(String::as_str)
        && member == snapshot.tool_members.get(&spec.name)
        && ((target.is_none() && member.is_none()) || tool.input_schema() == &spec.parameters)
}

/// `delegate_task`, when the snapshot has sub-agents. subagents.md "선언": no other tool, of the
/// agent or of the client, may have that name.
fn add_delegate(
    snapshot: &AgentSnapshot,
    client_names: &HashSet<&str>,
    kinds: &mut HashMap<String, CallKind>,
    offered: &mut Vec<ToolSpec>,
) -> Result<(), Exit> {
    if snapshot.subagents.is_empty() {
        return Ok(());
    }
    if kinds.contains_key(crate::subagents::DELEGATE)
        || client_names.contains(crate::subagents::DELEGATE)
    {
        return Err(conflict(format!(
            "a tool is named `{}`, the name of the tool that hands a task to a sub-agent",
            crate::subagents::DELEGATE
        )));
    }
    kinds.insert(crate::subagents::DELEGATE.to_owned(), CallKind::Delegate);
    offered.push(crate::subagents::delegate_spec(&snapshot.subagents));
    Ok(())
}

/// The table of a snapshot, with the code of `agent` (at a takeover, "not
/// attached" for what the agent no longer has). The client tools are the snapshot's, resolved
/// at the run's start (step 7b). The snapshot's sub-agents add `delegate_task`; a sub-agent's own run
/// (`child`) has no `ask_user` (subagents.md "자식 run").
pub(crate) fn build_table(
    agent: &Agent,
    snapshot: &AgentSnapshot,
    app_gate: bool,
    child: bool,
) -> Result<ToolTable, Exit> {
    let client_tools = &snapshot.client_tools;
    let mut kinds: HashMap<String, CallKind> = HashMap::new();
    let mut runs_on = HashMap::new();
    let has_skills = !snapshot.skills.is_empty();
    let code: HashMap<&str, &Tool> = agent
        .tools()
        .iter()
        .map(|tool| (tool.name(), tool))
        .collect();
    for spec in &snapshot.tools {
        let kind = match spec.name.as_str() {
            skills::READ_SKILL if has_skills => CallKind::ReadSkill,
            skills::READ_SKILL_FILE if has_skills => CallKind::ReadSkillFile,
            name => match code.get(name) {
                Some(tool) if matches_local_binding(tool, spec, snapshot) => {
                    match tool.ask_user_wait() {
                        Some(_) if child => continue,
                        Some(wait) => CallKind::AskUser { wait },
                        None => CallKind::Server((*tool).clone()),
                    }
                }
                _ => CallKind::Missing,
            },
        };
        kinds.insert(spec.name.clone(), kind);
    }
    // Reserve an unavailable name against client and toolset shadowing.
    let mut offered: Vec<_> = snapshot
        .tools
        .iter()
        .filter(|spec| !matches!(kinds.get(&spec.name), None | Some(CallKind::Missing)))
        .cloned()
        .collect();
    let toolsets: HashMap<String, Arc<dyn Toolset>> = agent
        .toolsets()
        .iter()
        .map(|toolset| (toolset.name().to_owned(), toolset.clone()))
        .collect();
    let client_names: HashSet<&str> = client_tools.iter().map(|spec| spec.name.as_str()).collect();
    let mut listings = HashMap::new();
    for listing in &snapshot.toolsets {
        for tool in &listing.tools {
            let full = format!("{}__{}", listing.name, tool.name());
            if RESERVED_TOOL_NAMES.contains(&tool.name()) {
                return Err(conflict(format!(
                    "the toolset `{}` has a tool named `{}`, a name kept for skills",
                    listing.name,
                    tool.name()
                )));
            }
            if kinds.contains_key(&full) || client_names.contains(full.as_str()) {
                return Err(conflict(format!(
                    "the toolset tool `{full}` has the name of another tool"
                )));
            }
            let kind = match toolsets.get(&listing.name) {
                Some(toolset) => CallKind::Toolset {
                    toolset: toolset.clone(),
                    tool: tool.clone(),
                },
                None => CallKind::Missing,
            };
            kinds.insert(full.clone(), kind);
            runs_on.insert(full.clone(), (RunsOn::Toolset, Some(listing.name.clone())));
            offered.push(
                ToolSpec::builder(full)
                    .description(tool.description())
                    .parameters(tool.input_schema().clone())
                    .build(),
            );
        }
        listings.insert(listing.name.clone(), listing.clone());
    }
    for spec in client_tools {
        if RESERVED_TOOL_NAMES.contains(&spec.name.as_str()) {
            return Err(conflict(format!(
                "a client tool is named `{}`, a name kept for skills",
                spec.name
            )));
        }
        // runtime.md "클라이언트 도구": a server tool of the same name is used.
        if spec.name == "ask_user" || kinds.contains_key(&spec.name) {
            continue;
        }
        kinds.insert(spec.name.clone(), CallKind::Client);
        runs_on.insert(spec.name.clone(), (RunsOn::Client, None));
        offered.push(spec.clone());
    }
    add_delegate(snapshot, &client_names, &mut kinds, &mut offered)?;
    let mut table = ToolTable {
        kinds,
        offered,
        required_skills: HashMap::new(),
        active_from: initial_activations(&snapshot.skills),
        pending_activation: HashSet::new(),
        runs_on,
        app_gate,
        toolsets,
        listings,
    };
    table.pin_skill_bindings(agent, snapshot);
    Ok(table)
}

/// A skill can select a single model-facing name or every member of a toolset.
pub(crate) fn owns_tool(skill: &SkillSnapshot, name: &str, set: Option<&str>) -> bool {
    skill.tools.iter().any(|tool| tool == name)
        || set.is_some_and(|set| skill.toolsets.iter().any(|toolset| toolset == set))
}

/// A client tool must not take the place of an unavailable local or MCP candidate.
fn shadows_skill_candidate(agent: &Agent, name: &str) -> bool {
    agent.is_skill_candidate(name, None)
        || stonetread_core::split_toolset_tool(name)
            .is_some_and(|(set, _)| agent.is_skill_candidate(name, Some(set)))
}

fn initial_activations(skills: &[SkillSnapshot]) -> HashMap<String, u64> {
    skills
        .iter()
        .filter_map(|skill| Some((skill.name.clone(), skill.active_from?)))
        .collect()
}

/// Tool results and their assistant messages have durable thread sequence numbers.
async fn restore_activations(
    store: &crate::body::StoreReads,
    run: &RunRef,
    active: &mut HashMap<String, u64>,
) -> Result<(), Exit> {
    let query = ToolCallQuery::new(&run.scope)
        .run(&run.run_id)
        .statuses([ToolCallStatus::Succeeded]);
    for call in read(|| store.tool_calls(&query)).await? {
        if call.name != skills::READ_SKILL {
            continue;
        }
        if let Some(seq) = call.result_seq
            && let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.arguments)
            && let Some(name) = args["name"].as_str()
        {
            let first = active.entry(name.to_owned()).or_insert(seq);
            *first = (*first).min(seq);
        }
    }
    Ok(())
}

/// Runtime data stays local to each worker. A new tool added after the original
/// run started must not block takeover of a snapshot that never offered it.
pub(crate) fn check_tool_data(
    agent: &Agent,
    data: &DataMap,
    snapshot: Option<&AgentSnapshot>,
) -> Result<(), String> {
    for tool in agent.tools() {
        if let Some(required) = tool.missing_data(data)
            && snapshot.is_none_or(|old| {
                old.tools
                    .iter()
                    .any(|spec| spec.name == tool.name() && matches_local_binding(tool, spec, old))
            })
        {
            return Err(format!(
                "agent `{}` tool `{}` requires Runtime data of type `{required}`",
                agent.key(),
                tool.name()
            ));
        }
    }
    Ok(())
}

/// The agent for this run: the fixed one with its key, else the resolver's.
async fn resolve(
    parts: &LoopParts,
    start: &RunStart,
    snapshot: Option<&AgentSnapshot>,
) -> Result<Agent, Exit> {
    let key = start.agent();
    if let Some(agent) = parts.agents.get(key) {
        return Ok(agent.clone());
    }
    let Some(resolver) = &parts.resolver else {
        return Err(Exit::Failed(Error::new(
            ErrorCode::AgentNotFound,
            format!("no agent `{key}` was found"),
        )));
    };
    match AssertUnwindSafe(async { resolver.resolve(start).await })
        .catch_unwind()
        .await
    {
        Ok(Ok(agent)) => {
            check_tool_data(&agent, &parts.data, snapshot).map_err(setup_failed)?;
            Ok(agent)
        }
        Ok(Err(error)) if error.is_not_found() => Err(Exit::Failed(Error::new(
            ErrorCode::AgentNotFound,
            error.message(),
        ))),
        Ok(Err(error)) => Err(Exit::Failed(Error::agent_setup_failed(
            key,
            error.message(),
        ))),
        Err(_) => Err(Exit::Failed(Error::agent_setup_failed(
            key,
            "the resolver panicked",
        ))),
    }
}

/// The name a resolved model is stored under: `provider:model`, which the registry resolves
/// back to the same provider and model at a takeover.
fn stored_model(model: &stonetread_core::ResolvedModel) -> String {
    format!("{}:{}", model.provider.name(), model.model)
}

/// What the store must be able to hold of the snapshot: its canonical model
/// name and the snapshot as JSON.
fn check_snapshot(snapshot: &AgentSnapshot) -> Result<(), Exit> {
    if let Err(error) = stonetread_core::limits::check_model_name(&snapshot.model) {
        return Err(setup_failed(format!(
            "the model `{}` cannot be stored: {error}",
            snapshot.model
        )));
    }
    let as_json = serde_json::to_value(snapshot)
        .map_err(|error| setup_failed(format!("the agent's snapshot cannot be stored: {error}")))?;
    if stonetread_core::limits::check_json("snapshot", &as_json).is_err() {
        return Err(setup_failed("the agent's snapshot is too large".to_owned()));
    }
    Ok(())
}

/// The complete bound capability set must match across a continuation. Listing order
/// and a server's opaque listing revision do not affect the set the model can call.
fn same_exposure(
    current: &SkillSnapshot,
    snapshot: &AgentSnapshot,
    prior: &SkillSnapshot,
    parent: &AgentSnapshot,
) -> bool {
    let sets = &snapshot.toolsets;
    current.description == prior.description
        && current.tools.len() == prior.tools.len()
        && current.tools.iter().all(|name| {
            if !prior.tools.contains(name) {
                return false;
            }
            if let Some(tool) = snapshot.tools.iter().find(|tool| &tool.name == name) {
                return snapshot.tool_targets.get(name) == parent.tool_targets.get(name)
                    && snapshot.tool_members.get(name) == parent.tool_members.get(name)
                    && parent.tools.iter().any(|previous| previous == tool);
            }
            if parent.tools.iter().any(|tool| &tool.name == name) {
                return false;
            }
            let Some((set, member)) = stonetread_core::split_toolset_tool(name) else {
                return false;
            };
            let Some(now) = sets.iter().find(|s| s.name == set) else {
                return false;
            };
            parent
                .toolsets
                .iter()
                .find(|s| s.name == set)
                .is_some_and(|old| {
                    now.account == old.account
                        && now.unavailable == old.unavailable
                        && now.tools.iter().find(|t| t.name() == member)
                            == old.tools.iter().find(|t| t.name() == member)
                })
        })
        && current.toolsets.len() == prior.toolsets.len()
        && current.toolsets.iter().all(|name| {
            if !prior.toolsets.contains(name) {
                return false;
            }
            let Some(now) = sets.iter().find(|set| &set.name == name) else {
                return false;
            };
            parent
                .toolsets
                .iter()
                .find(|set| &set.name == name)
                .is_some_and(|old| {
                    now.account == old.account
                        && now.unavailable == old.unavailable
                        && now.tools.len() == old.tools.len()
                        && now.tools.iter().all(|tool| old.tools.contains(tool))
                })
        })
}

/// For a dynamically loaded skill, read the fingerprint from its first durable
/// `read_skill` result. Its metadata is independent of the model-facing text limit.
async fn activation_fingerprint(
    store: &crate::body::StoreReads,
    run: &RunRef,
    skill: &SkillSnapshot,
    seq: u64,
) -> Result<Option<String>, Exit> {
    if skill.fingerprint.is_some() || seq == 0 {
        return Ok(skill.fingerprint.clone());
    }
    let query = MessageQuery::new(&run.scope)
        .after_seq(seq - 1)
        .through_seq(seq)
        .roles([Role::Tool]);
    let rows = read(|| store.messages(&query)).await?;
    Ok(rows
        .first()
        .and_then(|row| row.message.metadata.get(skills::FINGERPRINT_METADATA))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned))
}

/// A lazy source can change even when a takeover resolves the same skill name.
async fn restore_bound_skills(
    store: &crate::body::StoreReads,
    run: &RunRef,
    snapshot: &AgentSnapshot,
    agent: &Agent,
    table: &mut ToolTable,
) -> Result<(), Exit> {
    restore_activations(store, run, &mut table.active_from).await?;
    for binding in agent.skill_toolsets() {
        let source = binding.skill();
        if source.fingerprint().is_some() {
            continue;
        }
        let Some(seq) = table.active_from.get(source.name()).copied() else {
            continue;
        };
        let Some(skill) = snapshot
            .skills
            .iter()
            .find(|skill| skill.name == source.name())
        else {
            continue;
        };
        let expected = activation_fingerprint(store, run, skill, seq).await?;
        let current = source.load().await.ok().map(|read| read.fingerprint);
        if current.is_none() || expected != current {
            for owners in table.required_skills.values_mut() {
                owners.remove(&skill.name);
            }
        }
    }
    Ok(())
}

/// Inherit skill activations and client permissions from the run being continued.
/// The client tools are resolved at the start:
/// - A run that carries a step on (`continues`) offers a client tool only if the run it
///   continues offered it, with that run's definition: not given (`None`) keeps that run's
///   list; given a list keeps those of that run's tools whose names are in it (empty: none).
///   A name that run did not offer is dropped without a word.
/// - Any other run offers the list it was given, and none when it was given none.
///
/// Kept in this run's snapshot, so a takeover and a later carrier read them from there and
/// never walk a chain.
async fn continuation_tools(
    store: &crate::body::StoreReads,
    record: &stonetread_core::RunRecord,
    snapshot: &mut AgentSnapshot,
    agent: &Agent,
) -> Result<Vec<ToolSpec>, Exit> {
    let given = record.request.client_tools.as_ref();
    let Some(continues) = &record.continues else {
        return Ok(given.cloned().unwrap_or_default());
    };
    let has_bindings = !agent.skill_toolsets().is_empty();
    if !has_bindings && given.is_some_and(Vec::is_empty) {
        return Ok(Vec::new());
    }
    let asking = RunRef {
        scope: record.scope.clone(),
        run_id: continues.clone(),
    };
    let Some(parent) = read(|| store.run(&asking))
        .await?
        .and_then(|run| run.agent_snapshot)
    else {
        return Ok(Vec::new());
    };
    if has_bindings {
        let mut active = initial_activations(&parent.skills);
        restore_activations(store, &asking, &mut active).await?;
        for binding in agent.skill_toolsets() {
            let source = binding.skill();
            let Some(seq) = active.get(source.name()).copied() else {
                continue;
            };
            let Some(prior) = parent.skills.iter().find(|s| s.name == source.name()) else {
                continue;
            };
            let Some(index) = snapshot.skills.iter().position(|s| s.name == source.name()) else {
                continue;
            };
            if !same_exposure(&snapshot.skills[index], snapshot, prior, &parent) {
                continue;
            }
            let now = &mut snapshot.skills[index];
            let Some(expected) = activation_fingerprint(store, &asking, prior, seq).await? else {
                continue;
            };
            let fingerprint = match &now.fingerprint {
                Some(known) => Some(known.clone()),
                None => source.load().await.ok().map(|content| content.fingerprint),
            };
            if fingerprint.as_ref() == Some(&expected) {
                now.fingerprint = fingerprint;
                // The original sequence also proves this skill was active when a carried call was made.
                now.active_from = Some(seq);
                now.inherited_from = Some(asking.run_id.clone());
            }
        }
    }
    let base = parent.client_tools;
    Ok(match given {
        None => base,
        Some(list) => base
            .into_iter()
            .filter(|tool| list.iter().any(|named| named.name == tool.name))
            .collect(),
    })
}

/// The id of `RecentRuns`' message for one summary.
fn recent_run_id(thread: &str, run: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(thread.as_bytes());
    hash.update([0u8]);
    hash.update(run.as_bytes());
    let hex = hex::encode(hash.finalize());
    format!("rs-{}", &hex[..40])
}

/// Steps 4 and 5: the sources' instructions and hidden messages.
async fn call_sources(
    live_store: &crate::body::StoreReads,
    agent: &Agent,
    start: &RunStart,
) -> Result<(Vec<Instruction>, Vec<Message>), Exit> {
    let key = agent.key();
    let mut instructions = Vec::new();
    let mut messages = Vec::new();
    for (position, source) in agent.context_sources().iter().enumerate() {
        let source: &dyn ContextSource = &**source;
        if let Some(BuiltinContextSource::RecentRuns { threads, limit }) = source.builtin() {
            // Other threads only: this thread's own runs are in the context already. A list that is empty, or names this thread only, adds nothing and asks
            // the store nothing: a scope never widens when it is empty. So
            // does a limit of 0.
            let Some(current_thread) = start.conversation_id() else {
                // Standalone jobs begin with their own input; a general conversation
                // history source on a shared agent must not pull conversations into them.
                continue;
            };
            let threads: Vec<_> = threads
                .into_iter()
                .filter(|t| t != current_thread)
                .collect();
            if threads.is_empty() || limit == 0 {
                continue;
            }
            let query = RunSummaryQuery::new()
                .agent(key.clone())
                .threads(threads)
                .limit(limit);
            let summaries = read(|| live_store.run_summaries(&query)).await?;
            for summary in summaries {
                let Some(thread) = summary
                    .scope
                    .conversation_id()
                    .filter(|thread| *thread != current_thread)
                else {
                    continue;
                };
                let text = recent_run(
                    thread,
                    summary.finished_at,
                    &summary.request,
                    &summary.response,
                );
                messages.push(
                    Message::user(text).id(recent_run_id(thread.as_str(), summary.run_id.as_str())),
                );
            }
            continue;
        }
        match AssertUnwindSafe(async { source.before_run(start).await })
            .catch_unwind()
            .await
        {
            Ok(Ok(addition)) => {
                instructions.extend(addition.instructions);
                messages.extend(addition.messages);
            }
            Ok(Err(error)) => {
                return Err(Exit::Failed(Error::agent_setup_failed(
                    key,
                    format!(
                        "context source {} failed: {}",
                        position + 1,
                        error.message()
                    ),
                )));
            }
            Err(_) => {
                return Err(Exit::Failed(Error::agent_setup_failed(
                    key,
                    format!("context source {} panicked", position + 1),
                )));
            }
        }
    }
    for message in &mut messages {
        message.visible = false;
        message.for_agent = Some(key.clone());
        message.in_context = true;
    }
    Ok((instructions, messages))
}

fn skill_not_found(message: String) -> Exit {
    Exit::Failed(Error::new(ErrorCode::SkillNotFound, message))
}

/// Step 6: the skills' snapshots, the preloaded bodies and the picked ones.
async fn skill_parts(
    agent: &Agent,
    picked: &[String],
) -> Result<(Vec<SkillSnapshot>, Vec<Instruction>, Vec<Instruction>), Exit> {
    let mut snapshots = Vec::new();
    let mut preloaded = Vec::new();
    for skill in agent.skills() {
        let binding = agent
            .skill_toolsets()
            .iter()
            .find(|binding| binding.skill().name() == skill.name());
        snapshots.push(SkillSnapshot {
            name: skill.name().to_owned(),
            description: skill.description().to_owned(),
            fingerprint: skill.fingerprint().map(str::to_owned),
            preloaded: skill.is_preloaded(),
            tools: binding
                .into_iter()
                .flat_map(stonetread_core::SkillToolset::tool_names)
                .map(str::to_owned)
                .collect(),
            toolsets: binding
                .into_iter()
                .flat_map(stonetread_core::SkillToolset::toolset_names)
                .map(str::to_owned)
                .collect(),
            inherited_from: None,
            active_from: (binding.is_some()
                && (skill.is_preloaded() || picked.iter().any(|name| name == skill.name())))
            .then_some(0),
        });
        if skill.is_preloaded() {
            let content = skill.load().await.map_err(|error| {
                skill_not_found(format!(
                    "the skill `{}` could not be loaded: {error}",
                    skill.name()
                ))
            })?;
            preloaded.push(Instruction::new(skill.name(), content.body));
        }
    }
    let mut bodies = Vec::new();
    for name in picked {
        let Some(skill) = agent.skills().iter().find(|skill| skill.name() == name) else {
            return Err(skill_not_found(format!(
                "the agent `{}` has no skill `{name}`",
                agent.key()
            )));
        };
        if skill.is_preloaded() || bodies.iter().any(|body: &Instruction| &body.source == name) {
            continue;
        }
        let content = skill.load().await.map_err(|error| {
            skill_not_found(format!("the skill `{name}` could not be loaded: {error}"))
        })?;
        if let Some(snapshot) = snapshots.iter_mut().find(|snapshot| &snapshot.name == name) {
            snapshot.fingerprint = Some(content.fingerprint);
        }
        bodies.push(Instruction::new(name.clone(), content.body));
    }
    Ok((snapshots, preloaded, bodies))
}

/// Step 7: each toolset's listing for this run. A tool whose full name the store cannot hold is
/// left out, with one warning; an account label it cannot hold fails the run.
async fn listings(agent: &Agent, start: &RunStart) -> Result<Vec<ToolsetSnapshot>, Exit> {
    let mut snapshots = Vec::new();
    for toolset in agent.toolsets() {
        if let Some(label) = toolset.account()
            && let Err(error) = stonetread_core::limits::check_toolset_account(label)
        {
            return Err(setup_failed(format!(
                "the toolset `{}` has an account label the store cannot hold: {error}",
                toolset.name()
            )));
        }
        let listed = AssertUnwindSafe(async { toolset.list_tools(start).await })
            .catch_unwind()
            .await;
        snapshots.push(match listed {
            Ok(Ok(listing)) => {
                if listing.stale {
                    tracing::warn!(toolset = toolset.name(), "using a previously cached tool listing");
                }
                ToolsetSnapshot {
                name: toolset.name().to_owned(),
                account: toolset.account().map(str::to_owned),
                revision: listing.revision,
                tools: fitting(toolset.name(), listing.tools),
                unavailable: false,
                }
            }
            failed => {
                let reason = match failed {
                    Ok(Err(error)) => error.message().to_owned(),
                    _ => "listing panicked".to_owned(),
                };
                tracing::warn!(toolset = toolset.name(), %reason, "a toolset could not be listed; the run starts without it");
                ToolsetSnapshot {
                    name: toolset.name().to_owned(),
                    account: toolset.account().map(str::to_owned),
                    revision: None,
                    tools: Vec::new(),
                    unavailable: true,
                }
            }
        });
    }
    Ok(snapshots)
}

/// What a toolset's listing may put into a run (review of the MCP toolset, F5 and F6): the first
/// of each name (a listing that names a tool twice keeps the first, one warning); a
/// tool is left out, with one warning naming the toolset, the tool and why, when its full name
/// `{toolset}__{tool}` is not one a model can take, or its input schema is not an object schema,
/// is nested deeper than `MAX_TOOLSET_SCHEMA_DEPTH`, or is larger than
/// `MAX_TOOLSET_SCHEMA_BYTES`; a description longer than `MAX_TOOLSET_DESCRIPTION_BYTES` is cut
/// with a marker. The run goes on with the tools that remain.
fn fitting(
    toolset: &str,
    tools: Vec<stonetread_core::ToolsetTool>,
) -> Vec<stonetread_core::ToolsetTool> {
    let mut seen = HashSet::new();
    let mut doubled = 0usize;
    let kept: Vec<_> = tools
        .into_iter()
        .filter(|tool| {
            let first = seen.insert(tool.name().to_owned());
            if !first {
                doubled += 1;
            }
            first
        })
        .collect();
    if doubled > 0 {
        tracing::warn!(
            toolset,
            doubled,
            "a toolset listed a tool more than once; the first is kept"
        );
    }
    kept.into_iter()
        .filter_map(|tool| match left_out(toolset, &tool) {
            Some(reason) => {
                tracing::warn!(
                    toolset,
                    tool = tool.name(),
                    %reason,
                    "a toolset tool is left out of the run"
                );
                None
            }
            None => Some(with_description_cut(tool)),
        })
        .collect()
}

/// Why a listed tool cannot be offered to a model, if it cannot.
fn left_out(toolset: &str, tool: &stonetread_core::ToolsetTool) -> Option<String> {
    use stonetread_core::limits::{
        MAX_MODEL_TOOL_NAME_LEN, MAX_TOOLSET_SCHEMA_BYTES, MAX_TOOLSET_SCHEMA_DEPTH,
        is_model_tool_name, json_depth,
    };
    let full = format!("{toolset}__{}", tool.name());
    if !is_model_tool_name(&full) {
        return Some(format!(
            "its full name `{}` is not one a model can take (1 to {MAX_MODEL_TOOL_NAME_LEN} characters of A-Z, a-z, 0-9, `_` and `-`, the first one a letter or `_`)",
            full.chars().take(80).collect::<String>()
        ));
    }
    let schema = tool.input_schema();
    if schema.get("type").and_then(serde_json::Value::as_str) != Some("object") {
        return Some(
            "its input schema is not an object schema (`\"type\": \"object\"`)".to_owned(),
        );
    }
    let depth = json_depth(schema);
    if depth > MAX_TOOLSET_SCHEMA_DEPTH {
        return Some(format!(
            "its input schema is nested {depth} deep, more than {MAX_TOOLSET_SCHEMA_DEPTH}"
        ));
    }
    let size = serde_json::to_vec(schema).map_or(usize::MAX, |bytes| bytes.len());
    if size > MAX_TOOLSET_SCHEMA_BYTES {
        return Some(format!(
            "its input schema is {size} bytes as JSON, more than {MAX_TOOLSET_SCHEMA_BYTES}"
        ));
    }
    None
}

/// The tool, its description cut to `MAX_TOOLSET_DESCRIPTION_BYTES` at a character boundary,
/// ending with a marker that says so, when it is longer.
fn with_description_cut(tool: stonetread_core::ToolsetTool) -> stonetread_core::ToolsetTool {
    use stonetread_core::limits::MAX_TOOLSET_DESCRIPTION_BYTES;
    let description = tool.description();
    if description.len() <= MAX_TOOLSET_DESCRIPTION_BYTES {
        return tool;
    }
    let marker = format!(" [Cut: the description was {} bytes.]", description.len());
    let mut end = MAX_TOOLSET_DESCRIPTION_BYTES - marker.len();
    while !description.is_char_boundary(end) {
        end -= 1;
    }
    let cut = format!("{}{marker}", &description[..end]);
    stonetread_core::ToolsetTool::builder(tool.name())
        .description(cut)
        .input_schema(tool.input_schema().clone())
        .build()
        .annotations(*tool.hints())
        .idempotent(tool.is_idempotent())
}

/// `AGENT_SETUP_FAILED` with this message.
fn setup_failed(message: String) -> Exit {
    Exit::Failed(Error::new(ErrorCode::AgentSetupFailed, message))
}

/// Snapshot specs, membership and targets together so an unselected skill candidate
/// leaves no traces in the run, even when a later worker has a different candidate pool.
fn snapshot_local_tools(agent: &Agent, snapshot: &mut AgentSnapshot) {
    for tool in agent.tools() {
        let name = tool.name();
        if agent.is_skill_candidate(name, None)
            && !snapshot
                .skills
                .iter()
                .any(|skill| owns_tool(skill, name, None))
        {
            continue;
        }
        snapshot.tools.push(tool.spec());
        if let Some(member) = tool.member() {
            snapshot
                .tool_members
                .insert(name.to_owned(), member.clone());
        }
        if let Some(target) = tool.target() {
            snapshot
                .tool_targets
                .insert(name.to_owned(), target.as_str().to_owned());
        }
    }
    if !agent.skills().is_empty() {
        snapshot.tools.extend(skills::specs());
    }
}

/// How the run compacts, with the code (2.11.2): the run's policy, and for a custom one the code
/// of the policy the resolved agent would get (`code_from`) when it has the same name.
fn compaction_mode(run: &Compaction, code_from: &Compaction, who: &str) -> CompactionMode {
    match run {
        Compaction::Auto {
            trigger_at,
            keep_recent,
            summary_model,
        } => CompactionMode::Auto {
            trigger_at: *trigger_at,
            keep_recent: *keep_recent,
            summary_model: summary_model.clone(),
        },
        Compaction::Custom(policy) => {
            // Always the resolved agent's code: a snapshot read back at a takeover carries the
            // name only, whatever a store keeps in memory (2.11.2).
            let code = match code_from {
                Compaction::Custom(other) if other.name() == policy.name() => other.code().cloned(),
                _ => None,
            };
            if let Some(code) = code {
                CompactionMode::Custom {
                    name: policy.name().to_owned(),
                    code,
                }
            } else {
                tracing::warn!(
                    run = who,
                    kind = "compaction",
                    name = policy.name(),
                    "the custom compaction is not on the agent resolved here; compaction is skipped for the rest of the run"
                );
                CompactionMode::Off
            }
        }
        // Off, and a mode this engine does not know.
        _ => CompactionMode::Off,
    }
}

/// The same for the run summary; a missing custom one falls back to `cut()`'s defaults.
fn summary_mode(run: &SummaryPolicy, code_from: &SummaryPolicy, who: &str) -> SummaryMode {
    let cut = |request_chars: u32, response_chars: u32| SummaryMode::Cut {
        request_chars,
        response_chars,
    };
    match run {
        SummaryPolicy::Cut {
            request_chars,
            response_chars,
        } => cut(*request_chars, *response_chars),
        SummaryPolicy::Custom(policy) => {
            let code = match code_from {
                SummaryPolicy::Custom(other) if other.name() == policy.name() => {
                    other.code().cloned()
                }
                _ => None,
            };
            if let Some(code) = code {
                SummaryMode::Custom {
                    name: policy.name().to_owned(),
                    code,
                }
            } else {
                tracing::warn!(
                    run = who,
                    kind = "summary",
                    name = policy.name(),
                    "the custom run summary is not on the agent resolved here; the summary is cut instead"
                );
                cut(400, 800)
            }
        }
        // Off, and a mode this engine does not know.
        _ => SummaryMode::Off,
    }
}

/// Assembles the agent and returns the run ready to carry on.
// Resolves the agent and prepares the run context.
#[allow(clippy::too_many_lines)]
pub(crate) async fn assemble(
    parts: Arc<LoopParts>,
    owned: OwnedRun,
    budget: crate::budget::Budget,
) -> Result<Live, Exit> {
    let record = &owned.record;
    let key = record.agent.clone();
    let child = record.request.subagent_parent.is_some() || record.request.team.is_some();
    let start = RunStart::new(
        record.scope.clone(),
        record.run_id.clone(),
        key.clone(),
        record.requested_by.clone(),
        record.attempt,
    )
    .with_subagent_parent(record.request.subagent_parent.clone());
    // The application's hooks here cannot hold a stop: nothing is
    // prepared when one is cut.
    let kept = match &owned.ownership {
        Ownership::TakenOver(_) => record.agent_snapshot.clone(),
        Ownership::Started => None,
    };
    let agent = hooked(&owned.signals, resolve(&parts, &start, kept.as_ref())).await??;
    let who = format!("{}/{}", record.scope, record.run_id);
    let engine_policy: ContextPolicy = agent
        .context_policy()
        .cloned()
        .unwrap_or_else(|| parts.policy.clone());
    let (snapshot, model, mut table, boundary) = if let Some(snapshot) = kept {
        // At a takeover with a snapshot: the code only (runtime.md "인계는 저장된 것에서 시작한다").
        let model = parts
            .models
            .resolve(&snapshot.model)
            .map_err(|error| Exit::Failed(Error::new(ErrorCode::ModelFailed, error.to_string())))?;
        let mut table = build_table(&agent, &snapshot, parts.gate.is_some(), child)?;
        if !table.required_skills.is_empty() {
            let run = RunRef {
                scope: record.scope.clone(),
                run_id: record.run_id.clone(),
            };
            hooked(
                &owned.signals,
                restore_bound_skills(&owned.store, &run, &snapshot, &agent, &mut table),
            )
            .await??;
        }
        (snapshot, model, table, record.input_through_seq)
    } else {
        let model = parts
            .models
            .resolve(agent.model())
            .map_err(|error| Exit::Failed(Error::new(ErrorCode::ModelFailed, error.to_string())))?;
        // A fixed agent's spec was checked when the engine was built; a resolver's agent is
        // first seen here.
        model.spec.validate().map_err(|error| {
            setup_failed(format!(
                "the model `{}` of agent `{key}`: {}",
                agent.model(),
                error.message()
            ))
        })?;
        let store = owned.store.clone();
        let (extra, hidden) =
            hooked(&owned.signals, call_sources(&store, &agent, &start)).await??;
        let (skills, preloaded, picked) =
            hooked(&owned.signals, skill_parts(&agent, &record.request.skills)).await??;
        let toolsets = hooked(&owned.signals, listings(&agent, &start)).await??;
        for message in &hidden {
            if let Err(error) =
                stonetread_core::limits::check_payload_text("a hidden message", &message.content)
            {
                return Err(setup_failed(format!(
                    "a context source gave a message the store cannot hold: {error}"
                )));
            }
        }
        let output_speed = record
            .request
            .output_speed
            .or(agent.output_speed())
            .or(model.spec.output_speed)
            .unwrap_or(parts.speed);
        let mut instructions = agent.instructions().to_vec();
        instructions.extend(extra);
        let mut snapshot = AgentSnapshot {
            key: key.clone(),
            name: agent.name().to_owned(),
            model: stored_model(&model),
            params: agent.params().clone(),
            instructions,
            tools: Vec::new(),
            tool_members: BTreeMap::new(),
            tool_targets: BTreeMap::new(),
            skills,
            preloaded_skill_bodies: preloaded,
            picked_skill_bodies: picked,
            toolsets,
            context_policy: engine_policy.clone(),
            output_speed,
            max_steps: agent.max_steps(),
            read_messages_while_running: agent.read_messages_while_running(),
            client_tools: Vec::new(),
            background_agent: if child
                || record.requested_by.is_none()
                || record.scope.conversation_id().is_none()
                || record.request.dispatch_id.is_some()
            {
                None
            } else {
                agent.background_agent().cloned()
            },
            // A sub-agent's run hands no task on (subagents.md "깊이").
            subagents: if record.request.subagent_parent.is_some() {
                Vec::new()
            } else {
                crate::subagents::snapshots(&agent, owned.settings.subagent_timeout)
            },
        };
        snapshot_local_tools(&agent, &mut snapshot);
        for set in &mut snapshot.toolsets {
            if agent.is_skill_candidate("", Some(&set.name)) {
                set.tools.retain(|tool| {
                    let name = format!("{}__{}", set.name, tool.name());
                    snapshot
                        .skills
                        .iter()
                        .any(|skill| owns_tool(skill, &name, Some(&set.name)))
                });
            }
        }
        snapshot.client_tools = Box::pin(hooked(
            &owned.signals,
            continuation_tools(&store, record, &mut snapshot, &agent),
        ))
        .await??;
        // A client cannot supply the implementation of a missing candidate.
        snapshot
            .client_tools
            .retain(|tool| !shadows_skill_candidate(&agent, &tool.name));
        owned.settings.pin_tokenizers(&mut snapshot, &parts.models);
        check_snapshot(&snapshot)?;
        let table = build_table(&agent, &snapshot, parts.gate.is_some(), child)?;
        let prepared = owned
            .port
            .prepare(stonetread_core::RunPreparation {
                model: snapshot.model.clone(),
                agent_snapshot: snapshot.clone(),
                hidden_messages: hidden,
            })
            .await?;
        (snapshot, model, table, prepared.input_through_seq)
    };
    if let Some(target) = &snapshot.background_agent {
        if child || agent.background_agent() != Some(target) {
            return Err(setup_failed("background agent binding changed".into()));
        }
        for spec in crate::team::foreground_specs() {
            if table.kinds.contains_key(&spec.name) {
                return Err(conflict(format!(
                    "tool `{}` is reserved for background work",
                    spec.name
                )));
            }
            table
                .kinds
                .insert(spec.name.clone(), CallKind::Team(spec.clone()));
            table.offered.push(spec);
        }
    }
    if let Some(link) = &record.request.team {
        let inner = owned.engine.upgrade().ok_or(Exit::Lost)?;
        let (policy, depth) =
            crate::run_loop::read(|| crate::team::configuration(&inner, link)).await?;
        table.kinds.remove(crate::subagents::DELEGATE);
        table
            .offered
            .retain(|tool| tool.name != crate::subagents::DELEGATE);
        for spec in crate::team::specs(&snapshot, &policy, depth) {
            if table.kinds.contains_key(&spec.name) {
                return Err(conflict(format!(
                    "the tool '{}' is reserved for team tasks",
                    spec.name
                )));
            }
            table
                .kinds
                .insert(spec.name.clone(), CallKind::Team(spec.clone()));
            table.offered.push(spec);
        }
    }
    let author = Author::new(key.as_str()).name(snapshot.name.clone());
    owned.port.set_author(author.clone());
    snapshot.output_speed.validate().map_err(Exit::Failed)?;
    owned.port.set_output_speed(snapshot.output_speed);
    let compaction = compaction_mode(
        &snapshot.context_policy.compaction,
        &engine_policy.compaction,
        &who,
    );
    let summary = summary_mode(
        &snapshot.context_policy.run_summary,
        &engine_policy.run_summary,
        &who,
    );
    let shared = starting_output(&owned).await?;
    let tokenizer = owned
        .settings
        .pinned_counter(&snapshot, &snapshot.model)
        .map_err(Exit::Failed)?;
    let mut live = Live {
        tokenizer,
        boundary,
        owned,
        parts,
        agent,
        snapshot,
        compaction,
        summary,
        model,
        author,
        table,
        budget,
        steps: 0,
        inherited_steps: 0,
        usage: stonetread_core::Usage::default(),
        last_input_tokens: None,
        shared: Arc::new(Mutex::new(shared)),
        finish_questions: Vec::new(),
        cut_short: Vec::new(),
        open_model_call: None,
        unfinished_calls: Vec::new(),
        delegated: false,
        parked: Vec::new(),
    };
    // The live record says what the store now says: the run is prepared with this snapshot and
    // reads up to this boundary. Whatever reads the run's own record during the run (the
    // re-check of an in-run retry compares with the snapshot of the run that made the call)
    // reads these, not the row as it was before the preparation.
    live.owned.record.agent_snapshot = Some(live.snapshot.clone());
    if matches!(live.owned.ownership, Ownership::TakenOver(_)) {
        count_earlier_attempts(&mut live).await?;
    }
    Ok(live)
}

/// The shared state and activities the run starts from.
async fn starting_output(owned: &OwnedRun) -> Result<Shared, Exit> {
    let mut shared = Shared::default();
    let thread = &owned.record.scope;
    let so_far = match &owned.ownership {
        Ownership::TakenOver(so_far) => Some(so_far),
        Ownership::Started => None,
    };
    if let Some(state) = so_far.and_then(|so_far| so_far.state.clone()) {
        shared.state = Some(state);
        shared.state_changed = true;
    } else {
        shared.state = read(|| owned.store.inner().scope_state(thread)).await?;
    }
    let activities = so_far.map_or(&[][..], |so_far| so_far.activities.as_slice());
    if !activities.is_empty() {
        let query = MessageQuery::new(thread).roles([Role::Activity]);
        let stored: HashSet<_> = read(|| owned.store.messages(&query))
            .await?
            .into_iter()
            .map(|stored| stored.message.id)
            .collect();
        shared.activities = activities
            .iter()
            .map(|(id, kind, content)| {
                (
                    id.clone(),
                    ActivitySoFar {
                        kind: kind.clone(),
                        content: Some(content.clone()),
                        pending_patches: Vec::new(),
                        made_here: !stored.contains(id),
                    },
                )
            })
            .collect::<BTreeMap<_, _>>();
    }
    Ok(shared)
}

/// After a takeover: the steps, usage and last count of the earlier attempts, from the run's
/// model calls.
async fn count_earlier_attempts(live: &mut Live) -> Result<(), Exit> {
    let run = live.owned.record.run_ref();
    let calls = read(|| live.owned.store.model_calls(&run)).await?;
    for call in &calls {
        live.usage.add(call.usage);
        if call.purpose == ModelCallPurpose::Step {
            live.steps += 1;
        }
    }
    // The latest finished step only, and only when the provider reported it.
    live.last_input_tokens = calls
        .iter()
        .rev()
        .find(|call| call.purpose == ModelCallPurpose::Step && call.finished_at.is_some())
        .filter(|call| !call.usage_estimated)
        .map(|call| call.usage.input_tokens);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recent_run_id_is_rs_and_40_hex_digits() {
        let id = recent_run_id("t", "r");
        assert_eq!(id.len(), 43);
        assert!(id.starts_with("rs-"));
        assert_eq!(id, recent_run_id("t", "r"));
        assert_ne!(id, recent_run_id("tr", ""));
    }
}
