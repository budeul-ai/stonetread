//! Two readers use the same desk definition and separate calendars.
use anyhow::{Result, ensure};
use serde_json::json;
use stonetread::definition::AgentStore;
use stonetread::prelude::*;
use stonetread::testing::{ScriptedProvider, ScriptedToolset};
use stonetread::{TaskStatus, ToolsetPolicy, definition::MemoryAgents};

const DESK: &str = r"
key: desk
model: daily
instructions: Help the requester find or book a room.
toolsets: [{use: calendar, tools: [free]}]
skills: [lookup, booking]
";

fn calendar(id: &str, owner: &Author) -> ScriptedToolset {
    ScriptedToolset::new("calendar")
        .account(id)
        .account_owner(owner.clone())
        .tool("free", "List available rooms")
        .tool("book", "Reserve a room")
        .returns("free", json!("Maple"))
        .returns("book", json!("Reserved"))
        .policy(
            ToolsetPolicy::closed("out of scope")
                .open(["free"])
                .approval(["book"], Approval::new()),
        )
}

#[tokio::main]
async fn main() -> Result<()> {
    let sam = Author::user("sam");
    let lee = Author::user("lee");
    let east = calendar("east", &sam);
    let west = calendar("west", &lee);

    let lookup = Skill::builder("lookup")
        .description("Find a room")
        .body("Check available rooms.")
        .tool_refs(["calendar__free"])
        .build();
    let booking = Skill::builder("booking")
        .description("Book a room")
        .body("Reserve the requested room.")
        .tool_refs(["calendar__free", "calendar__book"])
        .build();
    let connections = [(sam.clone(), east.clone()), (lee.clone(), west.clone())];
    let catalog = AgentCatalog::builder()
        .model("daily", "scripted", "assistant")
        .skills([lookup, booking])
        .toolset_provider("calendar", move |request| {
            let selected = connections
                .iter()
                .find(|(owner, _)| request.requested_by() == Some(owner))
                .map(|(_, calendar)| calendar.clone());
            async move { Ok(selected) }
        })
        .build()?;

    let model = ScriptedProvider::new()
        .then_call("calendar__free", json!({}))
        .then_text("Maple is free.")
        .then_call("calendar__book", json!({"room":"Maple"}))
        .then_text("Maple reserved.");
    let roles = MemoryAgents::new();
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .catalog(catalog)
        .agent_source(roles.clone())
        .task_lead("desk", Collaboration::new())
        .delegated_approvals(true)
        .build()
        .await?;
    let checked = rt.check_agent(AgentSpec::from_yaml(DESK)?).await?;
    roles.create(checked, &Author::user("editor")).await?;

    // Free rooms are visible without a skill. Booking still needs the booking skill.
    let query = rt
        .start_task(
            TaskRequest::new(
                &ThreadId::from("east-desk"),
                "desk",
                &sam,
                "q1",
                "Which rooms are free?",
            )
            .options(TaskOptions::new()),
        )
        .await?;
    ensure!(query.wait().await?.status == TaskStatus::Completed);
    ensure!(east.calls().len() == 1 && west.calls().is_empty());
    ensure!(!model.requests()[0].tool_names().contains(&"calendar__book"));

    let room = ThreadId::from("west-desk");
    let task = rt
        .start_task(
            TaskRequest::for_message(&room, "desk", &lee, Message::user("Book Maple").id("q2"))
                .options(TaskOptions::new().skills(["lookup", "booking"])),
        )
        .await?;
    let questions = task
        .wait_for_questions(&lee)
        .await?
        .expect("booking approval");
    let proposal = &questions[0];
    ensure!(questions.len() == 1 && proposal.account.as_deref() == Some("west"));
    ensure!(proposal.tool.as_deref() == Some("calendar__book"));
    ensure!(proposal.account_owner.as_ref() == Some(&lee));
    ensure!(west.calls().is_empty());
    let request = &model.requests()[2];
    ensure!(
        request
            .tool_names()
            .iter()
            .filter(|n| **n == "calendar__free")
            .count()
            == 1
    );

    // Simulate Lee approving this one call. The skill selection did not approve it.
    rt.answer(&room, [Answer::approve(&proposal.id)], &lee)
        .await?;
    ensure!(task.wait().await?.status == TaskStatus::Completed);
    ensure!(east.calls().len() == 1 && west.calls().len() == 1);
    for request in model.requests() {
        let names = request.tool_names();
        ensure!(names.contains(&"read_skill"));
        ensure!(!names.contains(&"read_skill_file"));
    }
    model.assert_done();
    rt.shutdown().await;
    println!("East lookup: 1. West reservation: 1 after approval.");
    Ok(())
}
