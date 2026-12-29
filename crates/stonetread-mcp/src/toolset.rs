//! `McpToolset`: the builder, the listing and the call (api.md "toolset";
//! skills-and-toolsets.md "toolset", "규칙", "MCP에서 쓰는 것").

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use http::{HeaderName, HeaderValue};
use rmcp::RoleClient;
use rmcp::model::{
    CallToolRequest, CallToolRequestParams, CancelledNotificationParam, ClientRequest, ErrorCode,
    ErrorData, ListToolsRequest, PaginatedRequestParams, RequestId, ServerResult, Tool,
};
use rmcp::service::{Peer, PeerRequestOptions};
use rmcp::{ServiceError, model::CacheScope};
use serde_json::{Map, Value};
use stonetread_core::{
    Author, Error, PermissionDecision, Result, RunStart, ToolAnnotations, ToolContext, ToolEffect,
    ToolError, Toolset, ToolsetCall, ToolsetCallError, ToolsetListing, ToolsetOutput,
    ToolsetPolicy, ToolsetTool,
};

use crate::config::McpToolsetConfig;
use crate::connect::{self, Conn, ProtocolRevision, Target, Transport};
use crate::credentials::{CredentialFn, CredentialPurpose, CredentialRequest};
use crate::outcome::{Failure, Step, is_too_large, sort_transport};
use crate::registry::{
    AccountKey, Chosen, ClientKey, FAILED_START_MEMORY, ListEntry, SlotState, registry,
};
use crate::render::{MAX_RESULT_BYTES, cut, render};

/// The most tools offered without `.tools([..])`.
const MAX_TOOLS: usize = 64;

/// A server that keeps handing out cursors is not followed for ever.
const MAX_LIST_PAGES: usize = 100;

/// The most tools one listing reads, over all its pages. A server that lists more
/// gives an unreadable list; the largest public servers list a few hundred.
pub(crate) const MAX_LISTED_TOOLS: usize = 1000;

/// Limits the combined JSON size of the tool listing. rmcp bounds each page separately.
pub(crate) const MAX_LIST_BYTES: usize = 8 * 1024 * 1024;

const UNREADABLE_LIST: &str = "the tool server's tool list could not be read";

fn default_client_info() -> (String, String) {
    (
        connect::DEFAULT_CLIENT_NAME.to_owned(),
        connect::DEFAULT_CLIENT_VERSION.to_owned(),
    )
}

type GateFn = Arc<dyn Fn(&ToolsetTool, &Value, &ToolContext) -> PermissionDecision + Send + Sync>;

/// Points where the host can withdraw a run's access to a tool or its answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McpCheckPhase {
    /// The request is ready to send, including after credential refresh.
    BeforeSend,
    /// The service received the request. A refusal here withholds the result.
    BeforeResult,
}

type Recheck =
    Arc<dyn Fn(McpCheckPhase, ToolsetCall, ToolContext) -> BoxFuture<'static, bool> + Send + Sync>;

/// The tools of an MCP server, reached over Streamable HTTP, as an agent's toolset.
///
/// The application's resolver can build one per run. By default the process shares
/// clients and lists. Isolated sessions and explicit bearer-free accounts opt out.
pub struct McpToolset {
    name: String,
    headers: HashMap<HeaderName, HeaderValue>,
    account_key: AccountKey,
    direct_http: Option<reqwest::Client>,
    isolated_http_session: bool,
    without_bearer: bool,
    account_owner: Option<Author>,
    credentials: Option<CredentialFn>,
    /// Sorted, deduplicated tool names, also used as the registry key.
    chosen: Chosen,
    idempotent: HashSet<String>,
    effects: BTreeMap<String, ToolEffect>,
    observe_only: BTreeSet<String>,
    gate: Option<GateFn>,
    recheck: Option<Recheck>,
    policy: ToolsetPolicy,
    warned_missing_rules: std::sync::Once,
    timeout: Duration,
}

/// Builds an [`McpToolset`]; see [`McpToolset::http`].
pub struct McpToolsetBuilder {
    config: McpToolsetConfig,
    effects: BTreeMap<String, ToolEffect>,
    observe_only: BTreeSet<String>,
    revision: ProtocolRevision,
    ca_pem: Option<Arc<str>>,
    retry_calls: bool,
    isolated_http_session: bool,
    without_bearer: bool,
    account_binding: Option<Result<(String, Author, CredentialFn)>>,
    credentials: Option<CredentialFn>,
    gate: Option<GateFn>,
    recheck: Option<Recheck>,
}

impl McpToolset {
    /// Configure the server at this URL, exposing tools with this name as prefix.
    pub fn http(name: impl Into<String>, url: impl Into<String>) -> McpToolsetBuilder {
        Self::from_config(McpToolsetConfig::new(name, url))
    }

    /// Start with the application's saved configuration, then bind its callbacks.
    #[must_use]
    pub fn from_config(config: McpToolsetConfig) -> McpToolsetBuilder {
        McpToolsetBuilder {
            config,
            effects: BTreeMap::new(),
            observe_only: BTreeSet::new(),
            revision: ProtocolRevision::default(),
            ca_pem: None,
            retry_calls: true,
            isolated_http_session: false,
            without_bearer: false,
            account_binding: None,
            credentials: None,
            gate: None,
            recheck: None,
        }
    }
}

impl McpToolsetBuilder {
    /// All account configurations default to MCP 2026-07-28. Select a fixed revision
    /// or explicitly enable negotiation with [`ProtocolRevision::Auto`].
    /// Auto negotiates once per connection and disables retries even with `retry_calls(true)`.
    #[must_use]
    pub fn protocol_revision(mut self, revision: ProtocolRevision) -> Self {
        self.revision = revision;
        self
    }

    /// Require a fresh server-issued HTTP session for each listing and each
    /// call. Only [`ProtocolRevision::V2025_11_25`] supports this option.
    /// Sessions never enter snapshots, caches or connection pools. A missing
    /// session, expiry or transport failure never retries a call.
    ///
    /// The caller verifies the owner and destination. For an agent or
    /// [`McpToolset::call_raw`], bind the owner, specify `tools` and set a gate.
    /// The requester and any approver must be that owner. The gate can run
    /// several times, including after a fresh listing and before exposing the
    /// result. Keep it free of side effects. A session ID is required on the initialization
    /// response and cannot be set by a header. Cleanup attempts one bounded
    /// DELETE on exit and does not change the outcome if it fails.
    ///
    /// ```no_run
    /// # use stonetread_core::{Author, ToolsetCallError};
    /// # use stonetread_mcp::{CallAccount, McpToolset, ProtocolRevision};
    /// # async fn inspect(owner: &Author) -> Result<(), ToolsetCallError> {
    /// let account = CallAccount::without_bearer("reports", owner.clone());
    /// let catalog = McpToolset::http("reports", "https://reports.example/mcp")
    ///     .protocol_revision(ProtocolRevision::V2025_11_25)
    ///     .isolated_http_session(true)
    ///     .tools(["track"])
    ///     .discover_once(account, owner)
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn isolated_http_session(mut self, enabled: bool) -> Self {
        self.isolated_http_session = enabled;
        self
    }

