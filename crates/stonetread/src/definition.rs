//! Per-run assembly from a trusted registry and an application-owned source.
mod directory;
pub use directory::AgentDir;
pub use stonetread_core::definition::{
    AgentCatalog, AgentCatalogBuilder, AgentIssue, AgentLayer, AgentRead, AgentResources,
    AgentRevision, AgentSource, AgentSpec, AgentSpecError, AgentStore, CandidateRef,
    CatalogInventory, CatalogMember, CatalogSkill, CatalogTool, CatalogToolset, CheckedAgent,
    MAX_DEFINITION_BYTES, ModelRef, Reference, RunDefinition, RunDefinitionRead, SkillRef,
    SpecParams, SpecResult, StoredAgent, SubagentRef, ToolRef, ToolRequirements, ToolSelection,
    ToolsetRef, ToolsetRequest, ToolsetSelection,
};
pub use stonetread_store::MemoryAgents;
#[cfg(feature = "mysql")]
pub use stonetread_store::MysqlAgents;

use crate::Runtime;
use futures::{FutureExt, future::BoxFuture};
use std::{
    collections::{BTreeMap, BTreeSet},
    panic::AssertUnwindSafe,
    sync::Arc,
    time::Duration,
};
use stonetread_core::{
    Agent, AgentBuilder, AgentKey, AgentResolver, DataMap, ModelRegistry, ResolveError, RunStart,
};

type Layer = Arc<
    dyn Fn(RunStart, StoredAgent) -> BoxFuture<'static, Result<AgentLayer, ResolveError>>
        + Send
        + Sync,
>;

#[derive(Default)]
pub(crate) struct Config {
    pub catalog: Option<AgentCatalog>,
    pub source: Option<Arc<dyn AgentSource>>,
    pub layer: Option<Layer>,
    pub duplicate: bool,
}

/// Validate publishable drafts without running a worker, a model or a tool.
///
/// Construct one with [`crate::RuntimeBuilder::build_validator`] or reuse a
/// runtime's registrations with [`Runtime::validator`]. The host authorizes
/// publication and rechecks access before execution.
#[derive(Clone)]
pub struct AgentValidator(pub(crate) Arc<Definitions>);

impl AgentValidator {
    /// Check the draft and look up its dynamic direct delegates in the configured source.
    pub async fn check(&self, spec: AgentSpec) -> SpecResult<CheckedAgent> {
        self.validate(spec, None).await
    }

    /// Check a complete batch of direct dynamic delegates without source reads.
    ///
    /// Supply one trusted, authorized summary for each dynamic direct delegate,
    /// including delegates with descriptions on the parent. Omit static agents.
    /// Missing, duplicate and extra entries are errors, even for an empty batch.
    /// Summaries never grant execution rights or pin future revisions.
    pub async fn check_with_candidates(
        &self,
        spec: AgentSpec,
        candidates: Vec<CandidateRef>,
    ) -> SpecResult<CheckedAgent> {
        self.validate(spec, Some(candidates)).await
    }

    async fn validate(
        &self,
        spec: AgentSpec,
        candidates: Option<Vec<CandidateRef>>,
    ) -> SpecResult<CheckedAgent> {
        let (_, tools) = self
            .0
            .prepare(
                &spec,
                candidates,
                AgentCatalog::prepare_with_tools,
                |tools| &tools.resources,
            )
            .await?;
        Ok(CheckedAgent::from_validated(spec, tools))
    }
}

pub(crate) struct Definitions {
    config: Config,
    models: ModelRegistry,
    keys: BTreeSet<AgentKey>,
    data: DataMap,
    strict: bool,
    timeout: Option<Duration>,
}
impl Definitions {
    pub(crate) async fn setup(
        mut config: Config,
        models: ModelRegistry,
        fixed: &[Agent],
        data: DataMap,
        strict: bool,
        timeout: Option<Duration>,
        custom: bool,
    ) -> crate::Result<Option<Arc<Self>>> {
        if config.duplicate {
            return Err(crate::Error::invalid_argument(
                "duplicate agent resolver, source, catalog, policy or layer",
            ));
        }
        if config.source.is_some() && custom {
            return Err(crate::Error::invalid_argument(
                "agent_source and agent_resolver cannot be combined",
            ));
        }
        if config.source.is_none() && config.layer.is_some() {
            return Err(crate::Error::invalid_argument(
                "source_layer requires agent_source",
            ));
        }
        if config.catalog.is_none() && config.source.is_none() {
            return Ok(None);
        }
        config.catalog.get_or_insert_with(AgentCatalog::default);
        let mut keys = BTreeSet::new();
        for agent in fixed {
            if !keys.insert(agent.key().clone()) {
                return Err(crate::Error::invalid_argument(format!(
                    "two agents have the key `{}`",
                    agent.key()
                )));
            }
        }
        let definitions = Arc::new(Self {
            config,
            models,
            keys,
            data,
            strict,
            timeout,
        });
        if let Some(source) = &definitions.config.source {
            for key in &definitions.keys {
                if definitions.lookup(source.as_ref(), key).await?.is_some() {
                    return Err(crate::Error::invalid_argument(format!(
                        "agent key {key} is already registered"
                    )));
                }
            }
            definitions.check_set(source.as_ref()).await?;
        }
        Ok(Some(definitions))
    }

