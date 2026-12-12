use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

fn default_limit() -> u8 {
    2
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Rooms {
    /// 필요한 최소 좌석 수.
    #[schemars(range(min = 1, max = 20))]
    seats: u8,
    /// 보여 줄 회의실 수.
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 5))]
    limit: u8,
}

/// 인원에 맞는 회의실을 찾는다.
#[tool(idempotent)]
async fn find_rooms(Input(filter): Input<Rooms>) -> ToolResult<String> {
    let rooms = [("단풍", 4), ("소나무", 8), ("느티", 12)];
    Ok(rooms
        .iter()
        .filter(|(_, seats)| *seats >= filter.seats)
        .take(usize::from(filter.limit))
        .map(|(name, _)| *name)
        .collect::<Vec<_>>()
        .join(", "))
}

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let model = ScriptedProvider::new()
        .then_call("find_rooms", json!({"seats": 6, "limit": 8}))
        .then_call("find_rooms", json!({"seats": 6}))
        .then_text("6명이 들어갈 수 있는 회의실은 소나무와 느티입니다.");
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("office")
                .model("scripted")
                .tool(find_rooms)
                .build()?,
        )
        .build()
        .await?;
    let request = RunRequest::new("rooms", "office")
        .message(Message::user("6명이 쓸 수 있는 회의실을 찾아 줘."));
    let result = rt.run(request).await?.wait().await?;
    let requests = model.requests();
    assert!(
        requests[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("/limit"))
    );
    assert!(
        requests[2]
            .messages()
            .iter()
            .any(|m| m.text().contains("소나무, 느티"))
    );
    model.assert_done();
    println!("{}", result.text());
    rt.shutdown().await;
    Ok(())
}
