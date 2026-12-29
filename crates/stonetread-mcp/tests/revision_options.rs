//! Both handshakes, single-dispatch operation and credential isolation on the real transport.

#[path = "revision_options/accounts.rs"]
mod accounts;
#[path = "revision_options/auto.rs"]
mod auto;
#[path = "revision_options/catalog.rs"]
mod catalog;
#[path = "revision_options/session.rs"]
mod session;
mod support;

use std::future::ready;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use stonetread_core::{
    Author, PermissionDecision, ToolContext, ToolContextParts, ToolError, Toolset, ToolsetCallError,
};
use stonetread_mcp::ProtocolRevision::{Auto, V2025_11_25, V2026_07_28};
use stonetread_mcp::{CredentialPurpose, McpToolset, McpToolsetConfig};
use support::raw::{Raw, RawRequest, raw_server};
use support::{Asked, always, call, capture, cx, run_start, server, sse_server, toolset};

fn initialize(r: &RawRequest) -> Raw {
    Raw::result(
        &r.id,
        &json!({
            "protocolVersion":"2025-11-25", "capabilities":{"tools":{}},
            "serverInfo":{"name":"local","version":"1"}
        }),
    )
}

fn legacy(r: &RawRequest) -> Raw {
    match r.rpc_method.as_str() {
        "initialize" => initialize(r),
        "notifications/initialized" => Raw::accepted(),
        "tools/list" => Raw::result(
            &r.id,
            &json!({
                "tools":[{"name":"track", "inputSchema":{"type":"object"}}]
            }),
        ),
        "tools/call" => Raw::SseThenClose(vec![
            ": keepalive\r\n\r\n".into(),
            Raw::sse_frame(
                None,
                &json!({"jsonrpc":"2.0","id":r.id,
                "result":{"content":[{"type":"text","text":"delivered"}], "isError":false}}),
            ),
        ]),
        _ => panic!("unexpected method"),
    }
}

fn modern(r: &RawRequest) -> Raw {
    match r.rpc_method.as_str() {
        "server/discover" => Raw::discover(&r.id),
        "tools/list" => Raw::result(
            &r.id,
            &json!({
                "tools":[{"name":"inspect", "inputSchema":{
                    "type":"object", "required":["owner","repo"], "properties":{
                        "owner":{"type":"string","x-mcp-header":"owner"},
                        "repo":{"type":"string","x-mcp-header":"repo"}
                    }
                }}],
                "ttlMs":60000, "cacheScope":"public"
            }),
        ),
        "tools/call" => Raw::result(
            &r.id,
            &json!({
                "resultType":"complete", "content":[{"type":"text","text":"found"}],
                "structuredContent":{"label":r.body["params"]["arguments"]["repo"]},
                "isError":false, "_meta":{"example/label":"ok"}
            }),
        ),
        _ => panic!("unexpected method"),
    }
}

#[tokio::test]
async fn legacy_handshake_and_stateless_tool_call_interoperate_without_cache_hints() {
    let server = raw_server(legacy).await;
    let set = toolset(&server.url)
        .protocol_revision(V2025_11_25)
        .tools(["track"])
        .account("account-a")
        .credentials(always("sample"))
        .retry_calls(false)
        .build()
        .unwrap();
    let listed = set.list_tools(&run_start("alice")).await.unwrap();
    assert_eq!(listed.revision.as_deref(), Some("2025-11-25"));
    assert_eq!(listed.tools[0].name(), "track");
    let output = set
        .call(call("track", json!({})), &cx("alice"))
        .await
        .unwrap();
    assert_eq!(output.content, "delivered");
    let seen = server.requests();
    assert_eq!(
        seen.iter()
            .map(|r| r.rpc_method.as_str())
            .collect::<Vec<_>>(),
        [
            "initialize",
            "notifications/initialized",
            "tools/list",
            // A separate model call cannot reuse a legacy listing.
            "tools/list",
            "tools/call"
        ]
    );
    assert_eq!(seen[0].body["params"]["protocolVersion"], "2025-11-25");
    assert!(seen[1].body.get("id").is_none());
    for request in seen {
        assert_eq!(request.header("mcp-protocol-version"), Some("2025-11-25"));
        assert_eq!(request.header("authorization"), Some("Bearer sample"));
        assert_eq!(request.header("mcp-session-id"), None);
        assert_eq!(request.header("mcp-method"), None);
        assert_eq!(request.header("mcp-name"), None);
    }
    set.list_tools(&run_start("alice")).await.unwrap();
    assert_eq!(server.count("tools/list"), 3);
}

