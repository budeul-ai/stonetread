use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let writer = Agent::builder("writer")
        .name("회의록 작성자")
        .model("scripted")
        .instructions("회의에서 결정한 사항만 정리한다.")
        .build()?;
    let model = ScriptedProvider::new().then_text("금요일에 배포합니다.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(writer)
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
