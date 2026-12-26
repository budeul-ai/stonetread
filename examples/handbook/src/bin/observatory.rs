//! A planetarium reads a public timetable over MCP. Each operation uses a
//! short-lived session. The local service never receives a visitor credential.
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::ensure;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use serde_json::{Value, json};
use stonetread::mcp::{CallAccount, McpToolset, McpToolsetBuilder, ProtocolRevision};
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{ToolsetCall, ToolsetCallError};

const SESSION: &str = "mcp-session-id";
const ACCOUNT: &str = "public-timetable";

#[derive(Default)]
struct Sky {
    open: BTreeSet<String>,
    issued: usize,
    reads: usize,
    closed: usize,
    expired: usize,
    expire_next: bool,
}

type Service = Arc<Mutex<Sky>>;

async fn operation(
    State(service): State<Service>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if headers.contains_key("authorization") {
        return StatusCode::FORBIDDEN.into_response();
    }
    let reply = |v: Value| Json(json!({"jsonrpc":"2.0","id":body["id"],"result":v}));
    let mut sky = service.lock().unwrap();
    if body["method"] == "initialize" {
        assert!(!headers.contains_key(SESSION));
        sky.issued += 1;
        let id = format!("visit-{}", sky.issued);
        assert!(sky.open.insert(id.clone()));
        let hello = reply(json!({
            "protocolVersion":"2025-11-25", "capabilities":{"tools":{}},
            "serverInfo":{"name":"timetable","version":"1"}
        }));
        return ([(SESSION, id)], hello).into_response();
    }
    let Some(session) = headers.get(SESSION).and_then(|v| v.to_str().ok()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !sky.open.contains(session) {
        return StatusCode::NOT_FOUND.into_response();
    }
    match body["method"].as_str() {
        Some("notifications/initialized") => StatusCode::ACCEPTED.into_response(),
        Some("tools/list") if std::mem::take(&mut sky.expire_next) => {
            // A 404 retires the session at the server. The client must not
            // renew it, resend the request or try to delete it again.
            assert!(sky.open.remove(session));
            sky.expired += 1;
            StatusCode::NOT_FOUND.into_response()
        }
        Some("tools/list") => reply(json!({"tools":[{
            "name":"doors","description":"Local opening time for today's public show.",
            "inputSchema":{"type":"object","additionalProperties":false}
        }]}))
        .into_response(),
        Some("tools/call") if body["params"]["name"] == "doors" => {
            sky.reads += 1;
            reply(json!({"content":[{"type":"text","text":"18:45"}],"isError":false}))
                .into_response()
        }
        _ => StatusCode::BAD_REQUEST.into_response(),
    }
}

async fn close_session(State(service): State<Service>, headers: HeaderMap) -> StatusCode {
    assert!(!headers.contains_key("authorization"));
    let mut sky = service.lock().unwrap();
    assert!(sky.open.remove(headers[SESSION].to_str().unwrap()));
    sky.closed += 1;
    StatusCode::NO_CONTENT
}

fn service(url: &str) -> McpToolsetBuilder {
    McpToolset::http("sky", url)
        .protocol_revision(ProtocolRevision::V2025_11_25)
        .isolated_http_session(true)
        .tools(["doors"])
        .timeout(Duration::from_secs(4))
}

async fn visit(url: &str, member: &str, consent: bool) -> anyhow::Result<()> {
    let visitor = Author::user(member);
    let owner = visitor.clone();
    let endpoint = url.to_owned();
    let tool = Tool::builder("show_time")
        .description("Check when the planetarium opens today.")
        .input_schema(json!({"type":"object","additionalProperties":false}))
        .function(move |cx, _| {
            let endpoint = endpoint.clone();
            let owner = owner.clone();
            async move {
                // The runtime supplies the requester's actual execution context.
                // Recheck the visitor's choice immediately before dispatch.
                let account = CallAccount::without_bearer(ACCOUNT, owner);
                let lookup = ToolsetCall {
                    tool: "doors".into(),
                    arguments: json!({}),
                };
                match service(&endpoint)
                    .call_once(account, lookup, &cx, async { consent })
                    .await
                {
                    Ok(value) if value["isError"] != true => value["content"][0]["text"]
                        .as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| ToolError::new("Missing time")),
                    Err(ToolsetCallError::Unknown(_)) => {
                        Err(ToolError::unknown("Time unconfirmed"))
                    }
                    _ => Err(ToolError::new("Timetable unavailable")),
                }
            }
        })
        .effect(ToolEffect::ReadOnly);
    let model = ScriptedProvider::new()
        .then_call("show_time", json!({}))
        .then_text("Done");
    let agent = Agent::builder("guide")
        .model("scripted")
        .tool(tool)
        .build()?;
    let rt = Runtime::builder()
        .agent(agent)
        .model_provider(model.clone())
        .store(MemoryStore::new())
        .build()
        .await?;
    let finished = rt
        .run(
            RunRequest::new("lobby", "guide")
                .message(Message::user("When can we enter?").author(&visitor)),
        )
        .await?
        .wait()
        .await?;
    ensure!(finished.outcome == Outcome::Succeeded);
    let observed = model.requests()[1]
        .messages()
        .iter()
        .any(|row| row.text().contains("18:45"));
    ensure!(observed == consent);
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

async fn example() -> anyhow::Result<()> {
    let sky = Service::default();
    let router = Router::new()
        .route("/mcp", post(operation).delete(close_session))
        .with_state(sky.clone());
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}/mcp", socket.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(socket, router).await });
    let owner = Author::user("visitor");
    let account = || CallAccount::without_bearer(ACCOUNT, owner.clone());
    let wrong = service(&endpoint)
        .discover_once(account(), &Author::user("guest"))
        .await;
    ensure!(wrong.is_err() && sky.lock().unwrap().issued == 0);
    let listing = service(&endpoint)
        .discover_once(account(), &owner)
        .await
        .map_err(|_| anyhow::anyhow!("could not discover the public timetable"))?;
    ensure!(listing.tools.len() == 1 && listing.tools[0].name() == "doors");
    tokio::try_join!(
        visit(&endpoint, "visitor", true),
        visit(&endpoint, "guest", true)
    )?;
    visit(&endpoint, "visitor", false).await?;
    sky.lock().unwrap().expire_next = true;
    ensure!(
        service(&endpoint)
            .discover_once(account(), &owner)
            .await
            .is_err()
    );
    tokio::time::timeout(Duration::from_secs(5), async {
        while !sky.lock().unwrap().open.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    server.abort();
    let state = sky.lock().unwrap();
    ensure!((state.issued, state.closed, state.expired, state.reads) == (5, 4, 1, 2));
    println!(
        "Planetarium opens at 18:45. Two visits, one withdrawal. Four sessions closed and one expired."
    );
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    example().await
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn visitors_are_isolated_and_withdrawal_and_expiry_never_read_the_schedule() {
        super::example().await.unwrap();
    }
}
