//! A library accepts a single letter without creating a reader conversation.
//! An approved catalogue search goes to the staff room. Its result stays private.
use anyhow::{Context, Result, ensure};
use serde_json::json;
use stonetread::{
    prelude::*,
    task::{BackgroundAction, BackgroundDecision},
    testing::{Reply, ScriptedProvider},
};

#[tokio::main]
async fn main() -> Result<()> {
    let model = ScriptedProvider::new()
        .script(
            "desk",
            [
                Reply::call("start_task", json!({"instruction": "Check stock"})),
                Reply::text("Search requested."),
            ],
        )
        .script("catalogue", [Reply::text("Available.")]);
    let library = Runtime::builder()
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
        .allow_threadless_tasks(true)
        .background_task_policy(|call| async move {
            // Look up and validate the original letter. A model cannot select the
            // reader, the destination, the request ID or the actual search terms.
            if call.requested_by != Author::user("alex")
                || call.origin.request != RunRef::threadless("letter-18")
                || !matches!(call.action, BackgroundAction::Start { .. })
            {
                return Ok(None);
            }
            Ok(Some(BackgroundDecision::start(TaskRequest::new(
                "staff",
                "catalogue",
                &call.requested_by,
                "letter-18",
                "Find the star atlas",
            ))))
        })
        .build()
        .await?;
    let reader = Author::user("alex");
    let run = library
        .run(
            RunRequest::threadless("desk")
                .run_id("letter-18")
                .requested_by(&reader)
                .message(Message::user("Can I borrow the star atlas?").author(&reader)),
        )
        .await?;
    ensure!(run.wait().await?.text() == "Search requested.");
    let task = run
        .launched_tasks(&"staff".into(), &reader)
        .await?
        .pop()
        .context("missing task")?;
    let origin = task.origin(&reader).await?.context("missing link")?;
    ensure!(origin.request == run.run_ref());
    let done = task.wait().await?;
    ensure!(done.request_id.as_deref() == Some("letter-18"));
    ensure!(done.result.as_deref() == Some("Available."));
    println!(
        "{} — {}",
        origin.request.run_id,
        done.result.unwrap_or_default()
    );
    model.assert_done();
    library.shutdown().await;
    Ok(())
}
