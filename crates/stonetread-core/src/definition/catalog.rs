use super::{
    AgentIssue, AgentResources, AgentSpec, AgentSpecError, CatalogInventory, CatalogMember,
    CatalogSkill, CatalogTool, CatalogToolset, ModelRef, SpecResult, ToolsetSelection,
    narrow::Narrowed,
};
use crate::{
    Agent, AgentBuilder, AgentKey, Author, ContextSource, DataMap, Instruction, IntoTool,
    ModelParams, ResolveError, RunStart, Skill, SkillToolset, Subagent, Tool, ToolGroup, Toolset,
};
use futures::{
    FutureExt,
    future::{BoxFuture, try_join_all},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

type Set = Arc<dyn Toolset>;
type ToolsetProvider = Arc<
    dyn Fn(ToolsetRequest) -> BoxFuture<'static, Result<Option<Set>, ResolveError>> + Send + Sync,
>;

/// A set of tools declared by one source in the definition.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct ToolSelection {
    /// Exact names, including expanded tool groups and explicit `set__member` names.
    pub tools: BTreeSet<String>,
    /// A missing entry is distinct from selecting zero members.
    pub members: BTreeMap<String, ToolsetSelection>,
}

/// The union and origins of the tools selected by an agent definition.
/// This describes requirements before runtime layers and authorization.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct ToolRequirements {
    /// The same resolved resources as [`AgentCatalog::check`].
    pub resources: AgentResources,
    /// Tools declared directly by the agent.
    pub defaults: ToolSelection,
    /// Contributions by registered skill name, including preloaded skills.
    /// Overlapping tools appear in every source that selects them.
    pub by_skill: BTreeMap<String, ToolSelection>,
}

#[derive(Default)]
struct Origins {
    defaults: ToolSelection,
    by_skill: BTreeMap<String, ToolSelection>,
}

/// Inputs to an [`AgentCatalogBuilder::toolset_provider`] callback.
/// The host authorizes the requester before binding a connection.
#[derive(Clone, Debug)]
pub struct ToolsetRequest {
    pub start: RunStart,
    pub name: String,
    /// Untrusted selector. Verify access against the original requester.
    pub account: Option<String>,
}
impl ToolsetRequest {
    #[must_use]
    pub fn requested_by(&self) -> Option<&Author> {
        self.start.requested_by()
    }
    #[must_use]
    pub fn account(&self) -> Option<&str> {
        self.account.as_deref()
    }
}

/// Only application code can construct a layer. The definition cannot remove its constraints.
#[derive(Default)]
#[must_use]
pub struct AgentLayer {
    instructions: Vec<Instruction>,
    tools: Vec<Tool>,
    sets: Vec<Set>,
    skills: Vec<Skill>,
    sources: Vec<Arc<dyn ContextSource>>,
    background_agents: Vec<AgentKey>,
    model: Option<String>,
    params: Option<ModelParams>,
}
impl AgentLayer {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn instruction(mut self, v: Instruction) -> Self {
        self.instructions.push(v);
        self
    }
    pub fn tool(mut self, v: impl IntoTool) -> Self {
        self.tools.push(v.into_tool());
        self
    }
    pub fn toolset(mut self, v: impl Toolset) -> Self {
        self.sets.push(Arc::new(v));
        self
    }
    pub fn skill(mut self, v: Skill) -> Self {
        self.skills.push(v);
        self
    }
    pub fn context_source(mut self, v: impl ContextSource) -> Self {
        self.sources.push(Arc::new(v));
        self
    }
    /// Bind a host-approved lead for this assembly. It need not be selectable
    /// in a shared definition. A conflicting declaration fails at build time.
    pub fn background_agent(mut self, lead: impl Into<AgentKey>) -> Self {
        self.background_agents.push(lead.into());
        self
    }
    pub fn model(mut self, v: impl Into<String>) -> Self {
        self.model = Some(v.into());
        self
    }
    pub fn params(mut self, v: ModelParams) -> Self {
        self.params = Some(v);
        self
    }
    #[must_use]
    pub fn apply(self, mut b: AgentBuilder) -> AgentBuilder {
        b.add_sources(self.sources);
        for key in self.background_agents {
            b = b.background_agent(key);
        }
        if let Some(m) = self.model {
            b = b.model(m);
        }
        if let Some(p) = self.params {
            b = b.params(p);
        }
        for i in self.instructions {
            b = b.instruction(i);
        }
        b.tools(self.tools).toolsets(self.sets).skills(self.skills)
    }
}

