use serde_json::json;
use std::collections::BTreeMap;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

type Rooms = BTreeMap<String, u32>;

/// 회의실 이름으로 수용 인원을 조회한다.
#[tool(idempotent)]
async fn room_capacity(cx: &ToolContext, room: String) -> ToolResult<String> {
    let seats = cx
        .data::<Rooms>()
        .get(&room)
        .ok_or_else(|| ToolError::new("등록되지 않은 회의실입니다"))?;
    Ok(format!("{room} 회의실은 {seats}명까지 이용할 수 있습니다."))
}

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let model = ScriptedProvider::new()
        .then_call("room_capacity", json!({"room": "소나무"}))
        .then_text("8명입니다.");
    let agent = Agent::builder("office")
        .model("scripted")
        .tool(room_capacity)
        .build()?;
    let rooms = Rooms::from([("소나무".to_owned(), 8)]);
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(agent)
        .data(rooms)
        .build()
        .await?;

    let thread = ThreadId::from("office-chat");
    let request = RunRequest::new(&thread, "office")
        .message(Message::user("소나무 회의실에 몇 명까지 들어가?"));
    let result = runtime.run(request).await?.wait().await?;
    assert!(
        model.requests()[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("8명까지"))
    );
    model.assert_done();
    println!("{}", result.text());
    runtime.shutdown().await;
    Ok(())
}
