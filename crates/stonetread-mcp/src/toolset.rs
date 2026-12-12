//! `McpToolset`: the builder, the listing and the call (api.md "toolset";
//! skills-and-toolsets.md "toolset", "규칙", "MCP에서 쓰는 것").

use std::collections::{HashMap, HashSet};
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
    Author, Error, PermissionDecision, Result, RunStart, ToolAnnotations, ToolContext, ToolError,
    Toolset, ToolsetCall, ToolsetCallError, ToolsetListing, ToolsetOutput, ToolsetTool,
    check_toolset_name,
};

use crate::connect::{self, Conn, Target};
use crate::credentials::{CredentialFn, CredentialPurpose, CredentialRequest};
use crate::outcome::{Failure, Step, is_too_large, sort_transport};
use crate::registry::{
    AccountKey, Chosen, ClientKey, FAILED_START_MEMORY, ListEntry, SlotState, registry,
};
use crate::render::{MAX_RESULT_BYTES, cut, render};

/// How long one call waits when the application does not say. The design's examples use 30
/// seconds and give no default.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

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

/// Header names `.header(..)` refuses. Secrets go through `.credentials(f)` ("규칙", "고정
/// 헤더"); the others belong to the transport.
const REFUSED_HEADERS: [&str; 8] = [
    "authorization",
    "proxy-authorization",
    "cookie",
    "accept",
    "content-type",
    "content-length",
    "host",
    "last-event-id",
];

type GateFn = Arc<dyn Fn(&ToolsetTool, &ToolContext) -> PermissionDecision + Send + Sync>;

/// The tools of an MCP server, reached over Streamable HTTP, as an agent's toolset.
///
/// Cheap to build: the application's resolver makes one per run. The started clients and the
/// tool lists are shared by every `McpToolset` of the process.
pub struct McpToolset {
    name: String,
    headers: HashMap<HeaderName, HeaderValue>,
    account_key: AccountKey,
    account_owner: Option<Author>,
    credentials: Option<CredentialFn>,
    /// Sorted, deduplicated tool names, also used as the registry key.
    chosen: Chosen,
    idempotent: HashSet<String>,
    gate: Option<GateFn>,
    timeout: Duration,
}

/// Builds an [`McpToolset`]; see [`McpToolset::http`].
pub struct McpToolsetBuilder {
    name: String,
    url: String,
    headers: Vec<(String, String)>,
    account: Option<String>,
    account_owner: Option<Author>,
    credentials: Option<CredentialFn>,
    tools: Option<Vec<String>>,
    idempotent: HashSet<String>,
    gate: Option<GateFn>,
    timeout: Duration,
    client_info: Option<(String, String)>,
}

impl McpToolset {
    /// A toolset named `name` (the prefix the model sees, `{name}__{tool}`) for the MCP server
    /// at `url`, reached over Streamable HTTP.
    pub fn http(name: impl Into<String>, url: impl Into<String>) -> McpToolsetBuilder {
        McpToolsetBuilder {
            name: name.into(),
            url: url.into(),
            headers: Vec::new(),
            account: None,
            account_owner: None,
            credentials: None,
            tools: None,
            idempotent: HashSet::new(),
            gate: None,
            timeout: DEFAULT_TIMEOUT,
            client_info: None,
        }
    }
}

