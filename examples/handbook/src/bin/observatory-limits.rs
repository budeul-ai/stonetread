//! A public program desk limits a research team and also requests a weather report.
use anyhow::{Result, ensure};
use serde_json::json;
use stonetread::TaskStatus;
use stonetread::prelude::*;
use stonetread::testing::{Reply, ScriptedProvider};

fn assign(agent: &str) -> Reply {
    Reply::call(
        "spawn_agent",
        json!({"agent":agent,"task":"Prepare tonight's viewing guide."}),
    )
}

fn wait() -> Reply {
    Reply::call(
        "wait_agent",
        json!({"tasks":[],"mode":"all","timeout_ms":30000}),
    )
}

#[tokio::main]
async fn main() -> Result<()> {
    let model = ScriptedProvider::new()
        .script(
            "desk",
            [
                assign("research"),
                assign("weather"),
                wait(),
                Reply::text("Look for Saturn after nine under clear skies."),
            ],
        )
        .script(
            "research",
            [
                assign("telescope"),
                wait(),
                Reply::text("Saturn after nine."),
            ],
        )
        .script("telescope", [Reply::text("Saturn is visible after nine.")])
        .script("weather", [Reply::text("Clear skies.")]);
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("desk")
                .model("scripted:desk")
                .collaboration(Collaboration::new().max_tasks(16).max_depth(2))
                .subagent(Subagent::new("research").description("Check which planets are visible."))
                .subagent(Subagent::new("weather").description("Check the sky."))
                .build()?,
        )
        .agent(
            Agent::builder("research")
                .model("scripted:research")
                .subagent(Subagent::new("telescope").description("Read the telescope schedule."))
                .build()?,
        )
        .agent(
            Agent::builder("telescope")
                .model("scripted:telescope")
                .build()?,
        )
        .agent(
            Agent::builder("weather")
                .model("scripted:weather")
                .build()?,
        )
        .build()
        .await?;

    // The research task and its one child can spend four model steps together.
    let options = TaskOptions::new().subtree_limits(
        "research",
        Collaboration::new().max_tasks(2).max_depth(1).max_steps(4),
    );
    let thread = ThreadId::from("viewing");
    let root = rt
        .start_task(
            TaskRequest::new(
                &thread,
                "desk",
                &Author::user("visitor"),
                "tonight",
                "What can we see tonight?",
            )
            .options(options),
        )
        .await?;
    ensure!(root.wait().await?.status == TaskStatus::Completed);
    let tasks = rt.tasks(&thread).await?;
    ensure!(tasks.len() == 4 && tasks.iter().all(|t| t.status == TaskStatus::Completed));
    let research = model.requests_for("research");
    ensure!(research.len() + model.requests_for("telescope").len() == 4);
    ensure!(research[0].tool_names().contains(&"spawn_agent"));
    ensure!(!research[1].tool_names().contains(&"spawn_agent"));
    ensure!(model.requests_for("weather").len() == 1);
    model.assert_done();
    rt.shutdown().await;
    println!("Research: 2 tasks, 4 steps. Weather: 1 independent report.");
    Ok(())
}
