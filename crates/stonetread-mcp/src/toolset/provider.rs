//! A server's HTTP settings outlive the account selected for a single run.
use super::{
    CredentialFn, CredentialRequest, GateFn, McpCheckPhase, McpToolset, McpToolsetConfig,
    ProtocolRevision, Recheck,
};
use futures::future::BoxFuture;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use stonetread_core::{
    Author, Error, PermissionDecision, ResolveError, ToolContext, ToolEffect, ToolError,
    ToolsetCall, ToolsetPolicy, ToolsetTool, definition::ToolsetRequest,
};

/// Shared settings for an already running Streamable HTTP server.
/// A provider only gets the connection and tools selected for this request.
/// Credentials stay in the application's loader.
///
/// ```no_run
/// use stonetread_core::{Author, ResolveError, definition::{AgentCatalog, ToolsetRequest}};
/// use stonetread_mcp::{McpBinding, McpServer};
/// # fn example() -> Result<(), stonetread_core::definition::AgentSpecError> {
/// let mut catalog = AgentCatalog::builder();
/// for server in [
///     McpServer::new("calendar", "https://calendar.example/mcp").tools(["lookup"]),
///     McpServer::new("library", "https://books.example/mcp").tools(["lookup"]),
/// ] {
///     catalog = catalog.toolset_provider(server.name(), server.provider(resolve));
/// }
/// let catalog = catalog.build()?;
/// # Ok(()) }
/// async fn resolve(request: ToolsetRequest) -> Result<Option<McpBinding>, ResolveError> {
///     let owner = Author::user("sam");
///     if request.requested_by() != Some(&owner) {
///         return Ok(None);
///     }
///     let id = format!("{}-sam", request.name);
///     let binding = McpBinding::new(id, owner, |_request| async {
///         // Load a current credential for this verified connection.
///         Ok(Some("example-only".to_owned()))
///     }).tools(["lookup"]);
///     Ok(Some(binding))
/// }
/// ```
#[derive(Clone)]
#[must_use]
pub struct McpServer {
    config: McpToolsetConfig,
    revision: ProtocolRevision,
    ca: Option<Arc<str>>,
    isolated: bool,
    retry: bool,
}

impl McpServer {
    pub fn new(name: impl Into<String>, url: impl Into<String>) -> Self {
        Self::configured(McpToolsetConfig::new(name, url))
    }

    fn configured(config: McpToolsetConfig) -> Self {
        Self {
            config,
            revision: ProtocolRevision::default(),
            ca: None,
            isolated: false,
            retry: true,
        }
    }

    /// Validate non-secret HTTP settings before publishing a server.
    /// A shared configuration cannot select an account. A configured fixed
    /// destination applies to every binding on this server.
    pub fn from_config(config: McpToolsetConfig) -> stonetread_core::Result<Self> {
        config.validate()?;
        if config.account.is_some() || config.account_owner.is_some() {
            return Err(Error::invalid_argument(
                "a shared MCP server cannot bind an account",
            ));
        }
        Ok(Self::configured(config))
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.config.name
    }

    /// An upper bound on the members a binding can supply.
    pub fn tools(mut self, names: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.config.tools = Some(names.into_iter().map(Into::into).collect());
        self
    }

    /// An additional restriction on every connection. A conflict between
    /// independent approval terms fails closed.
    pub fn policy(mut self, policy: ToolsetPolicy) -> Self {
        self.config.policy = Some(policy);
        self
    }

    pub fn protocol_revision(mut self, revision: ProtocolRevision) -> Self {
        self.revision = revision;
        self
    }

    pub fn isolated_http_session(mut self, enabled: bool) -> Self {
        self.isolated = enabled;
        self
    }

    pub fn tls_ca_pem(mut self, pem: impl Into<String>) -> Self {
        self.ca = Some(Arc::from(pem.into()));
        self
    }

    pub fn retry_calls(mut self, retry: bool) -> Self {
        self.retry = retry;
        self
    }

