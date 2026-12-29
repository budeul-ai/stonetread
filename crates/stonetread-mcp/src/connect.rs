//! Starting an rmcp client: the revision, the transport settings, and the HTTP backend
//! (skills-and-toolsets.md "MCP에서 쓰는 것").

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::stream::BoxStream;
use http::{HeaderName, HeaderValue};
use rmcp::model::{
    ClientCapabilities, ClientConfig, ClientJsonRpcMessage, ClientNotification, ClientRequest,
    Implementation, ProtocolVersion, RequestId, ServerJsonRpcMessage, ServerResult, Tool,
};
use rmcp::service::{ClientCacheConfig, RunningService};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::common::client_side_sse::NeverRetry;
use rmcp::transport::streamable_http_client::{
    SseError, StreamableHttpClient, StreamableHttpClientTransportConfig, StreamableHttpError,
    StreamableHttpPostResponse, StreamableHttpResponseLimits,
};
use rmcp::{ClientLifecycleMode, ClientServiceExt, RoleClient};

use crate::outcome::{Failure, sort_start};
use crate::registry::Chosen;

mod negotiation;
mod post;

/// How to select a Streamable HTTP revision. Sessions require a separate opt-in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ProtocolRevision {
    /// Try `server/discover` first (up to 9 seconds and 1 MiB). A matching JSON-RPC
    /// method-not-found response or a verified HTTP 400 unsupported-version response
    /// listing 2025-11-25 allows one initialize handshake. Authentication failures,
    /// timeouts and ambiguous errors stop negotiation. Tool calls are never replayed.
    Auto,
    /// `initialize` and `notifications/initialized`. Stateless unless explicitly
    /// using [`crate::McpToolsetBuilder::isolated_http_session`].
    V2025_11_25,
    /// Stateless `server/discover` with per-request metadata and schema-derived headers.
    #[default]
    V2026_07_28,
}

impl ProtocolRevision {
    pub(crate) fn version(self) -> ProtocolVersion {
        match self {
            Self::V2025_11_25 => ProtocolVersion::V_2025_11_25,
            Self::Auto | Self::V2026_07_28 => ProtocolVersion::V_2026_07_28,
        }
    }
}

/// These settings affect both connection and listing reuse. The PEM is a public root only.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct Transport {
    pub(crate) revision: ProtocolRevision,
    pub(crate) ca_pem: Option<Arc<str>>,
    pub(crate) retry_calls: bool,
    // Disable silent retries and redirects without refreshing the run's
    // tool listing on takeover. Every explicit retry re-enters the gate.
    pub(crate) guarded: bool,
}

impl Default for Transport {
    fn default() -> Self {
        Self {
            revision: ProtocolRevision::default(),
            ca_pem: None,
            retry_calls: true,
            guarded: false,
        }
    }
}

/// rmcp reports an unreadable response stream as an early close. Retain
/// the reason for this POST only. A rejected listing must not be mistaken
/// for a missing answer and replaced with a stale tool list.
#[derive(Clone, Copy)]
pub(crate) enum EventIssue {
    TooLarge,
    Invalid,
    Ambiguous,
}

#[derive(Clone, Default)]
pub(crate) struct EventIssues(Arc<Mutex<HashMap<RequestId, EventIssue>>>);

impl EventIssues {
    // JSON replies are checked in post. Check SSE before either the startup
    // or the request decoder can collapse duplicate keys.
    fn watch(
        &self,
        response: StreamableHttpPostResponse,
        id: Option<RequestId>,
        startup: bool,
    ) -> StreamableHttpPostResponse {
        let StreamableHttpPostResponse::Sse(stream, session) = response else {
            return response;
        };
        let issues = self.clone();
        let watched = stream.map(move |frame| {
            if !startup
                && let (Some(id), Err(error)) = (&id, &frame)
                && is_event_too_large(error)
            {
                issues.mark(id.clone(), EventIssue::TooLarge);
            }
            let event = frame?;
            // Leave control frames and non-JSON heartbeats to rmcp.
            let message = matches!(event.event.as_deref(), None | Some("" | "message"));
            if (startup || message)
                && let Some(data) = event.data.as_deref().map(str::trim_start)
                // Bracketed heartbeats such as [keepalive] contain no objects.
                // Arrays containing objects still need the same key checks.
                && (data.starts_with('{') || data.starts_with('[') && data.contains('{'))
                && let Err(problem) = crate::wire::check(data.as_bytes())
            {
                if let Some(id) = &id {
                    let issue = match problem {
                        crate::wire::Rejection::Ambiguous => EventIssue::Ambiguous,
                        crate::wire::Rejection::Malformed => EventIssue::Invalid,
                    };
                    issues.mark(id.clone(), issue);
                }
                return Err(SseError::Body("unreadable MCP event".into()));
            }
            Ok(event)
        });
        StreamableHttpPostResponse::Sse(watched.boxed(), session)
    }