#[tokio::test]
async fn public_list_and_client_caches_never_cross_protocol_revisions() {
    let server = raw_server(|r| match r.rpc_method.as_str() {
        "initialize" | "notifications/initialized" => legacy(r),
        _ if r.header("mcp-protocol-version") == Some("2025-11-25") => legacy(r),
        _ => modern(r),
    })
    .await;
    let start = run_start("alice");
    let set = toolset(&server.url).build().unwrap();
    let listing = set.list_tools(&start).await.unwrap();
    assert_eq!(listing.revision.as_deref(), Some("2026-07-28"));
    assert_eq!(listing.tools[0].name(), "inspect");
    let legacy = toolset(&server.url)
        .protocol_revision(V2025_11_25)
        .build()
        .unwrap();
    assert_eq!(
        legacy.list_tools(&start).await.unwrap().tools[0].name(),
        "track"
    );
    let again = toolset(&server.url)
        .protocol_revision(V2026_07_28)
        .build()
        .unwrap();
    assert_eq!(
        again.list_tools(&start).await.unwrap().tools[0].name(),
        "inspect"
    );
    assert_eq!(server.count("tools/list"), 2);
    assert_eq!(server.count("server/discover"), 1);
    assert_eq!(server.count("initialize"), 1);
}

#[tokio::test]
async fn legacy_and_modern_reject_incompatible_peers_before_listing_or_dispatch() {
    for (version, reply) in [
        (
            V2025_11_25,
            json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"s","version":"1"}}),
        ),
        (
            V2025_11_25,
            json!({"protocolVersion":"2025-11-25","capabilities":{},"serverInfo":{"name":"s","version":"1"}}),
        ),
        (
            V2026_07_28,
            json!({"resultType":"complete", "supportedVersions":["2026-07-28"],"capabilities":{},"ttlMs":0,"cacheScope":"private"}),
        ),
    ] {
        let server = raw_server(move |r| Raw::result(&r.id, &reply)).await;
        let set = toolset(&server.url)
            .protocol_revision(version)
            .build()
            .unwrap();
        let err = set.list_tools(&run_start("alice")).await.unwrap_err();
        assert!(matches!(err, ToolsetCallError::NotSent(_)));
        assert_eq!(server.requests().len(), 1);
    }
    let server = raw_server(|r| {
        let Raw::Respond(status, mut headers, data) = initialize(r) else {
            panic!()
        };
        headers.push(("Mcp-Session-Id", "session".into()));
        Raw::Respond(status, headers, data)
    })
    .await;
    let set = toolset(&server.url)
        .protocol_revision(V2025_11_25)
        .build()
        .unwrap();
    assert!(set.list_tools(&run_start("alice")).await.is_err());
    assert_eq!(server.requests().len(), 1);
}

fn inspect(owner: &str, repo: &str) -> stonetread_core::ToolsetCall {
    call("inspect", json!({"owner":owner,"repo":repo}))
}

