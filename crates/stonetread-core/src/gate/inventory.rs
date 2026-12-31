//! The declared permission inventory. It never calls a gate or discovers a remote list.
use std::time::Duration;

use crate::toolset::policy::Rule;
use crate::{Agent, Approval, Remember, Tool};

/// How a tool is configured before the runtime's application gate runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum PermissionMode {
    Open,
    Approval,
    Deny,
    Custom,
    Undeclared,
}

/// Where the public name came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PermissionSource {
    Tool,
    Group(String),
    Toolset(String),
    Skill,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionInfo {
    /// Model-facing name or the toolset's default (`prefix__*`).
    pub name: String,
    pub source: PermissionSource,
    pub mode: PermissionMode,
    /// For a custom gate, this is conditional on the gate returning open.
    pub remember: Option<RememberInfo>,
    /// A local member that uses its group's default.
    pub inherited: bool,
    /// Only on a toolset default, after exact names and before the fallback.
    pub trust_read_only_hint: bool,
}

/// A declaration with a resolved public name, not evidence of a live grant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RememberInfo {
    /// A literal, a key template, or the public name used by a by-name declaration.
    pub key: String,
    pub upto: Remember,
    pub any_requester: bool,
    pub expires_in: Option<Duration>,
    by_name: bool,
}

impl RememberInfo {
    /// A possible association only. Different tools can intentionally share a key.
    #[must_use]
    pub fn matches_key(&self, key: &str) -> bool {
        if crate::check_grant_key(key).is_err() {
            return false;
        }
        if self.by_name {
            return self.key.strip_suffix("__*").map_or_else(
                || self.key == key,
                |prefix| {
                    crate::limits::is_model_tool_name(key)
                        && crate::split_toolset_tool(key).is_some_and(|(name, _)| name == prefix)
                },
            );
        }
        super::approval::matches_key(&self.key, key)
    }
}

impl PermissionInfo {
    pub(crate) fn new(
        name: String,
        source: PermissionSource,
        mode: PermissionMode,
        approval: Option<&Approval>,
    ) -> Self {
        Self {
            remember: approval.and_then(|value| value.remember_info(&name)),
            name,
            source,
            mode,
            inherited: false,
            trust_read_only_hint: false,
        }
    }
}

impl Approval {
    pub(crate) fn remember_info(&self, name: &str) -> Option<RememberInfo> {
        let offer = self.remember_policy()?;
        Some(RememberInfo {
            key: offer.key.clone().unwrap_or_else(|| name.to_owned()),
            by_name: offer.by_name,
            upto: offer.upto,
            any_requester: offer.any_requester,
            expires_in: offer.expires_in,
        })
    }
}

impl Agent {
    /// Inspect declarations without evaluating dynamic policies or checking access.
    #[must_use]
    pub fn permissions(&self) -> Vec<PermissionInfo> {
        let mut entries: Vec<_> = self
            .tools()
            .iter()
            .filter_map(Tool::permission_info)
            .collect();
        for set in self.toolsets() {
            let entry = |name: &str, mode, approval: Option<&Approval>| {
                PermissionInfo::new(
                    format!("{}__{name}", set.name()),
                    PermissionSource::Toolset(set.name().to_owned()),
                    mode,
                    approval,
                )
            };
            let Some(policy) = set.declared_policy() else {
                entries.push(entry("*", PermissionMode::Custom, None));
                continue;
            };
            // A definition can tighten an open toolset rule after policy evaluation.
            // Keep explicit denials and the original offers of existing approvals.
            let requires_approval = set.requires_approval();
            let rule_info = |name: &str, rule: Rule<'_>| match rule {
                Rule::Open if requires_approval => entry(name, PermissionMode::Approval, None),
                Rule::Open => entry(name, PermissionMode::Open, None),
                Rule::Deny(_) => entry(name, PermissionMode::Deny, None),
                Rule::Ask(approval) => entry(name, PermissionMode::Approval, approval),
            };
            entries.extend(policy.named().map(|(name, rule)| rule_info(name, rule)));
            let mut fallback = rule_info("*", policy.fallback());
            fallback.trust_read_only_hint = policy.trusts_hint();
            entries.push(fallback);
        }
        for skill in self.skills() {
            let approval = skill.read_approval();
            let mut entry = PermissionInfo::new(
                skill.name().to_owned(),
                PermissionSource::Skill,
                if approval.is_some() {
                    PermissionMode::Approval
                } else {
                    PermissionMode::Open
                },
                None,
            );
            entry.remember = approval
                .and_then(|ask| ask.remember)
                .map(|offer| RememberInfo {
                    key: offer.key,
                    upto: offer.upto,
                    any_requester: offer.any_requester,
                    expires_in: offer.expires_in,
                    by_name: false,
                });
            entries.push(entry);
        }
        entries
    }
}
