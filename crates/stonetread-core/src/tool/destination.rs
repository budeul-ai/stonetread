//! Host-attested identity. None of these values come from model arguments.
use crate::{Author, Error, Result, limits};
use serde::{Deserialize, Deserializer, Serialize, de};

/// An opaque, stable connection ID and its optional owner. Two connections
/// to the same external account can have different owners and permissions.
/// Keep mutable labels, tokens, and the destination out of the ID.
#[derive(Debug, Clone, Eq, PartialEq, Hash, Serialize)]
pub struct ToolConnection {
    id: String,
    owner: Option<Author>,
}

impl ToolConnection {
    /// Validate the non-secret ID and keep only the stable owner identity.
    pub fn new(id: impl Into<String>, owner: impl Into<Option<Author>>) -> Result<Self> {
        let id = id.into();
        limits::check_toolset_account(&id)?;
        let owner = owner.into();
        if let Some(owner) = &owner {
            owner.validate()?;
        }
        Ok(Self {
            id,
            owner: owner.as_ref().map(|owner| Author::new(owner.id())),
        })
    }

    pub(crate) fn from_binding(id: Option<&str>, owner: Option<&Author>) -> Option<Self> {
        Self::new(id?, owner.cloned()).ok()
    }

    /// Stable key selected by the authenticated host.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Connection owner. The requester, approver and grant issuer may differ.
    #[must_use]
    pub fn owner(&self) -> Option<&Author> {
        self.owner.as_ref()
    }
}

impl<'de> Deserialize<'de> for ToolConnection {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Wire {
            id: String,
            owner: Option<Author>,
        }
        let Wire { id, owner } = Wire::deserialize(d)?;
        Self::new(id, owner).map_err(de::Error::custom)
    }
}

/// The stable, non-secret identity of a tool's fixed execution destination.
///
/// Build the target and the client from the same immutable configuration. Include
/// tenant and resource IDs. Bind an authentication identity separately. Never use
/// credentials, mutable display names or untrusted model arguments. The key is
/// stored with the run, approval questions and grants, outside the model schema.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct ToolTarget(String);

impl ToolTarget {
    /// Retain the wire spelling of existing destinations.
    pub(crate) const PREFIX: &str = "local:v1:";

    /// Creates a target such as `ToolTarget::new("github", "org-7/repo-42/user-3")`.
    /// Service and slash-separated IDs accept ASCII letters, digits, `-`, `_`, `.`.
    /// The full target key must fit [`crate::limits::MAX_ACCOUNT_LEN`].
    pub fn new(service: &str, target: &str) -> crate::Result<Self> {
        fn segment(value: &str) -> bool {
            !matches!(value, "" | "." | "..")
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        }
        if !segment(service) || !target.split('/').all(segment) {
            return Err(crate::Error::invalid_argument(
                "a tool target needs a service and slash-separated stable IDs using ASCII letters, digits, '-', '_' or '.'",
            ));
        }
        let key = format!("{}{service}:{target}", Self::PREFIX);
        crate::limits::check_account(&key)?;
        Ok(Self(key))
    }

    /// The key used to match this target in approvals and grants.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<&str> for ToolTarget {
    type Error = Error;
    fn try_from(key: &str) -> Result<Self> {
        let (service, path) = key
            .strip_prefix(Self::PREFIX)
            .and_then(|s| s.split_once(':'))
            .ok_or_else(|| Error::invalid_argument("invalid tool target"))?;
        Self::new(service, path)
    }
}

impl<'de> Deserialize<'de> for ToolTarget {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        Self::try_from(String::deserialize(d)?.as_str()).map_err(de::Error::custom)
    }
}
