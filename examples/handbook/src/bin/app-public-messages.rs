//! 두 전시실에서 고른 설명 카드만 원래 순서대로 확인한다.
use stonetread::{MessageId, prelude::*, testing::ScriptedProvider};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(ScriptedProvider::new())
        .agent(Agent::builder("guide").model("scripted:guide").build()?)
        .build()
        .await?;
    let hall = ThreadId::from("sculpture");
    let gallery = ThreadId::from("painting");
    let card = MessageId::from("label");
    runtime
        .append(&hall, [Message::user("조각").id(&card)])
        .await?;
    runtime
        .append(
            &gallery,
            [
                Message::user("회화").id(&card),
                Message::user("작업 메모").id("draft").for_agent("guide"),
            ],
        )
        .await?;

    // 앱이 독자의 두 전시실 접근을 먼저 확인한다. 행의 부재도 자리를 유지한다.
    let rows = runtime
        .public_messages(&[
            (gallery.clone(), card.clone()),
            (hall, card.clone()),
            (gallery.clone(), "draft".into()),
            (gallery, card),
        ])
        .await?;
    let labels: Vec<_> = rows
        .iter()
        .map(|item| item.as_ref().map(|row| row.content.as_str()))
        .collect();
    assert_eq!(labels, [Some("회화"), Some("조각"), None, Some("회화")]);
    runtime.shutdown().await;
    println!("공개 설명 카드 세 장을 확인했습니다.");
    Ok(())
}