    /// Bind an explicit owner for a server that receives no Authorization
    /// header. Agent runs require explicit tools and a gate, and only the
    /// owner may request or approve calls. Listings are private even when
    /// the server advertises public caching. Use [`Self::for_account`] for
    /// a credential-protected endpoint.
    #[must_use]
    pub fn for_account_without_bearer(mut self, id: impl Into<String>, owner: Author) -> Self {
        self.without_bearer = true;
        self.for_account(id, owner, |_| std::future::ready(Ok(None)))
    }

    /// Trust only this one PEM root for an HTTPS endpoint. Proxies, redirects and HTTP
    /// transport retries are disabled. Supply the certificate itself, never a file path.
    #[must_use]
    pub fn tls_ca_pem(mut self, pem: impl Into<String>) -> Self {
        self.ca_pem = Some(Arc::from(pem.into()));
        self
    }

    /// With `false`, never replay a request on a redirect, HTTP 401, header mismatch or
    /// connection failure. This also turns off the toolset's idempotent retry hints.
    /// The default retains credential refresh and header negotiation.
    #[must_use]
    pub fn retry_calls(mut self, retry: bool) -> Self {
        self.retry_calls = retry;
        self
    }

    /// Bind the account, approving owner and credential provider together. This leaves
    /// the protocol unchanged. Set [`Self::protocol_revision`] before or after binding.
    /// Combining this with another account binding or separate account settings is an error.
    ///
    /// Use a connection ID verified for this endpoint and owner. Each provider captures
    /// that ID to select the credential. [`CredentialRequest::requested_by`] identifies the
    /// requester, who may differ from the owner or be absent. Check the caller's access to
    /// the bound connection in `load` before returning its credential.
    ///
    /// ```no_run
    /// use stonetread_core::{Agent, Author, Error, ToolError};
    /// use stonetread_mcp::{CredentialRequest, McpToolset};
    ///
    /// fn assistant<F, Fut>(
    ///     owner: Author, parcels_id: String, orders_id: String, load: F,
    /// ) -> Result<Agent, Error>
    /// where
    ///     F: Fn(String, CredentialRequest) -> Fut + Clone + Send + Sync + 'static,
    ///     Fut: Future<Output = Result<Option<String>, ToolError>> + Send + 'static,
    /// {
    ///     let connect = |name: &str, url: &str, connection_id: String| {
    ///         let load = load.clone();
    ///         McpToolset::http(name, url)
    ///             .for_account(connection_id.clone(), owner.clone(), move |request| {
    ///                 load(connection_id.clone(), request)
    ///             })
    ///             .build()
    ///     };
    ///     let parcels = connect("parcels", "https://parcels.example/mcp/", parcels_id)?;
    ///     let orders = connect("orders", "https://orders.example/mcp/", orders_id)?;
    ///     Agent::builder("assistant")
    ///         .model("model")
    ///         .toolsets([parcels, orders])
    ///         .build()
    /// }
    /// ```
    #[must_use]
    pub fn for_account<F, Fut>(
        mut self,
        label: impl Into<String>,
        owner: Author,
        credentials: F,
    ) -> Self
    where
        F: Fn(CredentialRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = std::result::Result<Option<String>, ToolError>> + Send + 'static,
    {
        self.account_binding = Some(if self.account_binding.is_some() {
            Err(Error::invalid_argument(
                "a toolset accepts only one account binding",
            ))
        } else {
            Ok((
                label.into(),
                owner,
                Arc::new(move |request| Box::pin(credentials(request))),
            ))
        });
        self
    }

    /// The application's function that gives the bearer token for a listing or a call, asked
    /// every time and, by default, once more after a 401. `Ok(None)` sends no token.
    /// An error is the call's `TOOLSET_UNAVAILABLE`, with its message, which the model reads.
    #[must_use]
    pub fn credentials<F, Fut>(mut self, f: F) -> Self
    where
        F: Fn(CredentialRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = std::result::Result<Option<String>, ToolError>> + Send + 'static,
    {
        self.credentials = Some(Arc::new(move |request| Box::pin(f(request))));
        self
    }

    /// A fixed header sent with every request. Not for secrets: `build()` refuses
    /// `Authorization`, cookies and the transport's own headers. A second value for the same
    /// name replaces the first.
    #[must_use]
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.config
            .headers
            .insert(name.into().to_ascii_lowercase(), value.into());
        self
    }

    /// Pin an immutable service destination in addition to the connection.
    #[must_use]
    pub fn target(mut self, target: stonetread_core::ToolTarget) -> Self {
        self.config.target = Some(target);
        self
    }

    /// The label of the account this toolset acts on. Not a secret; shown in questions.
    #[must_use]
    pub fn account(mut self, label: impl Into<String>) -> Self {
        self.config.account = Some(label.into());
        self
    }

    /// The account's owner, who approves its calls unless the application says otherwise.
    #[must_use]
    pub fn account_owner(mut self, owner: Author) -> Self {
        self.config.account_owner = Some(owner);
        self
    }

    /// Only these tools (bare names) are offered. Without it, every tool the server lists, up
    /// to 64. `.tools([])` offers nothing. A name the server does not list is named in a
    /// warning at each listing.
    #[must_use]
    pub fn tools<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.config.tools = Some(names.into_iter().map(Into::into).collect());
        self
    }

