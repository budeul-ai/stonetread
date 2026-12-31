//! One librarian reviews pending reservations from different desks.
use anyhow::{Result, ensure};
use serde_json::json;
use stonetread::{prelude::*, testing::ScriptedProvider};

/// Reserve one book after the librarian approves.
#[tool]
async fn reserve(title: String) -> ToolResult<String> {
    Ok(title)
}

#[tokio::main]
async fn main() -> Result<()> {
    let model = ScriptedProvider::new();
    let agent = Agent::builder("desk")
        .model("scripted:desk")
        .tool(reserve().approval())
        .build()?;
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .agent(agent)
        .model_provider(model.clone())
        .build()
        .await?;
    let librarian = Author::user("librarian");
    for desk in ["east", "west"] {
        model.queue(stonetread::testing::Reply::call(
            "reserve",
            json!({"title":"Trees"}),
        ));
        let run = runtime
            .run(
                RunRequest::new(desk, "desk")
                    .run_id("reservation")
                    .requested_by(&librarian)
                    .message(Message::user("Reserve Trees").author(&librarian)),
            )
            .await?;
        ensure!(run.wait().await?.pending_questions.len() == 1);
    }
    let page = runtime.questions_for(&librarian).await?;
    ensure!(page.items.len() == 2);
    let first = &page.items[0];
    let consent = Answer::approve(&first.id);
    model.queue(stonetread::testing::Reply::text("Reserved."));
    let run = runtime.run_handle(&first.run_ref());
    run.answer_once("decision-1", [consent.clone()], &librarian)
        .await?;
    run.answer_once("decision-1", [consent], &librarian).await?;
    let remaining = runtime.questions_for(&librarian).await?;
    ensure!(remaining.items.len() == 1);
    ensure!(remaining.items[0].run_ref() != first.run_ref());
    println!("One reservation still needs a decision.");
    runtime.shutdown().await;
    Ok(())
}
