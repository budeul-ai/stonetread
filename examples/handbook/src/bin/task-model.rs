//! Route a model request without sending task IDs in a prompt.
//! `cargo run --manifest-path examples/handbook/Cargo.toml --bin task-model`
use anyhow::ensure;
use stonetread::ModelProvider;
use stonetread::model::{ModelError, ModelRequest, ModelStream, ModelToolContext};
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{Outcome, callbacks::BoxFuture};

struct Inventory {
    ordinary: ScriptedProvider,
    scoped: ScriptedProvider,
}

impl ModelProvider for Inventory {
    fn name(&self) -> &'static str {
        "inventory"
    }

    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        self.ordinary.stream(request)
    }

    fn stream_with_tools(
        &self,
        request: ModelRequest,
        context: ModelToolContext,
    ) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        // The address selects a route. Verify access separately before loading data.
        let provider = match context.team() {
            Some(link) if link.task == link.root => &self.scoped,
            _ => &self.ordinary,
        };
        provider.stream_with_tools(request, context)
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(Inventory {
            ordinary: ScriptedProvider::new().then_text("General advice"),
            scoped: ScriptedProvider::new().then_text("Stock checked"),
        })
        .agent(
            Agent::builder("desk")
                .model("inventory:desk")
                .collaboration(Collaboration::new().max_tasks(1))
                .build()?,
        )
        .build()
        .await?;
    let owner = Author::user("sam");
    let room = ThreadId::generate();
    let question = "How many copies are available?";
    let run = runtime
        .run(RunRequest::new(&room, "desk").message(Message::user(question).author(&owner)))
        .await?;
    ensure!(run.wait().await?.outcome == Outcome::Succeeded);
    let task = runtime
        .start_task(TaskRequest::new(
            &room,
            "desk",
            &owner,
            "inventory-1",
            question,
        ))
        .await?;
    ensure!(task.wait().await?.result.as_deref() == Some("Stock checked"));
    runtime.shutdown().await;
    println!("The same question used the ordinary and task routes.");
    Ok(())
}