    /// The tools that may be called once more when a call's result is unknown. A name that is
    /// not among the offered tools is named in a warning at each listing.
    #[must_use]
    pub fn idempotent<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.config.idempotent = names.into_iter().map(Into::into).collect();
        self
    }

    /// Declare one tool's possible effect by bare name. This neither selects
    /// nor approves it. Server hints, caching and retries are independent.
    #[must_use]
    pub fn effect(mut self, name: impl Into<String>, effect: ToolEffect) -> Self {
        self.effects.insert(name.into(), effect);
        self
    }

    /// For these selected members, never send a second request to recover
    /// from a lost response. A task with a single owner approval may wait for
    /// the host to verify the original effect. The engine refuses resend
    /// approvals. Other unknown outcomes are final.
    ///
    /// A server error can follow a successful write. For these members
    /// only, a JSON-RPC error requires observation unless it explicitly
    /// refuses the method, arguments or parameter headers. A complete
    /// tool result with `isError: true` is still a reported failure.
    ///
    /// Use bare names from [`Self::tools`]. These members cannot also be
    /// idempotent. Their HTTP transport disables redirects and retries,
    /// independently of other members and [`Self::retry_calls`]. A new
    /// model call has its own ID. The host still deduplicates new requests.
    #[must_use]
    pub fn observe_only_on_unknown(
        mut self,
        names: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.observe_only.extend(names.into_iter().map(Into::into));
        self
    }

    /// Declare named rules and the fallback. Mutually exclusive with a custom gate.
    #[must_use]
    pub fn policy(mut self, policy: ToolsetPolicy) -> Self {
        self.config.policy = Some(policy);
        self
    }

    /// Revalidate the host's current access before dispatch and disclosure.
    ///
    /// The callback receives the bare tool name and arguments with the running
    /// context. Capture the verified connection and owner in the closure. A
    /// check can only restrict access, never authorize a call. Keep it free
    /// of side effects. False, timeout, cancellation and panic fail closed.
    /// A refusal after dispatch yields a final unknown, with no resend.
    ///
    /// The engine's original approval and grant checks still apply. This
    /// callback is for asynchronous application checks, including calls that
    /// used no remembered grant. A direct owner operation outside a runtime
    /// uses its own final check instead.
    #[must_use]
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

    /// An account-bound gate can run again before transmission and before
    /// disclosing results. It must be repeatable and free of side effects.
    /// The toolset's gate. Without it every call asks for approval ("Run {toolset}__{tool}?").
    #[must_use]
    pub fn gate(
        mut self,
        f: impl Fn(&ToolsetTool, &Value, &ToolContext) -> PermissionDecision + Send + Sync + 'static,
    ) -> Self {
        self.gate = Some(Arc::new(f));
        self
    }

    /// How long one call waits for its answer. It also bounds each call of the credential
    /// function, the whole start of a connection, and reading each page of the
    /// tool list. 30 seconds by default; zero is refused.
    #[must_use]
    pub fn timeout(mut self, d: Duration) -> Self {
        self.config.timeout = d;
        self
    }

    /// The name and version the client gives the server when it starts (MCP `clientInfo`).
    /// Without it, the neutral `mcp-client` and `0`: nothing tells a third-party server which
    /// framework the application is built on unless the application says so. Toolsets that
    /// name themselves differently do not share clients or lists.
    #[must_use]
    pub fn client_info(mut self, name: impl Into<String>, version: impl Into<String>) -> Self {
        self.config.client_info = Some((name.into(), version.into()));
        self
    }

    /// Checks the settings. `INVALID_ARGUMENT` for a name that is empty, holds `__` or ends in
    /// `_`, an address that is not http(s), a refused or malformed header, a credential
    /// function without an account label, a time limit of zero, an invalid TLS configuration,
    /// and an empty client name.
    pub fn build(self) -> Result<McpToolset> {
        self.build_inner(false)
    }

    fn check_effects(&self) -> Result<()> {
        for name in &self.observe_only {
            if self
                .config
                .tools
                .as_ref()
                .is_none_or(|names| !names.contains(name))
                || !stonetread_core::limits::is_model_tool_name(&format!(
                    "{}__{name}",
                    self.config.name
                ))
                || name.is_empty()
                || self.config.idempotent.contains(name)
            {
                return Err(Error::invalid_argument(
                    "observation requires an explicitly selected, non-idempotent member",
                ));
            }
        }
        for name in self.effects.keys() {
            // Direct discovery also supports names that cannot be exposed
            // unchanged in a model schema. The engine validates those separately.
            if name.trim().is_empty()
                || name.chars().any(char::is_control)
                || self
                    .config
                    .tools
                    .as_ref()
                    .is_some_and(|names| !names.contains(name))
            {
                return Err(Error::invalid_argument(
                    "effect requires a valid selected tool name",
                ));
            }
        }
        Ok(())
    }

    // Single operations obtain a scoped HTTP client only after verifying the credential.
    // The ordinary builder still validates its TLS configuration eagerly.
    fn build_inner(mut self, single_call: bool) -> Result<McpToolset> {
        self.check_effects()?;
        let mut config = self.config;
        if let Some(binding) = self.account_binding {
            if config.account.is_some()
                || config.account_owner.is_some()
                || self.credentials.is_some()
            {
                return Err(Error::invalid_argument(
                    "for_account cannot replace account, account_owner or credentials",
                ));
            }
            let (label, owner, credentials) = binding?;
            config.account = Some(label);
            config.account_owner = Some(owner);
            self.credentials = Some(credentials);
        }
        let revision = self.revision;
        if self.isolated_http_session && revision != ProtocolRevision::V2025_11_25 {
            return Err(Error::invalid_argument(
                "an isolated HTTP session requires MCP 2025-11-25",
            ));
        }
        let transport = Transport {
            revision,
            ca_pem: self.ca_pem,
            guarded: self.recheck.is_some() || (self.gate.is_some() && config.account.is_some()),
            retry_calls: self.retry_calls
                && revision != ProtocolRevision::Auto
                && !self.isolated_http_session
                && !self.without_bearer,
        };
        let headers = config.checked_headers()?;
        if (self.isolated_http_session || self.without_bearer)
            && headers.keys().any(session::reserved)
        {
            return Err(Error::invalid_argument("reserved MCP operation header"));
        }
        if self.gate.is_some() && config.policy.is_some() {
            return Err(Error::invalid_argument(
                "a toolset cannot combine policy and gate",
            ));
        }
        // With a credential per call, the label is what says whose account the calls
        // run on; it is compared before an approved or unknown call runs again, and it keeps
        // the lists and connections of different accounts apart.
        if self.credentials.is_some() && config.account.is_none() {
            return Err(Error::invalid_argument(format!(
                "toolset {}: a toolset with .credentials(f) needs .account(label): the label says \
                 whose account the calls run on, and it is what is compared before an approved \
                 or unknown call is run again",
                config.name
            )));
        }
        let header_key = header_key(&headers);
        let direct_http = (!single_call
            && (transport.ca_pem.is_some()
                || !transport.retry_calls
                || !self.observe_only.is_empty()
                || transport.guarded))
            .then(|| connect::direct_http(&config.url, transport.ca_pem.as_deref()))
            .transpose()?;
        let idempotent = if transport.retry_calls {
            config.idempotent.into_iter().collect()
        } else {
            HashSet::new()
        };
        Ok(McpToolset {
            direct_http,
            isolated_http_session: self.isolated_http_session,
            without_bearer: self.without_bearer,
            account_key: AccountKey {
                transport,
                url: config.url,
                headers: header_key,
                account: config.account,
                owner_id: config
                    .account_owner
                    .as_ref()
                    .map(|owner| owner.id().to_owned()),
                target: config.target,
                client_info: config.client_info.unwrap_or_else(default_client_info),
            },
            name: config.name,
            headers,
            account_owner: config.account_owner,
            credentials: self.credentials,
            chosen: config.tools.map(|mut names| {
                names.sort_unstable();
                names.dedup();
                Arc::new(names)
            }),
            idempotent,
            effects: self.effects,
            observe_only: self.observe_only,
            policy: config.policy.unwrap_or_default(),
            warned_missing_rules: std::sync::Once::new(),
            gate: self.gate,
            recheck: self.recheck,
            timeout: config.timeout,
        })
    }
}

fn header_key(headers: &HashMap<HeaderName, HeaderValue>) -> Vec<(String, String)> {
    let mut header_key: Vec<(String, String)> = headers
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_owned(),
                String::from_utf8_lossy(value.as_bytes()).into_owned(),
            )
        })
        .collect();
    header_key.sort();
    header_key
}

/// What a request came back with.
enum Answer {
    Result(Box<ServerResult>),
    /// The server answered with a JSON-RPC error.
    Rpc(ErrorData),
    /// The answer was over rmcp's 16 MiB limit: the request ran and its answer was not read.
    TooLarge,
}

impl Answer {
    // A JSON-RPC response alone is not proof that a write did not happen.
    fn inconclusive(&self) -> bool {
        match self {
            Self::Result(result) => !matches!(**result, ServerResult::CallToolResult(_)),
            Self::Rpc(error) => !rpc_refused(error.code),
            Self::TooLarge => true,
        }
    }
}

/// Sends the cancellation of a request whose future is dropped before its answer (the
/// engine stopped waiting). rmcp sends it itself when its time limit expires.
struct CancelOnDrop {
    peer: Option<Peer<RoleClient>>,
    id: RequestId,
}

