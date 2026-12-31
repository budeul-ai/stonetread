//! A library previews desk tools and limits the books provider to two actions.
use anyhow::{Result, ensure};
use stonetread::prelude::*;
use stonetread::testing::{ScriptedProvider, ScriptedToolset};

#[tokio::main]
async fn main() -> Result<()> {
    let catalog = AgentCatalog::builder()
        .model("desk", "scripted", "librarian")
        .toolset_provider("books", |_| async {
            Ok(Some(
                ScriptedToolset::new("books")
                    .account("branch")
                    .tool("find", "Locate a book")
                    .tool("lend", "Record a loan")
                    .policy(ToolsetPolicy::ask().open(["find"])),
            ))
        })
        .skill(
            Skill::builder("checkout")
                .description("Lend a book")
                .body("Check availability before lending the book.")
                .tool_refs(["books__find", "books__lend"])
                .build(),
        )
        .build()?;
    let spec = AgentSpec::from_yaml(
        "key: counter
model: desk
instructions: Help readers find books.
toolsets: [{use: books, tools: [find]}]
skills: [checkout]",
    )?;
    let roles = MemoryAgents::new();
    let model = ScriptedProvider::new().then_text("Welcome!");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .catalog(catalog)
        .agent_source(roles.clone())
        .agent_policy(|_, resources: AgentResources| async move {
            let Some(Some(books)) = resources.members.get("books") else {
                return Err(ResolveError::new("Select individual book tools"));
            };
            if books
                .iter()
                .any(|name| !matches!(name.as_str(), "find" | "lend"))
            {
                return Err(ResolveError::new("Unknown book action"));
            }
            Ok(())
        })
        .build()
        .await?;

    let checked = runtime.check_agent(spec).await?;
    let resources: &stonetread::AgentResources = checked.uses();
    let plan = checked.tool_requirements().expect("publication check");
    let checkout = &plan.by_skill["checkout"];
    // Both sources refer to find. Only checkout contributes lend.
    ensure!(resources.tools.contains("books__lend"));
    ensure!(plan.defaults.tools.contains("books__find"));
    ensure!(checkout.tools.contains("books__find"));
    let extra: Vec<_> = checkout.tools.difference(&plan.defaults.tools).collect();
    ensure!(extra == ["books__lend"]);
    println!("Default tools: {:?}", plan.defaults.tools);
    println!("Added by checkout: {extra:?}");

    roles.create(checked, &Author::user("editor")).await?;
    let run = runtime
        .run(RunRequest::new("lobby", "counter").message(Message::user("Hello")))
        .await?;
    ensure!(run.wait().await?.text() == "Welcome!");
    let requests = model.requests();
    let names = requests[0].tool_names();
    ensure!(names.contains(&"books__find") && !names.contains(&"books__lend"));
    runtime.shutdown().await;
    Ok(())
}
