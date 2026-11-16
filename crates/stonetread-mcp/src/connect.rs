//! Starting an rmcp client: the revision, the transport settings, and the HTTP backend
//! (skills-and-toolsets.md "MCP에서 쓰는 것").

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::StreamExt;
use futures::stream::BoxStream;
use http::{HeaderName, HeaderValue};
use rmcp::model::{
    ClientCapabilities, ClientConfig, ClientJsonRpcMessage, Implementation, ProtocolVersion,
    RequestId,
};
use rmcp::service::{ClientCacheConfig, ClientInitializeError, RunningService};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::common::client_side_sse::NeverRetry;
use rmcp::transport::streamable_http_client::{
    SseError, StreamableHttpClient, StreamableHttpClientTransportConfig, StreamableHttpError,
    StreamableHttpPostResponse,
};
use rmcp::{ClientLifecycleMode, ClientServiceExt, RoleClient};

use crate::outcome::{Failure, sort_start};

/// The revisions the design accepts: 2026-07-28 first, then the Streamable HTTP revisions of
/// 2025 (skills-and-toolsets.md "MCP에서 쓰는 것", "판"). Newest first.
pub(crate) const ACCEPTED_REVISIONS: [ProtocolVersion; 4] = [
    ProtocolVersion::V_2026_07_28,
    ProtocolVersion::V_2025_11_25,
    ProtocolVersion::V_2025_06_18,
    ProtocolVersion::V_2025_03_26,
];

/// The requests whose SSE answer had an event over rmcp's 16 MiB limit (review F3). rmcp ends
/// such a stream as if it had closed early; the call ran, and its result cannot be read.
#[derive(Clone, Default)]
pub(crate) struct Oversized(Arc<Mutex<HashSet<RequestId>>>);

impl Oversized {
    fn mark(&self, id: RequestId) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id);
    }

    /// Whether the answer to `id` was over the limit; forgets it.
    pub(crate) fn take(&self, id: &RequestId) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id)
    }
}

/// One started client: its own session on a 2025 server, none on a 2026-07-28 one.
pub(crate) struct Conn {
    pub(crate) service: RunningService<RoleClient, ClientConfig>,
    pub(crate) revision: ProtocolVersion,
    pub(crate) oversized: Oversized,
}

/// What a client is started with.
pub(crate) struct Target<'a> {
    pub(crate) http: &'a reqwest::Client,
    pub(crate) url: &'a str,
    pub(crate) headers: &'a HashMap<HeaderName, HeaderValue>,
    pub(crate) token: Option<&'a str>,
    /// The time limit of the whole start, both attempts together; the toolset's `.timeout(d)`
    /// (review F7).
    pub(crate) limit: Duration,
    /// The `clientInfo` name and version.
    pub(crate) client_info: &'a (String, String),
}

impl Target<'_> {
    fn transport(&self, oversized: &Oversized) -> StreamableHttpClientTransport<Backend> {
        let mut config = StreamableHttpClientTransportConfig::with_uri(self.url)
            .custom_headers(self.headers.clone())
            // rmcp opens a new session when a 2025 server says the old one is gone and sends
            // the request once more ("MCP에서 쓰는 것", "세션").
            .reinit_on_expired_session(true);
        if let Some(token) = self.token {
            config = config.auth_header(token);
        }
        // A broken answer is not resumed ("규칙", "끊긴 응답은 이어 받지 않는다").
        config.retry_config = Arc::new(NeverRetry::default());
        let backend = Backend {
            http: self.http.clone(),
            oversized: oversized.clone(),
        };
        StreamableHttpClientTransport::with_client(backend, config)
    }
}

/// The `clientInfo` a toolset sends unless the application names itself: nothing that tells
/// a third-party server which framework the application is built on (dogfooding ruling N7).
pub(crate) const DEFAULT_CLIENT_NAME: &str = "mcp-client";
/// The version sent with [`DEFAULT_CLIENT_NAME`].
pub(crate) const DEFAULT_CLIENT_VERSION: &str = "0";

fn client_config(client_info: &(String, String)) -> ClientConfig {
    // No capabilities: the server may not ask the person anything, make tasks or ask for
    // input ("MCP에서 쓰는 것": 서버가 사람에게 묻기는 받지 않는다; tasks는 나중).
    ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new(client_info.0.clone(), client_info.1.clone()),
    )
}

