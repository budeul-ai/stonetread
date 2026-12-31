//! Serializable agent definitions and storage contracts. No credentials or executable code.
mod catalog;
mod narrow;
#[cfg(test)]
mod revision_tests;
mod spec;
use crate::{AgentKey, Author, ResolveError, Result, RunStart};
pub use catalog::*;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
/// Transitional 0.4.x import. Use [`AgentResources`] before the next breaking release.
pub use spec::AgentResources as AgentUses;
pub use spec::*;
use std::sync::Arc;
use time::UtcDateTime;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredAgent {
    pub spec: AgentSpec,
    pub revision: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentRevision {
    pub key: AgentKey,
    pub revision: String,
    pub spec: Option<AgentSpec>,
    pub changed_by: String,
    pub changed_at: UtcDateTime,
}

pub type AgentRead<'a> = BoxFuture<'a, std::result::Result<Option<StoredAgent>, ResolveError>>;

/// Direct delegation metadata for this assembly only. A candidate is neither
/// authorization to run nor a pin for a later attempt.
#[derive(Clone, Debug, PartialEq)]
pub struct CandidateRef {
    pub key: AgentKey,
    pub revision: String,
    pub description: Option<String>,
}

impl CandidateRef {
    /// A candidate whose delegation description is supplied by the parent.
    #[must_use]
    pub fn new(key: impl Into<AgentKey>, revision: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            revision: revision.into(),
            description: None,
        }
    }
}

/// The selected agent and, optionally, its already-checked dynamic candidates.
/// When supplied, the list must contain exactly one row per dynamic direct
/// subagent. Static agents are resolved independently by the runtime.
#[derive(Clone, Debug, PartialEq)]
pub struct RunDefinition {
    pub agent: StoredAgent,
    pub candidates: Option<Vec<CandidateRef>>,
}

impl From<StoredAgent> for RunDefinition {
    fn from(agent: StoredAgent) -> Self {
        Self {
            agent,
            candidates: None,
        }
    }
}

pub type RunDefinitionRead<'a> =
    BoxFuture<'a, std::result::Result<Option<RunDefinition>, ResolveError>>;

/// Application sources should resolve a stable, tenant-qualified execution key.
pub trait AgentSource: Send + Sync + 'static {
    fn get<'a>(&'a self, key: &'a AgentKey) -> AgentRead<'a>;

    /// Resolve the selected agent on every attempt, including child runs.
    /// Override to reuse an authorized batch read. Only `candidates: None`
    /// requests individual lookups. Failures never fall back to another source.
    /// Administrative reads and unbatched publication checks use [`Self::get`].
    /// Publication with an explicit batch skips candidate lookups.
    fn get_for_run<'a>(&'a self, start: &'a RunStart) -> RunDefinitionRead<'a> {
        Box::pin(async move { Ok(self.get(start.agent()).await?.map(Into::into)) })
    }

    fn preloaded(&self) -> Vec<StoredAgent> {
        Vec::new()
    }

    /// Opt in to versioned administration of the same definitions. The default
    /// exposes no write capability, including for read-only source wrappers.
    fn writable_store(&self) -> Option<Arc<dyn AgentStore>> {
        None
    }
}

impl<S: AgentSource + ?Sized> AgentSource for Arc<S> {
    fn get<'a>(&'a self, key: &'a AgentKey) -> AgentRead<'a> {
        (**self).get(key)
    }
    fn get_for_run<'a>(&'a self, start: &'a RunStart) -> RunDefinitionRead<'a> {
        (**self).get_for_run(start)
    }
    fn preloaded(&self) -> Vec<StoredAgent> {
        (**self).preloaded()
    }
    fn writable_store(&self) -> Option<Arc<dyn AgentStore>> {
        (**self).writable_store()
    }
}

/// A validated draft. An application must still authorize publishing its resolved uses.
#[derive(Clone, Debug)]
pub struct CheckedAgent {
    spec: AgentSpec,
    uses: CheckedUses,
}

#[derive(Clone, Debug)]
enum CheckedUses {
    Basic(AgentResources),
    Detailed(ToolRequirements),
}

