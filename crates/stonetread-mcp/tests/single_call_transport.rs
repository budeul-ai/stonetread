//! Loopback TLS measurements include the builder, negotiation, listing, gate and tool.
#![allow(clippy::unwrap_used)]

mod support;

use std::future::ready;
use std::net::SocketAddr;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
};
use std::time::Instant;

use axum::{
    Json, Router,
    extract::State,
    response::{IntoResponse, Response},
    routing::post,
};
use http::{HeaderMap, StatusCode};
use serde_json::{Value, json};
use stonetread_core::{Author, ToolContext, ToolContextParts, ToolsetCallError};
use stonetread_mcp::{
    CallAccount, McpToolset,
    ProtocolRevision::{self, Auto, V2025_11_25, V2026_07_28},
};
use support::{call, cx};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, crypto, pki_types::PrivatePkcs8KeyDer},
    server::TlsStream,
};

#[derive(Default)]
struct Counts {
    connections: AtomicUsize,
    posts: AtomicUsize,
    listings: AtomicUsize,
    calls: AtomicUsize,
    legacy: AtomicBool,
    removed: AtomicBool,
    lost_reply: AtomicBool,
    rotated: AtomicUsize,
    arrivals: Mutex<Vec<Instant>>,
}

struct Listener(TcpListener, TlsAcceptor, Arc<Counts>);

impl axum::serve::Listener for Listener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (socket, addr) = self.0.accept().await.unwrap();
            socket.set_nodelay(true).unwrap();
            if let Ok(tls) = self.1.accept(socket).await {
                self.2.connections.fetch_add(1, Relaxed);
                return (tls, addr);
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.0.local_addr()
    }
}

async fn respond(
    State(count): State<Arc<Counts>>,
    headers: HeaderMap,
    Json(rpc): Json<Value>,
) -> Response {
    count.posts.fetch_add(1, Relaxed);
    assert!(headers.contains_key("authorization"));
    if headers["authorization"] == "Bearer rotated" {
        count.rotated.fetch_add(1, Relaxed);
    }
    assert!(!headers.contains_key("cookie"));
    let result = match rpc["method"].as_str().unwrap() {
        "server/discover" if count.legacy.load(Relaxed) => {
            return Json(json!({"jsonrpc":"2.0","id":rpc["id"],"error":{"code":-32601,"message":"Method not found"}})).into_response();
        }
        "server/discover" => json!({"resultType":"complete", "supportedVersions":["2026-07-28"],
            "capabilities":{"tools":{}}, "ttlMs":60000, "cacheScope":"public"}),
        "initialize" => {
            json!({"protocolVersion":"2025-11-25","serverInfo":{"name":"fixture","version":"1"},"capabilities":{"tools":{}}})
        }
        "notifications/initialized" => return StatusCode::ACCEPTED.into_response(),
        "tools/list" => {
            count.arrivals.lock().unwrap().push(Instant::now());
            count.listings.fetch_add(1, Relaxed);
            let mut tools = vec![json!({"name":"track","inputSchema":{"type":"object"}})];
            if count.removed.load(Relaxed) {
                tools.clear();
            }
            json!({"tools":tools,"ttlMs":60000,"cacheScope":"public"})
        }
        "tools/call" => {
            count.arrivals.lock().unwrap().push(Instant::now());
            count.calls.fetch_add(1, Relaxed);
            if count.lost_reply.load(Relaxed) {
                return StatusCode::BAD_GATEWAY.into_response();
            }
            json!({"resultType":"complete","content":[{"type":"text","text":"ok"}]})
        }
        _ => panic!("unexpected request"),
    };
    (
        [(http::header::SET_COOKIE, "state=fixture; Path=/")],
        Json(json!({"jsonrpc":"2.0","id":rpc["id"],"result":result})),
    )
        .into_response()
}

struct Endpoint {
    url: String,
    pem: String,
    count: Arc<Counts>,
}