enum Connection {
    Shared(Set),
    Dynamic(ToolsetProvider),
}

#[derive(Default)]
struct Entries {
    tools: BTreeMap<String, Vec<Tool>>,
    sets: BTreeMap<String, Connection>,
    skills: BTreeMap<String, SkillToolset>,
    skill_only: BTreeSet<String>,
    models: BTreeMap<String, ModelRef>,
    background_agents: BTreeSet<AgentKey>,
}
/// Implementations that an agent definition can select by name.
/// Store the definitions and their revisions in [`super::AgentStore`].
/// Clones share the same immutable registry.
#[derive(Clone, Default)]
pub struct AgentCatalog(Arc<Entries>);

/// Registers resources for an [`AgentCatalog`] and checks for duplicate names at build time.
#[derive(Default)]
#[must_use]
pub struct AgentCatalogBuilder {
    entries: Entries,
    errors: Vec<AgentIssue>,
}
impl AgentCatalogBuilder {
    fn registered(&mut self, key: String, duplicate: bool) {
        if duplicate || key.trim().is_empty() {
            self.errors.push(AgentIssue {
                path: key,
                code: "INVALID_REGISTRATION".into(),
                message: "duplicate or empty name".into(),
            });
        }
    }
    fn register_tools(mut self, key: String, tools: Vec<Tool>) -> Self {
        let duplicate = self.entries.tools.insert(key.clone(), tools).is_some();
        self.registered(key, duplicate);
        self
    }
    pub fn tool(self, t: impl IntoTool) -> Self {
        let t = t.into_tool();
        self.register_tools(t.name().to_owned(), vec![t])
    }
    pub fn tools<T: IntoTool>(self, ts: impl IntoIterator<Item = T>) -> Self {
        ts.into_iter().fold(self, Self::tool)
    }
    pub fn tool_group(self, group: ToolGroup) -> Self {
        self.register_tools(group.namespace().to_owned(), group.into_tools())
    }
    /// Reject drafts selecting this tool, group or toolset as a default.
    /// A Skill may still reference its exact model-facing names.
    pub fn skill_only(mut self, name: impl Into<String>) -> Self {
        self.entries.skill_only.insert(name.into());
        self
    }
    pub fn skill(mut self, skill: impl Into<SkillToolset>) -> Self {
        let binding = skill.into();
        let key = binding.skill().name().to_owned();
        let duplicate = self.entries.skills.insert(key.clone(), binding).is_some();
        self.registered(key, duplicate);
        self
    }
    pub fn skills<T: Into<SkillToolset>>(self, skills: impl IntoIterator<Item = T>) -> Self {
        skills.into_iter().fold(self, Self::skill)
    }
    fn set(mut self, key: String, set: Connection) -> Self {
        let duplicate = self.entries.sets.insert(key.clone(), set).is_some();
        self.registered(key, duplicate);
        self
    }
    pub fn toolset(self, t: impl Toolset) -> Self {
        self.set(t.name().to_owned(), Connection::Shared(Arc::new(t)))
    }
    /// Resolve a toolset per execution, including when resuming on another worker.
    /// Checking a definition does not call the provider. A skill can refer to individual
    /// `name__member` tools directly, without adding `name` to the agent's
    /// ordinary toolsets. To also expose ordinary members of this provider,
    /// explicitly select them in the toolset reference's `tools` list.
    pub fn toolset_provider<F, Fut, T>(self, name: impl Into<String>, f: F) -> Self
    where
        F: Fn(ToolsetRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<T>, ResolveError>> + Send + 'static,
        T: Toolset,
    {
        self.set(
            name.into(),
            Connection::Dynamic(Arc::new(move |r| {
                f(r).map(|v| v.map(|s| s.map(|t| Arc::new(t) as Set)))
                    .boxed()
            })),
        )
    }
    /// Allow definitions to select this logical background lead. Registration
    /// is independent of the runtime's model-initiated task admission policy.
    pub fn background_agent(mut self, lead: impl Into<AgentKey>) -> Self {
        let key = lead.into();
        if key.validate().is_err() || !self.entries.background_agents.insert(key) {
            self.errors.push(AgentIssue {
                path: "background_agent".into(),
                code: "INVALID_REGISTRATION".into(),
                message: "duplicate or invalid background lead".into(),
            });
        }
        self
    }
    pub fn model(
        mut self,
        alias: impl Into<String>,
        provider: impl Into<String>,
        name: impl Into<String>,
    ) -> Self {
        let key = alias.into();
        let duplicate = self
            .entries
            .models
            .insert(
                key.clone(),
                ModelRef::Named {
                    provider: provider.into(),
                    name: name.into(),
                },
            )
            .is_some();
        self.registered(key, duplicate);
        self
    }
    pub fn build(mut self) -> SpecResult<AgentCatalog> {
        for key in &self.entries.skill_only {
            if self.entries.tools.contains_key(key) == self.entries.sets.contains_key(key) {
                self.errors.push(AgentIssue {
                    path: key.clone(),
                    code: "INVALID_REGISTRATION".into(),
                    message: "unknown or ambiguous skill-only registration".into(),
                });
            }
        }
        for key in self.entries.sets.keys() {
            if crate::check_toolset_name(key).is_err() {
                self.errors.push(AgentIssue {
                    path: key.clone(),
                    code: "INVALID_TOOLSET".into(),
                    message: "invalid toolset name".into(),
                });
            }
        }
        let mut names = BTreeSet::new();
        for t in self.entries.tools.values().flatten() {
            if !names.insert(t.name()) {
                self.errors.push(AgentIssue {
                    path: t.name().into(),
                    code: "DUPLICATE_TOOL".into(),
                    message: "member appears in multiple registrations".into(),
                });
            }
        }
        for (alias, model) in &self.entries.models {
            if let ModelRef::Named { provider, name } = model
                && (alias.contains(':')
                    || provider.trim().is_empty()
                    || crate::limits::check_provider_name(provider).is_err()
                    || name.trim().is_empty())
            {
                self.errors.push(AgentIssue {
                    path: alias.clone(),
                    code: "INVALID_MODEL".into(),
                    message: "invalid model registration".into(),
                });
            }
        }
        if self.errors.is_empty() {
            Ok(AgentCatalog(Arc::new(self.entries)))
        } else {
            Err(AgentSpecError {
                issues: self.errors,
            })
        }
    }
}

impl AgentCatalog {
    pub fn builder() -> AgentCatalogBuilder {
        AgentCatalogBuilder::default()
    }
    /// List registered names without calling providers or revealing endpoints or secrets.
    /// A `toolsets` entry has `connector: true` for a per-run provider and `false` for a
    /// shared toolset. Entries with `skill_only: true` are unavailable as defaults.
    /// The app filters this list before publication.
    #[must_use]
    pub fn inventory(&self) -> CatalogInventory<'_> {
        let entries = &self.0;
        let tools = entries
            .tools
            .iter()
            .map(|(name, group)| CatalogTool {
                name,
                skill_only: entries.skill_only.contains(name),
                members: group
                    .iter()
                    .map(|tool| CatalogMember {
                        name: tool.name(),
                        description: tool.description(),
                        permission: tool.permission_mode(),
                    })
                    .collect(),
            })
            .collect();
        let skills = entries
            .skills
            .values()
            .map(|binding| CatalogSkill {
                name: binding.skill().name(),
                description: binding.skill().description(),
                tools: binding.tool_names().collect(),
                toolsets: binding.toolset_names().collect(),
                approval: binding.skill().read_approval().is_some(),
            })
            .collect();
        let toolsets = entries
            .sets
            .iter()
            .map(|(name, connection)| CatalogToolset {
                name,
                connector: matches!(connection, Connection::Dynamic(_)),
                skill_only: entries.skill_only.contains(name),
                policy: match connection {
                    Connection::Shared(set) => set.declared_policy(),
                    Connection::Dynamic(_) => None,
                },
            })
            .collect();
        CatalogInventory {
            models: &entries.models,
            background_agents: &entries.background_agents,
            tools,
            skills,
            toolsets,
        }
    }