    fn mark(&self, id: RequestId, issue: EventIssue) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, issue);
    }

    // Only initialization can receive events before the worker is ready.
    fn rejected_start(&self) -> bool {
        !self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
    }

    pub(crate) fn take(&self, id: &RequestId) -> Option<EventIssue> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id)
    }
}

pub(crate) const INVALID_INITIALIZE: &str = "expected stateless MCP 2025-11-25 with tools";

/// Maximum concurrent POSTs per connection, including list requests.
const MAX_POSTS: usize = 16;

/// One discovered client and the SSE responses it watches.
pub(crate) struct Conn {
    pub(crate) revision: ProtocolRevision,
    retry_calls: bool,
    pub(crate) service: RunningService<RoleClient, ClientConfig>,
    pub(crate) issues: EventIssues,
    listed: Mutex<ListedTools>,
    pub(crate) posts: tokio::sync::Semaphore,
}

// Toolsets with different selections may share an rmcp connection. Only a positive
// match from the latest complete listing for this selection can skip a preflight read.
#[derive(Clone, Default)]
pub(crate) struct ListedTools {
    chosen: Chosen,
    pub(crate) tools: Arc<Vec<Tool>>,
    valid_until: Option<Instant>,
}

impl ListedTools {
    pub(crate) fn reusable(&self, chosen: &Chosen, name: &str) -> bool {
        &self.chosen == chosen
            && self
                .valid_until
                .is_some_and(|deadline| Instant::now() < deadline)
            && self.tools.iter().any(|tool| tool.name == name)
    }

    // A different selection cannot authorize a call, but an overlapping
    // member can change the connection's parameter headers.
    pub(crate) fn covers(&self, chosen: &Chosen, name: &str) -> bool {
        &self.chosen == chosen || self.tools.iter().any(|tool| tool.name == name)
    }
}

impl Conn {
    pub(crate) fn needs_listing(&self) -> bool {
        !self.retry_calls || self.revision == ProtocolRevision::V2025_11_25
    }

    // An expired listing can veto an in-flight dispatch if another client
    // changed its definition. It can never skip a preflight read.
    pub(crate) fn listing(&self) -> ListedTools {
        self.listed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn replace_listing(
        &self,
        chosen: &Chosen,
        tools: Arc<Vec<Tool>>,
        valid_until: Option<Instant>,
    ) {
        let listing = ListedTools {
            chosen: chosen.clone(),
            tools,
            valid_until,
        };
        *self.listed.lock().unwrap_or_else(PoisonError::into_inner) = listing;
    }
}

/// What a client is started with.
pub(crate) struct Target<'a> {
    pub(crate) http: &'a reqwest::Client,
    pub(crate) revision: ProtocolRevision,
    pub(crate) retry_calls: bool,
    pub(crate) url: &'a str,
    pub(crate) headers: &'a HashMap<HeaderName, HeaderValue>,
    pub(crate) token: Option<&'a str>,
    /// The `clientInfo` name and version.
    pub(crate) client_info: &'a (String, String),
}

impl Target<'_> {
    fn transport(&self, issues: &EventIssues) -> StreamableHttpClientTransport<Backend> {
        let mut config = StreamableHttpClientTransportConfig::with_uri(self.url)
            .custom_headers(self.headers.clone())
            .max_concurrent_requests(MAX_POSTS);
        config.reinit_on_expired_session = false;
        if let Some(token) = self.token {
            config = config.auth_header(token);
        }
        // A broken answer is not resumed ("규칙", "끊긴 응답은 이어 받지 않는다").
        config.retry_config = Arc::new(NeverRetry::default());
        let backend = Backend {
            allow_initialize: (self.revision == ProtocolRevision::Auto)
                .then(|| Arc::new(AtomicBool::new(false))),
            started: (!self.retry_calls).then(|| Arc::new(AtomicBool::new(false))),
            http: self.http.clone(),
            issues: issues.clone(),
        };
        StreamableHttpClientTransport::with_client(backend, config)
    }
}

