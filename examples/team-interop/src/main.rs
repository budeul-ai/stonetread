//! Run the entire example on a temporary loopback port, without model credentials.
use anyhow::{Result, ensure};
use serde_json::json;
use stonetread::MessageId;
use stonetread::prelude::*;
use team_interop::{Client, Grant, demo, router};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<()> {
    let runtime = demo::runtime(demo::script()).await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let grant = Grant {
        thread: ThreadId::generate(),
        by: Author::user("demo"),
    };
    let token = MessageId::generate();
    let app = router(runtime.clone(), addr, [(token.to_string(), grant)].into());
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let client = Client::new(addr, token.as_str())?;
    let card = client.card().await?;
    ensure!(card["supportedInterfaces"][0]["protocolVersion"] == "1.0");
    let message =
        json!({"messageId":"m1","role":"ROLE_USER","parts":[{"text":"Prepare a report."}]});
    let response = client
        .call(1, "SendMessage", json!({"message":message}))
        .await?;
    ensure!(
        response["result"]["task"]["status"]["state"] == "TASK_STATE_COMPLETED",
        "{response}"
    );
    let task = client
        .call(2, "GetTask", json!({"id":response["result"]["task"]["id"]}))
        .await?;
    println!("{}", serde_json::to_string_pretty(&task)?);
    server.abort();
    runtime.shutdown().await;
    Ok(())
}
