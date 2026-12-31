//! One registration per implementation. Two editing skills share tools and a connection.
use anyhow::{Result, ensure};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use stonetread::prelude::*;
use stonetread::testing::{ScriptedProvider, ScriptedToolset};

/// Check the headline.
#[tool(open)]
async fn headline() -> ToolResult<String> {
    Ok("Today".into())
}

const ROLE: &str = r"
key: editor
model: daily
instructions: Prepare the next issue.
toolsets: [{use: archive, tools: [today]}, {use: press, tools: [status]}]
skills: [proof, publish]
";

#[tokio::main]
async fn main() -> Result<()> {
    let owner = Author::user("editor");
    let press = ScriptedToolset::new("press")
        .account("daily")
        .account_owner(owner.clone())
        .tool("status", "Publication status")
        .tool("send", "Publish an issue")
        .tool("remove", "Withdraw an issue")
        .policy(
            ToolsetPolicy::closed("disabled")
                .open(["status"])
                .approval(["send"], Approval::new()),
        );
    let archive = ScriptedToolset::new("archive")
        .tool("today", "Current issue")
        .tool("source", "Original text")
        .tool("erase", "Erase an issue")
        .policy(ToolsetPolicy::closed("disabled").open(["today", "source"]));
    let bindings = Arc::new(AtomicUsize::new(0));
    let count = bindings.clone();
    let connection = press.clone();
    let catalog = AgentCatalog::builder()
        .model("daily", "scripted", "desk")
        .tool(headline)
        .skill_only("headline")
        .toolset(archive)
        .toolset_provider("press", move |request| {
            count.fetch_add(1, Ordering::SeqCst);
            let allowed = request.requested_by() == Some(&Author::user("editor"));
            let chosen = allowed.then(|| connection.clone());
            async move { Ok(chosen) }
        })
        .skill(
            Skill::builder("proof")
                .description("Check text")
                .body("Proofread the draft.")
                .tool_refs(["headline", "archive__source"])
                .build(),
        )
        .skill(
            Skill::builder("publish")
                .description("Publish an issue")
                .body("Submit the proof.")
                .tool_refs(["headline", "archive__source", "press__send"])
                .build(),
        )
        .build()?;
    // An editor can read the declarations without connecting to the press.
    let inventory = catalog.inventory();
    ensure!(inventory.tools[0].skill_only);
    ensure!(
        inventory
            .toolsets
            .iter()
            .any(|t| t.connector && t.name == "press")
    );
    ensure!(bindings.load(Ordering::SeqCst) == 0);
    ensure!(
        catalog
            .check(&AgentSpec::from_yaml(format!("{ROLE}tools: [headline]"))?)
            .is_err()
    );
    let model = ScriptedProvider::new()
        .then_call("read_skill", json!({"name":"proof"}))
        .then_call("read_skill", json!({"name":"publish"}))
        .then_call("press__send", json!({}))
        .then_text("Published.");
    let roles = MemoryAgents::new();
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .catalog(catalog)
        .agent_source(roles.clone())
        .build()
        .await?;
    roles
        .create(
            rt.validator()?.check(AgentSpec::from_yaml(ROLE)?).await?,
            &owner,
        )
        .await?;
    ensure!(bindings.load(Ordering::SeqCst) == 0);
    let thread = ThreadId::from("issue");
    let first = rt
        .run(
            RunRequest::new(&thread, "editor")
                .requested_by(&owner)
                .message("Check and publish."),
        )
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(questions) = first.outcome else {
        anyhow::bail!("approval required")
    };
    ensure!(questions.len() == 1 && press.calls().is_empty());
    ensure!(bindings.load(Ordering::SeqCst) == 1);
    let mut expected = vec!["archive__today", "press__status", "read_skill"];
    for (i, request) in model.requests().iter().enumerate() {
        match i {
            1 => expected.extend(["headline", "archive__source"]),
            2 => expected.push("press__send"),
            _ => {}
        }
        expected.sort_unstable();
        let mut names = request.tool_names();
        names.sort_unstable();
        ensure!(names == expected);
        println!("Step {i} {names:?}");
    }
    let done = rt
        .answer(&thread, [Answer::approve(&questions[0].id)], &owner)
        .await?
        .wait()
        .await?;
    ensure!(done.text() == "Published." && press.calls().len() == 1);
    ensure!(bindings.load(Ordering::SeqCst) == 2);
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}