/// The `clientInfo` a toolset sends unless the application names itself: nothing that tells
/// a third-party server which framework the application is built on.
pub(crate) const DEFAULT_CLIENT_NAME: &str = "mcp-client";
/// The version sent with [`DEFAULT_CLIENT_NAME`].
pub(crate) const DEFAULT_CLIENT_VERSION: &str = "0";

pub(crate) fn client_config(client_info: &(String, String)) -> ClientConfig {
    // No capabilities: the server may not ask the person anything, make tasks or ask for
    // input ("MCP에서 쓰는 것": 서버가 사람에게 묻기는 받지 않는다; tasks는 나중).
    ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new(client_info.0.clone(), client_info.1.clone()),
    )
}

/// Fixed revisions keep their own lifecycle. Auto alone may negotiate before the first list.
pub(crate) async fn start(target: &Target<'_>) -> Result<Conn, Failure> {
    let version = target.revision.version();
    let lifecycle = match target.revision {
        ProtocolRevision::Auto => ClientLifecycleMode::Auto {
            preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            legacy_version: Some(ProtocolVersion::V_2025_11_25),
        },
        ProtocolRevision::V2025_11_25 => ClientLifecycleMode::Initialize,
        ProtocolRevision::V2026_07_28 => ClientLifecycleMode::Discover {
            preferred_versions: vec![version.clone()],
        },
    };
    let issues = EventIssues::default();
    let service = client_config(target.client_info)
        .with_protocol_version(version.clone())
        .serve_with_lifecycle(target.transport(&issues), lifecycle)
        .await
        .map_err(|error| {
            if issues.rejected_start() {
                Failure::RejectedResponse("the tool server returned invalid discovery data".into())
            } else {
                sort_start(&error, version.as_str())
            }
        })?;
    let info = service
        .peer()
        .peer_info()
        .ok_or_else(|| Failure::NotSent("missing MCP server information".into()))?;
    let revision = if info.protocol_version == ProtocolVersion::V_2025_11_25 {
        ProtocolRevision::V2025_11_25
    } else {
        ProtocolRevision::V2026_07_28
    };
    if info.protocol_version != revision.version()
        || info.capabilities.tools.is_none()
        || (target.revision != ProtocolRevision::Auto && target.revision != revision)
    {
        return Err(Failure::NotSent(
            "the server does not support the selected MCP revision and tools".into(),
        ));
    }
    // The toolset keeps its own list cache; rmcp's would hand back stale lists silently.
    service
        .peer()
        .set_response_cache_config(ClientCacheConfig::disabled())
        .await;
    Ok(Conn {
        revision,
        retry_calls: target.retry_calls,
        service,
        issues,
        listed: Mutex::default(),
        posts: tokio::sync::Semaphore::new(MAX_POSTS),
    })
}

/// Checks POST response streams and records unusable events. The tools transport is stateless.
#[derive(Clone)]
pub(crate) struct Backend {
    // An Auto probe must identify a legacy peer before the one permitted initialize.
    allow_initialize: Option<Arc<AtomicBool>>,
    // rmcp can repeat discovery on a version error even with one preferred revision.
    started: Option<Arc<AtomicBool>>,
    http: reqwest::Client,
    issues: EventIssues,
}

fn is_event_too_large(error: &SseError) -> bool {
    matches!(error, SseError::Body(body) if matches!(body.downcast_ref::<post::StreamFault>(),Some(post::StreamFault::Limit)))
}

// rmcp's worker logs the Debug representation of an initial POST error. A malformed
// 200 can contain a body preview even when the HTTP error-body limit is zero. Preserve
// only the status and flags used by outcome classification, never remote diagnostics.
fn startup_error(
    error: StreamableHttpError<reqwest::Error>,
) -> StreamableHttpError<reqwest::Error> {
    use StreamableHttpError as HttpError;
    use rmcp::transport::streamable_http_client::{
        AuthRequiredError, HttpStatusError, InsufficientScopeError,
    };
    let invalid = || HttpError::UnexpectedServerResponse("invalid MCP startup response".into());
    match error {
        HttpError::UnexpectedServerResponse(text) => {
            let status = text
                .strip_prefix("HTTP ")
                .and_then(|tail| tail.get(..3))
                .and_then(|code| code.parse::<u16>().ok());
            status.map_or_else(invalid, |code| {
                HttpError::UnexpectedServerResponse(format!("HTTP {code}").into())
            })
        }
        HttpError::AuthRequired(_) => {
            HttpError::AuthRequired(AuthRequiredError::new(String::new()))
        }
        HttpError::InsufficientScope(_) => {
            HttpError::InsufficientScope(InsufficientScopeError::new(String::new(), None))
        }
        HttpError::HttpStatus(status) => {
            HttpStatusError::new(status.status, status.retry_after.map(|_| String::new())).into()
        }
        HttpError::Client(error) if error.is_redirect() => HttpError::Client(error.without_url()),
        HttpError::ResponseBodyTooLarge { .. } | HttpError::TransportChannelClosed => error,
        HttpError::ReservedHeaderConflict(_) => HttpError::ReservedHeaderConflict(String::new()),
        _ => invalid(),
    }
}