    pub(crate) fn has_source(&self) -> bool {
        self.config.source.is_some()
    }

    async fn lookup(
        &self,
        source: &dyn AgentSource,
        key: &AgentKey,
    ) -> SpecResult<Option<StoredAgent>> {
        Ok(self
            .read(key, async { Ok(source.get(key).await?.map(Into::into)) })
            .await?
            .map(|r| r.agent))
    }

    async fn read(
        &self,
        key: &AgentKey,
        call: impl Future<Output = Result<Option<RunDefinition>, ResolveError>>,
    ) -> SpecResult<Option<RunDefinition>> {
        let call = AssertUnwindSafe(call).catch_unwind();
        let result = if let Some(limit) = self.timeout {
            tokio::time::timeout(limit, call)
                .await
                .map_err(|_| AgentSpecError::invalid("agent lookup timed out"))?
        } else {
            call.await
        };
        let found = result
            .map_err(|_| AgentSpecError::invalid("agent source panicked"))?
            .map_err(|_| AgentSpecError::invalid("agent source failed"))?;
        if let Some(row) = &found
            && (&row.agent.spec.key != key || !valid_revision(&row.agent.revision))
        {
            return Err(AgentSpecError::invalid(
                "agent source returned a mismatched key or invalid revision",
            ));
        }
        Ok(found)
    }
    async fn check_set(&self, source: &dyn AgentSource) -> SpecResult<()> {
        let mut keys = BTreeSet::new();
        for item in source.preloaded() {
            if !keys.insert(item.spec.key.clone()) {
                return Err(AgentSpecError::one("key", "DUPLICATE_AGENT", item.spec.key));
            }
            self.prepare_agent(&item.spec, None).await?;
        }
        Ok(())
    }
    fn validate_model(&self, model: &str) -> SpecResult<()> {
        let resolved = self
            .models
            .resolve(model)
            .map_err(|e| AgentSpecError::one("model.provider", "UNKNOWN_PROVIDER", e))?;
        resolved
            .spec
            .validate()
            .map_err(|e| AgentSpecError::one("model", "INVALID_MODEL", e))
    }

    // Execution and startup need the union alone. Only publication collects origins.
    async fn prepare_agent(
        &self,
        spec: &AgentSpec,
        candidates: Option<Vec<CandidateRef>>,
    ) -> SpecResult<(AgentBuilder, AgentResources)> {
        self.prepare(spec, candidates, AgentCatalog::prepare, |resources| {
            resources
        })
        .await
    }

    async fn prepare<T>(
        &self,
        spec: &AgentSpec,
        candidates: Option<Vec<CandidateRef>>,
        bind: impl FnOnce(
            &AgentCatalog,
            &AgentSpec,
            Option<(&DataMap, bool)>,
        ) -> SpecResult<(AgentBuilder, T)>,
        resources: fn(&T) -> &AgentResources,
    ) -> SpecResult<(AgentBuilder, T)> {
        spec.validate()?;
        if self.keys.contains(&spec.key) {
            return Err(AgentSpecError::one(
                "key",
                "DUPLICATE_AGENT",
                "key reserved by a static agent",
            ));
        }
        let catalog = self
            .config
            .catalog
            .as_ref()
            .ok_or_else(|| AgentSpecError::invalid("missing catalog"))?;
        // Fill in delegation descriptions before binding tools so both draft
        // checks and execution prepare the catalog once. Keep the submitted
        // definition intact for publication.
        let mut effective = std::borrow::Cow::Borrowed(spec);
        let mut delegation_errors = Vec::new();
        let mut batch = candidates.map(candidate_descriptions).transpose()?;
        for (i, child) in spec.subagents.iter().enumerate() {
            if !self.keys.contains(&child.key) {
                let description = if let Some(rows) = &mut batch {
                    rows.remove(&child.key)
                } else if let Some(src) = self.config.source.as_deref() {
                    self.lookup(src, &child.key)
                        .await?
                        .map(|r| r.spec.description)
                } else {
                    None
                };
                if let Some(description) = description {
                    if child.description.is_none() {
                        effective.to_mut().subagents[i].description = description;
                    }
                } else {
                    delegation_errors.push(AgentIssue {
                        path: format!("subagents[{i}].key"),
                        code: "UNKNOWN_AGENT".into(),
                        message: child.key.to_string(),
                    });
                    continue;
                }
            }
            if effective.subagents[i]
                .description
                .as_ref()
                .is_none_or(|s| s.trim().is_empty())
            {
                delegation_errors.push(AgentIssue {
                    path: format!("subagents[{i}].description"),
                    code: "MISSING_DESCRIPTION".into(),
                    message: "supply a delegation description".into(),
                });
            }
        }
        if batch.is_some_and(|rows| !rows.is_empty()) {
            return Err(AgentSpecError::invalid("unexpected dynamic candidate"));
        }
        let mut errors = Vec::new();
        let runtime = Some((&self.data, self.strict));
        let prepared = bind(catalog, &effective, runtime);
        if let Err(e) = &prepared {
            errors.extend(e.issues.clone());
        }
        if let ModelRef::Named { provider, name } = prepared
            .as_ref()
            .ok()
            .and_then(|(_, result)| resources(result).model.as_ref())
            .unwrap_or(&effective.model)
            && let Err(e) = self.validate_model(&format!("{provider}:{name}"))
        {
            errors.extend(e.issues);
        }
        errors.extend(delegation_errors);
        if errors.is_empty() {
            prepared
        } else {
            Err(AgentSpecError { issues: errors })
        }
    }

