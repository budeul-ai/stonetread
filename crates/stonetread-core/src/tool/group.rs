//! Local tool registration. Only the public member metadata crosses process boundaries.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::{RESERVED_TOOL_NAMES, Tool, ToolTarget};
use crate::error::{Error, Result};
use crate::limits::check_tool_name;

/// The provider-facing part of a local group's member. The key of the entry in
/// [`AgentSnapshot::tool_members`](crate::AgentSnapshot::tool_members) is the stable flat name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolMember {
    /// The public group name.
    pub namespace: String,
    /// The group's shared description. It must be safe to show with any subset of members.
    pub description: String,
    /// The bare name in this namespace.
    pub name: String,
    /// Eligible for lazy loading when the provider and its configuration allow it.
    pub deferred: bool,
}

#[derive(Clone)]
pub(super) struct Membership {
    // Distinguish different service instances even if their public metadata is identical.
    // Holds no closures or other members, so taking a subset drops the omitted tools.
    group: Arc<()>,
    member: ToolMember,
}

impl Tool {
    /// The local group membership, if any. A double underscore in a name doesn't imply one.
    #[must_use]
    pub fn member(&self) -> Option<&ToolMember> {
        self.inner.membership.as_ref().map(|link| &link.member)
    }
}

/// Local server tools that share a namespace. `#[toolset]` produces a group from an
/// implementation block. A remote server remains a [`Toolset`](crate::Toolset).
#[derive(Debug, Clone)]
pub struct ToolGroup {
    namespace: String,
    description: String,
    tools: Vec<Tool>,
    approval: Option<crate::Approval>,
    preserve_names: bool,
    deferred: HashSet<String>,
}

impl ToolGroup {
    #[must_use]
    pub fn namespace(&self) -> &str {
        &self.namespace
    }

    /// Give the local functions in declaration order, each with its bare name. The agent
    /// validates final names and uniqueness after all tools have been registered.
    #[must_use]
    pub fn new(namespace: &str, description: &str, tools: Vec<Tool>) -> Self {
        Self {
            namespace: namespace.to_owned(),
            description: description.to_owned(),
            tools,
            approval: None,
            preserve_names: false,
            deferred: HashSet::new(),
        }
    }

    /// Default for members without an explicit open, gate or approval.
    #[must_use]
    pub fn approval(mut self, policy: crate::Approval) -> Self {
        self.approval = Some(policy);
        self
    }

    /// Keep existing flat names when migrating tools referenced by skills or instructions.
    #[must_use]
    pub fn preserve_names(mut self) -> Self {
        self.preserve_names = true;
        self
    }

    /// Bind every member to the same verified connection.
    #[must_use]
    pub fn with_connection(mut self, connection: crate::ToolConnection) -> Self {
        let connections = std::iter::repeat_n(connection, self.tools.len());
        for (tool, connection) in self.tools.iter_mut().zip(connections) {
            tool.bind_connection(connection);
        }
        self
    }

    /// Bind every member to this target. A member already bound elsewhere will be
    /// rejected when the agent is built, just as for [`Tool::with_target`].
    #[must_use]
    pub fn with_target(mut self, target: ToolTarget) -> Self {
        let targets = std::iter::repeat_n(target, self.tools.len());
        for (tool, target) in self.tools.iter_mut().zip(targets) {
            tool.bind_target(target);
        }
        self
    }

    /// Mark bare member names as candidates for lazy loading. Unknown names and duplicates
    /// are rejected, including repeated entries across calls. This does not enable search.
    pub fn defer(mut self, names: impl IntoIterator<Item = impl AsRef<str>>) -> Result<Self> {
        for name in names {
            let name = name.as_ref();
            if !self.tools.iter().any(|tool| tool.name() == name) {
                return Err(Error::invalid_argument(format!(
                    "group `{}` has no member `{name}`",
                    self.namespace
                )));
            }
            if !self.deferred.insert(name.to_owned()) {
                return Err(Error::invalid_argument(format!(
                    "group `{}` defers member `{name}` twice",
                    self.namespace
                )));
            }
        }
        Ok(self)
    }

