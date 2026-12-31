//! A ticket desk retries an approval after losing its web response.
use anyhow::{Context, ensure};
use serde_json::json;
use stonetread::PendingQuestion;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

/// Hold one seat in a local example.
#[tool(approval)]
async fn reserve(seat: String) -> ToolResult<String> {
    Ok(format!("Held {seat}"))
}

async fn waiting(task: &TaskHandle, owner: &Author) -> anyhow::Result<PendingQuestion> {
    task.wait_for_questions(owner)
        .await?
        .and_then(|mut questions| questions.pop())
        .context("seat approval expected")
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then_call("reserve", json!({"seat":"A1"}))
        .then_call("reserve", json!({"seat":"C3"}))
        .then_text("A1 held");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .delegated_approvals(true)
        .model_provider(model)
        .agent(
            Agent::builder("desk")
                .model("scripted")
                .collaboration(Collaboration::new())
                .tool(reserve)
                .build()?,
        )
        .build()
        .await?;
    let visitor = Author::user("sam");
    let room = ThreadId::generate();
    let first = runtime
        .start_task(TaskRequest::new(
            &room,
            "desk",
            &visitor,
            "visit-1",
            "Reserve A1",
        ))
        .await?;
    let one = waiting(&first, &visitor).await?;
    let next = runtime
        .start_task(TaskRequest::new(
            &room,
            "desk",
            &visitor,
            "visit-2",
            "Reserve C3",
        ))
        .await?;
    let two = waiting(&next, &visitor).await?;

    // One UI action has one stable key. Retransmit the exact original answer.
    for _ in 0..2 {
        runtime
            .answer_once(&room, "confirm-a1", [Answer::approve(&one.id)], &visitor)
            .await?;
    }
    ensure!(first.wait().await?.result.as_deref() == Some("A1 held"));
    // Reusing that key for another operation cannot change a second task.
    ensure!(
        runtime
            .answer_once(&room, "confirm-a1", [Answer::approve(&two.id)], &visitor)
            .await
            .is_err()
    );
    ensure!(
        next.steer_once(&visitor, "confirm-a1", "Try a different row")
            .await
            .is_err()
    );
    ensure!(waiting(&next, &visitor).await?.id == two.id);
    next.cancel().await?;
    runtime.shutdown().await;
    println!("A1 was held once. The second request still needed its own approval.");
    Ok(())
}
