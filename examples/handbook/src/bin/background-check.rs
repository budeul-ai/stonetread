//! Use one private task for a member's request, even when the model calls twice.
use anyhow::{Context, ensure};
use serde_json::json;
use stonetread::{
    RunStart,
    callbacks::agent_resolver_fn,
    prelude::*,
    task::{BackgroundAction, BackgroundDecision},
    testing::{Reply, ScriptedProvider},
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .script(
            "chat",
            [
                Reply::call(
                    "start_task",
                    json!({"instruction":"Reserve the study room"}),
                )
                .and_call("start_task", json!({"instruction":"Try again"})),
                Reply::text("I will check availability."),
            ],
        )
        .script("lookup", [Reply::text("Maple is free at noon.")]);
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("desk")
                .model("scripted:chat")
                .background_agent("availability")
                .build()?,
        )
        .agent_resolver(agent_resolver_fn(|start: &RunStart| {
            let key = start.agent().clone();
            async move { Ok(Agent::builder(key).model("scripted:lookup").build()?) }
        }))
        .task_lead_policy(|room, lead, by| async move {
            let allowed = room.as_str() == "visits"
                && lead.as_str() == "member-desk"
                && by == Author::user("sam");
            Ok(allowed.then(|| Collaboration::new().max_tasks(1)))
        })
        .background_task_policy(|call| async move {
            let Some(source) = call.origin.source else {
                return Ok(None);
            };
            if call.origin.lead.as_str() != "availability"
                || source.message_id.as_str() != "visit-1"
                || !matches!(call.action, BackgroundAction::Start { .. })
            {
                return Ok(None);
            }
            // In a service, fetch the authorized original by its message ID.
            // Preserve the visitor's constraint instead of accepting the model's rewrite.
            let task = TaskRequest::new(
                "visits",
                "member-desk",
                &call.requested_by,
                source.message_id.as_str(),
                "Check Maple at noon. Do not book.",
            )
            .refuse_questions(true);
            Ok(Some(BackgroundDecision::start(task)))
        })
        .build()
        .await?;
    let visitor = Author::user("sam");
    let message = Message::user("Is Maple free at noon? Do not book.")
        .author(&visitor)
        .id("visit-1");
    let chat = runtime
        .run(
            RunRequest::new("chat", "desk")
                .message(message)
                .requested_by(&visitor),
        )
        .await?;
    println!("{}", chat.wait().await?.text());
    let tasks = chat
        .launched_tasks(&ThreadId::from("visits"), &visitor)
        .await?;
    ensure!(tasks.len() == 1);
    let done = tasks[0].wait().await?;
    println!("{}", done.result.context("missing availability")?);
    ensure!(model.requests_for("lookup").len() == 1);
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}