impl StreamableHttpClient for Backend {
    type Error = reqwest::Error;

    async fn post_message(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session: Option<Arc<str>>,
        auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<StreamableHttpPostResponse, StreamableHttpError<Self::Error>> {
        self.post_message_with_response_limits(
            uri,
            message,
            session,
            auth_header,
            custom_headers,
            StreamableHttpResponseLimits::default(),
        )
        .await
    }

    async fn post_message_with_max_sse_event_size(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session: Option<Arc<str>>,
        auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
        max_sse_event_size: usize,
    ) -> Result<StreamableHttpPostResponse, StreamableHttpError<Self::Error>> {
        let mut limits = StreamableHttpResponseLimits::default();
        limits.max_sse_event_size = max_sse_event_size;
        self.post_message_with_response_limits(
            uri,
            message,
            session,
            auth_header,
            custom_headers,
            limits,
        )
        .await
    }

    async fn post_message_with_response_limits(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        _session_id: Option<Arc<str>>,
        auth_header: Option<String>,
        mut custom_headers: HashMap<HeaderName, HeaderValue>,
        limits: StreamableHttpResponseLimits,
    ) -> Result<StreamableHttpPostResponse, StreamableHttpError<Self::Error>> {
        let mut initializing = false;
        let mut discovering = false;
        let id = match &message {
            ClientJsonRpcMessage::Request(request) => {
                initializing = matches!(request.request, ClientRequest::InitializeRequest(_));
                discovering = matches!(request.request, ClientRequest::DiscoverRequest(_));
                if initializing && let Some(allowed) = &self.allow_initialize {
                    if !allowed.swap(false, Ordering::AcqRel) {
                        return Err(StreamableHttpError::UnexpectedServerResponse(
                            INVALID_INITIALIZE.into(),
                        ));
                    }
                } else if (initializing || discovering)
                    && self
                        .started
                        .as_ref()
                        .is_some_and(|flag| flag.swap(true, Ordering::Relaxed))
                {
                    return Err(StreamableHttpError::UnexpectedServerResponse(
                        "MCP startup retry disabled".into(),
                    ));
                }
                if initializing {
                    custom_headers.insert(
                        HeaderName::from_static("mcp-protocol-version"),
                        HeaderValue::from_static("2025-11-25"),
                    );
                }
                if discovering && let Some(allowed) = &self.allow_initialize {
                    let mut post = self
                        .http
                        .post(uri.as_ref())
                        .header(http::header::ACCEPT, "application/json, text/event-stream")
                        .headers(custom_headers.into_iter().collect())
                        .json(&message);
                    if let Some(token) = auth_header {
                        post = post.bearer_auth(token);
                    }
                    return negotiation::discover(post, &request.id, allowed)
                        .await
                        .map_err(startup_error);
                }
                Some(request.id.clone())
            }
            _ => None,
        };
        let initialized = matches!(&message, ClientJsonRpcMessage::Notification(notification)
            if matches!(notification.notification, ClientNotification::InitializedNotification(_)));
        let startup = initializing || discovering || initialized;
        let mut request = self
            .http
            .post(uri.as_ref())
            .header(http::header::ACCEPT, "text/event-stream, application/json")
            .headers(custom_headers.into_iter().collect())
            .json(&message);
        if let Some(auth) = auth_header {
            request = request.bearer_auth(auth);
        }
        let answer = post::send(request, id.as_ref(), &self.issues, limits)
            .await
            .map_err(|error| if startup { startup_error(error) } else { error })?;
        if initialized && !matches!(answer, StreamableHttpPostResponse::Accepted) {
            return Err(StreamableHttpError::UnexpectedServerResponse(
                INVALID_INITIALIZE.into(),
            ));
        }
        let answer = self.issues.watch(answer, id, startup);
        if initializing || discovering {
            // Decode the initial SSE response before the worker can log a parser diagnostic.
            let (message, session) = answer.expect_initialized().await.map_err(startup_error)?;
            if initializing
                && (session.is_some()
                    || !matches!(&message, ServerJsonRpcMessage::Response(response)
                if matches!(&response.result, ServerResult::InitializeResult(hello)
                    if hello.protocol_version == ProtocolVersion::V_2025_11_25 && hello.capabilities.tools.is_some())))
            {
                return Err(StreamableHttpError::UnexpectedServerResponse(
                    INVALID_INITIALIZE.into(),
                ));
            }
            return Ok(StreamableHttpPostResponse::Json(message, session));
        }
        Ok(answer)
    }

    fn delete_session(
        &self,
        _uri: Arc<str>,
        _session_id: Arc<str>,
        _auth_header: Option<String>,
        _custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> impl Future<Output = Result<(), StreamableHttpError<Self::Error>>> {
        std::future::ready(Ok(()))
    }

    fn get_stream(
        &self,
        _uri: Arc<str>,
        _session_id: Option<Arc<str>>,
        _last_event_id: Option<String>,
        _auth_header: Option<String>,
        _custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> impl Future<
        Output = Result<
            BoxStream<'static, Result<sse_stream::Sse, SseError>>,
            StreamableHttpError<Self::Error>,
        >,
    > + Send
    + '_ {
        std::future::ready(Err(StreamableHttpError::ServerDoesNotSupportSse))
    }
}

/// The HTTP client every toolset of the process shares, and what it cannot do.
pub(crate) struct Http {
    /// `None` only when not even a client without TLS could be built.
    client: Option<reqwest::Client>,
    /// Set when TLS could not be set up: `https://` servers are not reached.
    tls_failed: bool,
}

const TLS_FAILED: &str = "TLS could not be set up, so https:// tool servers cannot be reached: \
     the system's CA certificates could not be loaded; install them (for example the \
     ca-certificates package of the image)";

impl Http {
    /// The client for a request to `url`, or why there is none.
    pub(crate) fn for_url(&self, url: &str) -> Result<&reqwest::Client, Failure> {
        let https = url
            .get(..8)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"));
        match &self.client {
            Some(_) if https && self.tls_failed => Err(Failure::NotSent(TLS_FAILED.into())),
            Some(client) => Ok(client),
            None => Err(Failure::NotSent(
                "the HTTP client for tool servers could not be set up; see the log".into(),
            )),
        }
    }
}

fn builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .pool_idle_timeout(Duration::from_secs(30))
        .redirect(same_origin_redirects())
}

/// A private root replaces the platform roots. Neither redirects nor transport retries may
/// replay a credential or a request. The ordinary toolset keeps its original shared client.
pub(crate) fn direct_http(
    url: &str,
    pem: Option<&str>,
) -> stonetread_core::Result<reqwest::Client> {
    use stonetread_core::Error;
    let mut client = builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never());
    if let Some(pem) = pem {
        let invalid = || {
            Error::invalid_argument("MCP requires an HTTPS endpoint and one PEM root certificate")
        };
        let url = reqwest::Url::parse(url).map_err(|_| invalid())?;
        let pem = pem.trim();
        if url.scheme() != "https"
            || url.query().is_some()
            || url.fragment().is_some()
            || !pem.starts_with("-----BEGIN CERTIFICATE-----")
            || !pem.ends_with("-----END CERTIFICATE-----")
            || pem.matches("-----BEGIN ").count() != 1
        {
            return Err(invalid());
        }
        let roots = reqwest::Certificate::from_pem_bundle(pem.as_bytes()).map_err(|_| invalid())?;
        if roots.len() != 1 {
            return Err(invalid());
        }
        client = client
            .tls_backend_rustls()
            .https_only(true)
            .tls_certs_only(roots);
    }
    client
        .build()
        .map_err(|_| Error::invalid_argument("could not configure the MCP HTTP client"))
}