    fn references(&self, s: &AgentSpec) -> SpecResult<ModelRef> {
        let mut issues = vec![];
        let mut check = |ok: bool, path: String, code: &str, name: &str| {
            if !ok {
                issues.push(AgentIssue {
                    path,
                    code: code.into(),
                    message: format!("invalid or unavailable reference: {name}"),
                });
            }
        };
        if let Some(lead) = &s.background_agent {
            check(
                self.0.background_agents.contains(lead),
                "background_agent".into(),
                "UNKNOWN_AGENT",
                lead.as_str(),
            );
        }
        for (i, r) in s.tools.iter().enumerate() {
            check(
                self.0.tools.contains_key(r.name()) && !self.0.skill_only.contains(r.name()),
                format!("tools[{i}]"),
                "UNKNOWN_TOOL",
                r.name(),
            );
        }
        for (i, r) in s.skills.iter().enumerate() {
            check(
                self.0.skills.contains_key(r.name()),
                format!("skills[{i}]"),
                "UNKNOWN_SKILL",
                r.name(),
            );
        }
        let mut seen = BTreeSet::new();
        for (i, r) in s.toolsets.iter().enumerate() {
            let set = self.0.sets.get(r.name());
            check(
                set.is_some() && !self.0.skill_only.contains(r.name()),
                format!("toolsets[{i}]"),
                "UNKNOWN_TOOLSET",
                r.name(),
            );
            check(
                seen.insert(r.name()),
                format!("toolsets[{i}]"),
                "DUPLICATE_TOOLSET",
                r.name(),
            );
            if r.options().is_some_and(|o| o.account.is_some()) {
                check(
                    matches!(set, Some(Connection::Dynamic(_))),
                    format!("toolsets[{i}].account"),
                    "STATIC_CONNECTION",
                    r.name(),
                );
            }
        }
        let model = match &s.model {
            ModelRef::Named { .. } => Some(&s.model),
            ModelRef::Alias(alias) => {
                let m = self.0.models.get(alias);
                check(m.is_some(), "model".into(), "UNKNOWN_MODEL", alias);
                m
            }
        };
        if !issues.is_empty() {
            return Err(AgentSpecError { issues });
        }
        model
            .cloned()
            .ok_or_else(|| AgentSpecError::invalid("missing model"))
    }