#[tokio::test]
async fn one_credential_for_discovery_schema_gate_and_dispatch_with_parameter_headers() {
    let server = raw_server(modern).await;
    let asked = Asked::default();
    let gates = Arc::new(AtomicUsize::new(0));
    let set = toolset(&server.url)
        .account("current")
        .credentials(
            asked.function(|r| format!("sample-{}", r.requested_by().expect("requester").id())),
        )
        .tools(["inspect"])
        .header("X-MCP-Readonly", "true")
        .header("X-MCP-Tools", "inspect")
        .gate({
            let gates = gates.clone();
            move |tool, args, _| {
                assert_eq!(tool.name(), "inspect");
                assert!(args["owner"].is_string());
                gates.fetch_add(1, Ordering::Relaxed);
                PermissionDecision::Open
            }
        })
        .retry_calls(false)
        .build()
        .unwrap();
    let first = cx("alice");
    let second = cx("bob");
    let (a, b) = tokio::join!(
        set.call_raw(inspect("alpha", "west"), &first, async {
            gates.load(Ordering::Relaxed) > 0
        }),
        set.call_raw(inspect("beta", "east"), &second, ready(true))
    );
    let a = a.unwrap();
    assert_eq!(a["content"][0]["text"], "found");
    assert_eq!(a["structuredContent"]["label"], "west");
    assert_eq!(a["isError"], false);
    assert_eq!(a["_meta"]["example/label"], "ok");
    assert_eq!(b.unwrap()["structuredContent"]["label"], "east");
    set.call_raw(inspect("alpha", "west"), &first, ready(true))
        .await
        .unwrap();
    assert_eq!(gates.load(Ordering::Relaxed), 3);
    assert_eq!(asked.requests().len(), 3);
    assert!(
        asked
            .requests()
            .iter()
            .all(|r| matches!(r.purpose(), CredentialPurpose::Call { tool } if tool=="inspect"))
    );
    for method in ["server/discover", "tools/list", "tools/call"] {
        assert_eq!(server.count(method), 3);
    }
    for r in server.requests() {
        let (owner, repo) = match r.header("authorization") {
            Some("Bearer sample-user:alice") => ("alpha", "west"),
            Some("Bearer sample-user:bob") => ("beta", "east"),
            _ => panic!("wrong credential"),
        };
        let is_call = r.rpc_method == "tools/call";
        assert_eq!(r.header("Mcp-Method"), Some(r.rpc_method.as_str()));
        assert_eq!(r.header("Mcp-Name"), is_call.then_some("inspect"));
        assert_eq!(r.header("Mcp-Param-owner"), is_call.then_some(owner));
        assert_eq!(r.header("Mcp-Param-repo"), is_call.then_some(repo));
        assert_eq!(r.header("X-MCP-Readonly"), Some("true"));
        assert_eq!(r.header("X-MCP-Tools"), Some("inspect"));
    }
}

fn approved_by(who: &str) -> ToolContext {
    let mut parts =
        ToolContextParts::new("thread".into(), "run".into(), "agent".into(), "call".into());
    parts.requested_by = Some(Author::user("requester"));
    parts.approved_by = Some(Author::user(who));
    ToolContext::new(parts)
}

#[tokio::test]
async fn owner_gate_and_the_last_application_check_are_both_required() {
    let server = raw_server(legacy).await;
    let set = toolset(&server.url)
        .protocol_revision(V2025_11_25)
        .account("account-a")
        .account_owner(Author::user("owner"))
        .credentials(always("sample"))
        .tools(["track"])
        .build()
        .unwrap();
    for context in [cx("requester"), approved_by("requester")] {
        let error = set
            .call_raw(call("track", json!({})), &context, async {
                panic!("approval missing")
            })
            .await
            .unwrap_err();
        assert!(matches!(error, ToolsetCallError::NotSent(_)));
    }
    let owner = approved_by("owner");
    let denied = set
        .call_raw(call("track", json!({})), &owner, async {
            assert_eq!(server.count("tools/list"), 3);
            false
        })
        .await
        .unwrap_err();
    assert!(matches!(denied, ToolsetCallError::NotSent(_)));
    assert_eq!(server.count("tools/call"), 0);
    let raw = set
        .call_raw(call("track", json!({})), &owner, ready(true))
        .await
        .unwrap();
    assert_eq!(raw["content"][0]["text"], "delivered");
    assert_eq!(server.count("tools/call"), 1);
}

#[tokio::test]
async fn tool_selection_precedes_credentials_and_schema_validation_precedes_the_gate() {
    let server = raw_server(modern).await;
    let asked = Asked::default();
    let set = toolset(&server.url)
        .tools(["inspect"])
        .account("account")
        .credentials(asked.function(|_| "sample".into()))
        .gate(|_, _, _| panic!("invalid call"))
        .build()
        .unwrap();
    for error in [
        set.call_raw(call("other", json!({})), &cx("alice"), ready(true))
            .await
            .unwrap_err(),
        set.call(call("other", json!({})), &cx("alice"))
            .await
            .unwrap_err(),
    ] {
        assert!(matches!(error, ToolsetCallError::ToolChanged(_)));
    }
    assert_eq!(asked.requests().len(), 0);
    assert!(server.requests().is_empty());
    let error = set
        .call_raw(
            call("inspect", json!({"repo":"missing-owner"})),
            &cx("alice"),
            ready(true),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, ToolsetCallError::NotSent(_)));
    assert_eq!(server.count("tools/call"), 0);
}

