//! A tool can be selected by name from the same registration in both construction paths.
use serde_json::json;
use stonetread::{
    Outcome, PermissionMode, RunStatus, ToolInvocation, ToolsetPolicy,
    definition::{AgentStore, MemoryAgents},
    prelude::*,
    testing::{ScriptedProvider, ScriptedToolset},
};

#[derive(Clone, Default)]
struct Labels(std::sync::Arc<tokio::sync::Mutex<Vec<&'static str>>>);

#[toolset(name = "labels", description = "Library labels", stateless)]
impl Labels {
    /// Format a catalogue label.
    #[tool(open)]
    async fn format(&self) -> ToolResult<String> {
        self.0.lock().await.push("format");
        Ok("ready".into())
    }

    /// Print a label.
    #[tool(approval)]
    async fn print(&self) -> ToolResult<String> {
        self.0.lock().await.push("print");
        Ok("printed".into())
    }
}

/// Look up an edition.
#[tool(open)]
async fn edition() -> ToolResult<String> {
    Ok("first".into())
}

fn label_skill() -> Skill {
    Skill::builder("issue")
        .description("Label a book")
        .body("Check the text.")
        .tool_refs(["labels__format", "edition", "books__lookup"])
        .build()
}

fn books() -> ScriptedToolset {
    ScriptedToolset::new("books")
        .account("private-id")
        .tool("lookup", "Look up a title")
        .tool("delete", "Delete an entry")
        .policy(ToolsetPolicy::closed("no").open(["lookup"]))
}

#[test]
fn registration_and_inventory_preserve_host_restrictions() -> anyhow::Result<()> {
    let catalog = AgentCatalog::builder()
        .model("desk", "scripted", "labels")
        .tool(edition)
        .tool_group(Labels::default().into_group())
        .skill_only("labels")
        .toolset(books())
        .skill_only("books")
        .toolset_provider("events", |_| async { Ok(None::<ScriptedToolset>) })
        .skill_only("events")
        .skill(label_skill())
        .build()?;
    let inv = catalog.inventory();
    assert!(!inv.tools[0].skill_only);
    assert_eq!(
        inv.tools[0].members[0].permission,
        Some(PermissionMode::Open)
    );
    assert!(inv.tools[1].skill_only);
    assert!(inv.toolsets.iter().all(|set| set.skill_only));
    assert!(inv.toolsets[0].policy.is_some());
    assert_eq!(
        inv.skills[0].tools,
        ["labels__format", "edition", "books__lookup"]
    );
    let wire = serde_json::to_value(&inv)?;
    let text = wire.to_string();
    assert!(!text.contains("private-id"));
    assert!(!text.contains("Check the text."));
    assert_eq!(wire["tools"][0]["members"][0]["permission"], "Open");
    assert_eq!(wire["toolsets"][0]["policy"]["open"], json!(["lookup"]));
    assert_eq!(
        wire["toolsets"][1],
        json!({"name":"events","connector":true,"skill_only":true})
    );
    assert_eq!(
        wire["models"]["desk"],
        json!({"provider":"scripted","name":"labels"})
    );
    for select in [
        "tools: [labels]",
        "toolsets: [books]",
        "toolsets: [{use: events, tools: [notify]}]",
    ] {
        let spec = AgentSpec::from_yaml(format!(
            "key: sample\nmodel: desk\ninstructions: Check.\n{select}"
        ))?;
        assert!(catalog.check(&spec).is_err());
    }
    assert!(
        AgentCatalog::builder()
            .skill_only("unknown")
            .build()
            .is_err()
    );
    assert!(
        AgentCatalog::builder()
            .tool(edition)
            .tool(edition)
            .build()
            .is_err()
    );
    assert!(
        AgentCatalog::builder()
            .toolset(books())
            .toolset_provider("books", |_| async { Ok(None::<ScriptedToolset>) })
            .build()
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn fixed_and_declarative_agents_keep_defaults_and_share_exact_references()
-> anyhow::Result<()> {
    let labels = Labels::default();
    let fixed = Agent::builder("fixed")
        .model("scripted:labels")
        .tool(edition)
        .tool_group(labels.clone().into_group())
        .skill_only("labels")
        .toolset(books())
        .skill_only("books")
        .skill(label_skill())
        .build()?;
    let catalog = AgentCatalog::builder()
        .model("desk", "scripted", "labels")
        .tool(edition)
        .tool_group(labels.clone().into_group())
        .toolset(books())
        .skill(label_skill())
        .build()?;
    let roles = MemoryAgents::new();
    let model = ScriptedProvider::new()
        .then_text("a")
        .then_text("b")
        .then_text("c")
        .then_text("d")
        .then_text("e");
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .catalog(catalog)
        .agent_source(roles.clone())
        .agent(fixed)
        .build()
        .await?;
    let by = Author::user("editor");
    let spec = AgentSpec::from_yaml(
        "key: desk\nmodel: desk\ninstructions: Check.\ntools: [edition]\nskills: [issue]",
    )?;
    roles
        .create(rt.validator()?.check(spec).await?, &by)
        .await?;
    let preloaded = AgentSpec::from_yaml(
        "key: ready\nmodel: desk\ninstructions: Check.\ntools: [edition]\nskills: [{use: issue, preload: true}]",
    )?;
    roles
        .create(rt.validator()?.check(preloaded).await?, &by)
        .await?;
    for (key, pick, active) in [
        ("fixed", false, false),
        ("desk", false, false),
        ("fixed", true, true),
        ("desk", true, true),
        ("ready", false, true),
    ] {
        let request = RunRequest::threadless(key).message(Message::user("Check."));
        let result = rt
            .run(if pick {
                request.skill("issue")
            } else {
                request
            })
            .await?
            .wait()
            .await?;
        assert_eq!(result.outcome, Outcome::Succeeded);
        let requests = model.requests();
        let mut names = requests.last().expect("request").tool_names();
        names.sort_unstable();
        if active {
            assert_eq!(
                names,
                ["books__lookup", "edition", "labels__format", "read_skill"]
            );
        } else {
            assert_eq!(names, ["edition", "read_skill"]);
        }
    }
    // Local group members have the same separator as remote tools.
    for key in ["fixed", "desk", "ready"] {
        let input = ToolInvocation::new(
            &format!("call-{key}"),
            key,
            by.clone(),
            "labels__format",
            json!({}),
        )?;
        rt.invoke_tool(input.clone()).await?.wait().await?;
        let status = rt.tool_invocation(input.root_id(), &by).await?;
        assert_eq!(status.status, RunStatus::Failed);
        assert!(status.call.is_none());
    }
    assert_eq!(labels.0.lock().await.len(), 0);
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}
