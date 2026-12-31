//! Serializable agent definitions and storage contracts. No credentials or executable code.
mod catalog;
mod execution;
mod narrow;
#[cfg(test)]
mod revision_tests;
mod spec;
mod store;
use crate::{AgentKey, ResolveError, RunStart};
pub use catalog::*;
use futures::future::BoxFuture;
pub use spec::*;
use std::sync::Arc;
pub use store::{AgentRevision, AgentStore, StoredAgent};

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
///
/// A runtime receives only the reader. Inject a separate [`AgentStore`] into
/// components authorized to publish, even when both handles share a backend.
///
/// ```compile_fail,E0599
/// use stonetread_core::definition::AgentSource;
/// fn retire(reader: &dyn AgentSource, key: &stonetread_core::AgentKey, by: &stonetread_core::Author) {
///     let _ = reader.delete(key, "v1", by);
/// }
/// ```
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
}

/// A validated draft. An application must still authorize publishing its resolved resources.
#[derive(Clone, Debug)]
pub struct CheckedAgent {
    spec: AgentSpec,
    resources: CheckedResources,
}

#[derive(Clone, Debug)]
enum CheckedResources {
    Basic(AgentResources),
    Detailed(ToolRequirements),
}

impl CheckedAgent {
    #[doc(hidden)]
    #[must_use]
    pub fn from_validated(spec: AgentSpec, resources: AgentResources) -> Self {
        Self {
            spec,
            resources: CheckedResources::Basic(resources),
        }
    }
    #[doc(hidden)]
    #[must_use]
    pub fn from_validated_with_tools(spec: AgentSpec, requirements: ToolRequirements) -> Self {
        Self {
            spec,
            resources: CheckedResources::Detailed(requirements),
        }
    }
    #[must_use]
    pub fn spec(&self) -> &AgentSpec {
        &self.spec
    }
    #[must_use]
    pub fn resources(&self) -> &AgentResources {
        match &self.resources {
            CheckedResources::Basic(resources) => resources,
            CheckedResources::Detailed(tools) => &tools.resources,
        }
    }
    /// Origins captured by the publication validator. Ordinary runtime assembly
    /// only collects the union available from [`Self::resources`].
    #[must_use]
    pub fn tool_requirements(&self) -> Option<&ToolRequirements> {
        match &self.resources {
            CheckedResources::Detailed(tools) => Some(tools),
            CheckedResources::Basic(_) => None,
        }
    }
    #[must_use]
    pub fn into_spec(self) -> AgentSpec {
        self.spec
    }
}