    /// Build a registration callback without loading any credentials.
    /// The host authenticates the original requester and verifies the selected
    /// connection on each resolution. Return `Ok(None)` to omit an optional
    /// toolset. A requested but unavailable account never falls back to another.
    pub fn provider<F, Fut>(
        &self,
        resolve: F,
    ) -> impl Fn(ToolsetRequest) -> BoxFuture<'static, Result<Option<McpToolset>, ResolveError>>
    + Clone
    + Send
    + Sync
    + use<F, Fut>
    where
        F: Fn(ToolsetRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<McpBinding>, ResolveError>> + Send + 'static,
    {
        let server = Arc::new(self.clone());
        let resolve = Arc::new(resolve);
        move |request| {
            let server = server.clone();
            let resolve = resolve.clone();
            Box::pin(async move {
                let agent = request.start.agent().clone();
                let unavailable = || ResolveError::not_found(&agent);
                if request.name != server.name() || request.requested_by().is_none() {
                    return Err(unavailable());
                }
                let selector = request.account().map(str::to_owned);
                let Some(binding) = resolve(request).await.map_err(|_| unavailable())? else {
                    return if selector.is_none() {
                        Ok(None)
                    } else {
                        Err(unavailable())
                    };
                };
                if selector.as_ref().is_some_and(|id| *id != binding.id) {
                    return Err(unavailable());
                }
                server.bind(binding).map(Some).map_err(|_| unavailable())
            })
        }
    }

    /// Build the toolset directly when the host must select the endpoint
    /// and its non-secret headers after resolving the connection.
    ///
    /// Verify the requester, endpoint, selected connection and owner before
    /// calling this method. [`Self::provider`] additionally checks a selection
    /// from the agent definition when the endpoint is known at registration.
    pub fn bind(&self, mut binding: McpBinding) -> stonetread_core::Result<McpToolset> {
        self.config.validate()?;
        if binding.gate.is_some() && binding.policy.is_some() {
            return Err(Error::invalid_argument(
                "a binding cannot combine policy and gate",
            ));
        }
        if let Some(policy) = &binding.policy {
            policy.validate(self.name(), Some(&binding.tools))?;
        }
        if let Some(allowed) = &self.config.tools {
            binding.tools.retain(|name| allowed.contains(name));
        }
        if binding.tools.is_empty() {
            return Err(Error::invalid_argument(
                "no authorized tools on this binding",
            ));
        }
        let mut config = self.config.clone();
        let ceiling = config.policy.take();
        config.tools = Some(binding.tools);
        let mut builder = McpToolset::from_config(config)
            .protocol_revision(self.revision)
            .isolated_http_session(self.isolated)
            .retry_calls(self.retry);
        builder.ca_pem.clone_from(&self.ca);
        if let Some(target) = binding.target {
            if self
                .config
                .target
                .as_ref()
                .is_some_and(|fixed| *fixed != target)
            {
                return Err(Error::invalid_argument(
                    "a binding cannot change the server's fixed target",
                ));
            }
            builder = builder.target(target);
        }
        builder.effects = binding.effects;
        builder.observe_only = binding.observe_only;
        builder.recheck = binding.recheck;
        let name = self.name().to_owned();
        let policy = binding.policy.unwrap_or_default();
        let gate = binding.gate;
        builder = builder.gate(move |tool, args, cx| {
            // No trust in read-only hints without proof that the listing is fresh.
            let server = ceiling.as_ref().map_or(PermissionDecision::Open, |p| {
                p.evaluate(&name, tool, args, true)
            });
            if matches!(server, PermissionDecision::Deny(_)) {
                return server;
            }
            let current = match &gate {
                Some(f) => f(tool, args, cx),
                None => policy.evaluate(&name, tool, args, true),
            };
            match (server, current) {
                (PermissionDecision::Open, other) | (other, PermissionDecision::Open) => other,
                (_, denied @ PermissionDecision::Deny(_)) => denied,
                (a, b) if a == b => a,
                _ => PermissionDecision::deny("incompatible MCP authorization terms"),
            }
        });
        match binding.credential {
            None => builder.for_account_without_bearer(binding.id, binding.owner),
            Some(load) => builder.for_account(binding.id, binding.owner, move |req| load(req)),
        }
        .build()
    }
}

/// Application-verified access to one server for this run. A binding
/// requires an explicit list of tools. The default asks on every call.
#[must_use]
pub struct McpBinding {
    id: String,
    owner: Author,
    target: Option<stonetread_core::ToolTarget>,
    credential: Option<CredentialFn>,
    tools: Vec<String>,
    effects: BTreeMap<String, ToolEffect>,
    observe_only: BTreeSet<String>,
    policy: Option<ToolsetPolicy>,
    gate: Option<GateFn>,
    recheck: Option<Recheck>,
}

impl McpBinding {
    /// Do not cache a bearer in the definition. The loader must check
    /// current access on every listing and call. Missing credentials fail
    /// closed and credential diagnostics are never returned to the model.
    pub fn new<F, Fut>(id: impl Into<String>, owner: Author, load: F) -> Self
    where
        F: Fn(CredentialRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<String>, ToolError>> + Send + 'static,
    {
        let mut binding = Self::without_bearer(id, owner);
        binding.credential = Some(Arc::new(move |request| {
            let loaded = load(request);
            Box::pin(async move {
                let Some(value) = loaded.await.ok().flatten().filter(|v| !v.trim().is_empty())
                else {
                    return Err(ToolError::new("MCP credential unavailable"));
                };
                Ok(Some(value))
            })
        }));
        binding
    }

    /// Bind an owner-only server explicitly configured to use no bearer.
    pub fn without_bearer(id: impl Into<String>, owner: Author) -> Self {
        Self {
            id: id.into(),
            owner,
            target: None,
            credential: None,
            tools: Vec::new(),
            effects: BTreeMap::new(),
            observe_only: BTreeSet::new(),
            policy: None,
            gate: None,
            recheck: None,
        }
    }

    /// Bind the execution destination independently of the authenticated connection.
    pub fn target(mut self, target: stonetread_core::ToolTarget) -> Self {
        self.target = Some(target);
        self
    }

    pub fn tools(mut self, names: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.tools = names.into_iter().map(Into::into).collect();
        self
    }

    pub fn effect(mut self, name: impl Into<String>, effect: ToolEffect) -> Self {
        self.effects.insert(name.into(), effect);
        self
    }

    pub fn observe_only_on_unknown(
        mut self,
        names: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.observe_only.extend(names.into_iter().map(Into::into));
        self
    }

    pub fn policy(mut self, policy: ToolsetPolicy) -> Self {
        self.policy = Some(policy);
        self
    }

    pub fn gate(
        mut self,
        f: impl Fn(&ToolsetTool, &Value, &ToolContext) -> PermissionDecision + Send + Sync + 'static,
    ) -> Self {
        self.gate = Some(Arc::new(f));
        self
    }

    pub fn recheck<F, Fut>(mut self, check: F) -> Self
    where
        F: Fn(McpCheckPhase, ToolsetCall, ToolContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = bool> + Send + 'static,
    {
        self.recheck = Some(Arc::new(move |phase, call, cx| {
            Box::pin(check(phase, call, cx))
        }));
        self
    }
}