    /// Resolve and validate without invoking connection or skill loaders.
    pub fn check(&self, s: &AgentSpec) -> SpecResult<AgentResources> {
        self.prepare(s, None).map(|(_, uses)| uses)
    }

    /// Inspect the default and per-skill tools without calling providers or loaders.
    /// An unrestricted toolset remains a wildcard. This does not grant access to
    /// any account or describe the tools currently exposed to a model.
    pub fn tool_requirements(&self, spec: &AgentSpec) -> SpecResult<ToolRequirements> {
        self.prepare_with_tools(spec, None).map(|(_, tools)| tools)
    }

    #[doc(hidden)]
    pub fn prepare_with_tools(
        &self,
        s: &AgentSpec,
        runtime: Option<(&DataMap, bool)>,
    ) -> SpecResult<(AgentBuilder, ToolRequirements)> {
        let mut origins = Origins::default();
        let (builder, uses) = self.resolve(s, runtime, Some(&mut origins))?;
        Ok((
            builder,
            ToolRequirements {
                resources: uses,
                defaults: origins.defaults,
                by_skill: origins.by_skill,
            },
        ))
    }

    #[doc(hidden)]
    pub fn prepare(
        &self,
        s: &AgentSpec,
        runtime: Option<(&DataMap, bool)>,
    ) -> SpecResult<(AgentBuilder, AgentResources)> {
        self.resolve(s, runtime, None)
    }