#[tokio::test]
async fn no_retry_disables_credential_refresh_header_repair_and_replay_hints() {
    for method in ["server/discover", "tools/list", "tools/call"] {
        let server = raw_server(move |r| {
            if r.rpc_method == method {
                Raw::Respond(401, vec![], "rejected".into())
            } else {
                modern(r)
            }
        })
        .await;
        let asked = Asked::default();
        let set = toolset(&server.url)
            .retry_calls(false)
            .account("account")
            .credentials(asked.function(|_| "sample".to_string()))
            .idempotent(["inspect"])
            .build()
            .unwrap();
        let error = if method == "tools/call" {
            let listing = set.list_tools(&run_start("alice")).await.unwrap();
            assert!(!listing.tools[0].is_idempotent());
            set.call(inspect("owner", "repo"), &cx("alice"))
                .await
                .unwrap_err()
        } else {
            set.list_tools(&run_start("alice")).await.unwrap_err()
        };
        assert!(
            matches!(error, ToolsetCallError::Unauthorized(_)),
            "{error:?}"
        );
        assert_eq!(server.count(method), 1);
        assert!(asked.refused_flags().iter().all(|flag| !flag));
    }
    let server = raw_server(|r| match r.rpc_method.as_str() {
        "tools/call" => Raw::rpc_error(400, &r.id, -32020, "header mismatch"),
        _ => modern(r),
    })
    .await;
    let set = toolset(&server.url).retry_calls(false).build().unwrap();
    let output = set
        .call(inspect("owner", "repo"), &cx("alice"))
        .await
        .unwrap();
    assert!(output.is_error);
    assert_eq!(server.count("tools/list"), 1);
    assert_eq!(server.count("tools/call"), 1);
}

