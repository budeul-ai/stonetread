//! A community seed library has already authorized two reservations at a
//! staffed kiosk. Its HTTP adapter does not need an agent or a model.
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::ensure;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use serde_json::{Value, json};
use stonetread::mcp::{CallAccount, McpCallCheck, McpToolset};
use stonetread::{Author, ToolsetCall, ToolsetCallError};

const CONNECTION: &str = "seed-desk";
const DEMO_TOKEN: &str = "local-fixture-only";

#[derive(Default)]
struct Library {
    requests: usize,
    reserved: Vec<String>,
}

type Stock = Arc<Mutex<Library>>;

async fn service(
    State(stock): State<Stock>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let bearer = format!("Bearer {DEMO_TOKEN}");
    if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some(bearer.as_str()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut library = stock.lock().unwrap();
    library.requests += 1;
    let result = match body["method"].as_str() {
        Some("server/discover") => json!({
            "resultType": "complete",
            "supportedVersions": ["2026-07-28"],
            "capabilities": {"tools": {}},
            "ttlMs": 0,
            "cacheScope": "private",
            "_meta": {"io.modelcontextprotocol/serverInfo": {"name": "library", "version": "1"}}
        }),
        Some("tools/list") => json!({
            "tools": [{"name": "reserve", "inputSchema": {
                "type": "object", "properties": {"seed": {"type": "string"}},
                "required": ["seed"], "additionalProperties": false
            }}],
            "ttlMs": 0,
            "cacheScope": "private"
        }),
        Some("tools/call") if body["params"]["name"] == "reserve" => {
            let Some(seed) = body["params"]["arguments"]["seed"].as_str() else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            library.reserved.push(seed.to_owned());
            // An intermediary loses the response after the library accepted it.
            if seed == "dill" {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            json!({
                "resultType": "complete",
                "content": [{"type": "text", "text": "Reserved"}],
                "structuredContent": {"reserved": seed},
                "isError": false
            })
        }
        _ => return StatusCode::BAD_REQUEST.into_response(),
    };
    Json(json!({"jsonrpc": "2.0", "id": body["id"], "result": result})).into_response()
}

struct Kiosk {
    url: String,
    member: Author,
    // A production kiosk would claim the request in its durable journal.
    claimed: Mutex<BTreeSet<String>>,
}

impl Kiosk {
    async fn reserve(
        &self,
        requester: &Author,
        request: &str,
        seed: &str,
    ) -> Result<Value, ToolsetCallError> {
        let account = CallAccount::new(CONNECTION, self.member.clone(), DEMO_TOKEN);
        let call = ToolsetCall {
            tool: "reserve".into(),
            arguments: json!({"seed": seed}),
        };
        McpToolset::http("library", &self.url)
            .tools(["reserve"])
            .timeout(Duration::from_secs(5))
            .call_once_for(account, call, requester, request, |check| async move {
                self.claim(check)
            })
            .await
    }

    fn claim(&self, check: McpCallCheck) -> bool {
        let approved = match check.request_id() {
            "reservation-1" => "basil",
            "reservation-2" => "dill",
            _ => return false,
        };
        check.requested_by() == &self.member
            && check.account_id() == CONNECTION
            && check.url() == self.url
            && check.call().tool == "reserve"
            && check.call().arguments == json!({"seed": approved})
            && self
                .claimed
                .lock()
                .unwrap()
                .insert(check.request_id().into())
    }
}

async fn example() -> anyhow::Result<()> {
    let stock = Stock::default();
    let api = Router::new()
        .route("/mcp", post(service))
        .with_state(stock.clone());
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let kiosk = Kiosk {
        url: format!("http://{}/mcp", socket.local_addr()?),
        member: Author::user("member"),
        claimed: Mutex::default(),
    };
    let server = tokio::spawn(async move { axum::serve(socket, api).await });
    let by = &kiosk.member;
    let wrong = kiosk
        .reserve(&Author::user("other"), "reservation-1", "basil")
        .await;
    ensure!(matches!(wrong, Err(ToolsetCallError::NotSent(_))));
    ensure!(stock.lock().unwrap().requests == 0);
    let changed = kiosk.reserve(by, "reservation-1", "thyme").await;
    ensure!(matches!(changed, Err(ToolsetCallError::NotSent(_))));
    // Two concurrent button clicks still claim the same approved request.
    let (left, right) = tokio::join!(
        kiosk.reserve(by, "reservation-1", "basil"),
        kiosk.reserve(by, "reservation-1", "basil")
    );
    let (accepted, blocked) = match (left, right) {
        (Ok(receipt), Err(reason)) | (Err(reason), Ok(receipt)) => (receipt, reason),
        _ => anyhow::bail!("expected a single reservation"),
    };
    ensure!(matches!(blocked, ToolsetCallError::NotSent(_)));
    ensure!(accepted["structuredContent"]["reserved"] == "basil");
    let lost = kiosk.reserve(by, "reservation-2", "dill").await;
    ensure!(matches!(lost, Err(ToolsetCallError::Unknown(_))));
    // A duplicate submission reaches the application's final check. Neither
    // the confirmed nor the uncertain reservation gets sent a second time.
    for (request, seed) in [("reservation-1", "basil"), ("reservation-2", "dill")] {
        let duplicate = kiosk.reserve(by, request, seed).await;
        ensure!(matches!(duplicate, Err(ToolsetCallError::NotSent(_))));
    }
    server.abort();
    ensure!(stock.lock().unwrap().reserved == ["basil", "dill"]);
    println!("Two packets reserved. One confirmed, one outcome unknown. No duplicate sends.");
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    example().await
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn the_kiosk_claims_each_authorized_reservation_once() {
        super::example().await.unwrap();
    }
}