    fn resolve(
        &self,
        s: &AgentSpec,
        runtime: Option<(&DataMap, bool)>,
        mut origins: Option<&mut Origins>,
    ) -> SpecResult<(AgentBuilder, AgentResources)> {
        s.validate()?;
        let model = self.references(s)?;
        let ModelRef::Named { provider, name } = &model else {
            return Err(AgentSpecError::invalid("unknown alias"));
        };
        let mut uses = s.declared_resources();
        let mut b = Agent::builder(s.key.clone())
            .instructions(&s.instructions)
            .model(format!("{provider}:{name}"))
            .params((&s.params).into());
        uses.model = Some(model);
        uses.tools.clear();
        if let Some(lead) = &s.background_agent {
            b = b.background_agent(lead.clone());
        }
        if let Some(n) = &s.name {
            b = b.name(n);
        }
        if let Some(n) = s.max_steps {
            b = b.max_steps(n);
        }
        if let Some(n) = s.max_tool_calls {
            b = b.max_tool_calls(n);
        }
        for (name, n) in &s.tool_call_limits {
            b = b.tool_call_limit(name, *n);
        }
        b = self.bind_tools(s, b, &mut uses)?;
        if let Some(sources) = &mut origins {
            sources.defaults.tools.clone_from(&uses.tools);
            sources.defaults.members.clone_from(&uses.members);
        }
        b = self.bind_skills(s, b, &mut uses, origins.as_deref_mut());
        b = self.bind_toolsets(s, b, &mut uses, origins)?;
        validate_limits(s, &uses)?;
        for r in &s.subagents {
            let mut child = Subagent::new(r.key.clone())
                .description(r.description.as_deref().unwrap_or(r.key.as_str()))
                .context(r.context);
            if let Some(duration) = r.duration()? {
                child = child.timeout(duration);
            }
            b = b.subagent(child);
        }
        let agent = b.clone().build().map_err(AgentSpecError::invalid)?;
        for set in agent.toolsets() {
            if b.skill_sources().contains_key(set.name())
                && agent
                    .skill_toolsets()
                    .iter()
                    .any(|binding| binding.toolset_names().any(|name| name == set.name()))
            {
                // A whole toolset bound to a skill must not supply a second
                // implementation for another skill's dynamic member.
                return Err(AgentSpecError::one(
                    "skills",
                    "DUPLICATE_TOOLSET",
                    set.name(),
                ));
            }
            if let Some(account) = set.account() {
                uses.connections.insert(set.name().into(), account.into());
            }
            if set.requires_approval() {
                uses.approval_required.insert(format!("{}__*", set.name()));
            }
        }
        for t in agent.tools() {
            check_local(t, runtime)?;
            uses.include_local(t);
        }
        Ok((b, uses))
    }

    fn bind_toolsets(
        &self,
        s: &AgentSpec,
        mut b: AgentBuilder,
        uses: &mut AgentResources,
        mut origins: Option<&mut Origins>,
    ) -> SpecResult<AgentBuilder> {
        for (i, r) in s.toolsets.iter().enumerate() {
            let mixed = b.skill_sources().contains_key(r.name());
            let members = r.options().and_then(|v| v.tools.as_ref());
            // Unbounded defaults would silently expose every skill-only member.
            if (mixed && members.is_none())
                || s.skills.iter().any(|skill| {
                    self.0.skills[skill.name()]
                        .toolset_names()
                        .any(|name| name == r.name())
                })
            {
                return Err(AgentSpecError::one(
                    format!("toolsets[{i}]"),
                    "DUPLICATE_TOOLSET",
                    r.name(),
                ));
            }
            if let Some(members) = members {
                for member in members {
                    let name = format!("{}__{member}", r.name());
                    if let Some(sources) = &mut origins {
                        sources.defaults.tools.insert(name.clone());
                    }
                    if mixed {
                        b.default_member(name.clone());
                    }
                    if !uses.tools.insert(name) && !mixed {
                        return Err(AgentSpecError::one(
                            format!("toolsets[{i}].tools"),
                            "DUPLICATE_TOOL",
                            member,
                        ));
                    }
                }
            }
            if let Connection::Shared(set) = &self.0.sets[r.name()] {
                let bound = narrow(set.clone(), r, &b);
                b = b.toolset(bound);
            }
        }
        Ok(b)
    }

