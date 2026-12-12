//! Round trips on duplex byte streams using the same newline framing as stdio.
use std::time::Duration;

use anyhow::Result;
use serde_json::{Value, json};
use stonetread::Author;
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use team_interop::{acp, demo};
use tokio::io::{self, AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};
use tokio::time::timeout;

async fn send(out: &mut DuplexStream, value: Value) -> Result<()> {
    out.write_all(format!("{value}\n").as_bytes()).await?;
    Ok(())
}

async fn receive(input: &mut Lines<BufReader<DuplexStream>>) -> Result<Value> {
    let line = timeout(Duration::from_secs(5), input.next_line())
        .await??
        .expect("ACP response");
    Ok(serde_json::from_str(&line)?)
}

async fn turn(expose: bool, cancel: Option<bool>) -> Result<()> {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                Reply::call(
                    "spawn_agent",
                    json!({"agent":"researcher","task":"private task"}),
                ),
                Reply::call(
                    "wait_agent",
                    json!({"tasks":[],"mode":"all","timeout_ms":10000}),
                ),
                Reply::text("Public answer."),
            ],
        )
        .script(
            "researcher",
            [Reply::text("private worker reply").pause_after(0, pause.clone())],
        );
    let rt = demo::runtime(model).await?;
    let (mut client, input) = io::duplex(8192);
    let (output, reader) = io::duplex(8192);
    let mut reader = BufReader::new(reader).lines();
    let agent = tokio::spawn(async move {
        let result = acp::serve(&rt, &Author::user("owner"), BufReader::new(input), output).await;
        rt.shutdown().await;
        result
    });
    let caps = if expose {
        json!({"subagents":{}})
    } else {
        json!({})
    };
    send(
        &mut client,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":1,"clientCapabilities":caps
        }}),
    )
    .await?;
    assert_eq!(receive(&mut reader).await?["result"]["protocolVersion"], 1);
    send(
        &mut client,
        json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{
            "cwd":"/","mcpServers":[]
        }}),
    )
    .await?;
    let session = receive(&mut reader).await?["result"]["sessionId"].clone();
    assert!(session.is_string());
    send(
        &mut client,
        json!({"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{
            "sessionId":session,"prompt":[{"type":"text","text":"Go."}]
        }}),
    )
    .await?;
    timeout(Duration::from_secs(5), pause.entered()).await?;
    if cancel.is_none() {
        pause.release();
    }
    let mut child = None;
    let mut idle = None;
    let mut answered = false;
    let prompt_canceled = cancel == Some(false);
    loop {
        let msg = receive(&mut reader).await?;
        assert!(!msg.to_string().contains("private"));
        if msg["id"] == 3 {
            assert_eq!(
                msg["result"]["stopReason"],
                if prompt_canceled {
                    "cancelled"
                } else {
                    "end_turn"
                }
            );
            break;
        }
        assert_eq!(msg["method"], "session/update");
        assert_eq!(msg["params"]["sessionId"], session);
        let update = &msg["params"]["update"];
        if update["sessionUpdate"] == "agent_message_chunk" {
            answered = true;
            assert_eq!(update["content"]["text"], "Public answer.");
            continue;
        }
        assert!(expose);
        assert_eq!(update["sessionUpdate"], "subagent_update");
        let id = &update["sessionId"];
        assert_ne!(id, &session);
        if let Some(previous) = &child {
            assert_eq!(previous, id);
        }
        if update["state"]["state"] == "running" && child.is_none() {
            assert!(update["capabilities"]["cancel"].is_object());
            if let Some(only_child) = cancel {
                let target = if only_child { id } else { &session };
                send(&mut client,json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":target}})).await?;
            }
        }
        if update["state"]["state"] == "idle" {
            idle = Some(update["state"]["stopReason"].clone());
            assert!(update["capabilities"].get("cancel").is_none());
        }
        child = Some(id.clone());
    }
    assert_eq!(answered, !prompt_canceled);
    assert_eq!(child.is_some(), expose);
    if expose {
        assert_eq!(
            idle,
            Some(json!(if cancel.is_some() {
                "cancelled"
            } else {
                "end_turn"
            }))
        );
    }
    pause.release();
    drop(client);
    timeout(Duration::from_secs(5), agent).await???;
    Ok(())
}

#[tokio::test]
async fn children_require_client_capability() -> Result<()> {
    turn(false, None).await?;
    turn(true, None).await
}

#[tokio::test]
async fn root_cancel_stops_the_turn_but_child_cancel_does_not() -> Result<()> {
    turn(true, Some(false)).await?;
    turn(true, Some(true)).await
}
