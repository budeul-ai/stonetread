//! A planetarium reads a public timetable over MCP. Each operation uses a
//! short-lived session. The local service never receives a visitor credential.
use std::collections::BTreeSet;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use anyhow::ensure;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use serde_json::{Value, json};
use stonetread::Outcome;
use stonetread::mcp::{CallAccount, McpToolset, McpToolsetBuilder, ProtocolRevision};
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

const SESSION: &str = "mcp-session-id";
const ACCOUNT: &str = "public-timetable";

#[derive(Default)]
struct Sky {
    open: BTreeSet<String>,
    issued: usize,
    listed: BTreeSet<String>,
    calls: BTreeSet<String>,
    reads: usize,
    closed: usize,
    expired: usize,
    refused: usize,
    fail_next_call: Option<StatusCode>,
    revoke_on_list: Option<Arc<AtomicBool>>,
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
        Some("tools/list") => {
            // The example has a single page. No session is reused by another run.
            assert!(sky.listed.insert(session.to_owned()));
            if let Some(allowed) = sky.revoke_on_list.take() {
                allowed.store(false, Ordering::SeqCst);
            }
            reply(json!({"tools":[{
                "name":"doors","description":"Local opening time for today's public show.",
                "inputSchema":{"type":"object","additionalProperties":false}
            }]}))
            .into_response()
        }
        Some("tools/call") if body["params"]["name"] == "doors" => {
            assert!(sky.listed.contains(session));
            assert!(sky.calls.insert(session.to_owned()));
            match sky.fail_next_call.take() {
                Some(StatusCode::NOT_FOUND) => {
                    assert!(sky.open.remove(session));
                    sky.expired += 1;
                    return StatusCode::NOT_FOUND.into_response();
                }
                Some(code) => {
                    sky.refused += 1;
                    return code.into_response();
                }
                None => {}
            }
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

#[derive(Clone, Copy, PartialEq)]
enum Visit {
    Read,
    Reject,
    Withdraw,
    Expired,
    Unauthorized,
}

async fn visit(url: &str, sky: &Service, member: &str, scenario: Visit) -> anyhow::Result<()> {
    let visitor = Author::user(member);
    let allowed = Arc::new(AtomicBool::new(true));
    let access = allowed.clone();
    let tools = service(url)
        .for_account_without_bearer(ACCOUNT, visitor.clone())
        .gate(move |tool, args, _| {
            if access.load(Ordering::SeqCst) && tool.name() == "doors" && args == &json!({}) {
                PermissionDecision::approval("Read the planetarium timetable?")
            } else {
                PermissionDecision::deny("Timetable access withdrawn")
            }
        })
        .build()?;
    let model = ScriptedProvider::new()
        .then_call("sky__doors", json!({}))
        .then_text("Done");
    let agent = Agent::builder("guide")
        .model("scripted")
        .toolset(tools)
        .build()?;
    let rt = Runtime::builder()
        .agent(agent)
        .model_provider(model.clone())
        .store(MemoryStore::new())
        .build()
        .await?;
    let thread = ThreadId::generate();
    let first = rt
        .run(
            RunRequest::new(&thread, "guide")
                .message(Message::user("When can we enter?").author(&visitor))
                .requested_by(visitor.clone()),
        )
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(asks) = first.outcome else {
        anyhow::bail!("Missing visitor approval")
    };
    ensure!(asks.len() == 1);
    let q = &asks[0];
    ensure!(q.tool.as_deref() == Some("sky__doors") && q.account.as_deref() == Some(ACCOUNT));
    ensure!(
        q.requested_by.as_ref() == Some(&visitor) && q.account_owner.as_ref() == Some(&visitor)
    );
    // Another visitor cannot approve this operation, even at a public endpoint.
    ensure!(
        rt.answer(
            &thread,
            [Answer::approve(&q.id)],
            &Author::user("bystander")
        )
        .await
        .is_err()
    );
    let answer = match scenario {
        Visit::Reject => Answer::reject(&q.id),
        other => {
            let mut service = sky.lock().unwrap();
            match other {
                Visit::Withdraw => service.revoke_on_list = Some(allowed),
                Visit::Expired => service.fail_next_call = Some(StatusCode::NOT_FOUND),
                Visit::Unauthorized => service.fail_next_call = Some(StatusCode::UNAUTHORIZED),
                Visit::Read | Visit::Reject => {}
            }
            Answer::approve(&q.id)
        }
    };
    let done = rt.answer(&thread, [answer], &visitor).await?.wait().await?;
    ensure!(done.outcome == Outcome::Succeeded && done.pending_questions.is_empty());
    let observed = model.requests()[1]
        .messages()
        .iter()
        .any(|row| row.text().contains("18:45"));
    ensure!(observed == (scenario == Visit::Read));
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
        visit(&endpoint, &sky, "visitor", Visit::Read),
        visit(&endpoint, &sky, "guest", Visit::Read)
    )?;
    for scenario in [
        Visit::Reject,
        Visit::Withdraw,
        Visit::Expired,
        Visit::Unauthorized,
    ] {
        visit(&endpoint, &sky, "visitor", scenario).await?;
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        while !sky.lock().unwrap().open.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    server.abort();
    let state = sky.lock().unwrap();
    ensure!((state.reads, state.calls.len(), state.expired, state.refused) == (2, 4, 1, 1));
    ensure!(state.issued == state.listed.len() && state.issued == state.closed + state.expired);
    println!(
        "Planetarium opens at 18:45. Two visitors, one rejection, one withdrawal. \
        One 404 and one 401, no replay. {} sessions closed, {} expired.",
        state.closed, state.expired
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
    async fn visitor_approvals_are_isolated_and_failed_calls_are_never_replayed() {
        super::example().await.unwrap();
    }
}
