//! Establish the snapshot and its input boundary before the agent loop starts.
//! A takeover can rebind local code, but only a fresh preparation may consult
//! context sources, list remote tools or write the snapshot.

use std::collections::BTreeMap;
use std::sync::Arc;

use stonetread_core::{
    Agent, AgentKey, AgentSnapshot, Error, ErrorCode, ResolvedModel, RunPreparation, RunStart,
    ToolSpec,
};

use super::{
    CallKind, ToolTable, build_table, call_sources, check_snapshot, conflict, continuation_tools,
    listings, owns_tool, resolve, restore_bound_skills, setup_failed, shadows_skill_candidate,
    skill_parts, stored_model,
};
use crate::body::{OwnedRun, Ownership};
use crate::run_loop::{Exit, LoopParts, hooked, read};
use crate::{skills, subagents, team};

pub(super) struct PreparedAgent {
    pub(super) agent: Agent,
    pub(super) snapshot: AgentSnapshot,
    pub(super) driver: crate::run_loop::Driver,
    pub(super) table: ToolTable,
    pub(super) boundary: u64,
}

pub(super) async fn load(
    parts: &LoopParts,
    owned: &OwnedRun,
) -> Result<(PreparedAgent, crate::run_loop::ApprovalContext), Exit> {
    let record = &owned.record;
    let child = record.request.subagent_parent.is_some() || record.request.team.is_some();
    let start = RunStart::new(
        record.scope.clone(),
        record.run_id.clone(),
        record.agent.clone(),
        record.requested_by.clone(),
        record.attempt,
    )
    .with_agent_instance(record.request.agent_instance.clone())
    .with_team(record.request.team.clone())
    .with_subagent_parent(record.request.subagent_parent.clone());
    // The previous worker may have stopped before it committed the snapshot.
    let kept = match &owned.ownership {
        Ownership::TakenOver(_) => record.agent_snapshot.clone(),
        Ownership::Started => None,
    };
    if let Some(root) = record
        .scope
        .standalone_root()
        .filter(|id| stonetread_core::ToolInvocation::is_root(id))
    {
        let request = read(|| owned.store.tool_invocation(root))
            .await?
            .ok_or_else(|| setup_failed("missing tool invocation".into()))?;
        return super::invocation::prepare(parts, owned, start, request, kept).await;
    }
    let start = start.with_restored_model(kept.as_ref().map(|s| s.model.as_str()));
    let agent = hooked(&owned.signals, resolve(parts, &start, kept.as_ref())).await??;
    if agent.is_tool_only() {
        return Err(setup_failed(
            "a tool-only agent requires an explicit invocation".into(),
        ));
    }
    let model_name = kept
        .as_ref()
        .map_or_else(|| agent.model(), |snapshot| snapshot.model.as_str());
    let model = parts
        .models
        .resolve(model_name)
        .map_err(|error| Exit::Failed(Error::new(ErrorCode::ModelFailed, error.to_string())))?;
    let mut prepared = match kept {
        Some(snapshot) => restore(parts, owned, agent, model, snapshot, start, child).await?,
        None => prepare_new(parts, owned, agent, model, start, child).await?,
    };
    let approval = Box::pin(prepared.bind_team_tools(owned)).await?;
    Ok((prepared, approval))
}

// A catalog declaration or a host layer can select a lead, but only an
// authenticated foreground run may offer the admission tools.
fn background_agent<'a>(agent: &'a Agent, owned: &OwnedRun, child: bool) -> Option<&'a AgentKey> {
    let lead = agent.background_agent()?;
    let record = &owned.record;
    if child || record.requested_by.is_none() || record.request.dispatch_id.is_some() {
        return None;
    }
    owned
        .engine
        .upgrade()?
        .collaborators
        .permits_background(
            agent.key(),
            lead,
            agent.definition_revision().is_some(),
            &record.scope,
        )
        .then_some(lead)
}

async fn restore(
    parts: &LoopParts,
    owned: &OwnedRun,
    agent: Agent,
    model: ResolvedModel,
    mut snapshot: AgentSnapshot,
    start: RunStart,
    child: bool,
) -> Result<PreparedAgent, Exit> {
    if snapshot.background_agent.as_ref() != background_agent(&agent, owned, child) {
        return Err(setup_failed("background agent binding changed".into()));
    }
    // A new delegation may not use a removed target or a revoked conversation grant.
    // Already parked calls recover against the durable original snapshot.
    let enabled = subagents::approvals_enabled(owned);
    snapshot.subagents.retain_mut(|old| {
        let Some(now) = agent
            .subagents()
            .iter()
            .find(|now| now.key == old.key && now.context == old.context)
        else {
            return false;
        };
        old.refuse_questions |= now.refuse_questions || !enabled;
        true
    });
    let mut table = build_table(&agent, &snapshot, parts.gate.is_some(), child)?;
    if !snapshot.skills.is_empty() {
        hooked(
            &owned.signals,
            restore_bound_skills(
                &owned.store,
                &owned.record,
                &mut snapshot,
                &agent,
                &mut table,
            ),
        )
        .await??;
    }
    Ok(PreparedAgent {
        agent,
        snapshot,
        driver: crate::run_loop::Driver::Model(model, Arc::new(start)),
        table,
        boundary: owned.record.input_through_seq,
    })
}

