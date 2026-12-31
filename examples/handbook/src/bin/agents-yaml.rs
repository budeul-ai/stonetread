use stonetread::definition::AgentDir;
use stonetread::{prelude::*, testing::ScriptedProvider};

/// 테스트용 서비스의 현재 상태를 확인한다.
#[tool(open)]
async fn service_status() -> ToolResult<String> {
    Ok("정상".into())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let definitions = AgentDir::open(concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/agents"))?;
    let catalog = AgentCatalog::builder()
        .tool(service_status)
        .model("local", "scripted", "demo")
        .build()?;
    let model = ScriptedProvider::new()
        .then_call("service_status", serde_json::json!({}))
        .then_text("서비스는 정상입니다.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .catalog(catalog)
        .agent_source(definitions)
        .require_declared_permissions()
        .build()
        .await?;
    let run = runtime
        .run(RunRequest::new("t1", "devops").message(Message::user("상태 알려줘")))
        .await?;
    let result = run.wait().await?;
    assert_eq!(result.text(), "서비스는 정상입니다.");
    assert!(model.requests()[0].instructions().contains("도구의 결과"));
    println!("{}", result.text());
    runtime.shutdown().await;
    Ok(())
}
