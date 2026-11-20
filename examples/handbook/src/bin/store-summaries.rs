use stonetread::RunSummaryQuery;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let writer = Agent::builder("writer").model("scripted").build()?;
    let model = ScriptedProvider::new()
        .then_text("예산 확정")
        .then_text("금요일 배포");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model)
        .agent(writer)
        .build()
        .await?;
    for (thread, question) in [
        ("meeting-41", "예산 결정은?"),
        ("meeting-42", "배포 결정은?"),
    ] {
        let request = RunRequest::new(thread, "writer").message(Message::user(question));
        let result = runtime.run(request).await?.wait().await?;
        assert_eq!(result.outcome, Outcome::Succeeded);
    }
    let query = RunSummaryQuery::new()
        .agent("writer")
        .threads(["meeting-42"])
        .limit(5);
    let summaries = runtime.run_summaries(query).await?;
    assert_eq!(summaries.len(), 1);
    for item in summaries {
        println!("{} → {}", item.request, item.response);
    }
    runtime.shutdown().await;
    Ok(())
}
