//! Read just today's support ticket without loading the queue's archive.
//! cargo run --locked --manifest-path examples/deskhand/Cargo.toml --example ticket_status

use anyhow::{Context, Result};
use serde_json::json;
use stonetread::{
    FinishedTask, ObserverError, TaskObserver,
    callbacks::BoxFuture,
    prelude::*,
    testing::{Reply, ScriptedProvider},
};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

struct Desk(UnboundedSender<FinishedTask>);
impl TaskObserver for Desk {
    fn task_finished<'a>(
        &'a self,
        _: &'a Runtime,
        event: &'a FinishedTask,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            let _ = self.0.send(event.clone());
            Ok(())
        })
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let (send, mut notices) = unbounded_channel();
    let model = ScriptedProvider::new()
        .script(
            "desk",
            [
                Reply::text("Last week's report."),
                Reply::call(
                    "spawn_agent",
                    json!({"agent":"stock","task":"Check the cord."}),
                ),
                Reply::call(
                    "wait_agent",
                    json!({"tasks":[],"mode":"all","timeout_ms":30000}),
                ),
                Reply::text("Available."),
                Reply::text("Received."),
            ],
        )
        .script("stock", [Reply::text("One left.")]);
    let desk = Agent::builder("desk")
        .model("scripted:desk")
        .collaboration(Collaboration::new())
        .subagent(Subagent::new("stock").description("Check available stock."))
        .build()?;
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model)
        .agent(desk)
        .agent(Agent::builder("stock").model("scripted:stock").build()?)
        .task_observer("desk", Desk(send))
        .build()
        .await?;
    let by = Author::user("sam");
    let thread = ThreadId::from("tickets");
    for (key, question) in [("T-17", "Report."), ("T-42", "Spare cord?")] {
        rt.start_task(TaskRequest::new(&thread, "desk", &by, key, question))
            .await?
            .wait()
            .await?;
    }
    let rows = rt.tasks_for_requests(&thread, &["T-42"]).await?;
    let root = rows
        .iter()
        .find(|r| r.parent_id.is_none())
        .context("ticket")?;
    let (handle, snapshot) = rt.open_task(&thread, &root.id).await?;
    assert_eq!(&snapshot, root);
    assert_eq!(rows, handle.family(&by).await?);
    let mut watch = rt.watch_task(&thread, &root.id, &by).await?;
    assert_eq!(watch.next().await.context("ticket status")??, [snapshot]);
    let event = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let event = notices.recv().await.context("desk closed")?;
            if event.task.id == root.id {
                break Ok::<_, anyhow::Error>(event);
            }
        }
    })
    .await??;
    assert_eq!(event.descendants.len(), 1);
    assert_eq!(event.descendants[0].agent, "stock");
    assert!(
        event
            .context_agents
            .iter()
            .any(|key| key.as_str() == "stock")
    );
    let chat = rt
        .run(
            RunRequest::new(&thread, "desk")
                .requested_by(&by)
                .message(Message::user("Thanks.")),
        )
        .await?;
    chat.wait().await?;
    let status = rt.run_progress(&[(chat.run_ref(), by)]).await?;
    assert!(status[0].is_some());
    println!("Ticket T-42: {}", event.task.result.context("answer")?);
    rt.shutdown().await;
    Ok(())
}
