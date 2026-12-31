//! A ceramics studio reopens a firing request after approval without starting it again.
use anyhow::{Context, ensure};
use serde_json::json;
use stonetread::Usage;
use stonetread::prelude::*;
use stonetread::testing::{Reply, ScriptedProvider};

/// Reserve one kiln in this local demonstration.
#[tool(approval)]
async fn reserve_kiln(kiln: String) -> ToolResult<String> {
    Ok(format!("Reserved {kiln}"))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then(Reply::call("reserve_kiln", json!({"kiln":"B"})).usage(Usage::new(20, 9)))
        .then(Reply::text("Reserved B").usage(Usage::new(35, 6)));
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .agent(
            Agent::builder("studio")
                .model("scripted")
                .tool(reserve_kiln)
                .build()?,
        )
        .model_provider(model.clone())
        .build()
        .await?;
    let member = Author::user("potter");
    let original = RunRef::threadless("firing-52");
    let run = rt
        .run(
            RunRequest::threadless("studio")
                .run_id(&original.run_id)
                .requested_by(&member)
                .message(Message::user("Reserve kiln B")),
        )
        .await?;
    let approval = run
        .wait()
        .await?
        .pending_questions
        .pop()
        .context("approval")?;
    run.answer([Answer::approve(&approval.id)], &member)
        .await?
        .wait()
        .await?;

    // A reconnecting client has the original identity, not the continuation ID.
    drop(run);
    let progress = rt.run_handle(&original).await?.progress(&member).await?;
    ensure!(progress.origin == original);
    ensure!(progress.current.run_id != original.run_id);
    ensure!(progress.usage == Usage::new(55, 15));
    println!(
        "{} · {} input tokens",
        progress.current.wait().await?.text(),
        progress.usage.input_tokens
    );
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}
