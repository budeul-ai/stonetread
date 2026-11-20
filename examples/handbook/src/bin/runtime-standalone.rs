use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let writer = Agent::builder("writer").model("scripted").build()?;
    let model = ScriptedProvider::new().then_text("금요일에 배포합니다.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(writer)
        .build()
        .await?;
    let key = "minutes-42-v1";
    let request = RunRequest::threadless("writer")
        .run_id(key)
        .message(Message::user("회의 원문: 금요일에 배포한다."));
    runtime.run(request.clone()).await?;
    let reopened = runtime.run_handle(&RunRef::threadless(key)).await?;
    let result = reopened.wait().await?;
    assert_eq!(result.outcome, Outcome::Succeeded);
    println!("{key} → {}", result.text());

    // 접수 응답을 잃어 같은 작업을 다시 요청한 경우.
    let retried = runtime.run(request).await?;
    assert_eq!(retried.run_ref(), reopened.run_ref());
    assert_eq!(retried.wait().await?.text(), result.text());
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}