impl CancelOnDrop {
    fn disarm(mut self) {
        self.peer = None;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        let (Some(peer), Ok(runtime)) = (self.peer.take(), tokio::runtime::Handle::try_current())
        else {
            return;
        };
        let params = CancelledNotificationParam::new(
            Some(self.id.clone()),
            Some("the caller stopped waiting".into()),
        );
        // rmcp cancels the current request by closing the response stream.
        runtime.spawn(async move {
            let _ = peer.notify_cancelled(params).await;
        });
    }
}

impl McpToolset {
    async fn token(
        &self,
        request: &CredentialRequest,
    ) -> std::result::Result<Option<String>, Failure> {
        let Some(credentials) = &self.credentials else {
            return Ok(None);
        };
        // The application's function is bounded by `.timeout(d)` like the rest.
        let given = tokio::time::timeout(self.timeout, credentials(request.clone()))
            .await
            .map_err(|_| {
                Failure::NotSent("the application did not give credentials in time".into())
            })?
            .map_err(|error| {
                Failure::NotSent(format!(
                    "no credentials for the tool server: {}",
                    error.message()
                ))
            })?;
        // A token a header cannot carry fails before anything is sent, and says so.
        if let Some(token) = &given
            && HeaderValue::from_str(&format!("Bearer {token}")).is_err()
        {
            return Err(Failure::NotSent(
                "the credentials the application gave cannot be sent as a header".into(),
            ));
        }
        Ok(given)
    }

    /// The listing key and client for this credential, starting a client if needed.
    async fn conn(
        &self,
        token: Option<&str>,
        retry_calls: bool,
    ) -> std::result::Result<(ClientKey, Arc<Conn>), Failure> {
        let mut key = registry().client_key(&self.account_key, token);
        key.account.transport.retry_calls = retry_calls;
        let began = tokio::time::Instant::now();
        let timed_out = |_| {
            Failure::NoAnswer(
                "the tool server did not answer the start of the connection in time".into(),
            )
        };
        let slot = registry().slot(&key);
        let mut slot = tokio::time::timeout(self.timeout, slot.lock())
            .await
            .map_err(timed_out)?;
        match &*slot {
            SlotState::Ready(conn) if !conn.posts.is_closed() && !conn.service.is_closed() => {
                return Ok((key.for_listing(conn), conn.clone()));
            }
            // The start that just failed answers for those who queued behind it.
            SlotState::Failed { failure, at } if at.elapsed() < FAILED_START_MEMORY => {
                return Err(failure.clone());
            }
            _ => {}
        }
        // Queueing for a shared client and discovery use one budget.
        let remaining = self.timeout.saturating_sub(began.elapsed());
        let http = match &self.direct_http {
            Some(client)
                if !retry_calls
                    || key.account.transport.guarded
                    || key.account.transport.ca_pem.is_some() =>
            {
                client
            }
            _ => registry().http.for_url(&self.account_key.url)?,
        };
        let start_time = Instant::now();
        let started = self.start_client(http, token, remaining, retry_calls).await;
        match started {
            Ok(conn) => {
                let conn = Arc::new(conn);
                *slot = SlotState::Ready(conn.clone());
                Ok((key.for_listing(&conn), conn))
            }
            Err(failure) => {
                // Fixed revisions can serve a previous list without reconnecting.
                // Rejected discovery never reaches read_pages to retire that list.
                if matches!(failure, Failure::RejectedResponse(_))
                    && self.account_key.transport.revision != ProtocolRevision::Auto
                {
                    registry().reject_list(&key, &self.chosen, start_time);
                }
                *slot = SlotState::Failed {
                    failure: failure.clone(),
                    at: Instant::now(),
                };
                Err(failure)
            }
        }
    }

    async fn start_client(
        &self,
        http: &reqwest::Client,
        token: Option<&str>,
        timeout: Duration,
        retry_calls: bool,
    ) -> std::result::Result<Conn, Failure> {
        let target = Target {
            http,
            url: &self.account_key.url,
            headers: &self.headers,
            token,
            client_info: &self.account_key.client_info,
            revision: self.account_key.transport.revision,
            retry_calls,
        };
        tokio::time::timeout(timeout, connect::start(&target))
            .await
            .map_err(|_| {
                Failure::NoAnswer(
                    "the tool server did not answer the start of the connection in time".into(),
                )
            })?
    }

    /// After a 401: drop the client of the refused credential and ask the application once
    /// more ("규칙", "서버가 401을 주면 resolver를 한 번 더 부르고"). The same credential again
    /// is final.
    async fn ask_again(
        &self,
        request: &CredentialRequest,
        refused: Option<&str>,
        message: String,
    ) -> std::result::Result<Option<String>, Failure> {
        let fresh = self.token(&request.after_refusal()).await?;
        if fresh.as_deref() == refused {
            return Err(Failure::Unauthorized {
                message: format!("{message}; the application gave the same credentials again"),
                ask_again: false,
            });
        }
        Ok(fresh)
    }

    async fn post_slot<'a>(
        &self,
        conn: &'a Conn,
        cx: Option<&ToolContext>,
        call: Option<&ToolsetCall>,
    ) -> std::result::Result<tokio::sync::SemaphorePermit<'a>, Failure> {
        // A stop that came while credentials were fetched or the client started
        // sends nothing.
        if cx.is_some_and(ToolContext::is_cancelled) {
            return Err(stopped_before_sending());
        }
        // Bound admission before enqueueing to rmcp, whose response timer cannot
        // distinguish waiting for a POST slot from an unanswered in-flight POST.
        let acquire = tokio::time::timeout(self.timeout, conn.posts.acquire());
        let acquired = match cx {
            Some(cx) => tokio::select! {
                biased;
                () = cx.cancelled() => return Err(stopped_before_sending()),
                result = acquire => result,
            },
            None => acquire.await,
        };
        let slot = acquired
            .map_err(|_| {
                Failure::NotSent("the call timed out waiting for a tool server request slot".into())
            })?
            .map_err(|_| Failure::NotSent("the tool server connection is closed".into()))?;
        // An awaited connection, list refresh or queue slot may have outlived
        // the user's permission. Check each dispatch, including a second 401
        // or header negotiation attempt, before handing the request to rmcp.
        if let (Some(call), Some(cx)) = (call, cx) {
            if !self.current(McpCheckPhase::BeforeSend, call, cx).await {
                return Err(Failure::NotSent(
                    "MCP operation no longer authorized".into(),
                ));
            }
            // A sibling sharing this connection could refresh the listing
            // during the slot or permission check.
            if let Some(latest) = conn.listing() {
                self.check_member(&latest.tools, &call.tool, cx)?;
            }
        }
        Ok(slot)
    }

    /// One request under the time limit; `cx`'s stop cancels it.
    async fn send(
        &self,
        conn: &Conn,
        request: ClientRequest,
        cx: Option<&ToolContext>,
        call: Option<&ToolsetCall>,
    ) -> std::result::Result<Answer, Failure> {
        let began = tokio::time::Instant::now();
        let _post = self.post_slot(conn, cx, call).await?;
        let remaining = self.timeout.saturating_sub(began.elapsed());
        if remaining.is_zero() {
            return Err(Failure::NotSent(
                "the call timed out before it was sent".into(),
            ));
        }
        let peer = conn.service.peer().clone();
        // Owner operations can send a tool call without a runtime context.
        // Determine ambiguous HTTP outcomes from the actual RPC method.
        let step = if matches!(&request, ClientRequest::CallToolRequest(_)) {
            Step::Call
        } else {
            Step::Other
        };
        // This step fails only when the request never reached the client's worker.
        let handle = peer
            .send_request_with_option(request, PeerRequestOptions::with_timeout(remaining))
            .await
            .map_err(|error| {
                if matches!(error, ServiceError::TransportClosed) {
                    conn.posts.close();
                }
                tracing::debug!(%error, toolset = %self.name, "MCP request not queued");
                Failure::NotSent("the request to the tool server could not be made".into())
            })?;
        let id = handle.id.clone();
        let guard = CancelOnDrop {
            peer: Some(peer),
            id: id.clone(),
        };
        let response = match cx {
            Some(cx) => tokio::select! {
                response = handle.await_response() => response,
                // The guard sends the cancellation as it is dropped.
                () = cx.cancelled() => {
                    return Err(Failure::Unknown("the run was stopped while the call was out".into()));
                }
            },
            None => handle.await_response().await,
        };
        // Answered, or rmcp sent the cancellation itself when its time limit expired.
        guard.disarm();
        // rmcp exposes JSON failures as send errors and closes rejected SSE
        // streams. Both are replies to the same outbound request.
        if response.is_err()
            && let Some(issue) = conn.issues.take(&id)
        {
            return rejected_reply(conn, issue, step, cx);
        }
        match response {
            Ok(result) => Ok(Answer::Result(Box::new(result))),
            Err(ServiceError::McpError(error)) => Ok(Answer::Rpc(error)),
            Err(ServiceError::Timeout { timeout }) => Err(Failure::Unknown(format!(
                "the tool server did not answer within {} seconds",
                timeout.as_secs_f32()
            ))),
            // After the send step: the answer was lost with its stream or its client.
            Err(ServiceError::TransportClosed) => {
                conn.posts.close();
                Err(Failure::Unknown(
                    "the connection to the tool server closed before its answer".into(),
                ))
            }
            Err(ServiceError::TransportSend(error)) if is_too_large(&error) => Ok(Answer::TooLarge),
            Err(ServiceError::TransportSend(error)) => {
                let failure = sort_transport(&error, step);
                if matches!(
                    failure,
                    Failure::Unauthorized {
                        ask_again: true,
                        ..
                    }
                ) {
                    // Retire precisely the connection which saw this refusal. A late
                    // response from an old generation cannot evict its replacement.
                    conn.posts.close();
                }
                Err(failure)
            }
            Err(error) => {
                tracing::debug!(%error, toolset = %self.name, "MCP request failed");
                Err(Failure::Unknown(
                    "the tool server's answer could not be read".into(),
                ))
            }
        }
    }
}

