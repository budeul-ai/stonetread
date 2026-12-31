use stonetread::Outcome;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let writer = Agent::builder("writer").model("scripted").build()?;
    let model = ScriptedProvider::new()
        .then_text("금요일 배포로 기록했습니다.")
        .then_text("배포일은 금요일입니다.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(writer)
        .build()
        .await?;
    let thread = ThreadId::parse("meeting-42")?;
    for text in ["배포는 금요일이야.", "배포일이 언제였지?"] {
        let message = Message::user(text).author("user:editor");
        let run = runtime
            .run(RunRequest::new(&thread, "writer").message(message))
            .await?;
        let result = run.wait().await?;
        assert_eq!(result.outcome, Outcome::Succeeded);
        println!("{}", result.text());
    }
    assert!(
        model.requests()[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("배포는 금요일이야."))
    );
    runtime.shutdown().await;
    Ok(())
}