impl CheckedAgent {
    #[doc(hidden)]
    #[must_use]
    pub fn from_validated(spec: AgentSpec, uses: AgentResources) -> Self {
        Self {
            spec,
            uses: CheckedUses::Basic(uses),
        }
    }
    #[doc(hidden)]
    #[must_use]
    pub fn from_validated_with_tools(spec: AgentSpec, requirements: ToolRequirements) -> Self {
        Self {
            spec,
            uses: CheckedUses::Detailed(requirements),
        }
    }
    #[must_use]
    pub fn spec(&self) -> &AgentSpec {
        &self.spec
    }
    #[must_use]
    pub fn uses(&self) -> &AgentResources {
        match &self.uses {
            CheckedUses::Basic(uses) => uses,
            CheckedUses::Detailed(tools) => &tools.uses,
        }
    }
    /// Origins captured by the publication validator. Ordinary runtime assembly
    /// only collects the union available from [`Self::uses`].
    #[must_use]
    pub fn tool_requirements(&self) -> Option<&ToolRequirements> {
        match &self.uses {
            CheckedUses::Detailed(tools) => Some(tools),
            CheckedUses::Basic(_) => None,
        }
    }
    #[must_use]
    pub fn into_spec(self) -> AgentSpec {
        self.spec
    }
}

