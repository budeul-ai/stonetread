//! In-process MCP servers for the tests, and small helpers.
//!
//! `server(Era)` is an rmcp Streamable HTTP server in one of three shapes, recording every HTTP
//! request it receives; `raw::raw_server` is a hand-written one for what an rmcp server does
//! not do. Every server has its own address path, so the process-wide caches of the toolset
//! never mix two tests.
// Test setup: a failure here is a broken test, and the panic says where. Each test file
// uses a different part of it.
#![allow(dead_code, clippy::unwrap_used)]

pub mod engine;
pub mod raw;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use http::HeaderMap;
use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock,
    DiscoverResult, ErrorCode, JsonObject, ListToolsResult, PaginatedRequestParams,
    ProtocolVersion, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, ServerHandler};
use serde_json::{Value, json};

use stonetread_core::{
    Author, DataMap, RunStart, ToolContext, ToolContextParts, ToolError, ToolsetCall,
};
use stonetread_mcp::{CredentialRequest, McpToolset, McpToolsetBuilder};
use tokio_util::sync::CancellationToken;

static PATHS: AtomicUsize = AtomicUsize::new(0);

/// A path no other server uses, also not one of another test process: nextest runs each test
/// in its own process, and a port one of them freed can be bound by the next while a client of
/// the first still sends to it.
pub fn next_path() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        PATHS.fetch_add(1, Ordering::SeqCst)
    )
}

/// Which revisions the rmcp test server speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Era {
    /// 2026-07-28 only: `server/discover`, no `initialize`, no session.
    Modern,
    /// A server older than 2026-07-28: it does not know `server/discover`, wants `initialize`
    /// and hands out a session.
    Legacy,
    /// A current SDK limited to 2025-11-25: it answers discovery with "unsupported protocol
    /// version" and its list, then wants `initialize` and a session.
    LegacyTyped,
}

/// One HTTP request as the server saw it.
#[derive(Clone, Debug)]
pub struct Seen {
    pub http_method: String,
    /// The JSON-RPC method of the body, or `""`.
    pub rpc_method: String,
    pub headers: HeaderMap,
    pub body: Value,
}

impl Seen {
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    }
}

/// What the test server does and what it saw. Tests change it while the server runs.
#[derive(Default)]
pub struct ServerState {
    pub seen: Mutex<Vec<Seen>>,
    pub tool_calls: AtomicUsize,
    /// How many running tools saw their request cancelled.
    pub tool_cancels: AtomicUsize,
    pub list_calls: AtomicUsize,
    /// `ttlMs` and `cacheScope` put on `tools/list` results; `None` leaves them to rmcp.
    pub list_ttl_ms: Mutex<Option<u64>>,
    pub list_cache_scope: Mutex<Option<CacheScope>>,
    /// Hands out the tools in pages of this size.
    pub page_size: Mutex<Option<usize>>,
    /// The tools the server offers now.
    pub tools: Mutex<Vec<String>>,
    /// Input schemas that replace the default one, by tool.
    pub schemas: Mutex<HashMap<String, Value>>,
    /// When set, only these bearer tokens are let in (401 otherwise, with a challenge).
    pub valid_tokens: Mutex<Option<HashSet<String>>>,
    /// Tokens answered with 403.
    pub forbidden_tokens: Mutex<HashSet<String>>,
    /// Answer 401 without the `WWW-Authenticate` challenge, as some proxies do.
    pub plain_401: Mutex<bool>,
    /// Forget the session of the next request that carries one (a 2025 "session gone").
    pub forget_next_session: Mutex<bool>,
    gone_sessions: Mutex<HashSet<String>>,
}

impl ServerState {
    pub fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    pub fn seen_rpc(&self, method: &str) -> Vec<Seen> {
        self.seen()
            .into_iter()
            .filter(|s| s.rpc_method == method)
            .collect()
    }

    pub fn methods(&self) -> Vec<String> {
        self.seen().into_iter().map(|s| s.rpc_method).collect()
    }

    pub fn tool_calls(&self) -> usize {
        self.tool_calls.load(Ordering::SeqCst)
    }

    pub fn list_calls(&self) -> usize {
        self.list_calls.load(Ordering::SeqCst)
    }

    pub fn tool_cancels(&self) -> usize {
        self.tool_cancels.load(Ordering::SeqCst)
    }

    pub fn allow_tokens(&self, tokens: &[&str]) {
        *self.valid_tokens.lock().unwrap() = Some(tokens.iter().map(|t| (*t).to_owned()).collect());
    }
}

#[derive(Clone)]
struct TestServer {
    era: Era,
    state: Arc<ServerState>,
}

fn object(value: Value) -> JsonObject {
    match value {
        Value::Object(map) => map,
        other => panic!("not an object: {other}"),
    }
}

fn tool_def(name: &str, schemas: &HashMap<String, Value>) -> Tool {
    let schema = object(schemas.get(name).cloned().unwrap_or_else(|| {
        json!({
            "type": "object",
            "properties": { "text": { "type": "string" }, "ms": { "type": "integer" } },
        })
    }));
    let mut tool = Tool::new(
        name.to_owned(),
        format!("the {name} tool"),
        Arc::new(schema),
    );
    if name == "echo" {
        tool.annotations = Some(serde_json::from_value(json!({"readOnlyHint": true})).unwrap());
    }
    tool
}

