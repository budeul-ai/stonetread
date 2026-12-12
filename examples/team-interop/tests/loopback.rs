//! Exercise a real HTTP connection and real StoneTread scheduler with scripted model replies.
use std::time::Duration;

use anyhow::Result;
use serde_json::{Value, json};
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use team_interop::{Client, Grant, router};
use tokio::net::TcpListener;

fn message(id: &str, text: &str) -> Value {
    json!({"message":{"role":"ROLE_USER","messageId":id,"parts":[{"text":text}]}})
}

#[tokio::test]
async fn task_roundtrip_and_access_control() -> Result<()> {
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                Reply::call(
                    "spawn_agent",
                    json!({"agent":"researcher","task":"Check a fact."}),
                ),
                Reply::call(
                    "wait_agent",
                    json!({"tasks":[],"mode":"all","timeout_ms":10000}),
                ),
                Reply::text("Done."),
                Reply::text("never").pause_after(0, pause.clone()),
            ],
        )
        .script("researcher", [Reply::text("private evidence")]);
    let rt = team_interop::demo::runtime(model.clone()).await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let grants = [
        (
            "owner".to_string(),
            Grant {
                thread: "t".into(),
                by: Author::user("a"),
            },
        ),
        (
            "peer".to_string(),
            Grant {
                thread: "t".into(),
                by: Author::user("b"),
            },
        ),
        (
            "other".to_string(),
            Grant {
                thread: "other".into(),
                by: Author::user("a"),
            },
        ),
    ];
    let app = router(rt.clone(), addr, grants.into());
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let client = Client::new(addr, "owner")?;
    let card = client.card().await?;
    assert_eq!(
        card["supportedInterfaces"][0]["url"],
        format!("http://{addr}/rpc")
    );
    assert!(
        Client::new(addr, "unknown")?
            .call(1, "ListTasks", json!({}))
            .await
            .is_err()
    );

    let first = message("first", "private instruction");
    let sent = client.call(1, "SendMessage", first.clone()).await?;
    let task = &sent["result"]["task"];
    assert_eq!(task["status"]["state"], "TASK_STATE_COMPLETED", "{sent}");
    assert_eq!(task["artifacts"][0]["parts"][0]["text"], "Done.");
    assert!(!task.to_string().contains("private instruction"));
    let child = rt
        .tasks(&"t".into())
        .await?
        .into_iter()
        .find(|task| task.parent_id.is_some())
        .expect("the lead spawned a private child");
    assert_eq!(child.result.as_deref(), Some("private evidence"));
    let hidden = client.call(20, "GetTask", json!({"id":child.id})).await?;
    assert_eq!(hidden["error"]["code"], -32001);
    assert!(!sent.to_string().contains("private evidence"));
    let fetched = client.call(2, "GetTask", json!({"id":task["id"]})).await?;
    assert_eq!(&fetched["result"], task);
    let replay = client.call(3, "SendMessage", first).await?;
    assert_eq!(&replay["result"]["task"], task);
    let closed = client
        .call(4, "CancelTask", json!({"id":task["id"]}))
        .await?;
    assert_eq!(closed["error"]["code"], -32002);

    let mut second = message("second", "Run in the background.");
    second["configuration"] = json!({"returnImmediately":true});
    let accepted = client.call(5, "SendMessage", second).await?;
    let id = &accepted["result"]["task"]["id"];
    assert!(id.is_string(), "{accepted}");
    tokio::time::timeout(Duration::from_secs(5), pause.entered()).await?;
    let page = client.call(6, "ListTasks", json!({"pageSize":1})).await?;
    let list = &page["result"];
    assert_eq!(list["totalSize"], 2);
    assert!(list["tasks"][0].get("artifacts").is_none());
    let next = client
        .call(
            7,
            "ListTasks",
            json!({"pageSize":1,"pageToken":list["nextPageToken"]}),
        )
        .await?;
    assert_ne!(next["result"]["tasks"][0]["id"], list["tasks"][0]["id"]);
    assert_eq!(next["result"]["nextPageToken"], "");

    let mut follow = message("follow", "Please summarize.");
    follow["message"]["taskId"] = id.clone();
    follow["configuration"] = json!({"returnImmediately":true});
    for key in ["peer", "other"] {
        let outsider = Client::new(addr, key)?;
        let hidden = outsider.call(8, "ListTasks", json!({})).await?;
        assert_eq!(hidden["result"]["totalSize"], 0);
        for method in ["GetTask", "CancelTask"] {
            let denied = outsider.call(9, method, json!({"id":id})).await?;
            assert_eq!(denied["error"]["code"], -32001);
        }
        let denied = outsider.call(10, "SendMessage", follow.clone()).await?;
        assert_eq!(denied["error"]["code"], -32001);
    }
    let steered = client.call(11, "SendMessage", follow).await?;
    assert_eq!(&steered["result"]["task"]["id"], id);
    let canceled = client.call(12, "CancelTask", json!({"id":id})).await?;
    assert_eq!(canceled["result"]["status"]["state"], "TASK_STATE_CANCELED");
    let completed = client
        .call(
            13,
            "ListTasks",
            json!({"status":"TASK_STATE_COMPLETED","includeArtifacts":true}),
        )
        .await?;
    assert_eq!(completed["result"]["tasks"], json!([task]));
    pause.release();
    server.abort();
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}