/// Versioned writes. Retired identities are reserved because grants outlive definitions.
pub trait AgentStore: AgentSource {
    fn create<'a>(
        &'a self,
        agent: CheckedAgent,
        by: &'a Author,
    ) -> BoxFuture<'a, Result<StoredAgent>>;
    fn update<'a>(
        &'a self,
        agent: CheckedAgent,
        expected: &'a str,
        by: &'a Author,
    ) -> BoxFuture<'a, Result<StoredAgent>>;
    fn delete<'a>(
        &'a self,
        key: &'a AgentKey,
        expected: &'a str,
        by: &'a Author,
    ) -> BoxFuture<'a, Result<()>>;
    fn list<'a>(
        &'a self,
        after: Option<&'a AgentKey>,
        limit: u32,
    ) -> BoxFuture<'a, Result<Vec<StoredAgent>>>;
    fn history<'a>(
        &'a self,
        key: &'a AgentKey,
        before: Option<&'a str>,
        limit: u32,
    ) -> BoxFuture<'a, Result<Vec<AgentRevision>>>;

    /// Install immutable, host-authorized definitions in input order. Use a new key
    /// for each deployment revision. Identical definitions are reused, never updated.
    ///
    /// Duplicate keys, conflicting active definitions and retired identities fail
    /// preflight before the first create. A competing create is accepted only when
    /// its full stored spec matches. Writes are individually committed: errors or
    /// cancellation during creation may leave a subset installed. Retry the same
    /// batch and expose it to users only after success.
    fn install<'a>(
        &'a self,
        drafts: Vec<CheckedAgent>,
        by: &'a Author,
    ) -> BoxFuture<'a, Result<Vec<StoredAgent>>> {
        Box::pin(async move {
            use crate::{Error, ErrorCode};
            by.validate()?;
            let mut keys = std::collections::BTreeSet::new();
            for draft in &drafts {
                let spec = draft.spec();
                spec.validate()?;
                if !keys.insert(spec.key.clone()) {
                    return Err(Error::invalid_argument("duplicate installation key"));
                }
            }
            let keys: Vec<_> = keys.into_iter().collect();
            let mut existing = self.install_heads(&keys).await?;
            let conflict =
                || Error::new(ErrorCode::AgentAlreadyExists, "agent key already allocated");
            for draft in &drafts {
                let spec = draft.spec();
                if let Some(head) = existing.get(&spec.key)
                    && (head.spec != *spec || head.revision.is_empty())
                {
                    return Err(conflict());
                }
            }
            let mut rows = Vec::with_capacity(drafts.len());
            for draft in drafts {
                if let Some(head) = existing.remove(&draft.spec().key) {
                    rows.push(head);
                    continue;
                }
                let expected = draft.spec().clone();
                let row = match self.create(draft, by).await {
                    Ok(row) => row,
                    Err(e) if e.code() == ErrorCode::AgentAlreadyExists => {
                        self.get(&expected.key).await?.ok_or_else(conflict)?
                    }
                    Err(e) => return Err(e),
                };
                if row.spec != expected || row.revision.is_empty() {
                    return Err(conflict());
                }
                rows.push(row);
            }
            Ok(rows)
        })
    }

    /// Backend preflight for [`Self::install`]. Return active heads, omit unused
    /// keys and reject retired identities. Override for batched storage reads.
    fn install_heads<'a>(
        &'a self,
        keys: &'a [AgentKey],
    ) -> BoxFuture<'a, Result<std::collections::BTreeMap<AgentKey, StoredAgent>>> {
        Box::pin(async move {
            let mut rows = std::collections::BTreeMap::new();
            for key in keys {
                key.validate()?;
                if let Some(row) = self.get(key).await? {
                    rows.insert(key.clone(), row);
                } else if !self.history(key, None, 1).await?.is_empty() {
                    return Err(crate::Error::new(
                        crate::ErrorCode::AgentAlreadyExists,
                        "retired agent key",
                    ));
                }
            }
            Ok(rows)
        })
    }

    /// Read exact revisions of active keys in input order, preserving repeats.
    /// A retired key, missing revision or deletion produces `None` in its slot.
    /// This is a read, not a grant. Recheck authorization at dispatch.
    fn active_revisions<'a>(
        &'a self,
        pins: &'a [(AgentKey, String)],
    ) -> BoxFuture<'a, Result<Vec<Option<StoredAgent>>>> {
        Box::pin(async move {
            let mut rows = Vec::with_capacity(pins.len());
            for (key, id) in pins {
                key.validate()?;
                if id.is_empty() {
                    return Err(crate::Error::invalid_argument("empty agent revision"));
                }
                let row = match self.get(key).await? {
                    None => None,
                    Some(head) if head.spec.key != *key => {
                        return Err(crate::Error::store("agent key mismatch"));
                    }
                    Some(head) if head.revision == *id => Some(head),
                    Some(_) => match self.get_revision(key, id).await? {
                        Some(r)
                            if r.key != *key
                                || r.revision != *id
                                || r.spec.as_ref().is_some_and(|s| s.key != *key) =>
                        {
                            return Err(crate::Error::store("agent history mismatch"));
                        }
                        Some(r) => r.spec.map(|spec| StoredAgent {
                            spec,
                            revision: r.revision,
                        }),
                        None => None,
                    },
                };
                rows.push(row);
            }
            Ok(rows)
        })
    }

    /// Read one historical revision by its exact key and revision ID, including
    /// retired definitions. A deletion has no spec. A missing revision returns
    /// `None`. The host authorizes history access separately from execution.
    ///
    /// Custom stores can override this lookup. The default walks [`Self::history`]
    /// with exclusive cursors, treating each revision ID as an opaque string.
    fn get_revision<'a>(
        &'a self,
        key: &'a AgentKey,
        revision: &'a str,
    ) -> BoxFuture<'a, Result<Option<AgentRevision>>> {
        Box::pin(async move {
            key.validate()?;
            if revision.is_empty() {
                return Err(crate::Error::invalid_argument("empty agent revision"));
            }
            let mut seen = std::collections::BTreeSet::new();
            let mut before = None;
            loop {
                let page = self.history(key, before.as_deref(), 100).await?;
                let Some(last) = page.last() else {
                    return Ok(None);
                };
                before = Some(last.revision.clone());
                if last.revision.is_empty() || !seen.insert(last.revision.clone()) {
                    return Err(crate::Error::store("invalid agent history cursor"));
                }
                for row in page {
                    if row.key != *key || row.spec.as_ref().is_some_and(|s| s.key != *key) {
                        return Err(crate::Error::store("agent history key mismatch"));
                    }
                    if row.revision == revision {
                        return Ok(Some(row));
                    }
                }
            }
        })
    }
}
