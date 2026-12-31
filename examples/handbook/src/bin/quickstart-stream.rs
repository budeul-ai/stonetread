use serde_json::json;
use stonetread::Subscribe;
use stonetread::agui::Event;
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
    let mut frames = runtime
        .subscribe(&thread, Subscribe::beginning().until_idle())
        .await?;
    runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("서울 날씨 어때?")))
        .await?;

    while let Some(frame) = frames.next().await {
        let frame = frame?;
        let Some(event) = frame.event()? else {
            continue;
        };
        match event {
            Event::TextMessageContent(e) => print!("{}", e.delta),
            Event::ToolCallStart(e) => println!("\n[도구: {}]", e.tool_call_name),
            Event::RunFinished(_) => println!(),
            _ => {}
        }
    }

    runtime.shutdown().await;
    provider.assert_done();
    Ok(())
}
