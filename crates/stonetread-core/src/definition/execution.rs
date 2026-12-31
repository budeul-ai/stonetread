//! Add the actual implementations to the declared resources without listing tools.
use super::{AgentResources, ToolsetSelection};
use crate::{Agent, Tool, split_toolset_tool};
use std::collections::BTreeSet;

impl AgentResources {
    pub(crate) fn include_local(&mut self, tool: &Tool) {
        let name = tool.name();
        self.tools.insert(name.into());
        if let Some(connection) = tool.connection() {
            self.local_connections
                .insert(name.into(), connection.id().into());
        }
        if tool.requires_approval() {
            self.approval_required.insert(name.into());
        }
    }

    pub(crate) fn include_agent(&mut self, agent: &Agent) {
        for tool in agent.tools() {
            // A fixed agent may register a pool of restricted implementations.
            // Match snapshot_tools: only selected Skills expose those members.
            if !agent.is_skill_candidate(tool.name(), None)
                || agent
                    .skill_toolsets()
                    .iter()
                    .any(|s| s.tool_names().any(|name| name == tool.name()))
            {
                self.include_local(tool);
            }
        }
        self.background_agent = agent.background_agent().cloned();
        self.subagents
            .extend(agent.subagents().iter().map(|a| a.key.clone()));
        for set in agent.toolsets() {
            let name = set.name();
            if let Some(id) = set.account() {
                self.connections.insert(name.into(), id.into());
            }
            if set.requires_approval() {
                self.approval_required.insert(format!("{name}__*"));
            }
            let selected = set.selected_members().or_else(|| {
                let mut names = agent.skill_members(name)?.clone();
                for tool in agent.default_members() {
                    if let Some((prefix, member)) = split_toolset_tool(tool)
                        && prefix == name
                        && !agent.tools().iter().any(|t| t.name() == tool.as_str())
                    {
                        names.insert(member.into());
                    }
                }
                Some(names)
            });
            let entry = self.members.entry(name.into());
            if let Some(names) = selected {
                let allowed = entry.or_insert_with(|| ToolsetSelection::Selected(BTreeSet::new()));
                for member in names {
                    allowed.select(&member);
                    self.tools.insert(format!("{name}__{member}"));
                }
            } else {
                entry.or_insert(ToolsetSelection::All);
            }
        }
        for skill in agent.skills() {
            self.skills.insert(skill.name().into());
            if skill.is_preloaded() {
                self.preloaded_skills.insert(skill.name().into());
            }
            // A local name may also contain "__". Only a registered source can
            // supply a remote member. Layers may add a Skill before connection.
            for name in skill.tool_refs() {
                self.tools.insert(name.clone());
                if let Some((set, member)) = split_toolset_tool(name)
                    && !agent.tools().iter().any(|t| t.name() == name.as_str())
                    && agent.skill_members(set).is_some_and(|m| m.contains(member))
                    && let Some(selection) = self.members.get_mut(set)
                {
                    selection.select(member);
                }
            }
        }
    }
}