async fn prepare_new(
    parts: &LoopParts,
    owned: &OwnedRun,
    agent: Agent,
    model: ResolvedModel,
    start: RunStart,
    child: bool,
) -> Result<PreparedAgent, Exit> {
    // A fixed agent's spec was checked when the engine was built; a resolver's agent is
    // first seen here.
    model.spec.validate().map_err(|error| {
        setup_failed(format!(
            "the model `{}` of agent `{}`: {}",
            agent.model(),
            owned.record.agent,
            error.message()
        ))
    })?;
    let record = &owned.record;
    let (extra, hidden) =
        hooked(&owned.signals, call_sources(&owned.store, &agent, &start)).await??;
    let (skills, preloaded, picked) = hooked(
        &owned.signals,
        skill_parts(&agent, &record.request.skills, parts.gate.is_some()),
    )
    .await??;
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
        definition_revision: agent.definition_revision().map(str::to_owned),
        tool_budget: Some(Box::new(stonetread_core::agent::ToolBudgetSnapshot::from(
            &agent,
        ))),
        key: record.agent.clone(),
        name: agent.name().to_owned(),
        model: stored_model(&model),
        params: agent.params().clone(),
        instructions,
        tools: Vec::new(),
        tool_members: BTreeMap::new(),
        tool_targets: BTreeMap::new(),
        tool_connections: BTreeMap::new(),
        skills,
        preloaded_skill_bodies: preloaded,
        picked_skill_bodies: picked,
        toolsets,
        context_policy: agent.context_policy().unwrap_or(&parts.policy).clone(),
        output_speed,
        max_steps: agent.max_steps(),
        read_messages_while_running: agent.read_messages_while_running(),
        client_tools: Vec::new(),
        background_agent: background_agent(&agent, owned, child).cloned(),
        subagents: subagents::snapshots(&agent, owned),
    };
    snapshot_tools(&agent, &mut snapshot);
    super::skill_access::verify_task_picks(&owned.store, record, &snapshot).await?;
    snapshot.client_tools = Box::pin(hooked(
        &owned.signals,
        continuation_tools(&owned.store, record, &mut snapshot, &agent),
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
        .prepare(RunPreparation {
            model: snapshot.model.clone(),
            agent_snapshot: snapshot.clone(),
            hidden_messages: hidden,
        })
        .await?;
    Ok(PreparedAgent {
        agent,
        snapshot,
        driver: crate::run_loop::Driver::Model(model, Arc::new(start)),
        table,
        boundary: prepared.input_through_seq,
    })
}

/// Snapshot specs, membership and targets together so an unselected skill candidate
/// leaves no traces in the run, even when a later worker has a different candidate pool.
fn snapshot_tools(agent: &Agent, snapshot: &mut AgentSnapshot) {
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
        snapshot.tools.push(tool.snapshot_spec());
        if let Some(member) = tool.member() {
            snapshot
                .tool_members
                .insert(name.to_owned(), member.clone());
        }
        if let Some(connection) = tool.connection() {
            snapshot
                .tool_connections
                .insert(name.to_owned(), connection.clone());
        }
        if let Some(target) = tool.target() {
            snapshot
                .tool_targets
                .insert(name.to_owned(), target.as_str().to_owned());
        }
    }
    if !agent.skills().is_empty() {
        // Reading the selected instructions or a packaged file does not
        // execute any tool the skill makes available for a later step.
        for read in skills::read_specs(agent.skills()) {
            snapshot.push_builtin_read(read);
        }
    }
    for set in &mut snapshot.toolsets {
        if agent.is_skill_candidate("", Some(&set.name)) {
            set.tools.retain(|tool| {
                let name = format!("{}__{}", set.name, tool.name());
                agent.is_default_member(&name)
                    || snapshot
                        .skills
                        .iter()
                        .any(|skill| owns_tool(skill, &name, Some(&set.name)))
            });
        }
    }
}

impl PreparedAgent {
    /// Team tools depend on the current role and depth, including after takeover.
    async fn bind_team_tools(
        &mut self,
        owned: &OwnedRun,
    ) -> Result<crate::run_loop::ApprovalContext, Exit> {
        if self.snapshot.background_agent.is_some() {
            self.table
                .add_team_tools(team::foreground_specs(&owned.record.scope), |name| {
                    format!("tool `{name}` is reserved for background work")
                })?;
        }
        if let Some(link) = &owned.record.request.team {
            let inner = owned.engine.upgrade().ok_or(Exit::Lost)?;
            let role = read(|| team::configuration(&inner, link, &owned.record)).await?;
            self.table.task_source = role.source;
            self.table.kinds.remove(subagents::DELEGATE);
            self.table
                .offered
                .retain(|tool| tool.name != subagents::DELEGATE);
            self.table.add_team_tools(
                team::specs(&self.snapshot, &role.policy, role.depth),
                |name| format!("the tool '{name}' is reserved for team tasks"),
            )?;
            return Ok(role.approval);
        }
        super::approval_context(owned).await
    }
}

impl ToolTable {
    fn add_team_tools(
        &mut self,
        specs: Vec<ToolSpec>,
        reserved: impl Fn(&str) -> String,
    ) -> Result<(), Exit> {
        for spec in specs {
            if self.kinds.contains_key(&spec.name) {
                return Err(conflict(reserved(&spec.name)));
            }
            self.kinds
                .insert(spec.name.clone(), CallKind::Team(spec.clone()));
            self.offered.push(spec);
        }
        Ok(())
    }
}
