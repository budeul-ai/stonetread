use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{Outcome, PermissionMode};

/// 팀별로 회의록을 공개한다.
#[tool(approval(remember = "publish:{team}"))]
async fn publish(team: String) -> ToolResult<String> {
    Ok(format!("{team} 팀에 공유했습니다."))
}

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let writer = Agent::builder("writer")
        .name("회의록 작성자")
        .model("scripted")
        .tool(publish)
        .max_tool_calls(4)
        .tool_call_limit("publish", 1)
        .instructions("회의에서 결정한 사항만 정리한다.")
        .build()?;
    let entries = writer.permissions();
    let entry = &entries[0];
    assert_eq!(entry.name, "publish");
    assert_eq!(entry.mode, PermissionMode::Approval);
    assert!(
        entry
            .remember
            .as_ref()
            .is_some_and(|r| r.matches_key("publish:dev"))
    );
    let model = ScriptedProvider::new().then_text("금요일에 배포합니다.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(writer)
        .require_declared_permissions()
        .build()
        .await?;
    let request = RunRequest::new("meeting-42", "writer").message(Message::user("회의 결론은?"));
    let result = runtime.run(request).await?.wait().await?;
    assert_eq!(result.outcome, Outcome::Succeeded);
    assert!(
        model.requests()[0]
            .instructions()
            .contains("회의에서 결정한 사항만 정리한다.")
    );
    println!("{}", result.text());
    runtime.shutdown().await;
    Ok(())
}