fn rejected_reply(
    conn: &Conn,
    issue: connect::EventIssue,
    step: Step,
    cx: Option<&ToolContext>,
) -> std::result::Result<Answer, Failure> {
    if matches!(issue, connect::EventIssue::TooLarge) {
        return Ok(Answer::TooLarge);
    }
    conn.posts.close();
    if step == Step::Other {
        return Err(Failure::RejectedResponse(UNREADABLE_LIST.into()));
    }
    if matches!(issue, connect::EventIssue::Ambiguous)
        && let Some(cx) = cx
    {
        cx.forbid_unknown_retry();
    }
    Err(Failure::Unknown(
        "the tool server returned an unreadable response".into(),
    ))
}

// ---- the tool list ------------------------------------------------------------------------------

/// A list read in pages, with the server's cache hints.
struct Pages {
    /// Complete bounded response. Apply the model selection after checking all pages.
    tools: Vec<Tool>,
    /// How many tools the server listed.
    server_tools: usize,
    /// The bytes of tool definitions read, as JSON.
    bytes: usize,
    /// Whether the server listed the tool asked about.
    saw: bool,
    /// The shortest lifetime reported by any page.
    server_limit: Duration,
    /// Earliest page expiration. A connection cannot reuse an expired tool name.
    valid_until: Option<Instant>,
    /// Every page said `cacheScope: public`.
    public: bool,
}

impl McpToolset {
    /// Reads every page through `conn` and keeps the list. With it, whether the server listed
    /// `look_for` (also when that tool is not one this toolset keeps).
    async fn read_list(
        &self,
        key: &ClientKey,
        conn: &Conn,
        look_for: Option<&str>,
    ) -> std::result::Result<(ListEntry, bool), Failure> {
        let pages = self.read_pages(key, conn, look_for).await?;
        let mut entry = ListEntry::new(
            pages.tools,
            pages.server_tools,
            conn.revision.version().to_string(),
            pages.server_limit,
        );
        // Remember what this connection actually saw, independently of the
        // model's selection and of whether the transport needs a preflight.
        // A later listing can remove a member or duplicate it past the cutoff.
        conn.replace_listing(&self.chosen, Arc::clone(&entry.tools), pages.valid_until);
        let offered = self.run_members(&entry.tools);
        if offered.len() != entry.tools.len() {
            entry.tools = Arc::new(offered.into_iter().cloned().collect());
        }
        registry().keep_list(key, &self.chosen, &entry, pages.public);
        Ok((entry, pages.saw))
    }