/// The HTTP client every toolset of the process shares.
///
/// - The connect time limit makes "cannot reach" a connect error (not sent) well before a
///   call's time limit.
/// - Idle connections are closed before common server keep-alives end, so a pooled connection
///   the server has just closed (which would make a call "unknown") is rare.
/// - Redirects are followed only to the same origin and only as 307/308, as rmcp's own default
///   client does: anything else would replay the fixed headers and credentials to another
///   host, or turn the POST into a GET.
/// - TLS checks certificates with the system's CA certificates (reqwest's `rustls` feature is
///   rustls with `rustls-platform-verifier`). On Linux without them (a distroless or slim
///   image) the build fails; then a client without TLS serves `http://` servers, and every
///   `https://` server is "not sent" with the cause and the fix. Logged once, here.
pub(crate) fn http_client() -> Http {
    shared_http(|builder| builder)
}

fn shared_http(adjust: fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder) -> Http {
    match adjust(builder()).build() {
        Ok(client) => Http {
            client: Some(client),
            tls_failed: false,
        },
        Err(error) => {
            tracing::error!(
                target: "stonetread_mcp",
                %error,
                "{TLS_FAILED}"
            );
            // An empty root store: TLS handshakes fail, plain HTTP works.
            let plain = builder().tls_certs_only([]).build();
            if let Err(error) = &plain {
                tracing::error!(
                    target: "stonetread_mcp",
                    %error,
                    "no HTTP client for tool servers could be built; every MCP toolset fails"
                );
            }
            Http {
                client: plain.ok(),
                tls_failed: true,
            }
        }
    }
}