    fn bind_tools(
        &self,
        s: &AgentSpec,
        mut b: AgentBuilder,
        uses: &mut AgentResources,
    ) -> SpecResult<AgentBuilder> {
        for (i, r) in s.tools.iter().enumerate() {
            let approval = r.options().is_some_and(|o| o.approval);
            if approval {
                uses.approval_required.remove(r.name());
            }
            for t in &self.0.tools[r.name()] {
                if !uses.tools.insert(t.name().into()) {
                    return Err(AgentSpecError::one(
                        format!("tools[{i}]"),
                        "DUPLICATE_TOOL",
                        t.name(),
                    ));
                }
                b = b.tool(if approval {
                    uses.approval_required.insert(t.name().into());
                    t.clone().require_approval()
                } else {
                    t.clone()
                });
            }
        }
        Ok(b)
    }

    fn bind_skills(
        &self,
        s: &AgentSpec,
        mut b: AgentBuilder,
        uses: &mut AgentResources,
        mut origins: Option<&mut Origins>,
    ) -> AgentBuilder {
        let mut selected = uses.tools.clone();
        for r in &s.skills {
            let mut binding = self.0.skills[r.name()].clone();
            if r.options().is_some_and(|o| o.preload) {
                binding.skill = binding.skill.preload();
            }
            if binding.skill.is_preloaded() {
                uses.preloaded_skills.insert(r.name().into());
            }
            let mut source = origins.as_mut().map(|sources| {
                let selected = sources.by_skill.entry(r.name().into()).or_default();
                selected
                    .tools
                    .extend(binding.tool_names().map(str::to_owned));
                selected.members.extend(
                    binding
                        .toolset_names()
                        .map(|n| (n.into(), ToolsetSelection::All)),
                );
                selected
            });
            for name in binding.toolset_names() {
                uses.members.insert(name.into(), ToolsetSelection::All);
            }
            uses.tools.extend(binding.tool_names().map(str::to_owned));
            for name in binding.skill().tool_refs() {
                if let Some(t) = self
                    .0
                    .tools
                    .values()
                    .flatten()
                    .find(|tool| tool.name() == name)
                {
                    if selected.insert(name.clone()) {
                        b = b.tool(t.clone()).skill_only(name);
                    }
                } else if let Some((prefix, member)) = crate::split_toolset_tool(name)
                    && let Some(set) = self.0.sets.get(prefix)
                {
                    // Record a member only after resolving it to a source. A local
                    // candidate may itself have a double underscore in its name.
                    for members in std::iter::once(&mut uses.members)
                        .chain(source.as_mut().map(|s| &mut s.members))
                    {
                        members
                            .entry(prefix.into())
                            .or_insert_with(|| ToolsetSelection::Selected(BTreeSet::new()))
                            .select(member);
                    }
                    if let Connection::Shared(source) = set
                        && !b.skill_sources().contains_key(prefix)
                        && !s.toolsets.iter().any(|r| r.name() == prefix)
                    {
                        b = b.toolset(source.clone());
                    }
                    b.reserve_skill_source(prefix).insert(member.to_owned());
                }
            }
            b = b.skill(binding);
        }
        b
    }

    /// Advanced assembly for custom resolvers that manage their own pre-connection checks.
    pub async fn assemble_for_resolver(
        &self,
        s: &AgentSpec,
        start: &RunStart,
    ) -> Result<AgentBuilder, ResolveError> {
        if start.agent() != &s.key {
            return Err(ResolveError::new("agent key differs from requested key"));
        }
        let (builder, _) = self.prepare(s, None)?;
        self.connect(builder, s, start).await
    }

