//! A library's private model conversation and the reader's display room.
use anyhow::{Context, Result, ensure};
use serde_json::json;
use stonetread::{
    prelude::*,
    task::{BackgroundAction, BackgroundDecision},
    testing::{Pause, Reply, ScriptedProvider},
};

async fn launch(
    rt: &Runtime,
    model_room: &ThreadId,
    room: &ThreadId,
    by: &Author,
    id: &str,
) -> Result<TaskHandle> {
    let turn = rt
        .run(
            RunRequest::new(model_room, "desk")
                .message(Message::user("Find this title").author(by).id(id))
                .requested_by(by),
        )
        .await?;
    ensure!(turn.wait().await?.text() == "Looking.");
    // This acknowledgement does not mean the research has finished.
    let mut roots = turn.launched_tasks(room, by).await?;
    ensure!(roots.len() == 1);
    roots.pop().context("missing task")
}

async fn report(root: &TaskHandle, by: &Author, model_room: &ThreadId) -> Result<()> {
    let origin = root.origin(by).await?.context("expected model launch")?;
    ensure!(origin.run.conversation_id() == Some(model_room));
    let done = root.wait().await?;
    // The reader owns both rooms in this local demo. No external write is required.
    ensure!(done.status == TaskStatus::Completed);
    let id = root.publish_result(by).await?;
    ensure!(root.publish_result(by).await? == id);
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let desk = ThreadId::from("private");
    let room = ThreadId::from("reading-room");
    let reader = Author::user("reader");
    let held = Pause::new();
    let lookup = || Reply::call("start_task", json!({"instruction":"Check the index"}));
    let model = ScriptedProvider::new()
        .script(
            "desk",
            [
                lookup(),
                Reply::text("Looking."),
                lookup(),
                Reply::text("Looking."),
            ],
        )
        .script(
            "catalogue",
            [
                Reply::text("First").pause_after(0, held.clone()),
                Reply::text("Second"),
            ],
        );
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("desk")
                .model("scripted:desk")
                .background_agent("catalogue")
                .build()?,
        )
        .agent(
            Agent::builder("catalogue")
                .model("scripted:catalogue")
                .collaboration(Collaboration::new())
                .build()?,
        )
        .background_task_policy(|call| async move {
            if call.requested_by != Author::user("reader")
                || call.origin.run.conversation_id() != Some(&ThreadId::from("private"))
                || !matches!(call.action, BackgroundAction::Start { .. })
            {
                return Ok(None);
            }
            let Some(input) = call.origin.source else {
                return Ok(None);
            };
            // Trusted host mapping. Neither a model argument nor a sequence guess.
            let (seq, title) = match input.message_id.as_str() {
                "input-1" => (1, "Find astronomy"),
                "input-2" => (2, "Find botany"),
                _ => return Ok(None),
            };
            Ok(Some(BackgroundDecision::start(
                TaskRequest::new(
                    "reading-room",
                    "catalogue",
                    &call.requested_by,
                    input.message_id.as_str(),
                    title,
                )
                .reply_to(seq),
            )))
        })
        .build()
        .await?;
    rt.append(
        &room,
        [
            Message::user("Astronomy").author(&reader).id("display-1"),
            Message::user("Botany").author(&reader).id("display-2"),
        ],
    )
    .await?;
    let first = launch(&rt, &desk, &room, &reader, "input-1").await?;
    held.entered().await;
    let second = launch(&rt, &desk, &room, &reader, "input-2").await?;
    report(&second, &reader, &desk).await?;
    held.release();
    report(&first, &reader, &desk).await?;
    let rows = rt.stored_messages(&room).await?;
    ensure!(rows.len() == 4);
    for (row, expected) in rows[2..].iter().zip(["display-2", "display-1"]) {
        ensure!(row.metadata.get("replyTo") == Some(&json!(expected)));
        println!("{expected} -> {}", row.text());
    }
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}
