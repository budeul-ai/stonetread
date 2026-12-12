use serde_json::json;
use stonetread::agui;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = ScriptedProvider::new()
        .then_call("open_page", json!({"path": "/projects/spring"}))
        .then_text("프로젝트를 열었습니다.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(Agent::builder("budeul").model("scripted").build()?)
        .build()
        .await?;
    let thread = ThreadId::parse("private-1")?;
    let me = Author::user("1");
    // 이 앱에서 user:1과 budeul의 개인 대화는 private-1이다.
    let mut request = json!({
        "threadId":"private-1", "runId":"web-1", "messages":[{"role":"user","id":"m1","content":"프로젝트 열어 줘"}],
        "tools":[{"name":"open_page","description":"화면 열기",
            "parameters":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}},
                 {"name":"other","description":"다른 도구","parameters":{"type":"object"}}],
        "context":[], "state":{}, "forwardedProps":{}
    });
    let input = agui::decode(request.to_string().as_bytes())?;
    let received = runtime.receive(&thread, &input, &me).await?;
    let screen_tools = received.client_tools.into_iter().filter(|t| {
        thread.as_str() == "private-1" && ["open_page", "show_message"].contains(&t.name.as_str())
    });
    let first = runtime
        .run(
            RunRequest::new(&thread, "budeul")
                .requested_by(me.clone())
                .client_tools(screen_tools),
        )
        .await?
        .wait()
        .await?;
    let call = &first.client_tool_calls[0];
    assert_eq!(call.name, "open_page");
    assert!(!model.requests()[0].tool_names().contains(&"other"));

    // 브라우저의 다음 AG-UI 요청에 실행 결과가 실린다.
    request["runId"] = json!("web-2");
    request["messages"].as_array_mut().unwrap().push(json!({
        "role": "tool", "id": "m2", "toolCallId": call.id.as_str(), "content": "봄 행사 화면을 열었다"
    }));
    let input = agui::decode(request.to_string().as_bytes())?;
    let received = runtime.receive(&thread, &input, &me).await?;
    println!("{}", received.continued[0].wait().await?.text());
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}
