//! One published role, with and without a skill. No network or database.
use serde_json::json;
use stonetread::{prelude::*, testing::ScriptedProvider};

/// Count this week's scheduled deliveries.
#[tool(open)]
async fn delivery_count() -> ToolResult<String> {
    Ok("3".into())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let skill = Skill::builder("weekly")
        .description("Weekly delivery report")
        .body("Include a count for this week.")
        .tool_refs(["delivery_count"])
        .build();
    let catalog = AgentCatalog::builder()
        .model("local", "scripted", "desk")
        .tool(delivery_count)
        .skill_only("delivery_count")
        .skill(skill)
        .build()?;
    let store = MemoryStore::new();
    let definitions = store.agents();
    let model = ScriptedProvider::new()
        .then_text("Hello.")
        .then_call("delivery_count", json!({}))
        .then_text("Three deliveries.");
    let runtime = Runtime::builder()
        .store(store)
        .catalog(catalog)
        .agent_source(definitions.clone())
        .task_lead("desk", Collaboration::new())
        .model_provider(model.clone())
        .build()
        .await?;
    let role = AgentSpec::from_yaml(
        "key: desk\nmodel: local\ninstructions: Help with deliveries.\nskills: [weekly]",
    )?;
    definitions
        .create(
            runtime.validator()?.check(role).await?,
            &Author::user("editor"),
        )
        .await?;

    let by = Author::user("sam");
    let room = ThreadId::from("desk");
    let hello = runtime
        .start_task(TaskRequest::new(&room, "desk", &by, "hello", "Hello"))
        .await?;
    assert_eq!(hello.wait().await?.status, TaskStatus::Completed);
    let question = Message::user("Weekly count").id("week-4");
    let request = TaskRequest::for_message(&room, "desk", &by, question).skill("weekly");
    let report = runtime.start_task(request.clone()).await?;
    assert_eq!(report.wait().await?.status, TaskStatus::Completed);
    assert_eq!(runtime.start_task(request).await?.id(), report.id());

    let requests = model.requests();
    assert!(!requests[0].tool_names().contains(&"delivery_count"));
    assert!(requests[1].tool_names().contains(&"delivery_count"));
    assert_eq!(runtime.tasks(&room).await?.len(), 2);
    model.assert_done();
    runtime.shutdown().await;
    println!("tasks=2 replay=same tool=weekly");
    Ok(())
}