    // Count over every page, including names after the cutoff. Remove
    // ambiguous entries from the original selection without filling gaps.
    fn run_members<'a>(&self, tools: &'a [Tool]) -> Vec<&'a Tool> {
        let mut counts = HashMap::<&str, usize>::new();
        for tool in tools {
            *counts.entry(&tool.name).or_default() += 1;
        }
        let limit = self.chosen.as_ref().map_or(MAX_TOOLS, |_| MAX_LISTED_TOOLS);
        tools
            .iter()
            .take(limit)
            .filter(|tool| self.selected(&tool.name) && counts.get(tool.name.as_ref()) == Some(&1))
            .collect()
    }

    async fn read_pages(
        &self,
        key: &ClientKey,
        conn: &Conn,
        look_for: Option<&str>,
    ) -> std::result::Result<Pages, Failure> {
        let began = Instant::now();
        self.read_all_pages(Channel::Stateless(conn), look_for)
            .await
            .inspect_err(|failure| {
                if matches!(failure, Failure::RejectedResponse(_)) {
                    registry().reject_list(key, &self.chosen, began);
                    conn.replace_listing(&self.chosen, Arc::default(), None);
                }
            })
    }

    // Catalog inspection and runs enforce the same bounds on the entire listing.
    async fn read_all_pages(
        &self,
        conn: Channel<'_>,
        look_for: Option<&str>,
    ) -> std::result::Result<Pages, Failure> {
        let mut pages = Pages {
            tools: Vec::new(),
            server_tools: 0,
            bytes: 0,
            saw: false,
            server_limit: Duration::MAX,
            valid_until: None,
            public: self.account_key.transport.revision != ProtocolRevision::Auto,
        };
        let mut cursor = None;
        for _ in 0..MAX_LIST_PAGES {
            let request = ClientRequest::ListToolsRequest(ListToolsRequest::with_param(
                PaginatedRequestParams::default().with_cursor(cursor.take()),
            ));
            let page = match conn.send(self, request, None).await? {
                Answer::Result(result) => match *result {
                    ServerResult::ListToolsResult(page) => page,
                    _ => return Err(Failure::RejectedResponse(UNREADABLE_LIST.into())),
                },
                Answer::Rpc(error) => {
                    return Err(Failure::NotSent(format!(
                        "the tool server refused to list its tools ({}): {}",
                        error.code.0, error.message
                    )));
                }
                Answer::TooLarge => return Err(Failure::RejectedResponse(UNREADABLE_LIST.into())),
            };
            if conn.revision() == ProtocolRevision::V2025_11_25 {
                // This revision declares neither a sharing scope nor a freshness lifetime.
                pages.server_limit = Duration::ZERO;
                pages.public = false;
            } else {
                let (Some(ttl_ms), Some(cache_scope)) = (page.ttl_ms, page.cache_scope) else {
                    return Err(Failure::RejectedResponse(
                        "the tool server omitted required MCP cache hints from its tool list"
                            .into(),
                    ));
                };
                let lifetime = Duration::from_millis(ttl_ms);
                pages.server_limit = pages.server_limit.min(lifetime);
                if let Channel::Stateless(conn) = conn
                    && conn.needs_listing()
                {
                    let now = Instant::now();
                    let until = now.checked_add(lifetime).unwrap_or(now);
                    pages.valid_until = Some(
                        pages
                            .valid_until
                            .map_or(until, |earlier| earlier.min(until)),
                    );
                }
                pages.public &= cache_scope == CacheScope::Public;
            }
            // Validate the complete list before narrowing it for a model.
            for tool in page.tools {
                pages.server_tools += 1;
                pages.bytes += json_size(&tool);
                if pages.server_tools > MAX_LISTED_TOOLS {
                    return Err(Failure::RejectedResponse(format!(
                        "the tool server lists more than {MAX_LISTED_TOOLS} tools, more than this client reads"
                    )));
                }
                if pages.bytes > MAX_LIST_BYTES {
                    return Err(Failure::RejectedResponse(format!(
                        "the tool server's tool list is larger than {} MiB, more than this client reads",
                        MAX_LIST_BYTES / (1024 * 1024)
                    )));
                }
                pages.saw |= look_for.is_some_and(|name| tool.name == name);
                pages.tools.push(tool);
            }
            if let Some(next) = page.next_cursor {
                cursor = Some(next);
            } else {
                return Ok(pages);
            }
        }
        Err(Failure::RejectedResponse(format!(
            "the tool server's tool list did not end after {MAX_LIST_PAGES} pages"
        )))
    }

    /// The list for this credential: fresh from the cache, or read, after a 401 once more
    /// with a new credential. With it, the key of the last credential tried: the one whose
    /// last list may stand in when the server did not answer. None when the application gave
    /// no credential.
    async fn list_for(
        &self,
        request: &CredentialRequest,
    ) -> (std::result::Result<ListEntry, Failure>, Option<ClientKey>) {
        let mut token = match self.token(request).await {
            Ok(token) => token,
            Err(failure) => return (Err(failure), None),
        };
        if self.account_key.transport.revision == ProtocolRevision::Auto {
            // Negotiate under the current identity before looking up a list. An Auto list
            // is private, keyed by the effective revision, with no stale fallback.
            let (key, conn) = match self
                .conn(token.as_deref(), self.account_key.transport.retry_calls)
                .await
            {
                Ok(connection) => connection,
                Err(error) => return (Err(error), None),
            };
            let read = registry()
                .list_or_read(&key, &self.chosen, self.timeout, || async {
                    self.read_list(&key, &conn, None)
                        .await
                        .map(|(listing, _)| listing)
                })
                .await;
            return (read, None);
        }
        let mut asked_again = false;
        loop {
            let key = registry().client_key(&self.account_key, token.as_deref());
            let load = || async {
                let (key, conn) = self
                    .conn(token.as_deref(), self.account_key.transport.retry_calls)
                    .await?;
                self.read_list(&key, &conn, None)
                    .await
                    .map(|(entry, _)| entry)
            };
            let read = if asked_again {
                // A refreshed credential must be tried against the server.
                load().await
            } else {
                registry()
                    .list_or_read(&key, &self.chosen, self.timeout, load)
                    .await
            };
            match read {
                Err(Failure::Unauthorized {
                    message,
                    ask_again: true,
                }) if self.account_key.transport.retry_calls && !asked_again => {
                    asked_again = true;
                    match self.ask_again(request, token.as_deref(), message).await {
                        Ok(fresh) => token = fresh,
                        Err(failure) => return (Err(failure), None),
                    }
                }
                other => return (other, Some(key)),
            }
        }
    }

    fn listing(&self, entry: &ListEntry, stale: bool) -> ToolsetListing {
        // The entry holds only what this toolset keeps: its `.tools([..])` the server lists,
        // or the first 64.
        if self.chosen.is_none() && entry.server_tools > MAX_TOOLS {
            // Cut to the first 64 in the server's order and say so in the log;
            // `ToolsetListing` has no place to say it.
            tracing::warn!(
                toolset = %self.name,
                server_tools = entry.server_tools,
                offered = MAX_TOOLS,
                "the server lists more tools than are offered without .tools([..]); the first are kept"
            );
        }
        self.warn_of_names_not_offered(&entry.tools);
        let listing = ToolsetListing::new(entry.tools.iter().map(|tool| self.toolset_tool(tool)))
            .revision(entry.revision.clone())
            .stale(stale);
        if self.chosen.is_none() && !self.warned_missing_rules.is_completed() {
            let missing = self.policy.missing_names(&listing.tools);
            if !missing.is_empty() {
                self.warned_missing_rules.call_once(|| {
                    tracing::warn!(toolset = %self.name, policy_not_listed = ?missing, "policy names missing from the tool listing");
                });
            }
        }
        listing
    }

    /// One warning per listing for the names in `.tools([..])` the server does not list and
    /// the names in `.idempotent([..])` that are not offered (review, usability).
    fn warn_of_names_not_offered(&self, offered: &[Tool]) {
        let is_offered = |name: &str| offered.iter().any(|tool| tool.name == name);
        let not_listed: Vec<&str> = self
            .chosen
            .iter()
            .flat_map(|names| names.iter())
            .map(String::as_str)
            .filter(|name| !is_offered(name))
            .collect();
        let mut idempotent_not_offered: Vec<&str> = self
            .idempotent
            .iter()
            .map(String::as_str)
            .filter(|name| !is_offered(name))
            .collect();
        idempotent_not_offered.sort_unstable();
        if !not_listed.is_empty() || !idempotent_not_offered.is_empty() {
            tracing::warn!(
                toolset = %self.name,
                tools_not_listed = ?not_listed,
                idempotent_not_offered = ?idempotent_not_offered,
                "names in .tools([..]) or .idempotent([..]) are not among the tools offered"
            );
        }
    }

    fn toolset_tool(&self, tool: &Tool) -> ToolsetTool {
        // A hint the server did not give stays unset.
        let hints = tool.annotations.as_ref().map(|hints| {
            let mut passed_on = ToolAnnotations::new();
            passed_on.read_only = hints.read_only_hint;
            passed_on.destructive = hints.destructive_hint;
            passed_on.idempotent = hints.idempotent_hint;
            passed_on.open_world = hints.open_world_hint;
            passed_on
        });
        let member = ToolsetTool::builder(tool.name.to_string());
        let member = if self.observe_only.contains(tool.name.as_ref()) {
            member.observe_only_on_unknown()
        } else {
            member
        };
        member
            .effect(
                self.effects
                    .get(tool.name.as_ref())
                    .copied()
                    .unwrap_or_default(),
            )
            .description(tool.description.as_deref().unwrap_or_default())
            .input_schema(Value::Object((*tool.input_schema).clone()))
            .build()
            .annotations(hints.unwrap_or_default())
            .idempotent(self.idempotent.contains(tool.name.as_ref()))
    }

    async fn list(
        &self,
        start: &RunStart,
    ) -> std::result::Result<ToolsetListing, ToolsetCallError> {
        if self.private_transport() {
            return Box::pin(self.private_listing(start)).await;
        }
        let request = CredentialRequest::new(
            start.agent().clone(),
            start.requested_by().cloned(),
            CredentialPurpose::ListTools,
        );
        match self.list_for(&request).await {
            (Ok(entry), _) => Ok(self.listing(&entry, false)),
            // "규칙", "서버가 답이 없어도 run은 시작한다": the last list this credential read,
            // only when the server gave no answer. A server that refused the credential did
            // answer, and a credential the application could not give has no list.
            (Err(failure), Some(key)) if failure.server_did_not_answer() => {
                match registry().last_list(&key, &self.chosen) {
                    Some(entry) => {
                        tracing::warn!(toolset = %self.name, ?failure, "the tool server did not answer the listing; the last list read with this credential is used");
                        Ok(self.listing(&entry, true))
                    }
                    None => Err(failure.into_error()),
                }
            }
            (Err(failure), _) => Err(failure.into_error()),
        }
    }
}

