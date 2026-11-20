use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let writer = Agent::builder("writer").model("scripted").build()?;
    let model = ScriptedProvider::new();
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model)
        .agent(writer)
        .build()
        .await?;
    let thread = ThreadId::parse("meeting-42")?;
    let note = Message::user("배포일은 금요일로 정했습니다.")
        .id("note-7")
        .author("user:editor");
    runtime.append(&thread, [note.clone()]).await?;
    runtime.append(&thread, [note]).await?;
    let saved = runtime.stored_messages(&thread).await?;
    let screen = runtime.snapshot(&thread).await?;
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].id.as_str(), "note-7");
    assert_eq!(screen.messages.len(), 1);
    println!("{} → {}", saved[0].id, saved[0].text());
    runtime.shutdown().await;
    Ok(())
}