impl ServerHandler for TestServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        match self.era {
            Era::Modern => Cow::Borrowed(&[ProtocolVersion::V_2026_07_28]),
            Era::Legacy => Cow::Borrowed(ProtocolVersion::KNOWN_VERSIONS),
            Era::LegacyTyped => Cow::Borrowed(&[ProtocolVersion::V_2025_11_25]),
        }
    }

    fn discover(
        &self,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<DiscoverResult, ErrorData>> + Send + '_ {
        std::future::ready(match self.era {
            // What a server older than 2026-07-28 answers.
            Era::Legacy => Err(ErrorData::new(
                ErrorCode::METHOD_NOT_FOUND,
                "Method not found",
                None,
            )),
            Era::Modern | Era::LegacyTyped => Ok(DiscoverResult::new(
                self.supported_protocol_versions().into_owned(),
                self.get_info().capabilities,
            )),
        })
    }

    fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> + Send + '_ {
        self.state.list_calls.fetch_add(1, Ordering::SeqCst);
        let schemas = self.state.schemas.lock().unwrap().clone();
        let all: Vec<Tool> = self
            .state
            .tools
            .lock()
            .unwrap()
            .iter()
            .map(|name| tool_def(name, &schemas))
            .collect();
        let start: usize = request
            .and_then(|r| r.cursor)
            .map_or(0, |c| c.parse().unwrap());
        let (tools, next) = match *self.state.page_size.lock().unwrap() {
            Some(size) => {
                let end = (start + size).min(all.len());
                (
                    all[start..end].to_vec(),
                    (end < all.len()).then(|| end.to_string()),
                )
            }
            None => (all, None),
        };
        let mut result = ListToolsResult::with_all_items(tools);
        result.next_cursor = next;
        result.ttl_ms = *self.state.list_ttl_ms.lock().unwrap();
        result.cache_scope = *self.state.list_cache_scope.lock().unwrap();
        std::future::ready(Ok(result))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.state.tool_calls.fetch_add(1, Ordering::SeqCst);
        let args = request.arguments.clone().unwrap_or_default();
        let name = request.name.to_string();
        if !self.state.tools.lock().unwrap().contains(&name) {
            // The specification's protocol error for a tool the server does not have.
            return Err(ErrorData::invalid_params(
                format!("Unknown tool: {name}"),
                None,
            ));
        }
        let result = match name.as_str() {
            "echo" => {
                let text = args.get("text").and_then(Value::as_str).unwrap_or("");
                let mut result = CallToolResult::success(vec![ContentBlock::text(text.to_owned())]);
                result.structured_content = Some(json!({ "echo": args }));
                result
            }
            "fail" => CallToolResult::error(vec![ContentBlock::text("the upstream API said no")]),
            "sleep" => {
                let ms = args.get("ms").and_then(Value::as_u64).unwrap_or(0);
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_millis(ms)) => {}
                    () = context.ct.cancelled() => {
                        self.state.tool_cancels.fetch_add(1, Ordering::SeqCst);
                        return Err(ErrorData::internal_error("cancelled", None));
                    }
                }
                CallToolResult::success(vec![ContentBlock::text("slept")])
            }
            "big" => {
                let n =
                    usize::try_from(args.get("ms").and_then(Value::as_u64).unwrap_or(0)).unwrap();
                CallToolResult::success(vec![ContentBlock::text("x".repeat(n))])
            }
            "whoami" => {
                let auth = context
                    .extensions
                    .get::<http::request::Parts>()
                    .and_then(|p| p.headers.get("authorization"))
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("<none>")
                    .to_owned();
                CallToolResult::success(vec![ContentBlock::text(auth)])
            }
            _ => CallToolResult::success(vec![ContentBlock::text(name.clone())]),
        };
        Ok(result.into())
    }
}

async fn record(State(state): State<Arc<ServerState>>, request: Request, next: Next) -> Response {
    let (parts, body) = request.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX)
        .await
        .unwrap_or_default();
    let body = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
    let rpc_method = body
        .get("method")
        .and_then(Value::as_str)
        .map_or_default(str::to_owned);
    state.seen.lock().unwrap().push(Seen {
        http_method: parts.method.to_string(),
        rpc_method,
        headers: parts.headers.clone(),
        body,
    });
    next.run(Request::from_parts(parts, Body::from(bytes)))
        .await
}

