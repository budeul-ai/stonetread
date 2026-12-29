//! A host-authenticated, single-tool request. No member can assert approval.
use crate::{
    AgentKey, Author, Error, Result, RunId, ToolCallId, ToolTarget, limits, split_toolset_tool,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_json::Value;
use sha2::{Digest, Sha256};
use time::UtcDateTime;

const PREFIX: &str = "tool.v1.";

/// Execute exactly one registered server tool or toolset member in a private scope.
/// The host authenticates the requester, authorizes the target and chooses a stable
/// key. Never deserialize a browser submission as an authorized invocation.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(remote = "Self", deny_unknown_fields)]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<ToolTarget>,
    #[serde(
        default,
        serialize_with = "crate::timestamp::option::serialize",
        deserialize_with = "read_deadline",
        skip_serializing_if = "Option::is_none"
    )]
    expires_at: Option<UtcDateTime>,
}

// Older requests used the reserved local target key as the account. Normalize it
// on input so redelivery compares equal to a request made with the current builder.
impl<'de> Deserialize<'de> for ToolInvocation {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let mut request = Self::deserialize(d)?;
        if request.target.is_none()
            && request.owner.is_none()
            && split_toolset_tool(&request.tool).is_none()
            && let Some(key) = request
                .account
                .as_deref()
                .filter(|k| k.starts_with(ToolTarget::PREFIX))
        {
            request.target = Some(ToolTarget::try_from(key).map_err(de::Error::custom)?);
            request.account = None;
        }
        Ok(request)
    }
}

impl Serialize for ToolInvocation {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        Self::serialize(self, s)
    }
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
            target: None,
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

    /// Pin the verified connection, leaving any fixed destination intact.
    #[must_use]
    pub fn with_connection(mut self, connection: &crate::ToolConnection) -> Self {
        self.account = Some(connection.id().into());
        self.owner = connection.owner().cloned();
        self
    }

    /// Pin a registered destination, leaving any connection and owner intact.
    #[must_use]
    pub fn target(mut self, target: &ToolTarget) -> Self {
        self.target = Some(target.clone());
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
    /// The expected destination, separate from the connection.
    #[must_use]
    pub fn expected_target(&self) -> Option<&ToolTarget> {
        self.target.as_ref()
    }

    /// The expected connection, if any.
    #[must_use]
    pub fn connection(&self) -> Option<crate::ToolConnection> {
        crate::ToolConnection::from_binding(self.account(), self.account_owner())
    }

    /// Expected non-secret connection ID.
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
        if let Some(id) = &self.account {
            crate::ToolConnection::new(id, self.owner.clone())?;
        } else if self.owner.is_some() {
            return Err(Error::invalid_argument(
                "a connection owner needs a connection ID",
            ));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolConnection;
    use serde_json::json;

    fn request() -> ToolInvocation {
        ToolInvocation::new("key", "archive", Author::user("sam"), "inspect", json!({})).unwrap()
    }

    #[test]
    fn a_connection_and_target_are_independent_selectors() {
        let c = ToolConnection::new("catalogue", Author::user("curator")).unwrap();
        let t = ToolTarget::new("archive", "north").unwrap();
        for connection in [None, Some(c.clone())] {
            for target in [None, Some(t.clone())] {
                let mut input = request();
                if let Some(value) = &connection {
                    input = input.with_connection(value);
                }
                if let Some(value) = &target {
                    input = input.target(value);
                }
                input.validate().unwrap();
                assert_eq!(input.expected_target(), target.as_ref());
                assert_eq!(input.account(), connection.as_ref().map(ToolConnection::id));
                assert_eq!(input.connection(), connection);
                let encoded = serde_json::to_string(&input).unwrap();
                assert_eq!(
                    serde_json::from_str::<ToolInvocation>(&encoded).unwrap(),
                    input
                );
            }
        }
        let first = request()
            .for_account(c.id(), c.owner().unwrap().clone())
            .target(&t);
        let second = request().target(&t).with_connection(&c);
        assert_eq!(first, second);
        assert_eq!(first.account_owner(), c.owner());
        assert_eq!(first.expected_target(), Some(&t));
        assert!(
            request()
                .for_account(t.as_str(), Author::user("x"))
                .validate()
                .is_err()
        );
    }

    #[test]
    fn an_old_local_binding_remains_a_target_only() {
        let t = ToolTarget::new("archive", "north").unwrap();
        let mut value = serde_json::to_value(request()).unwrap();
        value["account"] = json!(t.as_str());
        let saved: ToolInvocation = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(saved, request().target(&t));
        assert_eq!(saved.account(), None);
        assert_eq!(saved.expected_target(), Some(&t));
        value["account"] = json!("local:v1:archive:../wrong");
        assert!(serde_json::from_value::<ToolInvocation>(value).is_err());
    }
}
