use serde_json::json;
use stonetread::SkillToolset;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

/// 회의에서 결정한 내용을 회의록 한 줄로 만든다.
#[tool(idempotent)]
async fn format_decision(decision: String) -> ToolResult<String> {
    Ok(format!("- 결정: {decision}"))
}

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let skill = Skill::builder("meeting-notes")
        .description("회의 결과를 회의록으로 정리할 때 사용한다.")
        .body("결정 사항은 format_decision으로 정리한다. 담당자와 기한도 적는다.")
        .build();
    let minutes = SkillToolset::new(skill).tool(format_decision);
    let agent = Agent::builder("office")
        .model("scripted")
        .skill(minutes)
        .build()?;
    let model = ScriptedProvider::new()
        .then_call("format_decision", json!({"decision": "금요일 배포"}))
        .then_text("- 결정: 금요일 배포");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(agent)
        .build()
        .await?;
    let request = RunRequest::new("office-chat", "office")
        .skill("meeting-notes")
        .message(Message::user(
            "이번 주 금요일에 배포하기로 했어. 회의록을 써 줘.",
        ));
    let result = runtime.run(request).await?.wait().await?;
    let requests = model.requests();
    assert!(requests[0].instructions().contains("담당자와 기한"));
    assert!(requests[0].tool_names().contains(&"format_decision"));
    assert!(
        requests[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("- 결정: 금요일 배포"))
    );
    model.assert_done();
    println!("{}", result.text());
    runtime.shutdown().await;
    Ok(())
}