async fn gatekeeper(
    State(state): State<Arc<ServerState>>,
    request: Request,
    next: Next,
) -> Response {
    let token = request
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("")
        .to_owned();
    if state.forbidden_tokens.lock().unwrap().contains(&token) {
        return (http::StatusCode::FORBIDDEN, "forbidden").into_response();
    }
    let refused = state
        .valid_tokens
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|valid| !valid.contains(&token));
    if refused {
        let mut response = (http::StatusCode::UNAUTHORIZED, "unauthorized").into_response();
        if !*state.plain_401.lock().unwrap() {
            response.headers_mut().insert(
                "www-authenticate",
                http::HeaderValue::from_static("Bearer error=\"invalid_token\""),
            );
        }
        return response;
    }
    if let Some(session) = request
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
    {
        let mut forget = state.forget_next_session.lock().unwrap();
        if *forget && request.method() == http::Method::POST {
            *forget = false;
            state.gone_sessions.lock().unwrap().insert(session.clone());
        }
        drop(forget);
        if state.gone_sessions.lock().unwrap().contains(&session) {
            return (http::StatusCode::NOT_FOUND, "session not found").into_response();
        }
    }
    next.run(request).await
}

/// A running rmcp test server. Stops when dropped.
pub struct Server {
    pub url: String,
    pub state: Arc<ServerState>,
    ct: CancellationToken,
}

impl Server {
    /// Stops the server now; later requests are refused at the connection.
    pub async fn stop(&self) {
        self.ct.cancel();
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.ct.cancel();
    }
}

/// The tools a test server offers unless a test changes them.
pub const TOOLS: [&str; 5] = ["echo", "fail", "sleep", "big", "whoami"];

/// An rmcp server of `era` that answers every request as JSON.
pub async fn server(era: Era) -> Server {
    server_answering(era, true).await
}

/// The same server answering as SSE, the default of rmcp's server and of the TypeScript SDK.
pub async fn sse_server(era: Era) -> Server {
    server_answering(era, false).await
}

async fn server_answering(era: Era, json: bool) -> Server {
    let state = Arc::new(ServerState::default());
    *state.tools.lock().unwrap() = TOOLS.iter().map(|t| (*t).to_owned()).collect();
    let ct = CancellationToken::new();
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(era != Era::Modern)
        .with_json_response(json)
        .with_sse_keep_alive(None)
        .with_cancellation_token(ct.child_token());
    let handler = TestServer {
        era,
        state: state.clone(),
    };
    let service: StreamableHttpService<TestServer, LocalSessionManager> =
        StreamableHttpService::new(move || Ok(handler.clone()), Arc::default(), config);
    let path = format!("/mcp/{}", next_path());
    let router = axum::Router::new()
        .nest_service(&path, service)
        .layer(middleware::from_fn_with_state(state.clone(), gatekeeper))
        .layer(middleware::from_fn_with_state(state.clone(), record));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn({
        let ct = ct.clone();
        async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move { ct.cancelled_owned().await })
                .await;
        }
    });
    Server {
        url: format!("http://{addr}{path}"),
        state,
        ct,
    }
}

/// The start of a run asked for by `who`.
pub fn run_start(who: &str) -> RunStart {
    RunStart::new(
        "t-1".into(),
        "r-1".into(),
        "assistant".into(),
        Some(Author::user(who)),
        1,
    )
}

/// The context of a call made in a run asked for by `who`.
pub fn cx(who: &str) -> ToolContext {
    cx_with_cancel(who, CancellationToken::new())
}

pub fn cx_with_cancel(who: &str, cancel: CancellationToken) -> ToolContext {
    ToolContext::new(ToolContextParts {
        thread_id: "t-1".into(),
        run_id: "r-1".into(),
        agent: "assistant".into(),
        requested_by: Some(Author::user(who)),
        approved_by: None,
        tool_call_id: "call-1".into(),
        input: None,
        data: DataMap::new(),
        cancel,
        host: None,
    })
}

pub fn call(tool: &str, arguments: Value) -> ToolsetCall {
    ToolsetCall {
        tool: tool.into(),
        arguments,
    }
}

/// A toolset named `ext` with a 5 second time limit.
pub fn toolset(url: &str) -> McpToolsetBuilder {
    McpToolset::http("ext", url).timeout(Duration::from_secs(5))
}

/// Records what the credential function was asked.
#[derive(Clone, Default)]
pub struct Asked(Arc<Mutex<Vec<CredentialRequest>>>);

impl Asked {
    pub fn requests(&self) -> Vec<CredentialRequest> {
        self.0.lock().unwrap().clone()
    }

    pub fn refused_flags(&self) -> Vec<bool> {
        self.requests()
            .iter()
            .map(CredentialRequest::refused)
            .collect()
    }

    /// A credential function that records each request and gives the token `answer(request)`.
    pub fn function(
        &self,
        answer: impl Fn(&CredentialRequest) -> String + Send + Sync + 'static,
    ) -> impl Fn(CredentialRequest) -> std::future::Ready<Result<Option<String>, ToolError>>
    + Send
    + Sync
    + 'static {
        let asked = self.0.clone();
        move |request| {
            let token = Some(answer(&request));
            asked.lock().unwrap().push(request);
            std::future::ready(Ok(token))
        }
    }
}

/// A credential function that always gives `token`.
pub fn always(
    token: &'static str,
) -> impl Fn(CredentialRequest) -> std::future::Ready<Result<Option<String>, ToolError>>
+ Send
+ Sync
+ 'static {
    move |_| std::future::ready(Ok(Some(token.to_owned())))
}