impl Endpoint {
    async fn start(legacy: bool) -> Self {
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca = rcgen::CertifiedIssuer::self_signed(params, rcgen::KeyPair::generate().unwrap())
            .unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["127.0.0.1".to_owned()])
            .unwrap()
            .signed_by(&key, &ca)
            .unwrap();
        let tls =
            ServerConfig::builder_with_provider(Arc::new(crypto::aws_lc_rs::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![cert.der().clone()],
                    PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
                )
                .unwrap();
        let count = Arc::new(Counts::default());
        count.legacy.store(legacy, Relaxed);
        let listener = Listener(
            TcpListener::bind("127.0.0.1:0").await.unwrap(),
            TlsAcceptor::from(Arc::new(tls)),
            count.clone(),
        );
        let url = format!("https://{}/mcp", listener.0.local_addr().unwrap());
        let app = Router::new()
            .fallback(post(respond))
            .with_state(count.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            url,
            pem: ca.pem(),
            count,
        }
    }

    fn builder(&self) -> stonetread_mcp::McpToolsetBuilder {
        McpToolset::http("parcels", &self.url)
            .protocol_revision(Auto)
            .tls_ca_pem(&self.pem)
            .tools(["track"])
    }

    async fn invoke(&self, revision: ProtocolRevision) -> Result<Value, ToolsetCallError> {
        self.invoke_as(revision, "account").await
    }

    async fn invoke_as(
        &self,
        revision: ProtocolRevision,
        account_id: &str,
    ) -> Result<Value, ToolsetCallError> {
        let mut context = ToolContextParts::new(
            "thread".into(),
            "run".into(),
            "assistant".into(),
            stonetread_core::ToolCallId::generate(),
        );
        context.requested_by = Some(Author::user("sam"));
        let account = CallAccount::new(account_id, Author::user("sam"), "synthetic");
        McpToolset::http("parcels", &self.url)
            .protocol_revision(revision)
            .tls_ca_pem(&self.pem)
            .tools(["track"])
            .call_once(
                account,
                call("track", json!({"parcel":1})),
                &ToolContext::new(context),
                ready(true),
            )
            .await
    }
}

#[tokio::test]
async fn discovery_pins_the_verified_ca_and_uses_a_new_transport_for_each_read() {
    let server = Endpoint::start(false).await;
    let other = Endpoint::start(false).await;
    let owner = Author::user("sam");
    let account = || CallAccount::new("account", owner.clone(), "synthetic");
    assert!(
        server
            .builder()
            .tls_ca_pem(&other.pem)
            .discover_once(account(), &owner)
            .await
            .is_err()
    );
    assert_eq!(server.count.posts.load(Relaxed), 0);
    for i in 1..=2 {
        let catalog = server
            .builder()
            .discover_once(account(), &owner)
            .await
            .unwrap();
        assert_eq!(catalog.tools[0].name(), "track");
        assert_eq!(server.count.connections.load(Relaxed), i);
        assert_eq!(server.count.listings.load(Relaxed), i);
        assert_eq!(server.count.calls.load(Relaxed), 0);
    }
}

