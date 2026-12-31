//! A library desk reads the newest notes first. Only the host sees catalog metadata.
use stonetread::output::MessageCursor;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(ScriptedProvider::new())
        .agent(Agent::builder("guide").model("scripted").build()?)
        .build()
        .await?;
    let thread = ThreadId::from("library");
    let member = Author::user("librarian");
    rt.append(
        &thread,
        [
            Message::user("천문학 도감을 예약합니다.").metadata("catalog", 42),
            Message::assistant("예약 처리가 끝났습니다."),
            Message::assistant("내부 서가 정보").visible(false),
            Message::user("수령할 수 있나요?"),
        ],
    )
    .await?;

    // The desk has authorized this member for the thread. Continue across hidden notes.
    let mut scan = Some(MessageCursor::before(u64::MAX));
    let mut positions = vec![];
    while let Some(cursor) = scan {
        let page = rt.read_message_page(&thread, &member, cursor, 1).await?;
        scan = page.next;
        for note in page.messages {
            println!("{} · {}", note.seq, note.text());
            positions.push(note.seq);
        }
    }
    assert_eq!(positions, [4, 2, 1]);
    let first = rt
        .read_message_page(&thread, &member, MessageCursor::after(0), 2)
        .await?;
    assert_eq!(first.messages[0].metadata["catalog"], 42);
    rt.shutdown().await;
    Ok(())
}
