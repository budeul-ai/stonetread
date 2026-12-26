//! A host-authenticated, single-tool request. No member can assert approval.
use crate::{
    AgentKey, Author, Error, Result, RunId, ToolCallId, ToolTarget, limits, split_toolset_tool,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use time::UtcDateTime;

const PREFIX: &str = "tool.v1.";

/// Execute exactly one registered server tool or toolset member in a private scope.
/// The host authenticates the requester, authorizes the target and chooses a stable
/// key. Never deserialize a browser submission as an authorized invocation.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolInvocation {
    root: RunId,
    agent: AgentKey,
    requester: Author,
    tool: String,
    arguments: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    binding: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner: Option<Author>,
    #[serde(
        default,
        serialize_with = "crate::timestamp::option::serialize",
        deserialize_with = "read_deadline",
        skip_serializing_if = "Option::is_none"
    )]
    expires_at: Option<UtcDateTime>,
}

// Store clocks and SQL date columns have microsecond resolution. Always
// round toward the past, including when restoring a serialized request.
fn stored_deadline(at: UtcDateTime) -> UtcDateTime {
    at - time::Duration::nanoseconds(i64::from(at.nanosecond() % 1_000))
}

fn read_deadline<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<UtcDateTime>, D::Error> {
    crate::timestamp::option::deserialize(deserializer).map(|at| at.map(stored_deadline))
}

impl std::fmt::Debug for ToolInvocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolInvocation")
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

impl ToolInvocation {
    /// The same authenticated requester and request key identify the same operation.
    /// Changing the agent, arguments, target or expiry on redelivery is an error.
    pub fn new(
        request_key: &str,
        agent: impl Into<AgentKey>,
        requester: Author,
        name: impl Into<String>,
        mut arguments: Value,
    ) -> Result<Self> {
        if !limits::is_key(request_key, crate::id::MAX_ID_LEN) {
            return Err(Error::invalid_argument("invalid tool invocation key"));
        }
        requester.validate()?;
        let digest = Sha256::new()
            .chain_update(b"stonetread tool invocation v1\0")
            .chain_update(requester.id())
            .chain_update([0])
            .chain_update(request_key)
            .finalize();
        limits::check_json("tool arguments", &arguments)?;
        arguments.sort_all_objects();
        let request = Self {
            root: RunId::from(format!("{PREFIX}{}", hex::encode(digest))),
            agent: agent.into(),
            requester,
            tool: name.into(),
            arguments: arguments.to_string(),
            binding: None,
            account: None,
            owner: None,
            expires_at: None,
        };
        request.validate()?;
        Ok(request)
    }

    /// Expect the resolver's definition revision to equal this opaque value.
    /// Include the approved artifact version and policy revision in it when relevant.
    #[must_use]
    pub fn binding(mut self, revision: impl Into<String>) -> Self {
        self.binding = Some(revision.into());
        self
    }

    /// Pin a toolset account and its actual owner. This does not confer permission.
    #[must_use]
    pub fn for_account(mut self, label: impl Into<String>, owner: Author) -> Self {
        self.account = Some(label.into());
        self.owner = Some(owner);
        self
    }

    /// Pin a local tool's registered destination.
    #[must_use]
    pub fn target(mut self, target: &ToolTarget) -> Self {
        self.account = Some(target.as_str().to_owned());
        self.owner = None;
        self
    }

    /// An absolute cutoff shared by the original attempt and any continuation.
    /// Rounded down to the store's microsecond precision.
    #[must_use]
    pub fn expires_at(mut self, deadline: UtcDateTime) -> Self {
        self.expires_at = Some(stored_deadline(deadline));
        self
    }

    /// Private operation ID, stable across admission retries and restarts.
    #[must_use]
    pub fn root_id(&self) -> &RunId {
        &self.root
    }

    /// Stable call ID, including when a later run carries the approved call.
    #[must_use]
    pub fn tool_call_id(&self) -> ToolCallId {
        ToolCallId::from(format!("call.{}", self.root))
    }

    /// Agent whose registered tools the host selected.
    #[must_use]
    pub fn agent(&self) -> &AgentKey {
        &self.agent
    }
    /// Authenticated requester of the original call.
    #[must_use]
    pub fn requested_by(&self) -> &Author {
        &self.requester
    }
    /// Registered name, including the toolset namespace when applicable.
    #[must_use]
    pub fn tool(&self) -> &str {
        &self.tool
    }
    /// Original canonical object. Do not log credentials or private input.
    #[must_use]
    pub fn arguments(&self) -> &str {
        &self.arguments
    }
    /// Expected definition revision if one was explicitly pinned.
    #[must_use]
    pub fn expected_binding(&self) -> Option<&str> {
        self.binding.as_deref()
    }
    /// Expected account label or local target.
    #[must_use]
    pub fn account(&self) -> Option<&str> {
        self.account.as_deref()
    }
    /// Expected account owner, not an approver supplied by a caller.
    #[must_use]
    pub fn account_owner(&self) -> Option<&Author> {
        self.owner.as_ref()
    }
    /// Fixed admission and execution deadline.
    #[must_use]
    pub fn deadline(&self) -> Option<UtcDateTime> {
        self.expires_at
    }

    /// Validate before admitting or restoring a host request.
    pub fn validate(&self) -> Result<()> {
        self.agent.validate()?;
        self.requester.validate()?;
        self.root.validate()?;
        limits::check_tool_name(&self.tool)?;
        if !Self::is_root(&self.root)
            || self
                .binding
                .as_deref()
                .is_some_and(|s| !limits::is_key(s, crate::id::MAX_ID_LEN))
            || self.tool.contains("__") && split_toolset_tool(&self.tool).is_none()
        {
            return Err(Error::invalid_argument("invalid tool invocation binding"));
        }
        match (
            self.account.as_deref(),
            self.owner.as_ref(),
            split_toolset_tool(&self.tool),
        ) {
            (None, None, _) => (),
            (Some(label), Some(owner), Some(_)) => {
                limits::check_toolset_account(label)?;
                owner.validate()?;
            }
            (Some(label), None, None) if label.starts_with("local:v1:") => (),
            _ => return Err(Error::invalid_argument("invalid tool invocation account")),
        }
        limits::check_payload_text("tool arguments", &self.arguments)?;
        let value: Value = serde_json::from_str(&self.arguments)
            .map_err(|_| Error::invalid_argument("invalid tool invocation arguments"))?;
        if !value.is_object() {
            return Err(Error::invalid_argument(
                "tool invocation arguments must be an object",
            ));
        }
        limits::check_json("tool arguments", &value)
    }

    /// Reserved only in the standalone namespace. Missing execution data must never
    /// turn a tool request into a model request.
    #[doc(hidden)]
    #[must_use]
    pub fn is_root(root: &RunId) -> bool {
        root.as_str().strip_prefix(PREFIX).is_some_and(|suffix| {
            suffix.len() == 64
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
    }
}