#[tokio::test]
#[ignore = "local TLS timings, no external server"]
async fn single_call_cost() {
    const N: usize = 100;
    for (revision, legacy, posts) in [
        (V2026_07_28, false, 3),
        (Auto, false, 3),
        (V2025_11_25, true, 4),
        (Auto, true, 5),
    ] {
        let server = Endpoint::start(legacy).await;
        let count = &server.count;
        let mut samples = [Vec::with_capacity(N), Vec::with_capacity(N)];
        let mut connections = [0; 2];
        for i in 0..N {
            // Alternate the order to expose both groups to the same process load.
            let fresh = format!("account-{i}");
            let labels = [fresh.as_str(), "account"];
            for group in [i % 2, 1 - i % 2] {
                let start = count.connections.load(Relaxed);
                let sent = count.posts.load(Relaxed);
                let now = Instant::now();
                let result = server.invoke_as(revision, labels[group]).await.unwrap();
                let elapsed = now.elapsed().as_micros();
                let mut arrivals = count.arrivals.lock().unwrap();
                let list = arrivals[0];
                let dispatch = arrivals[1];
                arrivals.clear();
                samples[group].push([
                    elapsed,
                    (list - now).as_micros(),
                    (dispatch - list).as_micros(),
                ]);
                connections[group] += count.connections.load(Relaxed) - start;
                assert_eq!(result["content"][0]["text"], "ok");
                assert_eq!(count.posts.load(Relaxed) - sent, posts);
            }
        }
        assert_eq!(count.calls.load(Relaxed), 2 * N);
        assert_eq!(count.listings.load(Relaxed), 2 * N);
        assert_eq!(connections[0], N);
        for (group, mut timings) in samples.into_iter().enumerate() {
            let cold = timings[0][0];
            let mut percentile = |field: usize, index: usize| {
                timings[1..].sort_unstable_by_key(|row| row[field]);
                timings[index][field]
            };
            println!(
                "revision={revision:?} legacy={legacy} account={} calls={N} posts={} tls={} cold_us={cold} warm_p50_us={} warm_p95_us={} to_list_p50_us={} list_to_call_p50_us={}",
                ["new", "same"][group],
                posts * N,
                connections[group],
                percentile(0, 50),
                percentile(0, 95),
                percentile(1, 50),
                percentile(2, 50)
            );
        }
        // The oldest idle scope must have been evicted even if it has not yet expired.
        let before = count.connections.load(Relaxed);
        server.invoke_as(revision, "account-0").await.unwrap();
        assert_eq!(count.connections.load(Relaxed), before + 1);
    }
}

#[tokio::test]
async fn https_reuse_requires_the_same_trust_endpoint_and_credential_scope() {
    let server = Endpoint::start(false).await;
    let count = &server.count;
    server.invoke(Auto).await.unwrap();
    server.invoke(Auto).await.unwrap();
    assert_eq!(count.connections.load(Relaxed), 1);

    let scoped = || server.builder();
    for (set, label, owner, token) in [
        (scoped(), "other", "sam", "synthetic"),
        (scoped(), "account", "alex", "synthetic"),
        (scoped(), "account", "sam", "rotated"),
        (
            scoped().tools(["other", "track"]),
            "account",
            "sam",
            "synthetic",
        ),
        (
            scoped().header("X-Region", "east"),
            "account",
            "sam",
            "synthetic",
        ),
        (
            scoped().protocol_revision(V2026_07_28),
            "account",
            "sam",
            "synthetic",
        ),
        (
            McpToolset::http("parcels", format!("{}/other", server.url))
                .protocol_revision(Auto)
                .tls_ca_pem(&server.pem)
                .tools(["track"]),
            "account",
            "sam",
            "synthetic",
        ),
    ] {
        let before = count.connections.load(Relaxed);
        set.call_once(
            CallAccount::new(label, Author::user(owner), token),
            call("track", json!({})),
            &cx(owner),
            ready(true),
        )
        .await
        .unwrap();
        assert_eq!(count.connections.load(Relaxed), before + 1);
    }
    assert_eq!(count.rotated.load(Relaxed), 3);

    let other = Endpoint::start(false).await;
    let before = count.posts.load(Relaxed);
    let denied = scoped()
        .tls_ca_pem(&other.pem)
        .call_once(
            CallAccount::new("account", Author::user("sam"), "synthetic"),
            call("track", json!({})),
            &cx("sam"),
            ready(true),
        )
        .await;
    assert!(denied.is_err());
    assert_eq!(count.posts.load(Relaxed), before);
    server.invoke(Auto).await.unwrap();
    assert_eq!(count.connections.load(Relaxed), 8);
}