/// Starts a client: 2026-07-28 first, a 2025 handshake for a server that does not speak it.
pub(crate) async fn start(target: &Target<'_>) -> Result<Conn, Failure> {
    let auto = ClientLifecycleMode::Auto {
        preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        legacy_version: Some(ProtocolVersion::V_2025_11_25),
    };
    let deadline = tokio::time::Instant::now() + target.limit;
    let oversized = Oversized::default();
    let first = tokio::time::timeout_at(
        deadline,
        client_config(target.client_info).serve_with_lifecycle(target.transport(&oversized), auto),
    )
    .await;
    let service = match first {
        Err(_) => return Err(start_timed_out()),
        Ok(Ok(service)) => service,
        // A server that knows 2026-07-28's discovery but speaks only 2025 revisions answers
        // with "unsupported protocol version" and its list; rmcp's `Auto` stops there. Start
        // again with `initialize` and the newest 2025 revision it named.
        Ok(Err(ClientInitializeError::NoCompatibleProtocolVersion {
            server_supported, ..
        })) => start_with_initialize(target, &server_supported, deadline, &oversized).await?,
        Ok(Err(error)) => return Err(sort_start(&error)),
    };
    let revision = service
        .peer_info()
        .map_or_default(|info| info.protocol_version.clone());
    // rmcp takes whatever revision `initialize` names, 2024-11-05 (HTTP+SSE) included.
    if !ACCEPTED_REVISIONS.contains(&revision) {
        let _ = service.cancel().await;
        return Err(Failure::NotSent(format!(
            "the tool server speaks MCP {revision}, which is not supported"
        )));
    }
    // The toolset keeps its own list cache; rmcp's would hand back stale lists silently.
    service
        .peer()
        .set_response_cache_config(ClientCacheConfig::disabled())
        .await;
    Ok(Conn {
        service,
        revision,
        oversized,
    })
}

async fn start_with_initialize(
    target: &Target<'_>,
    server_supported: &[ProtocolVersion],
    deadline: tokio::time::Instant,
    oversized: &Oversized,
) -> Result<RunningService<RoleClient, ClientConfig>, Failure> {
    let Some(version) = ACCEPTED_REVISIONS[1..]
        .iter()
        .find(|version| server_supported.contains(version))
        .cloned()
    else {
        return Err(Failure::NotSent(
            "the tool server speaks no MCP revision this client supports".into(),
        ));
    };
    let mut config = client_config(target.client_info);
    config.protocol_version = version;
    let second = tokio::time::timeout_at(
        deadline,
        config.serve_with_lifecycle(target.transport(oversized), ClientLifecycleMode::Initialize),
    )
    .await;
    match second {
        Err(_) => Err(start_timed_out()),
        Ok(Ok(service)) => Ok(service),
        Ok(Err(error)) => Err(sort_start(&error)),
    }
}

fn start_timed_out() -> Failure {
    Failure::NoAnswer("the tool server did not answer the start of the connection in time".into())
}

/// rmcp's reqwest backend without the long-lived GET stream rmcp opens for every 2025 session.
/// Tools need no messages the server starts itself, and with a client per token that stream
/// would hold one connection per account per process. `ServerDoesNotSupportSse` makes rmcp
/// skip it. A GET that resumes a broken answer is never made, because of `NeverRetry`.
///
/// It also watches every SSE answer for an event over rmcp's size limit, which rmcp itself
/// reports only as a stream that closed early (review F3).
#[derive(Clone)]
pub(crate) struct Backend {
    http: reqwest::Client,
    oversized: Oversized,
}

/// rmcp 3.10.0's error for an SSE event over its limit is private (`BoundedSseStreamError::
/// EventTooLarge`, client_side_sse.rs:20-26); only its text tells it apart. The test
/// `an_sse_result_over_16_mib_is_said_to_have_run` fails if rmcp changes it.
fn is_event_too_large(error: &SseError) -> bool {
    matches!(error, SseError::Body(body) if body.to_string().starts_with("SSE event exceeded the maximum size"))
}

impl StreamableHttpClient for Backend {
    type Error = reqwest::Error;

    async fn post_message(
        &self,
        uri: Arc<str>,
        message: ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<StreamableHttpPostResponse, StreamableHttpError<Self::Error>> {
        let id = match &message {
            ClientJsonRpcMessage::Request(request) => Some(request.id.clone()),
            _ => None,
        };
        let answer = self
            .http
            .post_message(uri, message, session_id, auth_header, custom_headers)
            .await?;
        Ok(match (answer, id) {
            (StreamableHttpPostResponse::Sse(stream, session), Some(id)) => {
                let oversized = self.oversized.clone();
                let watched = stream.inspect(move |event| {
                    if let Err(error) = event
                        && is_event_too_large(error)
                    {
                        oversized.mark(id.clone());
                    }
                });
                StreamableHttpPostResponse::Sse(watched.boxed(), session)
            }
            (answer, _) => answer,
        })
    }

    async fn delete_session(
        &self,
        uri: Arc<str>,
        session_id: Arc<str>,
        auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<(), StreamableHttpError<Self::Error>> {
        self.http
            .delete_session(uri, session_id, auth_header, custom_headers)
            .await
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
    /// Set when TLS could not be set up: `https://` servers are not reached (review F10).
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

/// The HTTP client every toolset of the process shares.
///
/// - The connect time limit makes "cannot reach" a connect error (not sent) well before a
///   call's time limit.
/// - Idle connections are closed before common server keep-alives end, so a pooled connection
///   the server has just closed (which would make a call "unknown") is rare.
/// - Redirects are followed only to the same origin and only as 307/308, as rmcp's own default
///   client does: anything else would replay the fixed headers and the session id to another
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

/// Why a redirect was not followed (review F11). It reaches the toolset as the source of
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

    /// Review F10: the build fails where rustls-platform-verifier fails on Linux without CA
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