const MAX_REDIRECTS: usize = 10;

/// Why a redirect was not followed. It reaches the toolset as the source of
/// reqwest's redirect error; it carries no address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotFollowed {
    /// A redirect to another origin.
    OtherOrigin(u16),
    /// A redirect to the same origin that would turn the POST into a GET (301, 302, 303).
    SameOrigin(u16),
    TooMany,
}

impl std::fmt::Display for NotFollowed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OtherOrigin(status) => write!(
                f,
                "the tool server redirected to another origin with HTTP {status}; use the final address"
            ),
            Self::SameOrigin(status) => write!(
                f,
                "the tool server redirected to the same origin with HTTP {status}; use the final address"
            ),
            Self::TooMany => write!(f, "the tool server redirected too many times"),
        }
    }
}

impl std::error::Error for NotFollowed {}

/// Why reqwest's error is a redirect that was not followed, if it is one.
pub(crate) fn not_followed(error: &reqwest::Error) -> Option<NotFollowed> {
    let mut source = std::error::Error::source(error);
    while let Some(error) = source {
        if let Some(reason) = error.downcast_ref::<NotFollowed>() {
            return Some(*reason);
        }
        source = error.source();
    }
    None
}

fn same_origin_redirects() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        let status = attempt.status().as_u16();
        let keeps_body = matches!(
            attempt.status(),
            reqwest::StatusCode::TEMPORARY_REDIRECT | reqwest::StatusCode::PERMANENT_REDIRECT
        );
        let same_origin = attempt
            .previous()
            .first()
            .is_some_and(|first| first.origin() == attempt.url().origin());
        if !same_origin {
            attempt.error(NotFollowed::OtherOrigin(status))
        } else if !keeps_body {
            attempt.error(NotFollowed::SameOrigin(status))
        } else if attempt.previous().len() > MAX_REDIRECTS {
            attempt.error(NotFollowed::TooMany)
        } else {
            attempt.follow()
        }
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    /// A server on a raw socket that answers one request with `200 ok`.
    async fn plain_server() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer).await;
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok")
                .await;
        });
        format!("http://{addr}/mcp")
    }

    /// The build fails where rustls-platform-verifier fails on Linux without CA
    /// certificates (the TLS setup of `build()`); here a TLS option rustls refuses stands in.
    fn tls_setup_fails(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        builder.tls_danger_accept_invalid_hostnames(true)
    }

    #[tokio::test]
    async fn without_tls_an_https_server_is_not_sent_with_the_cause_and_the_fix() {
        let http = shared_http(tls_setup_fails);
        let Err(Failure::NotSent(message)) = http.for_url("https://mcp.example.com/mcp") else {
            panic!("an https:// server was given a client");
        };
        assert!(message.contains("CA certificates"), "{message}");
        assert!(message.contains("install"), "{message}");
        assert!(!message.contains("example.com"), "no address: {message}");
        assert!(http.for_url("HTTPS://mcp.example.com/mcp").is_err());
    }

    #[tokio::test]
    async fn without_tls_an_http_server_still_works() {
        let http = shared_http(tls_setup_fails);
        let url = plain_server().await;
        let client = http.for_url(&url).unwrap();
        let answer = client.get(&url).send().await.unwrap();
        assert_eq!(answer.status(), 200);
        assert_eq!(answer.text().await.unwrap(), "ok");
    }

    #[test]
    fn the_normal_client_serves_both_schemes() {
        let http = http_client();
        assert!(http.for_url("https://mcp.example.com/mcp").is_ok());
        assert!(http.for_url("http://127.0.0.1:1/mcp").is_ok());
    }
}
