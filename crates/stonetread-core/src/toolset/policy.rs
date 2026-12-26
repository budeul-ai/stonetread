//! Explicit names take precedence over trusted hints and the default.
//! The same validated data drives evaluation, inventory and takeover checks.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{ToolsetTool, run_question};
use crate::{Approval, Error, PermissionDecision, Result, limits};

/// Serializable rules for remote tools. Names do not include the toolset prefix.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolsetPolicy {
    #[serde(default, rename = "default")]
    fallback: Fallback,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    open: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    approval: Vec<Approvals>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    deny: Vec<Denials>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    trust_read_only_hint: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Fallback {
    #[default]
    Ask,
    AskWith(Approval),
    Closed(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Approvals {
    tools: Vec<String>,
    #[serde(flatten)]
    approval: Approval,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Denials {
    tools: Vec<String>,
    reason: String,
}

#[derive(Clone, Copy, Serialize)]
pub(crate) enum Rule<'a> {
    Open,
    Ask(Option<&'a Approval>),
    Deny(&'a str),
}

impl ToolsetPolicy {
    /// Ask for every unlisted tool, without offering a grant.
    #[must_use]
    pub const fn ask() -> Self {
        Self {
            fallback: Fallback::Ask,
            open: Vec::new(),
            approval: Vec::new(),
            deny: Vec::new(),
            trust_read_only_hint: false,
        }
    }

    /// Ask for unlisted tools with this approval policy.
    #[must_use]
    pub fn ask_with(approval: Approval) -> Self {
        Self {
            fallback: Fallback::AskWith(approval),
            ..Self::ask()
        }
    }

    /// Refuse tools that match neither a name nor a trusted hint.
    #[must_use]
    pub fn closed(reason: impl Into<String>) -> Self {
        Self {
            fallback: Fallback::Closed(reason.into()),
            ..Self::ask()
        }
    }

    #[must_use]
    pub fn open(mut self, names: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.open.extend(names.into_iter().map(Into::into));
        self
    }

    #[must_use]
    pub fn approval(
        mut self,
        names: impl IntoIterator<Item = impl Into<String>>,
        approval: Approval,
    ) -> Self {
        self.approval.push(Approvals {
            tools: names.into_iter().map(Into::into).collect(),
            approval,
        });
        self
    }

    #[must_use]
    pub fn deny(
        mut self,
        names: impl IntoIterator<Item = impl Into<String>>,
        reason: impl Into<String>,
    ) -> Self {
        self.deny.push(Denials {
            tools: names.into_iter().map(Into::into).collect(),
            reason: reason.into(),
        });
        self
    }

    /// Opt in only for a trusted server. Never rely on a stale listing's hints.
    #[must_use]
    pub fn trust_read_only_hint(mut self) -> Self {
        self.trust_read_only_hint = true;
        self
    }

    pub(crate) fn named(&self) -> impl Iterator<Item = (&str, Rule<'_>)> {
        self.open
            .iter()
            .map(|name| (name.as_str(), Rule::Open))
            .chain(self.approval.iter().flat_map(|entry| {
                entry
                    .tools
                    .iter()
                    .map(|name| (name.as_str(), Rule::Ask(Some(&entry.approval))))
            }))
            .chain(self.deny.iter().flat_map(|entry| {
                entry
                    .tools
                    .iter()
                    .map(|name| (name.as_str(), Rule::Deny(&entry.reason)))
            }))
    }

    pub(crate) fn trusts_hint(&self) -> bool {
        self.trust_read_only_hint
    }

    pub(crate) fn fallback(&self) -> Rule<'_> {
        match &self.fallback {
            Fallback::Ask => Rule::Ask(None),
            Fallback::AskWith(a) => Rule::Ask(Some(a)),
            Fallback::Closed(reason) => Rule::Deny(reason),
        }
    }

    /// Check declarations before asking the server for a listing.
    pub fn validate(&self, prefix: &str, tools: Option<&[String]>) -> Result<()> {
        if let Fallback::AskWith(policy) = &self.fallback {
            policy.validate()?;
        }
        for entry in &self.approval {
            entry.approval.validate()?;
        }
        if self.approval.iter().any(|e| e.tools.is_empty())
            || self.deny.iter().any(|e| e.tools.is_empty())
        {
            return Err(Error::invalid_argument("a toolset rule must name a tool"));
        }
        let mut seen = HashSet::new();
        for (name, _) in self.named() {
            if name.is_empty() || !limits::is_model_tool_name(&format!("{prefix}__{name}")) {
                return Err(Error::invalid_argument(
                    "invalid tool name in toolset policy",
                ));
            }
            if !seen.insert(name) {
                return Err(Error::invalid_argument(format!(
                    "two rules for tool `{name}`"
                )));
            }
            if tools.is_some_and(|names| !names.iter().any(|s| s == name)) {
                return Err(Error::invalid_argument(format!(
                    "policy names tool `{name}` outside the selected tools"
                )));
            }
        }
        Ok(())
    }

    /// Rule names absent from the effective listing, for a single diagnostic.
    #[must_use]
    pub fn missing_names<'a>(&'a self, tools: &[ToolsetTool]) -> Vec<&'a str> {
        self.named()
            .map(|(name, _)| name)
            .filter(|name| !tools.iter().any(|t| t.name() == *name))
            .collect()
    }

    /// Apply to validated arguments, using bare names for selection and the
    /// full name for the question and by-name grants.
    #[must_use]
    pub fn evaluate(
        &self,
        prefix: &str,
        tool: &ToolsetTool,
        arguments: &Value,
        stale: bool,
    ) -> PermissionDecision {
        let rule = self
            .named()
            .find(|(name, _)| *name == tool.name())
            .map_or_else(
                || {
                    if !stale && self.trust_read_only_hint && tool.hints().read_only == Some(true) {
                        Rule::Open
                    } else {
                        self.fallback()
                    }
                },
                |(_, rule)| rule,
            );
        match rule {
            Rule::Open => PermissionDecision::Open,
            Rule::Deny(reason) => PermissionDecision::deny(reason),
            Rule::Ask(approval) => {
                let public = format!("{prefix}__{}", tool.name());
                let Some(approval) = approval else {
                    return PermissionDecision::approval(run_question(&public));
                };
                PermissionDecision::Approval(approval.ask(
                    &public,
                    || run_question(&public),
                    |field| arguments.get(field),
                ))
            }
        }
    }

    /// Canonical per-tool declarations, independent of insertion order, list
    /// grouping and token rotation. A custom gate's function body is opaque.
    #[doc(hidden)]
    pub fn fingerprint(
        policy: Option<&Self>,
        tools: Option<&[String]>,
        idempotent: &HashSet<String>,
    ) -> Result<String> {
        let rules = policy.map(|p| {
            (
                p.fallback(),
                p.named().collect::<BTreeMap<_, _>>(),
                p.trust_read_only_hint,
            )
        });
        let selected = tools.map(|names| names.iter().collect::<BTreeSet<_>>());
        let retries = idempotent.iter().collect::<BTreeSet<_>>();
        let bytes = serde_json::to_vec(&("toolset.v1", rules, selected, retries))
            .map_err(|_| Error::invalid_argument("cannot fingerprint toolset policy"))?;
        Ok(hex::encode(Sha256::digest(bytes)))
    }

    /// Include host declarations in takeover checks without changing the
    /// fingerprint of toolsets that have never made such a declaration.
    #[doc(hidden)]
    pub fn fingerprint_with_effects(
        policy: Option<&Self>,
        tools: Option<&[String]>,
        idempotent: &HashSet<String>,
        effects: &BTreeMap<String, crate::ToolEffect>,
    ) -> Result<String> {
        let original = Self::fingerprint(policy, tools, idempotent)?;
        if effects.is_empty() {
            return Ok(original);
        }
        let bytes = serde_json::to_vec(&("toolset.effects.v1", original, effects))
            .map_err(|_| Error::invalid_argument("cannot fingerprint tool effects"))?;
        Ok(hex::encode(Sha256::digest(bytes)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Remember, ToolAnnotations};
    use serde_json::json;

    fn tool(name: &str) -> ToolsetTool {
        ToolsetTool::builder(name)
            .input_schema(json!({"type":"object"}))
            .build()
            .annotations(ToolAnnotations::new().read_only(true))
    }

    #[test]
    fn exact_rules_precede_hints_and_stale_hints_never_open_a_tool() {
        let policy = ToolsetPolicy::closed("closed")
            .trust_read_only_hint()
            .open(["list"])
            .deny(["erase"], "no")
            .approval(
                ["write"],
                Approval::new().remember("repo:{id}").upto(Remember::Always),
            );
        policy.validate("git", None).expect("valid");
        let check = |name, stale| policy.evaluate("git", &tool(name), &json!({"id":"site"}), stale);
        assert_eq!(check("erase", false), PermissionDecision::deny("no"));
        assert_eq!(check("list", true), PermissionDecision::Open);
        assert_eq!(check("read", false), PermissionDecision::Open);
        assert_eq!(check("read", true), PermissionDecision::deny("closed"));
        assert_eq!(
            check("write", false),
            PermissionDecision::approval("Run git__write?")
                .remember("repo:site")
                .upto(Remember::Always)
        );
        assert_eq!(
            policy.evaluate("git", &tool("write"), &json!({}), false),
            PermissionDecision::approval("Run git__write?")
        );
        assert_eq!(
            ToolsetPolicy::ask_with(Approval::new().remember_by_name()).evaluate(
                "git",
                &tool("read"),
                &json!({}),
                false
            ),
            PermissionDecision::approval("Run git__read?").remember("git__read")
        );
    }

    #[test]
    fn serialization_matches_the_config_and_preserves_the_rules() {
        let value = json!({
            "default":{"ask_with":{"message":"Confirm?"}},
            "open":["search"],
            "approval":[{"tools":["publish"],"remember":{"key":"docs:{id}","upto":"always"}}],
            "deny":[{"tools":["remove"],"reason":"no"}],
            "trust_read_only_hint":true
        });
        let policy: ToolsetPolicy = serde_json::from_value(value.clone()).expect("valid policy");
        policy.validate("docs", None).expect("valid names");
        assert_eq!(serde_json::to_value(&policy).expect("serialize"), value);
        assert_eq!(
            policy.missing_names(&[tool("search")]),
            ["publish", "remove"]
        );
        for bad in [
            json!({"defaut":"ask"}),
            json!({"default":"open"}),
            json!({"approval":[{"tools":["publish"],"remmber":{"key":"docs"}}]}),
            json!({"approval":[{"tools":["publish"],"remember":{"key":"docs","upto":"forever"}}]}),
        ] {
            assert!(
                serde_json::from_value::<ToolsetPolicy>(bad.clone()).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn fingerprints_are_canonical_and_keep_empty_selection_distinct() -> Result<()> {
        let first = ToolsetPolicy::ask().open(["a", "b"]).deny(["c", "d"], "no");
        let second = ToolsetPolicy::ask()
            .deny(["d"], "no")
            .open(["b", "a"])
            .deny(["c"], "no");
        let hash = |policy: Option<&ToolsetPolicy>, tools: Option<&[String]>| {
            ToolsetPolicy::fingerprint(policy, tools, &HashSet::new())
        };
        let original = hash(Some(&first), None)?;
        assert_eq!(original, hash(Some(&second), None)?);
        assert_ne!(original, hash(Some(&first), Some(&[]))?);
        assert_ne!(original, hash(None, None)?);
        assert_ne!(original, hash(Some(&second.trust_read_only_hint()), None)?);
        Ok(())
    }
}