impl McpToolsetBuilder {
    /// The application's function that gives the bearer token for a listing or a call, asked
    /// every time and once more after a 401. `Ok(None)` sends no token. An error is the call's
    /// `TOOLSET_UNAVAILABLE`, with its message, which the model reads.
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
        self.headers.push((name.into(), value.into()));
        self
    }

    /// The label of the account this toolset acts on. Not a secret; shown in questions.
    #[must_use]
    pub fn account(mut self, label: impl Into<String>) -> Self {
        self.account = Some(label.into());
        self
    }

    /// The account's owner, who approves its calls unless the application says otherwise.
    #[must_use]
    pub fn account_owner(mut self, owner: Author) -> Self {
        self.account_owner = Some(owner);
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
        self.tools = Some(names.into_iter().map(Into::into).collect());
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
        self.idempotent = names.into_iter().map(Into::into).collect();
        self
    }

    /// The toolset's gate. Without it every call asks for approval ("Run {toolset}__{tool}?").
    #[must_use]
    pub fn gate(
        mut self,
        f: impl Fn(&ToolsetTool, &ToolContext) -> PermissionDecision + Send + Sync + 'static,
    ) -> Self {
        self.gate = Some(Arc::new(f));
        self
    }

    /// How long one call waits for its answer. It also bounds each call of the credential
    /// function, the whole start of a connection, and reading each page of the
    /// tool list. 30 seconds by default; zero is refused.
    #[must_use]
    pub fn timeout(mut self, d: Duration) -> Self {
        self.timeout = d;
        self
    }

    /// The name and version the client gives the server when it starts (MCP `clientInfo`).
    /// Without it, the neutral `mcp-client` and `0`: nothing tells a third-party server which
    /// framework the application is built on unless the application says so. Toolsets that
    /// name themselves differently do not share clients or lists.
    #[must_use]
    pub fn client_info(mut self, name: impl Into<String>, version: impl Into<String>) -> Self {
        self.client_info = Some((name.into(), version.into()));
        self
    }

    /// Checks the settings. `INVALID_ARGUMENT` for a name that is empty, holds `__` or ends in
    /// `_`, an address that is not http(s), a refused or malformed header, a credential
    /// function without an account label, a time limit of zero, and an empty client name.
    pub fn build(self) -> Result<McpToolset> {
        // Core's rule, the one `Agent::build()` checks: `{toolset}__{tool}` must split back.
        check_toolset_name(&self.name)?;
        let url = reqwest::Url::parse(&self.url).map_err(|_| {
            Error::invalid_argument(format!(
                "toolset {}: the server address is not a URL",
                self.name
            ))
        })?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(Error::invalid_argument(format!(
                "toolset {}: the server address must be http or https",
                self.name
            )));
        }
        let headers = check_headers(&self.name, &self.headers)?;
        if self
            .client_info
            .as_ref()
            .is_some_and(|(name, _)| name.trim().is_empty())
        {
            return Err(Error::invalid_argument(format!(
                "toolset {}: .client_info(name, version) needs a name",
                self.name
            )));
        }
        if self.timeout.is_zero() {
            return Err(Error::invalid_argument(format!(
                "toolset {}: .timeout(d) must be longer than zero",
                self.name
            )));
        }
        // With a credential per call, the label is what says whose account the calls
        // run on; it is compared before an approved or unknown call runs again, and it keeps
        // the lists and connections of different accounts apart.
        if self.credentials.is_some() && self.account.is_none() {
            return Err(Error::invalid_argument(format!(
                "toolset {}: a toolset with .credentials(f) needs .account(label): the label says \
                 whose account the calls run on, and it is what is compared before an approved \
                 or unknown call is run again",
                self.name
            )));
        }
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
        Ok(McpToolset {
            account_key: AccountKey {
                url: self.url,
                headers: header_key,
                account: self.account,
                client_info: self.client_info.unwrap_or_else(|| {
                    (
                        connect::DEFAULT_CLIENT_NAME.to_owned(),
                        connect::DEFAULT_CLIENT_VERSION.to_owned(),
                    )
                }),
            },
            name: self.name,
            headers,
            account_owner: self.account_owner,
            credentials: self.credentials,
            chosen: self.tools.map(|mut names| {
                names.sort_unstable();
                names.dedup();
                Arc::new(names)
            }),
            idempotent: self.idempotent,
            gate: self.gate,
            timeout: self.timeout,
        })
    }
}

fn check_headers(
    toolset: &str,
    headers: &[(String, String)],
) -> Result<HashMap<HeaderName, HeaderValue>> {
    let mut checked = HashMap::new();
    for (name, value) in headers {
        let parsed = HeaderName::from_bytes(name.as_bytes()).map_err(|_| {
            Error::invalid_argument(format!("toolset {toolset}: {name:?} is not a header name"))
        })?;
        if REFUSED_HEADERS.contains(&parsed.as_str()) || parsed.as_str().starts_with("mcp-") {
            return Err(Error::invalid_argument(format!(
                "toolset {toolset}: the header {name:?} cannot be fixed; credentials go through .credentials(f)"
            )));
        }
        let value = HeaderValue::from_str(value).map_err(|_| {
            Error::invalid_argument(format!(
                "toolset {toolset}: the value of {name:?} is not a header value"
            ))
        })?;
        checked.insert(parsed, value);
    }
    Ok(checked)
}

