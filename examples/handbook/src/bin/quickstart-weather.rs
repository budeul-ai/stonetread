use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

/// 예제 도시의 날씨를 반환한다.
#[tool]
async fn weather(city: String) -> ToolResult<String> {
    Ok(format!("{city}: 맑음, 12도"))
}

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let provider = ScriptedProvider::new()
        .then_call("weather", json!({ "city": "서울" }))
        .then_text("서울은 맑고 12도입니다.");
    let agent = Agent::builder("assistant")
        .model("scripted")
        .tool(weather)
        .build()?;

    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(provider.clone())
        .agent(agent)
        .build()
        .await?;

    let thread = ThreadId::generate();
    let message = Message::user("서울 날씨 어때?");
    let request = RunRequest::new(&thread, "assistant").message(message);
    let run = runtime.run(request).await?;

    let result = run.wait().await?;
    println!("{}", result.text());

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}