// ---- the call -----------------------------------------------------------------------------------

mod catalog;
mod once;
mod provider;
mod raw;
mod scoped;
mod session;
use session::Channel;

pub use catalog::McpToolCatalog;
pub use once::{CallAccount, McpCallCheck};
pub use provider::{McpBinding, McpServer};

impl McpToolset {
    fn configured_gate(
        &self,
        tool: &ToolsetTool,
        arguments: &Value,
        cx: &ToolContext,
    ) -> PermissionDecision {
        match &self.gate {
            Some(gate) => gate(tool, arguments, cx),
            None => self.policy.evaluate(&self.name, tool, arguments, false),
        }
    }

    fn selected(&self, name: &str) -> bool {
        self.chosen.as_ref().is_none_or(|names| {
            names
                .binary_search_by(|chosen| chosen.as_str().cmp(name))
                .is_ok()
        })
    }

    // A public list may have come from another client. Ensure this client has the
    // selected tool's parameter headers before dispatch, without a header-mismatch retry.
    async fn ensure_listing(
        &self,
        key: &ClientKey,
        conn: &Conn,
        tool: &str,
        cx: &ToolContext,
    ) -> std::result::Result<(), Failure> {
        if !conn.needs_listing() {
            return Ok(());
        }
        if let Some(listing) = conn.listing()
            && listing.reusable(&self.chosen, tool)
        {
            return self.check_member(&listing.tools, tool, cx);
        }
        let pages = until_stopped(cx, self.read_pages(key, conn, None))
            .await
            .map_err(before_dispatch)?;
        let tools = Arc::new(pages.tools);
        conn.replace_listing(&self.chosen, Arc::clone(&tools), pages.valid_until);
        // Compare this very read even when it expires immediately.
        self.check_member(&tools, tool, cx)
    }

    async fn call_tool(
        &self,
        call: &ToolsetCall,
        cx: &ToolContext,
    ) -> std::result::Result<ToolsetOutput, Failure> {
        if !self.selected(&call.tool) {
            return Err(Failure::ToolGone(
                "the tool is outside the selected toolset".into(),
            ));
        }
        let arguments = call_arguments(&call.arguments)?;
        let request = call_credential(cx, &call.tool);
        let mut token = until_stopped(cx, self.token(&request)).await?;
        let mut asked_again = false;
        let mut listed_again = false;
        let observe = self.observe_only.contains(&call.tool);
        let retry_calls = self.account_key.transport.retry_calls && !observe;
        loop {
            if cx.is_cancelled() {
                return Err(stopped_before_sending());
            }
            let sent = match until_stopped(cx, self.conn(token.as_deref(), retry_calls)).await {
                Ok((key, conn)) => {
                    self.ensure_listing(&key, &conn, &call.tool, cx).await?;
                    let answer = self
                        .send(
                            &conn,
                            call_request(&call.tool, arguments.cloned()),
                            Some(cx),
                            Some(call),
                        )
                        .await;
                    Ok((key, conn, answer))
                }
                Err(failure) => Err(failure),
            };
            let (key, conn, answer) = match sent {
                Ok((key, conn, Ok(answer))) => (key, conn, answer),
                Ok((
                    _,
                    _,
                    Err(Failure::Unauthorized {
                        message,
                        ask_again: true,
                    }),
                ))
                | Err(Failure::Unauthorized {
                    message,
                    ask_again: true,
                }) if retry_calls && !asked_again => {
                    asked_again = true;
                    token = until_stopped(cx, self.ask_again(&request, token.as_deref(), message))
                        .await?;
                    continue;
                }
                Ok((_, conn, Err(failure))) => {
                    if conn.service.is_closed() {
                        conn.posts.close();
                    }
                    return Err(failure);
                }
                Err(failure) => return Err(failure),
            };
            if observe && answer.inconclusive() {
                return Err(Failure::Unknown("no complete MCP tool result".into()));
            }
            match answer {
                Answer::Result(result) => return call_result(*result),
                // The call ran, and its result cannot be read.
                Answer::TooLarge => {
                    return Ok(ToolsetOutput::new(
                        "The call ran, but its result was larger than 16 MiB and could not be read.",
                    )
                    .is_error(true));
                }
                // The server refused before running anything: a client that never listed did
                // not mirror the parameters marked `x-mcp-header`. List through it and send once
                // more (MCP basic/transports/streamable-http, "Custom Headers from Tool
                // Parameters").
                Answer::Rpc(error)
                    if retry_calls && error.code == ErrorCode::HEADER_MISMATCH && !listed_again =>
                {
                    listed_again = true;
                    // Only the list request can be in flight here. The server refused
                    // the original call and the retry has not been sent yet.
                    let (entry, _) = until_stopped(cx, self.read_list(&key, &conn, None))
                        .await
                        .map_err(|failure| match failure {
                            Failure::Unknown(message) => Failure::NotSent(format!(
                                "could not refresh the tool list before retrying: {message}"
                            )),
                            other => other,
                        })?;
                    self.check_member(&entry.tools, &call.tool, cx)?;
                }
                Answer::Rpc(error)
                    if retry_calls
                        && (error.code == ErrorCode::INVALID_PARAMS
                            || error.code == ErrorCode::METHOD_NOT_FOUND) =>
                {
                    return self
                        .gone_or_refused(cx, &key, &conn, &call.tool, &error)
                        .await;
                }
                // The server answered; the model reads the error.
                Answer::Rpc(error) => return Ok(rpc_error_output(&error)),
            }
        }
    }

    /// MCP's "unknown tool" and "invalid arguments" share -32602. A fresh list tells them apart:
    /// a tool that is gone is `TOOLSET_TOOL_CHANGED` ("규칙"); otherwise the model reads the
    /// server's error.
    async fn gone_or_refused(
        &self,
        cx: &ToolContext,
        key: &ClientKey,
        conn: &Conn,
        tool: &str,
        error: &ErrorData,
    ) -> std::result::Result<ToolsetOutput, Failure> {
        // Only a complete list can establish removal. A cancelled or failed
        // refresh leaves the original RPC refusal as the call's result.
        if let Ok((_, false)) = until_stopped(cx, self.read_list(key, conn, Some(tool))).await {
            return Err(Failure::ToolGone(format!(
                "the tool server no longer has the tool {tool}"
            )));
        }
        Ok(rpc_error_output(error))
    }
}