/// What a request came back with.
enum Answer {
    Result(Box<ServerResult>),
    /// The server answered with a JSON-RPC error.
    Rpc(ErrorData),
    /// The answer was over rmcp's 16 MiB limit: the request ran and its answer was not read.
    TooLarge,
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
    fn default_gate(&self, tool: &ToolsetTool) -> PermissionDecision {
        PermissionDecision::approval(format!("Run {}__{}?", self.name, tool.name()))
    }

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

    /// The client for this credential, started when there is none.
    async fn conn(
        &self,
        token: Option<&str>,
    ) -> std::result::Result<(ClientKey, Arc<Conn>), Failure> {
        let key = registry().client_key(&self.account_key, token);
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
                return Ok((key, conn.clone()));
            }
            // The start that just failed answers for those who queued behind it.
            SlotState::Failed { failure, at } if at.elapsed() < FAILED_START_MEMORY => {
                return Err(failure.clone());
            }
            _ => {}
        }
        let target = Target {
            http: registry().http.for_url(&self.account_key.url)?,
            url: &self.account_key.url,
            headers: &self.headers,
            token,
            client_info: &self.account_key.client_info,
        };
        // Queueing for a shared client and discovery use one budget.
        let remaining = self.timeout.saturating_sub(began.elapsed());
        let started = tokio::time::timeout(remaining, connect::start(&target))
            .await
            .map_err(timed_out)
            .flatten();
        match started {
            Ok(conn) => {
                let conn = Arc::new(conn);
                *slot = SlotState::Ready(conn.clone());
                Ok((key, conn))
            }
            Err(failure) => {
                *slot = SlotState::Failed {
                    failure: failure.clone(),
                    at: Instant::now(),
                };
                Err(failure)
            }
        }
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

    /// One request under the time limit; `cx`'s stop cancels it.
    async fn send(
        &self,
        conn: &Conn,
        request: ClientRequest,
        cx: Option<&ToolContext>,
    ) -> std::result::Result<Answer, Failure> {
        // A stop that came while credentials were fetched or the client started
        // sends nothing.
        if cx.is_some_and(ToolContext::is_cancelled) {
            return Err(stopped_before_sending());
        }
        // Bound admission before enqueueing to rmcp, whose response timer cannot
        // distinguish waiting for a POST slot from an unanswered in-flight POST.
        let began = tokio::time::Instant::now();
        let acquire = tokio::time::timeout(self.timeout, conn.posts.acquire());
        let acquired = match cx {
            Some(cx) => tokio::select! {
                biased;
                () = cx.cancelled() => return Err(stopped_before_sending()),
                result = acquire => result,
            },
            None => acquire.await,
        };
        let _post = acquired
            .map_err(|_| {
                Failure::NotSent("the call timed out waiting for a tool server request slot".into())
            })?
            .map_err(|_| Failure::NotSent("the tool server connection is closed".into()))?;
        let remaining = self.timeout.saturating_sub(began.elapsed());
        if remaining.is_zero() {
            return Err(Failure::NotSent(
                "the call timed out before it was sent".into(),
            ));
        }
        let peer = conn.service.peer().clone();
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
        let step = if cx.is_some() {
            Step::Call
        } else {
            Step::Other
        };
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
        match response {
            Ok(result) => Ok(Answer::Result(Box::new(result))),
            Err(ServiceError::McpError(error)) => Ok(Answer::Rpc(error)),
            Err(ServiceError::Timeout { timeout }) => Err(Failure::Unknown(format!(
                "the tool server did not answer within {} seconds",
                timeout.as_secs_f32()
            ))),
            // An SSE answer whose event was over the limit: rmcp ends the stream as if it closed
            // early, and the call ran.
            Err(ServiceError::TransportClosed) if conn.oversized.take(&id) => Ok(Answer::TooLarge),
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

// ---- the tool list ------------------------------------------------------------------------------

/// A list read in pages, with the server's cache hints.
struct Pages {
    /// What can be offered: the chosen tools, or the first 64.
    tools: Vec<Tool>,
    /// How many tools the server listed.
    server_tools: usize,
    /// The bytes of tool definitions read, as JSON.
    bytes: usize,
    /// Whether the server listed the tool asked about.
    saw: bool,
    /// The shortest lifetime reported by any page.
    server_limit: Duration,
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
        let pages = self.read_pages(conn, look_for).await?;
        let entry = ListEntry::new(
            pages.tools,
            pages.server_tools,
            connect::PROTOCOL_VERSION.to_string(),
            pages.server_limit,
        );
        registry().keep_list(key, &self.chosen, &entry, pages.public);
        Ok((entry, pages.saw))
    }

    /// Whether a tool the server lists is kept: one of `.tools([..])`, or one of the first 64.
    fn keeps(&self, tool: &Tool, kept: usize) -> bool {
        match &self.chosen {
            Some(names) => names
                .binary_search_by(|name| name.as_str().cmp(tool.name.as_ref()))
                .is_ok(),
            None => kept < MAX_TOOLS,
        }
    }

    async fn read_pages(
        &self,
        conn: &Conn,
        look_for: Option<&str>,
    ) -> std::result::Result<Pages, Failure> {
        let mut pages = Pages {
            tools: Vec::new(),
            server_tools: 0,
            bytes: 0,
            saw: false,
            server_limit: Duration::MAX,
            public: true,
        };
        let mut cursor = None;
        for _ in 0..MAX_LIST_PAGES {
            let request = ClientRequest::ListToolsRequest(ListToolsRequest::with_param(
                PaginatedRequestParams::default().with_cursor(cursor.take()),
            ));
            let page = match self.send(conn, request, None).await? {
                Answer::Result(result) => match *result {
                    ServerResult::ListToolsResult(page) => page,
                    _ => return Err(Failure::NotSent(UNREADABLE_LIST.into())),
                },
                Answer::Rpc(error) => {
                    return Err(Failure::NotSent(format!(
                        "the tool server refused to list its tools ({}): {}",
                        error.code.0, error.message
                    )));
                }
                Answer::TooLarge => return Err(Failure::NotSent(UNREADABLE_LIST.into())),
            };
            let (Some(ttl_ms), Some(cache_scope)) = (page.ttl_ms, page.cache_scope) else {
                return Err(Failure::NotSent(
                    "the tool server omitted required MCP cache hints from its tool list".into(),
                ));
            };
            pages.server_limit = pages.server_limit.min(Duration::from_millis(ttl_ms));
            pages.public &= cache_scope == CacheScope::Public;
            // Bounded in all, and only what can be offered is kept.
            for tool in page.tools {
                pages.server_tools += 1;
                pages.bytes += json_size(&tool);
                if pages.server_tools > MAX_LISTED_TOOLS {
                    return Err(Failure::NotSent(format!(
                        "the tool server lists more than {MAX_LISTED_TOOLS} tools, more than this client reads"
                    )));
                }
                if pages.bytes > MAX_LIST_BYTES {
                    return Err(Failure::NotSent(format!(
                        "the tool server's tool list is larger than {} MiB, more than this client reads",
                        MAX_LIST_BYTES / (1024 * 1024)
                    )));
                }
                pages.saw |= look_for.is_some_and(|name| tool.name == name);
                if self.keeps(&tool, pages.tools.len()) {
                    pages.tools.push(tool);
                }
            }
            if let Some(next) = page.next_cursor {
                cursor = Some(next);
            } else {
                return Ok(pages);
            }
        }
        Err(Failure::NotSent(format!(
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
        let mut asked_again = false;
        loop {
            let key = registry().client_key(&self.account_key, token.as_deref());
            let load = || async {
                let (key, conn) = self.conn(token.as_deref()).await?;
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
                }) if !asked_again => {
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
        ToolsetListing::new(entry.tools.iter().map(|tool| self.toolset_tool(tool)))
            .revision(entry.revision.clone())
            .stale(stale)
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
        ToolsetTool::builder(tool.name.to_string())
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

impl McpToolset {
    async fn call_tool(
        &self,
        call: ToolsetCall,
        cx: &ToolContext,
    ) -> std::result::Result<ToolsetOutput, Failure> {
        let arguments = match call.arguments {
            Value::Object(map) => Some(map),
            Value::Null => None,
            _ => {
                return Err(Failure::NotSent(
                    "the arguments of a tool call must be a JSON object".into(),
                ));
            }
        };
        let request = CredentialRequest::new(
            cx.agent().clone(),
            cx.requested_by().cloned(),
            CredentialPurpose::Call {
                tool: call.tool.clone(),
            },
        );
        let mut token = until_stopped(cx, self.token(&request)).await?;
        let mut asked_again = false;
        let mut listed_again = false;
        loop {
            if cx.is_cancelled() {
                return Err(stopped_before_sending());
            }
            let sent = match until_stopped(cx, self.conn(token.as_deref())).await {
                Ok((key, conn)) => {
                    let answer = self
                        .send(&conn, call_request(&call.tool, arguments.clone()), Some(cx))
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
                }) if !asked_again => {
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
            match answer {
                Answer::Result(result) => {
                    return match *result {
                        ServerResult::CallToolResult(result) => {
                            Ok(render(&result, MAX_RESULT_BYTES))
                        }
                        // The server says the work started, and this client cannot
                        // read its result: unknown, not failed.
                        ServerResult::CreateTaskResult(_) => Err(Failure::Unknown(
                            "the tool server started the work as a long-running task, whose result this client cannot read"
                                .into(),
                        )),
                        other => Ok(not_a_result(&other)),
                    };
                }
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
                Answer::Rpc(error) if error.code == ErrorCode::HEADER_MISMATCH && !listed_again => {
                    listed_again = true;
                    // Only the list request can be in flight here. The server refused
                    // the original call and the retry has not been sent yet.
                    until_stopped(cx, self.read_list(&key, &conn, None))
                        .await
                        .map_err(|failure| match failure {
                            Failure::Unknown(message) => Failure::NotSent(format!(
                                "could not refresh the tool list before retrying: {message}"
                            )),
                            other => other,
                        })?;
                }
                Answer::Rpc(error)
                    if error.code == ErrorCode::INVALID_PARAMS
                        || error.code == ErrorCode::METHOD_NOT_FOUND =>
                {
                    return self.gone_or_refused(&key, &conn, &call.tool, &error).await;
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
        key: &ClientKey,
        conn: &Conn,
        tool: &str,
        error: &ErrorData,
    ) -> std::result::Result<ToolsetOutput, Failure> {
        let still_there = match self.read_list(key, conn, Some(tool)).await {
            Ok((_, saw)) => saw,
            // The list cannot be read now; do not claim the tool is gone.
            Err(_) => true,
        };
        if still_there {
            return Ok(rpc_error_output(error));
        }
        Err(Failure::ToolGone(format!(
            "the tool server no longer has the tool {tool}"
        )))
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

fn call_request(tool: &str, arguments: Option<Map<String, Value>>) -> ClientRequest {
    let mut params = CallToolRequestParams::new(tool.to_owned());
    if let Some(arguments) = arguments {
        params = params.with_arguments(arguments);
    }
    ClientRequest::CallToolRequest(CallToolRequest::new(params))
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

    fn account_owner(&self) -> Option<&Author> {
        self.account_owner.as_ref()
    }

    fn list_tools<'a>(
        &'a self,
        start: &'a RunStart,
    ) -> BoxFuture<'a, std::result::Result<ToolsetListing, ToolsetCallError>> {
        Box::pin(self.list(start))
    }

    fn gate(&self, tool: &ToolsetTool, cx: &ToolContext) -> PermissionDecision {
        match &self.gate {
            Some(gate) => gate(tool, cx),
            None => self.default_gate(tool),
        }
    }

    fn call<'a>(
        &'a self,
        call: ToolsetCall,
        cx: &'a ToolContext,
    ) -> BoxFuture<'a, std::result::Result<ToolsetOutput, ToolsetCallError>> {
        Box::pin(async move {
            // Boxed: the call's state machine is large (clippy `large_futures`).
            Box::pin(self.call_tool(call, cx))
                .await
                .map_err(Failure::into_error)
        })
    }
}
