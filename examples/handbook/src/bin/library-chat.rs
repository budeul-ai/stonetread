//! A published library chat can answer now, ask a reader, or launch a private search.
use anyhow::{Result, ensure};
use serde_json::json;
use std::time::Duration;
use stonetread::{
    agui,
    prelude::*,
    task::{BackgroundAction, BackgroundDecision},
    testing::{Pause, Reply, ScriptedProvider},
};

async fn ask(rt: &Runtime, thread: &ThreadId, question: &str) -> Result<RunHandle> {
    let visitor = Author::user("visitor");
    let request = RunRequest::new(thread, "librarian")
        .requested_by(visitor.clone())
        .message(Message::user(question).author(visitor));
    let run = rt.run(request).await?;
    println!("{}", run.wait().await?.text());
    Ok(run)
}

#[tokio::main]
async fn main() -> Result<()> {
    let catalog = AgentCatalog::builder()
        .model("desk", "scripted", "chat")
        .background_agent("research")
        .build()?;
    let roles = MemoryAgents::new();
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "chat",
            [
                Reply::text("Open until six."),
                Reply::call(
                    "start_task",
                    json!({"instruction":"Find the first edition."}),
                ),
                Reply::text("The search is running."),
                Reply::call(
                    "delegate_task",
                    json!({"agent":"reader","task":"Check the title."}),
                ),
                Reply::text("It is The Tempest."),
            ],
        )
        .script("reader", [Reply::text("The Tempest")])
        .script(
            "research",
            [Reply::text("Found a copy.").pause_after(0, pause.clone())],
        );
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .catalog(catalog)
        .agent_source(roles.clone())
        .agent(Agent::builder("reader").model("scripted:reader").build()?)
        .agent(
            Agent::builder("research")
                .model("scripted:research")
                .collaboration(Collaboration::new())
                .build()?,
        )
        .background_task_policy(|request| async move {
            let origin = request.origin;
            if origin.launcher.as_str() != "librarian"
                || origin.lead.as_str() != "research"
                || request.requested_by != Author::user("visitor")
                || origin.run.conversation_id() != Some(&ThreadId::from("desk"))
            {
                return Ok(None);
            }
            let BackgroundAction::Start { instruction } = request.action else {
                return Ok(None);
            };
            let task = TaskRequest::new(
                "desk",
                "research",
                &request.requested_by,
                &request.request_id,
                &instruction,
            )
            .task_timeout(Duration::from_secs(60))
            .refuse_questions(true);
            Ok(Some(BackgroundDecision::start(task)))
        })
        .build()
        .await?;
    let spec = AgentSpec::from_yaml(include_str!("../../fixtures/library-chat.yaml"))?;
    let published = roles
        .create(rt.validator()?.check(spec).await?, &Author::user("editor"))
        .await?;
    let room = ThreadId::from("desk");
    let visitor = Author::user("visitor");
    let first = ask(&rt, &room, "What are today's hours?").await?;
    let snapshot = agui::run_snapshot(&rt, &room, &first.run_id).await?;
    ensure!(snapshot.definition_revision.as_ref() == Some(&published.revision));
    ensure!(first.launched_tasks(&room, &visitor).await?.is_empty());
    let search = ask(&rt, &room, "Start a long search for a first edition.").await?;
    let tasks = search.launched_tasks(&room, &visitor).await?;
    ensure!(tasks.len() == 1);
    let task = &tasks[0];
    tokio::time::timeout(Duration::from_secs(10), pause.entered()).await?;
    ask(&rt, &room, "Meanwhile, ask the reader for the title.").await?;
    ensure!(!task.snapshot().await?.status.is_terminal());
    pause.release();
    let settled = task.wait().await?;
    ensure!(settled.status == TaskStatus::Completed);
    println!("Private result: {}", settled.result.unwrap_or_default());
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}
