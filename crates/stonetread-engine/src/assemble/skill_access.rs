//! The policy and content that authorize a skill are pinned independently of
//! the shared `read_skill` tool. A worker may only reattach that exact exposure.

use std::collections::HashMap;
use stonetread_core::{
    Agent, AgentSnapshot, MessageQuery, Role, RunRecord, RunRef, Skill, SkillSnapshot,
    SkillToolset, ToolCallQuery, ToolCallStatus, ToolsetSnapshot,
};

use super::{ToolTable, bind_toolset, initial_activations, setup_failed};
use crate::run_loop::{Exit, read};
use crate::skills;

pub(super) fn snapshot_skill(
    agent: &Agent,
    skill: &Skill,
    runtime_gate: bool,
) -> Result<SkillSnapshot, Exit> {
    let binding = agent
        .skill_toolsets()
        .iter()
        .find(|b| b.skill().name() == skill.name());
    Ok(SkillSnapshot {
        name: skill.name().to_owned(),
        description: skill.description().to_owned(),
        fingerprint: skill.fingerprint().map(str::to_owned),
        lazy: skill.fingerprint().is_none(),
        approval_fingerprint: skill.approval_fingerprint().map_err(Exit::Failed)?,
        revision: skill.revision_id().map(str::to_owned),
        runtime_gate,
        preloaded: skill.is_preloaded(),
        tools: binding
            .into_iter()
            .flat_map(SkillToolset::tool_names)
            .filter(|name| !agent.is_default_member(name))
            .map(str::to_owned)
            .collect(),
        toolsets: binding
            .into_iter()
            .flat_map(SkillToolset::toolset_names)
            .map(str::to_owned)
            .collect(),
        inherited_from: None,
        active_from: None,
    })
}

fn same_declaration(now: &SkillSnapshot, prior: &SkillSnapshot) -> bool {
    now.description == prior.description
        && now.approval_fingerprint == prior.approval_fingerprint
        && now.runtime_gate == prior.runtime_gate
        && now.revision == prior.revision
        && now.lazy == prior.lazy
        && now.preloaded == prior.preloaded
        && now.tools.len() == prior.tools.len()
        && now.tools.iter().all(|name| prior.tools.contains(name))
        && now.toolsets.len() == prior.toolsets.len()
        && now
            .toolsets
            .iter()
            .all(|name| prior.toolsets.contains(name))
}

impl ToolTable {
    /// The table has already checked the local member, execution target and
    /// schema, and each remote account, owner and policy against the pinned listing.
    fn still_bound(&self, prior: &SkillSnapshot) -> bool {
        prior
            .tools
            .iter()
            .all(|name| self.has_binding(name, &prior.name))
            && prior.toolsets.iter().all(|name| {
                self.listings.get(name).is_some_and(|set| {
                    bind_toolset(set, self.toolsets.get(name)).is_ok()
                        && set.tools.iter().all(|tool| {
                            self.has_binding(&format!("{name}__{}", tool.name()), &prior.name)
                        })
                })
            })
    }

    fn disable_skill(&mut self, name: &str) {
        self.blocked_skills.insert(name.to_owned());
        self.active_from.remove(name);
        for owners in self.required_skills.values_mut() {
            owners.remove(name);
        }
    }
}

/// A lazy source can change even when a takeover resolves the same skill name.
/// Never invoke the loader for a skill awaiting its first approval.
pub(super) async fn restore_bound_skills(
    store: &crate::body::StoreReads,
    run: &RunRecord,
    snapshot: &mut AgentSnapshot,
    agent: &Agent,
    table: &mut ToolTable,
) -> Result<(), Exit> {
    restore_activations(store, &run.run_ref(), &mut snapshot.skills).await?;
    table.active_from = initial_activations(&snapshot.skills);
    let picks = task_picks(run);
    if !picks.is_empty() && snapshot.definition_revision.as_deref() != agent.definition_revision() {
        return Err(selection_changed());
    }
    for prior in &mut snapshot.skills {
        let Some(source) = agent.skills().iter().find(|s| s.name() == prior.name) else {
            table.disable_skill(&prior.name);
            continue;
        };
        let now = snapshot_skill(agent, source, table.app_gate)?;
        let picked = picks.contains(&prior.name);
        if (picked || prior.guarded() || now.guarded())
            && (!same_declaration(&now, prior)
                || (!now.lazy && prior.fingerprint != now.fingerprint)
                || !table.still_bound(prior))
        {
            table.disable_skill(&prior.name);
            continue;
        }
        if !now.lazy
            || (!picked && !prior.guarded() && prior.tools.is_empty() && prior.toolsets.is_empty())
        {
            continue;
        }
        if prior.active_from.is_none() {
            continue;
        }
        if prior.fingerprint.is_none()
            || source.load().await.ok().map(|read| read.fingerprint) != prior.fingerprint
        {
            table.disable_skill(&prior.name);
        }
    }
    if picks.iter().any(|name| table.blocked_skills.contains(name)) {
        return Err(selection_changed());
    }
    Ok(())
}

fn task_picks(run: &RunRecord) -> &[String] {
    if run.request.team.is_some() {
        &run.request.skills
    } else {
        &[]
    }
}

fn selection_changed() -> Exit {
    setup_failed("the task's selected skill or its bindings changed".into())
}

