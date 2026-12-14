use serde_json::json;
use stonetread::mcp::{McpToolset, McpToolsetConfig};
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Deskhand 데모 서버가 정의한 로컬 acme-east 계정.
    let mut config = McpToolsetConfig::new("carrier", "http://127.0.0.1:18085/mcp");
    config.account = Some("mcp:v1:acme-east".into());
    config.account_owner = Some(Author::user("sam"));
    config.tools = Some(vec!["track_parcel".into(), "book_pickup".into()]);
    config.idempotent = vec!["track_parcel".into()];
    config.policy = Some(
        ToolsetPolicy::closed("등록되지 않은 배송 도구입니다.")
            .open(["track_parcel"])
            .approval(
                ["book_pickup"],
                Approval::new().message("acme-east 계정으로 수거를 예약할까요?"),
            ),
    );
    config.validate()?;
    let carrier = McpToolset::from_config(config)
        .credentials(|_| async { Ok(Some("demo-token-east-7f3a".to_owned())) })
        .build()?;
    let agent = Agent::builder("orders")
        .model("scripted")
        .toolset(carrier)
        .build()?;
    let model = ScriptedProvider::new()
        .then_call("carrier__track_parcel", json!({"order_id": "O-123"}))
        .then_call(
            "carrier__book_pickup",
            json!({"order_id": "O-123", "date": "2026-12-02"}),
        )
        .then_text("O-123 배송을 확인하고 수거를 예약했습니다.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .agent(agent)
        .model_provider(model.clone())
        .build()
        .await?;
    let run = runtime
        .run(RunRequest::new("orders-chat", "orders").message(
            Message::user("O-123을 조회하고 12월 2일 수거를 예약해 줘.").author("user:lee"),
        ))
        .await?;
    let first = run.wait().await?;
    let Outcome::Interrupted(questions) = first.outcome else {
        anyhow::bail!(
            "배송 데모 서버와 연결 후 수거 승인을 기다려야 합니다. 결과: {:?}",
            first.outcome
        );
    };
    let resumed = runtime
        .answer_run(
            &run.run_ref(),
            [Answer::approve(&questions[0].id)],
            &Author::user("sam"),
        )
        .await?;
    let result = resumed.wait().await?;
    let requests = model.requests();
    assert!(
        requests[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("Springfield depot"))
    );
    assert!(
        requests[2]
            .messages()
            .iter()
            .any(|m| m.text().contains("Pickup booked for O-123"))
    );
    model.assert_done();
    println!("{}", result.text());
    runtime.shutdown().await;
    Ok(())
}