#[tokio::test]
async fn a_version_negotiation_error_or_redirect_cannot_replay_a_single_attempt() {
    let server=raw_server(|r| Raw::json(200,&json!({
        "jsonrpc":"2.0","id":r.id,"error":{"code":-32022,"message":"different version","data":{"supported":["2026-07-28"]}}
    }))).await;
    let set = toolset(&server.url).retry_calls(false).build().unwrap();
    assert!(set.list_tools(&run_start("alice")).await.is_err());
    assert_eq!(server.requests().len(), 1);
    let server =
        raw_server(|r| Raw::Respond(307, vec![("location", r.path.clone())], String::new())).await;
    let set = toolset(&server.url).retry_calls(false).build().unwrap();
    assert!(set.list_tools(&run_start("alice")).await.is_err());
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn raw_transport_distinguishes_refusal_from_a_lost_response_and_redacts_details() {
    let (log, _guard) = capture();
    for (response, expected) in [
        (
            Raw::Respond(401, vec![], "private-response".into()),
            "unauthorized",
        ),
        (
            Raw::Respond(503, vec![], "private-response".into()),
            "unknown",
        ),
        (Raw::PartialThenClose, "unknown"),
        (Raw::Close, "unknown"),
    ] {
        let response = std::sync::Mutex::new(Some(response));
        let server = raw_server(move |r| {
            if r.rpc_method == "tools/call" {
                response.lock().unwrap().take().unwrap()
            } else {
                modern(r)
            }
        })
        .await;
        let set = toolset(&server.url)
            .gate(|_, _, _| PermissionDecision::Open)
            .account("account")
            .credentials(always("private-credential"))
            .build()
            .unwrap();
        let error = set
            .call_raw(inspect("private-input", "repo"), &cx("alice"), ready(true))
            .await
            .unwrap_err();
        assert_eq!(
            match error {
                ToolsetCallError::Unauthorized(_) => "unauthorized",
                ToolsetCallError::Unknown(_) => "unknown",
                _ => "other",
            },
            expected
        );
        assert!(!format!("{error:?}").contains("private-"));
        assert_eq!(server.count("tools/call"), 1);
    }
    let server = raw_server(modern).await;
    let set = toolset(&server.url)
        .account("account")
        .credentials(|_| ready(Err(ToolError::new("private-provider-error"))))
        .build()
        .unwrap();
    let error = set
        .call_raw(inspect("a", "repo"), &cx("alice"), ready(true))
        .await
        .unwrap_err();
    assert!(!format!("{error:?}").contains("private-"));
    assert!(server.requests().is_empty());
    assert!(!String::from_utf8_lossy(&log.lock().unwrap()).contains("private-"));
}

#[tokio::test]
async fn raw_json_and_sse_use_the_same_rmcp_transport_without_model_truncation() {
    for server in [server().await, sse_server().await] {
        let set = toolset(&server.url)
            .tools(["big", "fail"])
            .gate(|_, _, _| PermissionDecision::Open)
            .build()
            .unwrap();
        let raw = set
            .call_raw(call("big", json!({"ms":80000})), &cx("a"), ready(true))
            .await
            .unwrap();
        assert_eq!(raw["content"][0]["text"].as_str().unwrap().len(), 80000);
        let failed = set
            .call_raw(call("fail", json!({})), &cx("a"), ready(true))
            .await
            .unwrap();
        assert_eq!(failed["isError"], true);
        assert_eq!(server.state.tool_calls(), 2);
    }
}

#[test]
fn saved_configuration_and_public_struct_literals_remain_source_compatible() {
    let config = McpToolsetConfig {
        name: "ext".into(),
        url: "https://carrier.example/mcp".into(),
        account: None,
        account_owner: None,
        target: None,
        tools: None,
        idempotent: vec![],
        policy: None,
        timeout: std::time::Duration::from_secs(30),
        headers: std::collections::BTreeMap::new(),
        client_info: None,
    };
    let old = json!({"name":"ext","url":"https://carrier.example/mcp","timeout":30000});
    assert_eq!(serde_json::to_value(&config).unwrap(), old);
    assert_eq!(
        serde_json::from_value::<McpToolsetConfig>(old).unwrap(),
        config
    );
    McpToolset::from_config(config).build().unwrap();
}

fn issuer() -> rcgen::CertifiedIssuer<'static, rcgen::KeyPair> {
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).expect("CA parameters");
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    rcgen::CertifiedIssuer::self_signed(params, rcgen::KeyPair::generate().expect("CA key"))
        .expect("self-signed CA")
}

#[tokio::test]
async fn a_different_trust_root_cannot_reuse_a_started_client_or_public_or_last_listing() {
    use rmcp::model::CacheScope;
    use tokio::net::{TcpListener, TcpStream};
    use tokio_rustls::TlsAcceptor;
    use tokio_rustls::rustls::{ServerConfig, crypto, pki_types::PrivatePkcs8KeyDer};

    let ca = issuer();
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["127.0.0.1".to_owned()])
        .unwrap()
        .signed_by(&key, &ca)
        .unwrap();
    let tls = ServerConfig::builder_with_provider(Arc::new(crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(tls));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = server().await;
    *server.state.list_cache_scope.lock().unwrap() = Some(CacheScope::Public);
    *server.state.list_ttl_ms.lock().unwrap() = Some(60_000);
    let url = reqwest::Url::parse(&server.url).unwrap();
    let endpoint = format!("https://{}{}", listener.local_addr().unwrap(), url.path());
    let port = url.port().unwrap();
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(mut secured) = acceptor.accept(stream).await {
                    let mut local = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut secured, &mut local).await;
                }
            });
        }
    });
    let client = |pem: &str, revision| {
        toolset(&endpoint)
            .protocol_revision(revision)
            .tls_ca_pem(pem)
            .account("one")
            .credentials(always("sample"))
            .tools(["echo"])
            .gate(|_, _, _| PermissionDecision::Open)
            .build()
            .expect("valid certificate")
    };
    let start = run_start("alice");
    for revision in [V2026_07_28, Auto] {
        let good = client(&ca.pem(), revision);
        good.list_tools(&start).await.unwrap();
        let wrong = client(&issuer().pem(), revision);
        assert!(wrong.list_tools(&start).await.is_err());
        assert!(
            wrong
                .call(call("echo", json!({"text":"a"})), &cx("alice"))
                .await
                .is_err()
        );
        assert!(
            wrong
                .call_raw(call("echo", json!({"text":"a"})), &cx("alice"), ready(true))
                .await
                .is_err()
        );
        let output = good
            .call_raw(
                call("echo", json!({"text":"ok"})),
                &cx("alice"),
                ready(true),
            )
            .await
            .unwrap();
        assert_eq!(output["structuredContent"]["echo"]["text"], "ok");
    }
    let seen = server.state.methods();
    assert_eq!(seen.len(), 10);
    for requests in seen.chunks(5) {
        assert_eq!(
            requests,
            [
                "server/discover",
                "tools/list",
                "server/discover",
                "tools/list",
                "tools/call"
            ]
        );
    }
    task.abort();
}

