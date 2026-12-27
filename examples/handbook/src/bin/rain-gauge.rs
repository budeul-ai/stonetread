//! A weather station records one rainfall reading. If the receipt is ambiguous,
//! the operator reads the original observation instead of sending it twice.
use std::sync::{Arc, Mutex};

use anyhow::ensure;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use serde_json::{Value, json};
use stonetread::mcp::{CallAccount, McpToolset, ProtocolRevision};
use stonetread::{Author, ToolsetCall, ToolsetCallError};

type Readings = Arc<Mutex<Vec<Value>>>;

async fn station(State(rows): State<Readings>, Json(rpc): Json<Value>) -> Response {
    let id = &rpc["id"];
    match rpc["method"].as_str() {
        Some("initialize") => (
            [("mcp-session-id", "gauge-demo")],
            Json(json!({"jsonrpc":"2.0","id":id,"result":{
                "protocolVersion":"2025-11-25","capabilities":{"tools":{}},
                "serverInfo":{"name":"weather","version":"1"}
            }})),
        )
            .into_response(),
        Some("notifications/initialized") => StatusCode::ACCEPTED.into_response(),
        Some("tools/list") => Json(json!({"jsonrpc":"2.0","id":id,"result":{"tools":[
            {"name":"record","inputSchema":{"type":"object","required":["sample","mm"],
                "properties":{"sample":{"type":"string"},"mm":{"type":"integer"}}}},
            {"name":"lookup","inputSchema":{"type":"object","required":["sample"],
                "properties":{"sample":{"type":"string"}}}}
        ]}}))
        .into_response(),
        Some("tools/call") => {
            let args = &rpc["params"]["arguments"];
            let mut observed = rows.lock().unwrap();
            match rpc["params"]["name"].as_str() {
                Some("record") => {
                    observed.push(args.clone());
                    // Both spellings decode to "recorded". A JSON map would hide the first.
                    let result = r#"{"content":[],"structuredContent":{"recorded":false,"rec\u006frded":true}}"#;
                    (
                        [("content-type", "application/json")],
                        format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{result}}}"#),
                    )
                        .into_response()
                }
                Some("lookup") => {
                    let row = observed.iter().find(|r| r["sample"] == args["sample"]);
                    let reply = json!({"jsonrpc":"2.0","id":id,"result":{"content":[],"structuredContent":{"row":row}}});
                    (
                        [("content-type", "text/event-stream")],
                        format!("data: {reply}\n\n"),
                    )
                        .into_response()
                }
                _ => StatusCode::BAD_REQUEST.into_response(),
            }
        }
        _ => StatusCode::BAD_REQUEST.into_response(),
    }
}

async fn example() -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}/mcp", listener.local_addr()?);
    let readings = Readings::default();
    let app = Router::new()
        .route(
            "/mcp",
            post(station).delete(|| async { StatusCode::NO_CONTENT }),
        )
        .with_state(readings.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await });

    let operator = Author::user("weather-observer");
    let send = async |tool: &str, args: Value| {
        let request = ToolsetCall {
            tool: tool.into(),
            arguments: args,
        };
        let account = CallAccount::without_bearer("weather-station", operator.clone());
        McpToolset::http("weather", &endpoint)
            .protocol_revision(ProtocolRevision::V2025_11_25)
            .isolated_http_session(true)
            .tools([tool])
            .call_once_for(
                account,
                request,
                &operator,
                &format!("{tool}-7"),
                |check| async move {
                    match check.call().tool.as_str() {
                        "record" => {
                            check.request_id() == "record-7"
                                && check.call().arguments == json!({"sample":"bay-7","mm":12})
                        }
                        "lookup" => {
                            check.request_id() == "lookup-7"
                                && check.call().arguments == json!({"sample":"bay-7"})
                        }
                        _ => false,
                    }
                },
            )
            .await
    };
    let sample = json!({"sample":"bay-7","mm":12});
    let receipt = send("record", sample.clone()).await;
    ensure!(matches!(receipt, Err(ToolsetCallError::Unknown(_))));
    let verification = send("lookup", json!({"sample":"bay-7"}))
        .await
        .map_err(|_| anyhow::anyhow!("cannot confirm the original reading"))?;
    ensure!(verification["structuredContent"]["row"] == sample);
    ensure!(readings.lock().unwrap().len() == 1);
    server.abort();
    println!("Receipt unknown. Original observation confirmed 12 mm. One write.");
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    example().await
}

#[tokio::test]
async fn reconcile_without_resubmitting() -> anyhow::Result<()> {
    example().await
}
