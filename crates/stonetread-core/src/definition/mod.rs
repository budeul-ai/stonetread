//! Serializable agent definitions and storage contracts. No credentials or executable code.
mod catalog;
mod narrow;
mod spec;
use crate::{AgentKey, Author, ResolveError, Result};
pub use catalog::*;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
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
/// Application sources should resolve a stable, tenant-qualified execution key.
pub trait AgentSource: Send + Sync + 'static {
    fn get<'a>(&'a self, key: &'a AgentKey) -> AgentRead<'a>;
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
    uses: AgentUses,
}
impl CheckedAgent {
    #[doc(hidden)]
    #[must_use]
    pub fn from_validated(spec: AgentSpec, uses: AgentUses) -> Self {
        Self { spec, uses }
    }
    #[must_use]
    pub fn spec(&self) -> &AgentSpec {
        &self.spec
    }
    #[must_use]
    pub fn uses(&self) -> &AgentUses {
        &self.uses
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
}
