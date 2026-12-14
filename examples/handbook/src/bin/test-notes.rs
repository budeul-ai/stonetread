use std::time::Duration;

use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider, ScriptedToolset};

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let pause = Pause::new();
    let provider = ScriptedProvider::new()
        .then_call("notes__search", json!({"query": "회의록"}))
        .then(Reply::text("회의록을 찾았습니다.").pause_after(0, pause.clone()));
    let tools = ScriptedToolset::new("notes")
        .tool("search", "회의록을 찾습니다")
        .returns("search", json!({"path": "/notes/42"}))
        .gate(|_, _, _| PermissionDecision::Open);
    let agent = Agent::builder("assistant")
        .model("scripted")
        .toolset(tools.clone())
        .build()?;
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(provider.clone())
        .agent(agent)
        .build()
        .await?;

    let run = runtime
        .run(
            RunRequest::new("t-1", "assistant")
                .message(Message::user("회의록 찾아 줘").author("user:1")),
        )
        .await?;
    tokio::time::timeout(Duration::from_secs(5), pause.entered())
        .await
        .expect("두 번째 모델 응답이 멈추는 지점에 도달해야 합니다");
    let calls = tools.calls();
    pause.release();

    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].tool, "search");
    assert_eq!(calls[0].arguments, json!({"query": "회의록"}));
    let result = run.wait().await?;
    assert_eq!(result.text(), "회의록을 찾았습니다.");
    println!("{}", result.text());
    provider.assert_done();
    runtime.shutdown().await;
    Ok(())
}
