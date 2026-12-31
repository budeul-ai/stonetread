use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{Instruction, Outcome, RecentRuns};

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let writer = Agent::builder("writer")
        .model("scripted")
        .instruction(Instruction::new(
            "team",
            "결정, 담당자, 마감일 순서로 적는다.",
        ))
        .context_source(RecentRuns::in_threads(["meeting-41"]).limit(3))
        .build()?;
    let model = ScriptedProvider::new()
        .then_text("예산을 확정했습니다.")
        .then_text("지난 회의에서 예산을 확정했습니다.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(writer)
        .build()
        .await?;
    for (thread, prompt) in [
        ("meeting-41", "오늘 예산을 확정합니다."),
        ("meeting-42", "지난 회의의 결론은?"),
    ] {
        let request = RunRequest::new(thread, "writer").message(Message::user(prompt));
        let result = runtime.run(request).await?.wait().await?;
        assert_eq!(result.outcome, Outcome::Succeeded);
    }
    let stored = runtime
        .stored_messages(&ThreadId::parse("meeting-42")?)
        .await?;
    let hidden = stored
        .iter()
        .find(|m| {
            !m.visible
                && m.for_agent
                    .as_ref()
                    .is_some_and(|key| key.as_str() == "writer")
        })
        .expect("writer에게 전달된 요약");
    assert!(hidden.text().contains("예산을 확정했습니다."));
    assert!(
        model.requests()[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("오늘 예산을 확정합니다."))
    );
    println!("{}", hidden.text());
    runtime.shutdown().await;
    Ok(())
}
