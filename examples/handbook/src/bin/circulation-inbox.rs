//! One librarian reviews pending reservations from different desks.
use anyhow::{Result, ensure};
use serde_json::json;
use stonetread::{
    prelude::*,
    testing::{Reply, ScriptedProvider, ScriptedToolset},
};

/// Reserve one book after the librarian approves.
#[tool]
async fn reserve(title: String) -> ToolResult<String> {
    Ok(title)
}

#[tokio::main]
async fn main() -> Result<()> {
    let model = ScriptedProvider::new();
    let librarian = Author::user("librarian");
    let curator = Author::user("curator");
    let agent = Agent::builder("desk")
        .model("scripted:desk")
        .collaboration(Collaboration::new())
        .tool(reserve().approval())
        .build()?;
    let archive = ScriptedToolset::new("archive")
        .tool("lend", "Lend a rare book")
        .account("special-collections")
        .account_owner(curator.clone());
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .agent(agent)
        .agent(
            Agent::builder("rare")
                .model("scripted:rare")
                .collaboration(Collaboration::new())
                .toolset(archive)
                .build()?,
        )
        .delegated_approvals(true)
        .model_provider(model.clone())
        .build()
        .await?;
    for desk in ["east", "west"] {
        model.queue(Reply::call("reserve", json!({"title":"Trees"})));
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
    ensure!(page.task_context(first).is_none());
    let consent = Answer::approve(&first.id);
    model.queue(Reply::text("Reserved."));
    let run = runtime.run_handle(&first.run_ref());
    run.answer_once("decision-1", [consent.clone()], &librarian)
        .await?;
    run.answer_once("decision-1", [consent], &librarian).await?;
    let remaining = runtime.questions_for(&librarian).await?;
    ensure!(remaining.items.len() == 1);
    ensure!(remaining.items[0].run_ref() != first.run_ref());
    println!("One reservation still needs a decision.");
    run.progress(&librarian).await?.current.wait().await?;

    // Only the original requester sees the sources behind the task.
    let room = ThreadId::from("loans");
    for (agent, tool, approver) in [
        ("desk", "reserve", &librarian),
        ("rare", "archive__lend", &curator),
    ] {
        model.queue(Reply::call(tool, json!({"title":"Trees"})));
        let task = runtime
            .start_task(TaskRequest::new(
                &room,
                agent,
                &librarian,
                agent,
                "Lend Trees",
            ))
            .await?;
        ensure!(task.wait_for_questions(approver).await?.is_some());
        let page = runtime.questions_for(approver).task(task.id()).await?;
        let context = page.task_context(&page.items[0]);
        ensure!(
            context.map(|c| c.root_id.as_str()) == (approver == &librarian).then_some(task.id())
        );
        task.cancel().await?;
    }
    // The host has already checked this librarian's access to all three desks.
    // Preserve the correspondence between each desk, its tasks and its last entry.
    let desks = [ThreadId::from("west"), room, ThreadId::from("east")];
    let tasks = runtime.tasks_by_thread(&desks).await?;
    let pages = runtime.latest_message_pages(&desks, &librarian).await?;
    ensure!(tasks[0].is_empty() && tasks[2].is_empty());
    ensure!(tasks[1].len() == 2);
    ensure!(
        tasks[1]
            .iter()
            .all(|t| t.requested_by.as_deref() == Some(librarian.id()))
    );
    for (thread, page) in desks.iter().zip(pages) {
        let last = runtime
            .read_message_page(
                thread,
                &librarian,
                stonetread::output::MessageCursor::before(u64::MAX),
                1,
            )
            .await?;
        ensure!(
            page.messages
                .iter()
                .map(|m| &m.id)
                .eq(last.messages.iter().map(|m| &m.id))
        );
    }
    ensure!(!run.progress(&librarian).await?.has_task_launch);
    println!("Three desks checked. Two independent loans.");
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}