/// An explicit pick belongs to the whole root task, including approval
/// continuations and fresh turns after a steer. Compare against its first
/// snapshot rather than authorizing a new body by name alone.
pub(super) async fn verify_task_picks(
    store: &crate::body::StoreReads,
    run: &RunRecord,
    snapshot: &AgentSnapshot,
) -> Result<(), Exit> {
    let picks = task_picks(run);
    if picks.is_empty() {
        return Ok(());
    }
    let root = run.scope.standalone_root().ok_or_else(selection_changed)?;
    if root == &run.run_id {
        return Ok(());
    }
    let first = RunRef::threadless(root);
    let initial = read(|| store.run(&first))
        .await?
        .filter(|r| r.request.team == run.request.team && r.request.skills == run.request.skills)
        .and_then(|r| r.agent_snapshot)
        .ok_or_else(selection_changed)?;
    if initial.definition_revision != snapshot.definition_revision
        || !picks.iter().all(|name| {
            let current = snapshot.skills.iter().find(|s| &s.name == name);
            let original = initial.skills.iter().find(|s| &s.name == name);
            current.zip(original).is_some_and(|(now, prior)| {
                now.fingerprint.is_some()
                    && now.fingerprint == prior.fingerprint
                    && same_exposure(now, snapshot, prior, &initial)
            })
        })
    {
        return Err(selection_changed());
    }
    Ok(())
}

fn same_toolset(now: &ToolsetSnapshot, old: &ToolsetSnapshot) -> bool {
    now.account == old.account
        && now.owner_id == old.owner_id
        && now.target == old.target
        && now.policy_fingerprint == old.policy_fingerprint
        && now.unavailable == old.unavailable
        && now.stale == old.stale
}

/// The complete bound capability set must match across a continuation. Listing order
/// and a server's opaque listing revision do not affect the set the model can call.
pub(crate) fn same_exposure(
    current: &SkillSnapshot,
    snapshot: &AgentSnapshot,
    prior: &SkillSnapshot,
    parent: &AgentSnapshot,
) -> bool {
    let sets = &snapshot.toolsets;
    same_declaration(current, prior)
        && current.tools.iter().all(|name| {
            if let Some(tool) = snapshot.tools.iter().find(|tool| &tool.name == name) {
                return snapshot.tool_targets.get(name) == parent.tool_targets.get(name)
                    && snapshot.tool_connections.get(name) == parent.tool_connections.get(name)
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
                    same_toolset(now, old)
                        && now.tools.iter().find(|t| t.name() == member)
                            == old.tools.iter().find(|t| t.name() == member)
                })
        })
        && current.toolsets.iter().all(|name| {
            let Some(now) = sets.iter().find(|set| &set.name == name) else {
                return false;
            };
            parent
                .toolsets
                .iter()
                .find(|set| &set.name == name)
                .is_some_and(|old| {
                    same_toolset(now, old)
                        && now.tools.len() == old.tools.len()
                        && now.tools.iter().all(|tool| old.tools.contains(tool))
                })
        })
}

/// Mutate only the in-memory copy. A carried call belongs to the run that
/// asked, but the read belongs to the run that actually wrote its result.
/// Correlate both rows by ID and result sequence, never by model-visible text.
pub(super) async fn restore_activations(
    store: &crate::body::StoreReads,
    run: &RunRef,
    skills: &mut [SkillSnapshot],
) -> Result<(), Exit> {
    // A result can be 1 MiB. Page through one run and reuse each row's
    // pre-truncation fingerprint, including for lazy skills without bindings.
    const PAGE: u32 = 32;
    if !skills.iter().any(|s| {
        s.active_from.is_none() && (s.guarded() || !s.tools.is_empty() || !s.toolsets.is_empty())
    }) {
        return Ok(());
    }
    let mut messages = MessageQuery::new(&run.scope)
        .run(&run.run_id)
        .roles([Role::Tool])
        .limit(PAGE);
    loop {
        let page = read(|| store.messages(&messages)).await?;
        let entries: HashMap<_, _> = page
            .iter()
            .filter_map(|row| Some((row.message.tool_call_id.clone()?, row)))
            .collect();
        if !entries.is_empty() {
            let query = ToolCallQuery::new(&run.scope)
                .ids(entries.keys().cloned())
                .statuses([ToolCallStatus::Succeeded]);
            for call in read(|| store.tool_calls(&query)).await? {
                if call.name == skills::READ_SKILL
                    && let Some(row) = entries.get(&call.tool_call_id)
                    && call.result_seq == Some(row.seq)
                    && let Ok(args) = serde_json::from_str::<serde_json::Value>(&call.arguments)
                    && let Some(name) = args["name"].as_str()
                    && let Some(skill) = skills.iter_mut().find(|s| s.name == name)
                    && skill.active_from.is_none_or(|seq| row.seq < seq)
                {
                    skill.active_from = Some(row.seq);
                    if skill.lazy {
                        skill.fingerprint = row
                            .message
                            .metadata
                            .get(skills::FINGERPRINT_METADATA)
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_owned);
                    }
                }
            }
        }
        if let Some(last) = page.last()
            && page.len() == PAGE as usize
        {
            messages.after_seq = last.seq;
        } else {
            return Ok(());
        }
    }
}