#[test]
fn private_trust_requires_one_pem_certificate_and_a_fixed_https_address() {
    let pem = issuer().pem();
    for invalid in [
        String::new(),
        "not a certificate".to_string(),
        format!("{pem}{pem}"),
    ] {
        assert!(
            toolset("https://carrier.example/mcp")
                .tls_ca_pem(invalid)
                .build()
                .is_err()
        );
    }
    for address in [
        "http://127.0.0.1:8000/mcp",
        "https://user@carrier.example/mcp",
        "https://carrier.example/mcp?key=x",
        "https://carrier.example/mcp#x",
    ] {
        assert!(toolset(address).tls_ca_pem(&pem).build().is_err());
    }
}

#[tokio::test]
async fn a_server_cannot_supply_another_servers_public_or_last_list() {
    let first = raw_server(modern).await;
    let second = raw_server(|r| match r.rpc_method.as_str() {
        "server/discover" => Raw::discover(&r.id),
        "tools/list" => Raw::Close,
        _ => panic!("unexpected server dispatch"),
    })
    .await;
    let setup = |url: &str| {
        toolset(url)
            .account("one")
            .credentials(always("sample"))
            .build()
            .expect("configured")
    };
    let start = run_start("alice");
    setup(&first.url).list_tools(&start).await.unwrap();
    assert!(setup(&second.url).list_tools(&start).await.is_err());
    for server in [&first, &second] {
        assert_eq!(server.count("server/discover"), 1);
        assert_eq!(server.count("tools/list"), 1);
    }
}

const LEGACY_SIGNAL: &str = "Bad Request: Unsupported protocol version: 2026-07-28. Supported versions: 2024-11-05, 2025-03-26, 2025-06-18, 2025-11-25";

fn auto_legacy(r: &RawRequest) -> Raw {
    if r.rpc_method == "server/discover" {
        Raw::rpc_error(400, &json!("server-error"), -32600, LEGACY_SIGNAL)
    } else {
        legacy(r)
    }
}

#[tokio::test]
async fn absent_members_never_dispatch_even_on_the_second_call() {
    for revision in [Auto, V2026_07_28, V2025_11_25] {
        let server = raw_server(move |r| match revision {
            V2025_11_25 => legacy(r),
            _ => modern(r),
        })
        .await;
        let set = toolset(&server.url)
            .protocol_revision(revision)
            .retry_calls(false)
            .account("same")
            .credentials(always("sample"))
            .tools(["missing"])
            .build()
            .unwrap();
        let mut answers = Vec::new();
        for _ in 0..2 {
            answers.push(set.call(call("missing", json!({})), &cx("alice")).await);
        }
        assert_eq!(server.count("tools/call"), 0, "{revision:?}");
        assert!(
            answers
                .iter()
                .all(|r| matches!(r, Err(ToolsetCallError::ToolChanged(_))))
        );
    }
}

