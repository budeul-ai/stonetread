use stonetread::prelude::*;
use stonetread::store::MysqlStore;
use stonetread::testing::ScriptedProvider;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let url = std::env::var("STONETREAD_HANDBOOK_MYSQL_URL")
        .map_err(|_| "예제 전용 데이터베이스의 STONETREAD_HANDBOOK_MYSQL_URL을 설정하세요.")?;
    let store = MysqlStore::connect(&url).await?;
    store.migrate().await?;
    let writer = Agent::builder("writer").model("scripted").build()?;
    let model = ScriptedProvider::new();
    let runtime = Runtime::builder()
        .store(store)
        .model_provider(model)
        .agent(writer)
        .build()
        .await?;
    let thread = ThreadId::parse("handbook-store")?;
    let note = Message::user("스키마 준비를 확인했습니다.")
        .id("schema-check")
        .author("user:editor");
    runtime.append(&thread, [note]).await?;
    let messages = runtime.stored_messages(&thread).await?;
    let saved = messages
        .iter()
        .find(|m| m.id.as_str() == "schema-check")
        .expect("저장한 메시지");
    println!("{}", saved.text());
    runtime.shutdown().await;
    Ok(())
}
