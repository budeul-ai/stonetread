//! An archive checks a document notice after losing the first acknowledgement.
use stonetread::{prelude::*, testing::ScriptedProvider};

struct Bulletin {
    thread: ThreadId,
    editor: Author,
}

impl Bulletin {
    // Both the viewer and the expected notice come from trusted application state.
    async fn confirm(
        &self,
        runtime: &Runtime,
        viewer: &Author,
        expected: &Message,
    ) -> anyhow::Result<Option<u64>> {
        anyhow::ensure!(
            viewer.id() == self.editor.id(),
            "not an editor of this bulletin"
        );
        let row = runtime.public_message(&self.thread, &expected.id).await?;
        // Compare the entire original, including author, role, text and document edition.
        Ok(row
            .filter(|row| row.run_id.is_none() && &row.message == expected)
            .map(|row| row.seq))
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let model = ScriptedProvider::new();
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(Agent::builder("archive").model("scripted").build()?)
        .build()
        .await?;
    let board = Bulletin {
        thread: ThreadId::parse("archive-notices")?,
        editor: Author::user("editor"),
    };
    let notice = Message::user("The updated map collection is ready.")
        .id("map-catalog-7")
        .author(&board.editor)
        .metadata("edition", 7);
    // The archive loses the acknowledgement. Another post arrives before the retry.
    runtime.append(&board.thread, [notice.clone()]).await?;
    runtime
        .append(&board.thread, [Message::user("Opening at noon.")])
        .await?;
    let head = runtime.append(&board.thread, [notice.clone()]).await?;
    assert_eq!(head, 2);
    let receipt = board.confirm(&runtime, &board.editor, &notice).await?;
    assert_eq!(receipt, Some(1));
    let guest = Author::user("visitor");
    assert!(board.confirm(&runtime, &guest, &notice).await.is_err());
    let mut changed = notice.clone();
    changed.content = "A new exhibition is ready.".into();
    for other in [
        changed,
        notice.clone().author(guest),
        notice.metadata("edition", 8),
    ] {
        assert_eq!(board.confirm(&runtime, &board.editor, &other).await?, None);
    }
    println!("Document notice confirmed at sequence 1, conversation head {head}.");
    runtime.shutdown().await;
    model.assert_done();
    Ok(())
}
