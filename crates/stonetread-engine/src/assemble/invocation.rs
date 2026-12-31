//! Prepare only the single binding selected by the host. Never resolve a
//! model, load a skill, ask a context source, or list another account.
use super::{
    CallKind, build_table, check_snapshot, listings, prepare::PreparedAgent, resolve, setup_failed,
};
use crate::body::OwnedRun;
use crate::run_loop::{ApprovalContext, Driver, Exit, LoopParts, hooked, read};
use std::{collections::BTreeMap, sync::Arc};
use stonetread_core::{
    Agent, AgentSnapshot, Author, Compaction, ContextPolicy, RunPreparation, RunStart,
    SummaryPolicy, ToolInvocation, split_toolset_tool,
};

fn invalid() -> Exit {
    setup_failed("tool invocation binding is unavailable or changed".into())
}

pub(super) async fn prepare(
    parts: &LoopParts,
    owned: &OwnedRun,
    start: RunStart,
    input: ToolInvocation,
    kept: Option<AgentSnapshot>,
) -> Result<(PreparedAgent, ApprovalContext), Exit> {
    let record = &owned.record;
    input.validate().map_err(Exit::Failed)?;
    if record.scope.standalone_root() != Some(input.root_id())
        || record.requested_by.as_ref() != Some(input.requested_by())
        || record.agent != *input.agent()
        || record.request.team.is_some()
        || record.request.subagent_parent.is_some()
        || record.request.dispatch_id.is_some()
        || record.request.client_tools.is_some()
    {
        return Err(invalid());
    }
    let request = Arc::new(input);
    let start = start.with_tool_invocation(request.clone());
    let agent = hooked(&owned.signals, resolve(parts, &start, kept.as_ref())).await??;
    if agent.key() != request.agent()
        || request
            .expected_binding()
            .is_some_and(|v| agent.definition_revision() != Some(v))
        || agent.is_skill_candidate(request.tool(), None)
        || split_toolset_tool(request.tool())
            .is_some_and(|(set, _)| agent.is_skill_candidate(request.tool(), Some(set)))
        || !agent.is_default_member(request.tool())
            && agent.skill_toolsets().iter().any(|binding| {
                binding.tool_names().any(|t| t == request.tool())
                    || split_toolset_tool(request.tool())
                        .is_some_and(|(set, _)| binding.toolset_names().any(|name| name == set))
            })
    {
        return Err(invalid());
    }
    let (snapshot, boundary) = if let Some(snapshot) = kept {
        (snapshot, record.input_through_seq)
    } else {
        let snapshot = hooked(&owned.signals, snapshot(&agent, &request, &start, parts)).await??;
        check_snapshot(&snapshot)?;
        let prepared = owned
            .port
            .prepare(RunPreparation {
                model: snapshot.model.clone(),
                agent_snapshot: snapshot.clone(),
                hidden_messages: Vec::new(),
            })
            .await?;
        (snapshot, prepared.input_through_seq)
    };
    if snapshot.definition_revision.as_deref() != agent.definition_revision() {
        return Err(invalid());
    }
    if record.continues.is_some() {
        let root = stonetread_core::RunRef::threadless(request.root_id());
        let original = read(|| owned.store.run(&root))
            .await?
            .and_then(|r| r.agent_snapshot)
            .ok_or_else(invalid)?;
        if original.definition_revision != snapshot.definition_revision {
            return Err(invalid());
        }
    }
    let table = build_table(&agent, &snapshot, parts.gate.is_some(), false)?;
    // A missing or rebound implementation must not run a pending step left
    // by a worker. A continuation still goes through the normal gate recheck.
    if record.continues.is_none() {
        let matches = match table.kind_at(request.tool(), u64::MAX) {
            CallKind::Server(tool) => snapshot
                .tools
                .first()
                .is_some_and(|spec| tool.input_schema() == &spec.parameters),
            CallKind::Toolset { stale: false, .. } => true,
            _ => false,
        };
        if !matches {
            return Err(invalid());
        }
    }
    Ok((
        PreparedAgent {
            agent,
            snapshot,
            driver: Driver::Tool(request),
            table,
            boundary,
        },
        super::approval_context(owned).await?,
    ))
}

async fn snapshot(
    agent: &Agent,
    input: &ToolInvocation,
    start: &RunStart,
    parts: &LoopParts,
) -> Result<AgentSnapshot, Exit> {
    let mut snapshot = AgentSnapshot {
        key: agent.key().clone(),
        name: agent.name().to_owned(),
        definition_revision: agent.definition_revision().map(str::to_owned),
        tool_budget: Some(Box::new(stonetread_core::agent::ToolBudgetSnapshot::from(
            agent,
        ))),
        model: "host:tool".into(),
        params: stonetread_core::ModelParams::default(),
        instructions: Vec::new(),
        tools: Vec::new(),
        tool_members: BTreeMap::new(),
        tool_targets: BTreeMap::new(),
        tool_connections: BTreeMap::new(),
        skills: Vec::new(),
        preloaded_skill_bodies: Vec::new(),
        picked_skill_bodies: Vec::new(),
        toolsets: Vec::new(),
        client_tools: Vec::new(),
        context_policy: ContextPolicy::new()
            .compaction(Compaction::Off)
            .run_summary(SummaryPolicy::Off),
        output_speed: parts.speed,
        max_steps: 1,
        read_messages_while_running: false,
        subagents: Vec::new(),
        background_agent: None,
    };
    let name = input.tool();
    // A local ToolGroup member can use the same separator as a Toolset.
    let local = agent.tools().iter().find(|tool| tool.name() == name);
    let member = split_toolset_tool(name);
    if let Some((set, _)) = member
        && local.is_some()
        && agent.toolsets().iter().any(|t| t.name() == set)
    {
        // An ambiguous host selection must not fall back to either implementation.
        return Err(invalid());
    }
    if let Some((set, bare)) = member.filter(|_| local.is_none()) {
        let target = agent
            .toolsets()
            .iter()
            .find(|t| t.name() == set)
            .ok_or_else(invalid)?;
        if target.account() != input.account()
            || target.target() != input.expected_target()
            || target.account_owner().map(Author::id) != input.account_owner().map(Author::id)
        {
            return Err(invalid());
        }
        let mut found = listings(agent, start).await?;
        let [listing] = found.as_mut_slice() else {
            return Err(invalid());
        };
        listing.tools.retain(|tool| tool.name() == bare);
        if listing.stale
            || listing.unavailable
            || listing.tools.len() != 1
            || listing.account.as_deref() != input.account()
            || listing.target.as_ref() != input.expected_target()
            || listing.owner_id.as_deref() != input.account_owner().map(Author::id)
        {
            return Err(invalid());
        }
        snapshot.toolsets = found;
    } else {
        let tool = local.ok_or_else(invalid)?;
        if tool.ask_user_wait().is_some()
            || tool.target() != input.expected_target()
            || tool.connection() != input.connection().as_ref()
        {
            return Err(invalid());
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
    Ok(snapshot)
}