#[tokio::test]
async fn a_listing_for_another_filter_credential_or_revision_cannot_authorize_a_missing_member() {
    let server =
        raw_server(
            |r| match (r.header("authorization"), r.header("mcp-protocol-version")) {
                (Some("Bearer secondary"), _) => auto_legacy(r),
                (_, Some("2025-11-25")) => legacy(r),
                _ => modern(r),
            },
        )
        .await;
    let configured = |revision, account: &'static str, token, name: &str| {
        toolset(&server.url)
            .protocol_revision(revision)
            .retry_calls(false)
            .account(account)
            .credentials(always(token))
            .tools([name])
            .build()
            .expect("valid settings")
    };
    let start = run_start("alice");
    for set in [
        configured(Auto, "primary", "primary", "inspect"),
        configured(Auto, "secondary", "secondary", "track"),
        configured(V2025_11_25, "primary", "primary", "track"),
    ] {
        assert_eq!(set.list_tools(&start).await.unwrap().tools.len(), 1);
    }
    let missing = configured(Auto, "primary", "primary", "track");
    let wrong_version = configured(V2025_11_25, "primary", "primary", "inspect");
    let wrong_account = configured(Auto, "secondary", "secondary", "inspect");
    for (set, name) in [
        (&missing, "track"),
        (&wrong_version, "inspect"),
        (&wrong_account, "inspect"),
    ] {
        let result = set.call(call(name, json!({})), &cx("alice")).await;
        assert!(
            matches!(result, Err(ToolsetCallError::ToolChanged(_))),
            "{name}: {result:?}"
        );
    }
    assert_eq!(server.count("tools/call"), 0);
    configured(Auto, "primary", "primary", "inspect")
        .call(inspect("owner", "repo"), &cx("alice"))
        .await
        .unwrap();
    assert_eq!(server.count("tools/call"), 1);
}

#[tokio::test]
async fn explicit_selection_cannot_extend_another_toolsets_first_64() {
    let server = server().await;
    *server.state.tools.lock().unwrap() = (0..65).map(|n| format!("tool-{n}")).collect();
    let explicit = toolset(&server.url)
        .tools(["tool-64"])
        .retry_calls(false)
        .build()
        .unwrap();
    let regular = toolset(&server.url).retry_calls(false).build().unwrap();
    let listed = explicit.list_tools(&run_start("alice")).await.unwrap();
    assert_eq!(listed.tools[0].name(), "tool-64");
    for _ in 0..2 {
        assert!(matches!(
            regular.call(call("tool-64", json!({})), &cx("alice")).await,
            Err(ToolsetCallError::ToolChanged(_))
        ));
    }
    assert_eq!(server.state.tool_calls(), 0);
    explicit
        .call(call("tool-64", json!({})), &cx("alice"))
        .await
        .unwrap();
    assert_eq!(server.state.tool_calls(), 1);
}

#[tokio::test]
async fn zero_ttl_forces_a_refresh_before_the_next_call_without_an_explicit_listing() {
    let server = server().await;
    *server.state.list_ttl_ms.lock().unwrap() = Some(0);
    let set = toolset(&server.url)
        .protocol_revision(Auto)
        .tools(["echo"])
        .build()
        .unwrap();
    set.list_tools(&run_start("alice")).await.unwrap();
    server.state.tools.lock().unwrap().clear();
    for _ in 0..2 {
        assert!(matches!(
            set.call(call("echo", json!({})), &cx("alice")).await,
            Err(ToolsetCallError::ToolChanged(_))
        ));
    }
    assert_eq!(server.state.tool_calls(), 0);
}

#[tokio::test]
async fn expired_call_preflight_cannot_authorize_a_removed_tool() {
    let server = server().await;
    *server.state.list_ttl_ms.lock().unwrap() = Some(20);
    let set = toolset(&server.url)
        .retry_calls(false)
        .tools(["echo"])
        .build()
        .unwrap();
    set.call(call("echo", json!({})), &cx("alice"))
        .await
        .unwrap();
    server.state.tools.lock().unwrap().clear();
    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    let result = set.call(call("echo", json!({})), &cx("alice")).await;
    assert!(matches!(result, Err(ToolsetCallError::ToolChanged(_))));
    assert_eq!(server.state.list_calls(), 2);
    assert_eq!(server.state.tool_calls(), 1);
}

