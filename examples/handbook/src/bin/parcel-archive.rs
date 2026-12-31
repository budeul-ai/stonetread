//! A parcel desk restarts between asking for approval and receiving the answer.
use anyhow::{Context, Result, ensure};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use stonetread::{
    Store,
    definition::{AgentSource, AgentStore},
    forward_store_methods,
    prelude::*,
    store::TeamStore,
    testing::ScriptedProvider,
};

// Ordinary forwarding does not opt wrappers into capabilities they cannot preserve.
#[derive(Clone)]
struct Archive {
    inner: MemoryStore,
}

impl Store for Archive {
    forward_store_methods!((inner); event_writes, run_state, sweeps, observers, grants, thread_admin, reads, maintenance, event_pages);

    fn team_store(&self) -> Option<&dyn TeamStore> {
        self.inner.team_store()
    }

    fn supports_delegated_approvals(&self) -> bool {
        self.inner.supports_delegated_approvals()
    }

    fn supports_stop_observers(&self) -> bool {
        self.inner.supports_stop_observers()
    }

    fn supports_public_id_hint(&self) -> bool {
        self.inner.supports_public_id_hint()
    }
}

static LABELS: AtomicUsize = AtomicUsize::new(0);

/// Print the label approved by the clerk.
#[tool(approval)]
async fn print_label(parcel: String) -> ToolResult<String> {
    LABELS.fetch_add(1, Ordering::SeqCst);
    Ok(format!("Printed {parcel}"))
}

#[tokio::main]
async fn main() -> Result<()> {
    let archive = Archive {
        inner: MemoryStore::new(),
    };
    let publisher = Arc::new(archive.inner.agents());
    let reader: Arc<dyn AgentSource> = publisher.clone();
    let clerk = Author::user("clerk");
    let thread = ThreadId::generate();
    let model = ScriptedProvider::new()
        .then_call("print_label", json!({"parcel":"box-1"}))
        .then_text("Label printed");
    let catalog = AgentCatalog::builder()
        .model("local", "scripted", "desk")
        .tool(print_label)
        .build()?;
    let worker = || {
        Runtime::builder()
            .store(archive.clone())
            .model_provider(model.clone())
            .catalog(catalog.clone())
            .agent_source(reader.clone())
            .delegated_approvals(true)
            .task_lead("desk", Collaboration::new())
    };
    let draft = AgentSpec::from_yaml(
        "key: desk\nmodel: local\ninstructions: Print the requested label\ntools: [print_label]",
    )?;
    let checked = worker().build_validator().await?.check(draft).await?;
    publisher.create(checked, &Author::user("editor")).await?;
    let first = worker().build().await?;
    let task = first
        .start_task(TaskRequest::new(
            &thread,
            "desk",
            &clerk,
            "package-1",
            "Label box-1",
        ))
        .await?;
    let question = task
        .wait_for_questions(&clerk)
        .await?
        .and_then(|mut pending| pending.pop())
        .context("missing label approval")?;
    let id = task.id().to_owned();
    first.shutdown().await;

    let next = worker().build().await?;
    let task = next.task_handle(&thread, &id).await?;
    for _ in 0..2 {
        next.answer_once(
            &thread,
            "confirm-1",
            [Answer::approve(&question.id)],
            &clerk,
        )
        .await?;
    }
    ensure!(task.wait().await?.result.as_deref() == Some("Label printed"));
    ensure!(LABELS.load(Ordering::SeqCst) == 1);
    next.shutdown().await;
    model.assert_done();
    println!("One label printed after restart and duplicate approval delivery.");
    Ok(())
}