#[tokio::test]
async fn a_warm_transport_rechecks_protocol_listing_and_final_authorization() {
    let server = Endpoint::start(false).await;
    let count = &server.count;
    server.invoke(Auto).await.unwrap();
    count.legacy.store(true, Relaxed);
    server.invoke(Auto).await.unwrap();
    assert_eq!(count.posts.load(Relaxed), 8);
    assert_eq!(count.connections.load(Relaxed), 1);
    let denied = server
        .builder()
        .call_once(
            CallAccount::new("account", Author::user("sam"), "synthetic"),
            call("track", json!({})),
            &cx("sam"),
            ready(false),
        )
        .await;
    assert!(matches!(denied, Err(ToolsetCallError::NotSent(_))));
    count.removed.store(true, Relaxed);
    assert!(matches!(
        server.invoke(Auto).await,
        Err(ToolsetCallError::ToolChanged(_))
    ));
    assert_eq!(count.listings.load(Relaxed), 4);
    assert_eq!(count.calls.load(Relaxed), 2);
    assert_eq!(count.connections.load(Relaxed), 2);
}

#[tokio::test]
async fn no_replay_or_return_to_the_pool_after_an_uncertain_call() {
    let server = Endpoint::start(false).await;
    let count = &server.count;
    server.invoke(Auto).await.unwrap();
    count.lost_reply.store(true, Relaxed);
    assert!(matches!(
        server.invoke(Auto).await,
        Err(ToolsetCallError::Unknown(_))
    ));
    assert_eq!(count.calls.load(Relaxed), 2);
    assert_eq!(count.connections.load(Relaxed), 1);
    count.lost_reply.store(false, Relaxed);
    server.invoke(Auto).await.unwrap();
    assert_eq!(count.connections.load(Relaxed), 2);
}

#[tokio::test]
async fn active_traffic_does_not_extend_the_transport_lifetime() {
    let server = Endpoint::start(false).await;
    server.invoke(Auto).await.unwrap();
    for expected in [1, 2] {
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(18)).await;
        tokio::time::resume();
        server.invoke(Auto).await.unwrap();
        assert_eq!(server.count.connections.load(Relaxed), expected);
    }
}

#[tokio::test]
async fn an_owner_request_rechecks_tls_identity_and_retires_a_lost_reply() {
    let server = Endpoint::start(false).await;
    let count = &server.count;
    let reserve = |person: &'static str, request: &'static str, token: &'static str| {
        let client = server.builder();
        async move {
            let owner = Author::user(person);
            client
                .call_once_for(
                    CallAccount::new("account", owner.clone(), token),
                    call("track", json!({})),
                    &owner,
                    request,
                    |check| ready(check.request_id() == request),
                )
                .await
        }
    };
    reserve("sam", "one", "synthetic").await.unwrap();
    reserve("sam", "two", "synthetic").await.unwrap();
    assert_eq!(count.connections.load(Relaxed), 1);
    reserve("alex", "three", "synthetic").await.unwrap();
    reserve("sam", "four", "rotated").await.unwrap();
    assert_eq!(count.connections.load(Relaxed), 3);
    assert_eq!(count.rotated.load(Relaxed), 3);
    let other = Endpoint::start(false).await;
    let posts = count.posts.load(Relaxed);
    let denied = server
        .builder()
        .tls_ca_pem(&other.pem)
        .call_once_for(
            CallAccount::new("account", Author::user("sam"), "synthetic"),
            call("track", json!({})),
            &Author::user("sam"),
            "wrong-root",
            |_| ready(true),
        )
        .await;
    assert!(denied.is_err());
    assert_eq!(posts, count.posts.load(Relaxed));

    count.lost_reply.store(true, Relaxed);
    assert!(matches!(
        reserve("sam", "five", "synthetic").await,
        Err(ToolsetCallError::Unknown(_))
    ));
    assert_eq!(count.calls.load(Relaxed), 5);
    count.lost_reply.store(false, Relaxed);
    let before = count.connections.load(Relaxed);
    reserve("sam", "six", "synthetic").await.unwrap();
    assert_eq!(count.connections.load(Relaxed), before + 1);
    assert_eq!(count.listings.load(Relaxed), 6);
    assert_eq!(count.calls.load(Relaxed), 6);
}
