//! Effect declarations belong to the private run snapshot. Keep client and
//! model schemas, remote listings and existing public snapshot literals intact.
use super::{AgentSnapshot, ToolSpec, ToolsetSnapshot, ToolsetTool, split_toolset_tool};
use crate::{RunsOn, ToolEffect};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

impl AgentSnapshot {
    /// Register a read implemented by the runtime itself. Only call this
    /// while building a new private snapshot, never when restoring one or
    /// importing a client or remote tool specification.
    #[doc(hidden)]
    pub fn push_builtin_read(&mut self, mut spec: ToolSpec) {
        spec.host_effect = ToolEffect::ReadOnly;
        self.tools.push(spec);
    }

    /// Resolve a recorded name and execution location against the original
    /// run. The toolset name is returned only for a matching listed member.
    /// Client tools and undeclared effects are always unknown.
    #[must_use]
    pub fn tool_declaration(&self, name: &str, runs_on: RunsOn) -> (ToolEffect, Option<&str>) {
        match runs_on {
            RunsOn::Server => {
                let effect = self
                    .tools
                    .iter()
                    .find(|t| t.name == name)
                    .map_or(ToolEffect::Unknown, |t| t.host_effect);
                (effect, None)
            }
            RunsOn::Toolset => split_toolset_tool(name)
                .and_then(|(set, bare)| {
                    let listing = self
                        .toolsets
                        .iter()
                        .find(|s| s.name == set && !s.unavailable)?;
                    let tool = listing.tools.iter().find(|t| t.name() == bare)?;
                    Some((tool.declared_effect(), Some(listing.name.as_str())))
                })
                .unwrap_or_default(),
            RunsOn::Client => (ToolEffect::Unknown, None),
        }
    }
}

impl ToolsetSnapshot {
    /// Pin the host's decision independently of later resolver changes.
    #[doc(hidden)]
    pub fn forbid_unknown_retry(&mut self) {
        for member in &mut self.tools {
            member.no_retry = true;
        }
    }

    /// Bind a host's member restrictions to this run, never the server listing.
    #[doc(hidden)]
    pub fn pin_retry_policy(&mut self, toolset: &dyn crate::Toolset) {
        for member in &mut self.tools {
            member.no_retry |= !toolset.allows_unknown_retry_for(member.name());
        }
    }

    /// Whether this snapshot forbids replay of this member after an unknown result.
    #[doc(hidden)]
    #[must_use]
    pub fn forbids_unknown_retry(&self, name: &str) -> bool {
        self.tools
            .iter()
            .any(|t| t.name() == name && (t.no_retry || t.observe_only))
    }

    /// Both policies must be present on a current host listing.
    #[doc(hidden)]
    #[must_use]
    pub fn observes_unknown(&self, name: &str) -> bool {
        !self.stale
            && !self.unavailable
            && self
                .tools
                .iter()
                .any(|t| t.name() == name && t.no_retry && t.observe_only)
    }
}

pub(super) trait Member {
    fn effect(&self) -> ToolEffect;
    fn no_retry(&self) -> bool {
        false
    }
    fn observe_only(&self) -> bool {
        false
    }
    fn restore(self, effect: ToolEffect, no_retry: bool, observe_only: bool) -> Self;
}

impl Member for ToolSpec {
    fn effect(&self) -> ToolEffect {
        self.host_effect
    }
    fn restore(mut self, effect: ToolEffect, _no_retry: bool, _observe_only: bool) -> Self {
        self.host_effect = effect;
        self
    }
}

impl Member for ToolsetTool {
    fn effect(&self) -> ToolEffect {
        self.declared_effect()
    }
    fn no_retry(&self) -> bool {
        self.no_retry
    }
    fn observe_only(&self) -> bool {
        self.observe_only
    }
    fn restore(mut self, effect: ToolEffect, no_retry: bool, observe_only: bool) -> Self {
        self.no_retry = no_retry;
        self.observe_only = observe_only;
        ToolsetTool::effect(self, effect)
    }
}

#[derive(Serialize, Deserialize)]
struct Entry<T> {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effect: Option<ToolEffect>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    no_retry: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    observe_only: bool,
    #[serde(flatten)]
    tool: T,
}

pub(super) fn serialize<T: Member + Serialize, S: Serializer>(
    items: &[T],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(items.iter().map(|tool| {
        let effect = tool.effect();
        Entry {
            effect: (effect != ToolEffect::Unknown).then_some(effect),
            no_retry: tool.no_retry(),
            observe_only: tool.observe_only(),
            tool,
        }
    }))
}

pub(super) fn deserialize<'de, T: Member + Deserialize<'de>, D: Deserializer<'de>>(
    de: D,
) -> Result<Vec<T>, D::Error> {
    Ok(Vec::<Entry<T>>::deserialize(de)?
        .into_iter()
        .map(|entry| {
            entry.tool.restore(
                entry.effect.unwrap_or_default(),
                entry.no_retry,
                entry.observe_only,
            )
        })
        .collect())
}