    #[doc(hidden)]
    pub async fn connect(
        &self,
        mut b: AgentBuilder,
        s: &AgentSpec,
        start: &RunStart,
    ) -> Result<AgentBuilder, ResolveError> {
        let ordinary = s.toolsets.iter().map(|r| (r.name(), Some(r)));
        let scoped = b
            .skill_sources()
            .keys()
            .filter(|name| !s.toolsets.iter().any(|r| r.name() == *name))
            .map(|name| (name.as_str(), None));
        let pending = ordinary.chain(scoped).filter_map(|(name, reference)| {
            let Connection::Dynamic(f) = self.0.sets.get(name)? else {
                return None;
            };
            // The host layer must not silently supply a different account
            // if the requested connection is unavailable.
            let occupied = b.has_toolset(name);
            let request = ToolsetRequest {
                start: start.clone(),
                name: name.into(),
                account: reference.and_then(|r| r.options()?.account.clone()),
            };
            Some(async move {
                if occupied {
                    return Err(ResolveError::new(format!("duplicate toolset {name}")));
                }
                let expected = request.account.clone();
                let selected = f(request)
                    .await
                    .map_err(|_| ResolveError::new(format!("toolset provider {name} failed")))?;
                match selected {
                    Some(set)
                        if set.name() == name
                            && set.account().is_some_and(|id| {
                                !id.trim().is_empty() && expected.as_ref().is_none_or(|e| e == id)
                            }) =>
                    {
                        Ok(Some((set, reference)))
                    }
                    None if expected.is_none() => Ok(None),
                    _ => Err(ResolveError::new(format!(
                        "unavailable or mismatched connection {name}"
                    ))),
                }
            })
        });
        for (set, reference) in try_join_all(pending).await?.into_iter().flatten() {
            if let Some(reference) = reference {
                let bound = narrow(set, reference, &b);
                b = b.toolset(bound);
            } else {
                b = b.toolset(set);
            }
        }
        Ok(b)
    }
}
fn narrow(inner: Set, r: &super::Reference<super::ToolsetRef>, builder: &AgentBuilder) -> Narrowed {
    Narrowed {
        inner,
        members: r
            .options()
            .and_then(|o| o.tools.as_ref())
            .map(|ts| ts.iter().cloned().collect()),
        additional: builder
            .skill_sources()
            .get(r.name())
            .cloned()
            .unwrap_or_default(),
        approval: r.options().is_some_and(|o| o.approval),
    }
}
fn check_local(t: &Tool, runtime: Option<(&DataMap, bool)>) -> SpecResult<()> {
    if let Some((data, strict)) = runtime {
        if strict && t.is_undeclared() {
            return Err(AgentSpecError::one(
                "tools",
                "UNDECLARED_PERMISSION",
                t.name(),
            ));
        }
        if let Some(req) = t.missing_data(data) {
            return Err(AgentSpecError::one(
                "tools",
                "MISSING_DATA",
                format!("{} requires {req}", t.name()),
            ));
        }
    }
    Ok(())
}

fn validate_limits(s: &AgentSpec, uses: &AgentResources) -> SpecResult<()> {
    for name in s.tool_call_limits.keys() {
        let remote = crate::split_toolset_tool(name).is_some_and(|(prefix, _)| {
            matches!(uses.members.get(prefix), Some(ToolsetSelection::All))
        });
        let builtin = (matches!(name.as_str(), "read_skill" | "read_skill_file")
            && !s.skills.is_empty())
            || (name == "delegate_task" && !s.subagents.is_empty())
            || (s.background_agent.is_some() && crate::agent::is_background_tool(name));
        if !uses.tools.contains(name) && !remote && !builtin {
            return Err(AgentSpecError::one(
                format!("tool_call_limits.{name}"),
                "UNKNOWN_TOOL",
                name,
            ));
        }
    }
    Ok(())
}