    /// Convert to ordinary server tools. Membership survives `.tools(..)` and `.skill_only(..)`
    /// even if only some members are registered. Unregistered members are never offered.
    #[must_use]
    pub fn into_tools(mut self) -> Vec<Tool> {
        let group = Arc::new(());
        for tool in &mut self.tools {
            if !tool.has_gate()
                && !tool.inner.explicit_open
                && let Some(policy) = &self.approval
            {
                tool.set_approval(policy.clone(), true);
            }
            let inner = Arc::make_mut(&mut tool.inner);
            let member = ToolMember {
                namespace: self.namespace.clone(),
                description: self.description.clone(),
                name: inner.name.clone(),
                deferred: self.deferred.contains(&inner.name),
            };
            if !self.preserve_names {
                inner.name = format!("{}__{}", self.namespace, member.name);
            }
            inner.membership = Some(Box::new(Membership {
                group: group.clone(),
                member,
            }));
        }
        self.tools
    }

    pub(crate) fn validate(tools: &[Tool]) -> Result<()> {
        let mut groups = HashMap::new();
        for link in tools
            .iter()
            .filter_map(|tool| tool.inner.membership.as_deref())
        {
            let member = &link.member;
            for name in [&member.namespace, &member.name] {
                check_tool_name(name)?;
                if RESERVED_TOOL_NAMES.contains(&name.as_str()) {
                    return Err(Error::invalid_argument(format!(
                        "`{name}` is reserved for skills"
                    )));
                }
            }
            let namespace = &member.namespace;
            if member.description.trim().is_empty() {
                return Err(Error::invalid_argument(format!(
                    "group `{namespace}` needs a description"
                )));
            }
            if let Some(existing) = groups.insert(namespace.as_str(), &link.group)
                && !Arc::ptr_eq(existing, &link.group)
            {
                return Err(Error::invalid_argument(format!(
                    "two local groups named `{namespace}`"
                )));
            }
        }
        if let Some(tool) = tools
            .iter()
            .find(|tool| tool.member().is_none() && groups.contains_key(tool.name()))
        {
            return Err(Error::invalid_argument(format!(
                "group `{}` has the name of another tool",
                tool.name()
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Agent;

    #[test]
    fn the_question_builtin_cannot_be_rebound_as_a_local_method() {
        use crate::IntoTool as _;
        let ask = crate::tools::ask_user().into_tool();
        let group = ToolGroup::new("ops", "Operations", vec![ask.clone()]);
        assert!(
            Agent::builder("a")
                .model("m")
                .tool_group(group)
                .build()
                .is_err()
        );
        let bound = ask.with_target(ToolTarget::new("ops", "demo").unwrap());
        assert!(Agent::builder("a").model("m").tool(bound).build().is_err());
    }

    fn function(name: &str) -> Tool {
        Tool::builder(name).function(|_, _| async { Ok("done") })
    }

    fn tools(namespace: &str, member: &str) -> ToolGroup {
        ToolGroup::new(namespace, "Shared description", vec![function(member)])
    }

    #[test]
    fn into_tools_preserves_selected_members_without_guessing_from_separators() -> Result<()> {
        let group = ToolGroup::new(
            "issues",
            "Manage issues",
            vec![function("list"), function("close")],
        )
        .defer(["close"])?;
        let builder = Agent::builder("assistant").model("model");
        let direct = builder.clone().tool_group(group.clone()).build()?;
        let expanded = builder.clone().tools(group.clone().into_tools()).build()?;
        for agent in [&direct, &expanded] {
            let [list, close] = agent.tools() else {
                panic!("expected both members")
            };
            assert_eq!(list.name(), "issues__list");
            assert_eq!(close.name(), "issues__close");
            assert!(!list.member().expect("group").deferred);
            let member = close.member().expect("group");
            assert_eq!(member.namespace, "issues");
            assert_eq!(member.description, "Manage issues");
            assert_eq!(member.name, "close");
            assert!(member.deferred);
        }
        let partial = builder
            .tools(group.into_tools().into_iter().take(1))
            .tool(function("issues__close"))
            .build()?;
        assert!(partial.tools()[1].member().is_none());
        Ok(())
    }

    #[test]
    fn bare_names_and_final_names_are_validated_independently() -> Result<()> {
        let builder = Agent::builder("assistant").model("model");
        let group = tools("gh", "search");
        builder
            .clone()
            .tool_group(tools("gh", &"x".repeat(60)))
            .build()?;
        for invalid in [
            tools("gh", &"x".repeat(61)),
            tools("gh", "2bad"),
            tools("gh", "read_skill"),
            tools("read_skill_file", "ok"),
            tools("bad.group", "ok").preserve_names(),
            ToolGroup::new("gh", " ", vec![function("ok")]),
        ] {
            assert!(builder.clone().tool_group(invalid).build().is_err());
        }
        assert!(group.clone().defer(["gh__search"]).is_err());
        assert!(group.clone().defer(["missing"]).is_err());
        assert!(group.defer(["search"])?.defer(["search"]).is_err());
        Ok(())
    }

    #[test]
    fn preserving_flat_names_keeps_deferral_and_checks_legacy_collisions() -> Result<()> {
        let group = tools("gh", "search").defer(["search"])?.preserve_names();
        let builder = Agent::builder("assistant").model("model");
        let agent = builder.clone().tool_group(group.clone()).build()?;
        let tool = &agent.tools()[0];
        assert_eq!(tool.name(), "search");
        assert!(tool.member().expect("group").deferred);
        assert!(
            builder
                .clone()
                .tool(function("search"))
                .tool_group(group.clone())
                .build()
                .is_err()
        );
        assert!(
            builder
                .tool_group(group)
                .tool_group(tools("gitlab", "search").preserve_names())
                .build()
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn a_service_target_cannot_be_relabelled_or_reset_by_regrouping() -> Result<()> {
        let a = ToolTarget::new("shop", "a")?;
        let b = ToolTarget::new("shop", "b")?;
        let builder = Agent::builder("assistant").model("model");
        let bound = function("refund").with_target(a.clone());
        let group = tools("ops", "refund").with_target(a.clone());
        let conflict = bound.clone().with_target(b.clone()).with_target(a.clone());
        assert_eq!(conflict.target(), Some(&a));
        let wrapped = ToolGroup::new("outer", "Outer tools", group.clone().into_tools())
            .with_target(b.clone())
            .preserve_names();
        for invalid in [
            builder.clone().tool(conflict.clone()),
            builder
                .clone()
                .tool_group(group.clone().with_target(b).with_target(a.clone())),
            builder.clone().tools(wrapped.into_tools()),
            builder.clone().tool(conflict).skill_only("refund"),
        ] {
            let error = invalid.build().expect_err("conflicting targets");
            assert!(error.message().contains("conflicting execution targets"));
        }
        builder.clone().tool(bound.with_target(a.clone())).build()?;
        builder.tool_group(group.with_target(a)).build()?;
        Ok(())
    }

    #[test]
    fn identical_namespace_strings_do_not_merge_independent_service_instances() {
        let builder = Agent::builder("assistant")
            .model("model")
            .tool_group(tools("gh", "search"));
        for invalid in [
            builder.clone().tools(tools("gh", "close").into_tools()),
            builder.clone().tool(function("gh__search")),
            builder.clone().tool(function("gh")),
            builder
                .clone()
                .tool_group(tools("gh", "search").preserve_names()),
        ] {
            assert!(invalid.build().is_err());
        }
        assert!(
            builder
                .tool_group(tools("gitlab", "search"))
                .build()
                .is_ok()
        );
    }
}