    async fn assemble(&self, start: &RunStart) -> Result<Agent, ResolveError> {
        let source = self
            .config
            .source
            .as_deref()
            .ok_or_else(|| ResolveError::not_found(start.agent()))?;
        let RunDefinition {
            agent: row,
            candidates,
        } = self
            .read(start.agent(), async { source.get_for_run(start).await })
            .await?
            .ok_or_else(|| ResolveError::not_found(start.agent()))?;
        start.freeze_assembly()?;
        let (mut builder, resources) = self.prepare_agent(&row.spec, candidates).await?;
        start.authorize_resources(&resources, &self.models).await?;
        if let Some(layer) = &self.config.layer {
            builder = layer(start.clone(), row.clone()).await?.apply(builder);
            let agent = builder.clone().build()?;
            self.validate_model(agent.model())?;
            start.authorize_agent(&agent, &self.models).await?;
        }
        let catalog = self
            .config
            .catalog
            .as_ref()
            .ok_or_else(|| ResolveError::new("missing catalog"))?;
        let builder = catalog.connect(builder, &row.spec, start).await?;
        tracing::debug!(agent=%start.agent(),revision=%row.revision,attempt=start.attempt(),"agent definition resolved");
        let agent = builder.definition_revision(row.revision).build()?;
        // The engine checks the connected agent at its common resolution boundary.
        Ok(agent)
    }
}

fn valid_revision(id: &str) -> bool {
    !id.is_empty() && id.len() <= 256
}

fn candidate_descriptions(
    candidates: Vec<CandidateRef>,
) -> SpecResult<BTreeMap<AgentKey, Option<String>>> {
    let mut rows = BTreeMap::new();
    for row in candidates {
        if !valid_revision(&row.revision)
            || row
                .description
                .as_ref()
                .is_some_and(|s| s.chars().count() > 1024)
            || rows.insert(row.key, row.description).is_some()
        {
            return Err(AgentSpecError::invalid(
                "invalid or duplicate dynamic candidate",
            ));
        }
    }
    Ok(rows)
}

impl AgentResolver for Definitions {
    fn resolve<'a>(&'a self, start: &'a RunStart) -> BoxFuture<'a, Result<Agent, ResolveError>> {
        Box::pin(self.assemble(start))
    }
}

impl Runtime {
    /// Read a published definition under the same hook timeout and source checks
    /// as execution. The host authorizes this read. A lookup neither runs the
    /// agent policy nor pins a revision for a later run.
    pub async fn lookup_agent(&self, key: &AgentKey) -> SpecResult<Option<StoredAgent>> {
        key.validate()
            .map_err(|e| AgentSpecError::one("key", "INVALID_ID", e))?;
        let defs = self
            .definitions()
            .ok_or_else(|| AgentSpecError::invalid("configure agent_source first"))?;
        let source = defs
            .config
            .source
            .as_deref()
            .ok_or_else(|| AgentSpecError::invalid("configure agent_source first"))?;
        defs.lookup(source, key).await
    }

    /// Reuse this runtime's registered resources and source for draft validation.
    pub fn validator(&self) -> SpecResult<AgentValidator> {
        self.definitions()
            .cloned()
            .map(AgentValidator)
            .ok_or_else(|| AgentSpecError::invalid("configure catalog or agent_source first"))
    }

    #[must_use]
    pub fn catalog(&self) -> Option<&AgentCatalog> {
        self.definitions()?.config.catalog.as_ref()
    }
}
