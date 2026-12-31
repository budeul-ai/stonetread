//! A museum checks staff access before either of its agents can use the model.
use anyhow::{Result, ensure};
use stonetread::{
    Outcome, ResolveError,
    definition::{AgentStore, MemoryAgents},
    prelude::*,
    testing::ScriptedProvider,
};

#[tokio::main]
async fn main() -> Result<()> {
    let catalog = AgentCatalog::builder()
        .model("guide", "scripted", "museum")
        .build()?;
    let editions = MemoryAgents::new();
    let model = ScriptedProvider::new()
        .then_text("Welcome!")
        .then_text("Gallery four.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("entrance")
                .model("scripted:museum")
                .build()?,
        )
        .catalog(catalog)
        .agent_source(editions.clone())
        .agent_policy(|start, resources: AgentResources| async move {
            if start.agent() == "storage" && start.requested_by() != Some(&Author::user("staff")) {
                return Err(ResolveError::new("Staff access required"));
            }
            if !resources.members.is_empty() {
                return Err(ResolveError::new("No remote collections"));
            }
            Ok(())
        })
        .build()
        .await?;
    let storage =
        AgentSpec::from_yaml("key: storage\nmodel: guide\ninstructions: Locate exhibits")?;
    editions
        .create(runtime.check_agent(storage).await?, &Author::user("editor"))
        .await?;
    for (agent, user, allowed) in [
        ("entrance", "visitor", true),
        ("storage", "visitor", false),
        ("storage", "staff", true),
    ] {
        let answer = runtime
            .run(
                RunRequest::threadless(agent)
                    .requested_by(Author::user(user))
                    .message(Message::user("Where is the exhibition?")),
            )
            .await?
            .wait()
            .await?;
        ensure!(matches!(answer.outcome, Outcome::Succeeded) == allowed);
        println!("{user} / {agent} allowed={allowed}");
    }
    ensure!(model.requests().len() == 2);
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}
