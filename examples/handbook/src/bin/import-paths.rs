//! The application uses the prelude. The editor names its storage and validation APIs.
use stonetread::{prelude::*, testing::ScriptedProvider};

const GUIDE: &str = "key: guide\nmodel: local\ninstructions: Answer trail questions.";

mod editor {
    use stonetread::definition::{AgentStore, CheckedAgent};
    use stonetread::{AgentSpec, Author, Runtime};

    pub async fn publish(
        runtime: &Runtime,
        store: &dyn AgentStore,
        yaml: &str,
    ) -> anyhow::Result<()> {
        let checked: CheckedAgent = runtime
            .validator()?
            .check(AgentSpec::from_yaml(yaml)?)
            .await?;
        store.create(checked, &Author::user("editor")).await?;
        Ok(())
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let store = MemoryStore::new();
    let definitions = store.agents();
    let runtime = Runtime::builder()
        .store(store)
        .model_provider(ScriptedProvider::new().then_text("The lake trail is open."))
        .catalog(
            AgentCatalog::builder()
                .model("local", "scripted", "guide")
                .build()?,
        )
        .agent_source(definitions.clone())
        .build()
        .await?;
    editor::publish(&runtime, &definitions, GUIDE).await?;
    let input = Message::user("Can I walk around the lake?").author("visitor");
    let answer = runtime
        .run(RunRequest::new("day", "guide").message(input))
        .await?
        .wait()
        .await?;
    assert_eq!(answer.text(), "The lake trail is open.");
    println!("{}", answer.text());
    runtime.shutdown().await;
    Ok(())
}
