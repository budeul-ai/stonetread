//! A tiny MCP server for the carrier (Acme Parcel): Streamable HTTP, JSON responses, no
//! sessions, MCP 2025-06-18. Each account has its own bearer token; every request is logged
//! with the account it came with, so a scenario can see on whose account a call arrived.
//!
//! ```text
//! deskhand-mcp [--port 18085] [--log var/mcp-calls.jsonl]
//! ```

use std::io::Write as _;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};

const VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2025-11-25"];

#[derive(Clone)]
struct Srv {
    log: Arc<std::sync::Mutex<std::fs::File>>,
}

fn account_of(headers: &HeaderMap) -> Option<&'static str> {
    let auth = headers.get("authorization")?.to_str().ok()?;
    match auth.strip_prefix("Bearer ")? {
        "demo-token-east-7f3a" => Some("acme-east"),
        "demo-token-west-91c2" => Some("acme-west"),
        _ => None,
    }
}

fn tools() -> Value {
    json!([
        {
            "name": "track_parcel",
            "description": "Where an order's parcel is now. Read only.",
            "inputSchema": {"type": "object", "properties": {
                "order_id": {"type": "string"},
                "delay_secs": {"type": "integer", "description": "for testing: answer this much later"}
            }, "required": ["order_id"]},
            "annotations": {"readOnlyHint": true}
        },
        {
            "name": "book_pickup",
            "description": "Books a carrier pickup of a parcel (a return) on a date (YYYY-MM-DD).",
            "inputSchema": {"type": "object", "properties": {
                "order_id": {"type": "string"},
                "date": {"type": "string"},
                "delay_secs": {"type": "integer", "description": "for testing: answer this much later"}
            }, "required": ["order_id", "date"]}
        }
    ])
}

impl Srv {
    fn log(&self, line: Value) {
        println!("{line}");
        if let Ok(mut f) = self.log.lock() {
            let _ = writeln!(f, "{line}");
        }
    }
}

fn rpc_result(id: &Value, result: Value) -> Response {
    Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
}

fn rpc_error(id: &Value, code: i64, message: &str, data: Option<Value>) -> Response {
    let mut err = json!({"code": code, "message": message});
    if let Some(d) = data {
        err["data"] = d;
    }
    Json(json!({"jsonrpc": "2.0", "id": id, "error": err})).into_response()
}

async fn mcp(State(srv): State<Srv>, headers: HeaderMap, Json(msg): Json<Value>) -> Response {
    let method = msg["method"].as_str().unwrap_or("").to_owned();
    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    let version = headers
        .get("mcp-protocol-version")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let account = account_of(&headers);
    let at = stonetread::chrono::Utc::now().to_rfc3339();
    srv.log(json!({
        "at": at, "method": method, "account": account, "protocol_header": version,
        "params": msg.get("params").cloned().unwrap_or(Value::Null),
    }));
    let Some(account) = account else {
        return (
            StatusCode::UNAUTHORIZED,
            [("www-authenticate", "Bearer")],
            "unknown or missing token",
        )
            .into_response();
    };
    // A request that names a version this server does not speak (the 2026-07-28 revision).
    if !version.is_empty() && !VERSIONS.contains(&version.as_str()) && method != "initialize" {
        return rpc_error(
            &id,
            -32022,
            "Unsupported protocol version",
            Some(json!({"supported": VERSIONS, "requested": version})),
        );
    }
    if msg.get("id").is_none() {
        // A notification (notifications/initialized, notifications/cancelled).
        return StatusCode::ACCEPTED.into_response();
    }
    match method.as_str() {
        "initialize" => {
            let asked = msg["params"]["protocolVersion"].as_str().unwrap_or("");
            let v = if VERSIONS.contains(&asked) {
                asked
            } else {
                VERSIONS[0]
            };
            rpc_result(
                &id,
                json!({
                    "protocolVersion": v,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "acme-parcel", "version": "0.1.0"}
                }),
            )
        }
        "ping" => rpc_result(&id, json!({})),
        "tools/list" => rpc_result(&id, json!({"tools": tools()})),
        "tools/call" => {
            let name = msg["params"]["name"].as_str().unwrap_or("");
            let args = &msg["params"]["arguments"];
            let order = args["order_id"].as_str().unwrap_or("?").to_owned();
            let delay = args["delay_secs"].as_u64().unwrap_or(0);
            if delay > 0 {
                tokio::time::sleep(Duration::from_secs(delay)).await;
            }
            let text = match name {
                "track_parcel" => format!(
                    "Parcel of {order}: at the Springfield depot, out for delivery tomorrow (account {account})."
                ),
                "book_pickup" => format!(
                    "Pickup booked for {order} on {} (account {account}, booking BK-{}).",
                    args["date"].as_str().unwrap_or("?"),
                    stonetread::chrono::Utc::now().timestamp_millis() % 100_000
                ),
                _ => return rpc_error(&id, -32602, &format!("Unknown tool: {name}"), None),
            };
            srv.log(json!({"at": stonetread::chrono::Utc::now().to_rfc3339(), "done": name, "order": order, "account": account}));
            rpc_result(
                &id,
                json!({"content": [{"type": "text", "text": text}], "isError": false}),
            )
        }
        _ => rpc_error(&id, -32601, &format!("Method not found: {method}"), None),
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut port = 18085u16;
    let mut log = "var/mcp-calls.jsonl".to_owned();
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--port" => port = it.next().and_then(|v| v.parse().ok()).unwrap_or(port),
            "--log" => log = it.next().unwrap_or(log),
            _ => {}
        }
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)?;
    let srv = Srv {
        log: Arc::new(std::sync::Mutex::new(file)),
    };
    let app = Router::new()
        .route(
            "/mcp",
            post(mcp)
                .get(|| async { StatusCode::METHOD_NOT_ALLOWED })
                .delete(|| async { StatusCode::OK }),
        )
        .with_state(srv);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    eprintln!("deskhand-mcp listening on {port}");
    axum::serve(listener, app).await?;
    Ok(())
}