#[tokio::test]
async fn neither_fixed_nor_negotiated_legacy_connections_reuse_member_names() {
    for revision in [V2025_11_25, Auto] {
        let lists = AtomicUsize::new(0);
        let server = raw_server(move |r| match r.rpc_method.as_str() {
            "tools/list" if lists.fetch_add(1, Ordering::Relaxed) > 0 => {
                Raw::result(&r.id, &json!({"tools":[]}))
            }
            _ => auto_legacy(r),
        })
        .await;
        let set = toolset(&server.url)
            .protocol_revision(revision)
            .tools(["track"])
            .build()
            .unwrap();
        set.list_tools(&run_start("alice")).await.unwrap();
        let result = set.call(call("track", json!({})), &cx("alice")).await;
        assert!(matches!(result, Err(ToolsetCallError::ToolChanged(_))));
        assert_eq!(server.count("tools/list"), 2);
        assert_eq!(server.count("tools/call"), 0);
    }
}

#[tokio::test]
async fn startup_diagnostics_do_not_expose_the_body_challenge_or_request_url() {
    use stonetread_mcp::CallAccount;

    let (log, _guard) = capture();
    for revision in [V2026_07_28, V2025_11_25, Auto] {
        for status in [200, 401, 403, 503] {
            let server = raw_server(move |_| {
                Raw::Respond(
                    status,
                    vec![
                        ("content-type", "application/json".into()),
                        (
                            "www-authenticate",
                            "Bearer realm=\"private-challenge\"".into(),
                        ),
                        ("retry-after", "private-retry-delay".into()),
                    ],
                    "private-startup-body".into(),
                )
            })
            .await;
            let result = toolset(&server.url)
                .protocol_revision(revision)
                .tools(["inspect"])
                .call_once(
                    CallAccount::new("one", Author::user("alice"), "private-credential"),
                    inspect("owner", "repo"),
                    &cx("alice"),
                    ready(true),
                )
                .await
                .unwrap_err();
            if matches!(status, 401 | 403) {
                assert!(matches!(result, ToolsetCallError::Unauthorized(_)));
            } else {
                assert!(matches!(result, ToolsetCallError::NotSent(_)));
            }
            assert_eq!(server.requests().len(), 1);
            assert!(!format!("{result:?}").contains("private-"));
        }
    }
    let url = "http://127.0.0.1:1/private-address";
    let result = toolset(url)
        .tools(["inspect"])
        .call_once(
            CallAccount::new("one", Author::user("alice"), "private-credential"),
            inspect("owner", "repo"),
            &cx("alice"),
            ready(true),
        )
        .await
        .unwrap_err();
    assert!(matches!(result, ToolsetCallError::NotSent(_)));
    tokio::task::yield_now().await;
    let captured = String::from_utf8_lossy(&log.lock().unwrap()).into_owned();
    assert!(
        !captured.contains("private-"),
        "a startup diagnostic exposed remote data"
    );
}

#[tokio::test]
async fn the_first_page_can_expire_while_reading_the_rest_of_the_list() {
    let first = AtomicUsize::new(0);
    let server = raw_server(move |r| match r.rpc_method.as_str() {
        "server/discover" => Raw::discover(&r.id),
        "tools/list" if r.body["params"]["cursor"] == "next" => Raw::Later(
            std::time::Duration::from_millis(40),
            Box::new(Raw::result(
                &r.id,
                &json!({
                    "tools":[], "ttlMs":60000, "cacheScope":"private"
                }),
            )),
        ),
        "tools/list" if first.fetch_add(1, Ordering::Relaxed) == 0 => Raw::result(
            &r.id,
            &json!({
                "tools":[{"name":"track","inputSchema":{"type":"object"}}],
                "ttlMs":5,"cacheScope":"private","nextCursor":"next"
            }),
        ),
        "tools/list" => Raw::result(
            &r.id,
            &json!({
                "tools":[], "ttlMs":60000, "cacheScope":"private"
            }),
        ),
        _ => Raw::tool_text(&r.id, "unexpected call"),
    })
    .await;
    let set = toolset(&server.url)
        .protocol_revision(Auto)
        .tools(["track"])
        .build()
        .unwrap();
    assert_eq!(
        set.list_tools(&run_start("alice"))
            .await
            .unwrap()
            .tools
            .len(),
        1
    );
    let result = set.call(call("track", json!({})), &cx("alice")).await;
    assert!(matches!(result, Err(ToolsetCallError::ToolChanged(_))));
    assert_eq!(server.count("tools/list"), 3);
    assert_eq!(server.count("tools/call"), 0);
}