fn call_result(result: ServerResult) -> std::result::Result<ToolsetOutput, Failure> {
    match result {
        ServerResult::CallToolResult(result) => Ok(render(&result, MAX_RESULT_BYTES)),
        // The server started a task whose final result this client cannot retrieve.
        ServerResult::CreateTaskResult(_) => Err(Failure::Unknown(
            "the tool server started the work as a long-running task, whose result this client cannot read"
                .into(),
        )),
        other => Ok(not_a_result(&other)),
    }
}

/// The size of `value` as JSON, without keeping the text.
fn json_size(value: &Tool) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    // Writing to `Count` cannot fail, and a `Tool` always serializes; a failure counts what
    // was written so far.
    let _ = serde_json::to_writer(&mut count, value);
    count.0
}

fn call_credential(cx: &ToolContext, name: &str) -> CredentialRequest {
    CredentialRequest::new(
        cx.agent().clone(),
        cx.requested_by().cloned(),
        CredentialPurpose::Call {
            tool: name.to_owned(),
        },
    )
}

fn before_dispatch(failure: Failure) -> Failure {
    match failure {
        Failure::Unknown(_) => Failure::NotSent(UNREADABLE_LIST.into()),
        other => other,
    }
}

fn stopped_before_sending() -> Failure {
    Failure::NotSent("the run was stopped before the call was sent".into())
}

/// `work`, unless the run is stopped first: then nothing was sent.
async fn until_stopped<T>(
    cx: &ToolContext,
    work: impl Future<Output = std::result::Result<T, Failure>>,
) -> std::result::Result<T, Failure> {
    tokio::select! {
        done = work => done,
        () = cx.cancelled() => Err(stopped_before_sending()),
    }
}

fn call_arguments(arguments: &Value) -> std::result::Result<Option<&Map<String, Value>>, Failure> {
    match arguments {
        Value::Object(map) => Ok(Some(map)),
        Value::Null => Ok(None),
        _ => Err(Failure::NotSent(
            "the arguments of a tool call must be a JSON object".into(),
        )),
    }
}

fn call_request(tool: &str, arguments: Option<Map<String, Value>>) -> ClientRequest {
    let mut params = CallToolRequestParams::new(tool.to_owned());
    if let Some(arguments) = arguments {
        params = params.with_arguments(arguments);
    }
    ClientRequest::CallToolRequest(CallToolRequest::new(params))
}

fn rpc_refused(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::METHOD_NOT_FOUND | ErrorCode::INVALID_PARAMS | ErrorCode::HEADER_MISMATCH
    )
}

fn rpc_error_output(error: &ErrorData) -> ToolsetOutput {
    let content = format!(
        "The tool server answered with an error ({}): {}",
        error.code.0, error.message
    );
    ToolsetOutput::new(cut(content, MAX_RESULT_BYTES)).is_error(true)
}

/// Answers the client does not support. It declares no capabilities, so a server should send
/// none of them ("MCP에서 쓰는 것": 서버가 사람에게 묻기와 tasks는 나중).
fn not_a_result(answer: &ServerResult) -> ToolsetOutput {
    let content = match answer {
        ServerResult::InputRequiredResult(_) => {
            "The tool server asked for more input, which this client does not support."
        }
        _ => "The tool server gave an answer that is not a tool result.",
    };
    ToolsetOutput::new(content).is_error(true)
}

impl Toolset for McpToolset {
    fn name(&self) -> &str {
        &self.name
    }

    fn account(&self) -> Option<&str> {
        self.account_key.account.as_deref()
    }

    fn target(&self) -> Option<&stonetread_core::ToolTarget> {
        self.account_key.target.as_ref()
    }

    fn account_owner(&self) -> Option<&Author> {
        self.account_owner.as_ref()
    }

    fn list_tools<'a>(
        &'a self,
        start: &'a RunStart,
    ) -> BoxFuture<'a, std::result::Result<ToolsetListing, ToolsetCallError>> {
        Box::pin(async move {
            let listing = self.list(start).await?;
            if self.observe_only.iter().any(|name| {
                listing
                    .tools
                    .iter()
                    .filter(|tool| tool.name() == name)
                    .count()
                    != 1
            }) {
                return Err(ToolsetCallError::ToolChanged(
                    "an observation-only member is missing or ambiguous".into(),
                ));
            }
            Ok(listing)
        })
    }

    fn declared_policy(&self) -> Option<&ToolsetPolicy> {
        self.gate.is_none().then_some(&self.policy)
    }

    fn check_policy(&self) -> Result<()> {
        if self.private_transport() {
            self.check_run_binding()?;
        }
        if let Some(policy) = self.declared_policy() {
            policy.validate(self.name(), None)?;
        }
        Ok(())
    }

    fn allows_unknown_retry(&self) -> bool {
        !self.private_transport()
    }

    fn allows_unknown_retry_for(&self, member: &str) -> bool {
        self.allows_unknown_retry() && !self.observe_only.contains(member)
    }

    fn policy_fingerprint(&self) -> Result<String> {
        let policy = ToolsetPolicy::fingerprint_with_effects(
            self.declared_policy(),
            self.chosen.as_deref().map(Vec::as_slice),
            &self.idempotent,
            &self.effects,
        )?;
        let policy = if self.observe_only.is_empty() {
            policy
        } else {
            scoped::digest(&("mcp.observe.v1", policy, &self.observe_only))?
        };
        let policy = if self.recheck.is_some() {
            scoped::digest(&("mcp.recheck.v1", policy))?
        } else {
            policy
        };
        if self.binds_gate() || self.recheck.is_some() || !self.observe_only.is_empty() {
            self.binding_fingerprint(&policy)
        } else {
            Ok(policy)
        }
    }

    fn gate(&self, tool: &ToolsetTool, arguments: &Value, cx: &ToolContext) -> PermissionDecision {
        if self.binds_gate() {
            self.checked_gate(tool, arguments, cx)
        } else {
            self.configured_gate(tool, arguments, cx)
        }
    }

    fn call<'a>(
        &'a self,
        call: ToolsetCall,
        cx: &'a ToolContext,
    ) -> BoxFuture<'a, std::result::Result<ToolsetOutput, ToolsetCallError>> {
        Box::pin(async move {
            if self.private_transport() {
                return Box::pin(self.private_call(call, cx)).await;
            }
            // Boxed: the call's state machine is large (clippy `large_futures`).
            let outcome = Box::pin(self.call_tool(&call, cx)).await;
            // A protected response, even an RPC error, can carry private
            // service data. Bare, anonymous calls keep the original refusal
            // if cancellation only stopped a diagnostic listing refresh.
            let guarded = self.account().is_some()
                || self.recheck.is_some()
                || self.gate.is_some()
                || cx.approved_by().is_some();
            if guarded
                && matches!(&outcome, Ok(_) | Err(Failure::Unknown(_)))
                && !self.current(McpCheckPhase::BeforeResult, &call, cx).await
            {
                cx.forbid_unknown_retry();
                return Err(ToolsetCallError::Unknown("MCP result withheld".into()));
            }
            outcome.map_err(Failure::into_error)
        })
    }
}
