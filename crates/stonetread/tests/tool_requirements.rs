//! Inspect sources without listing tools, resolving a connection or loading skill text.
use std::collections::BTreeSet;
use stonetread::prelude::*;
use stonetread::testing::{ScriptedProvider, ScriptedToolset};

fn names<const N: usize>(names: [&str; N]) -> BTreeSet<String> {
    names.into_iter().map(str::to_owned).collect()
}

fn skill(name: &str, tools: &[&str]) -> Skill {
    Skill::builder(name)
        .description(name)
        .body("Use the assigned tools.")
        .tool_refs(tools.iter().copied())
        .build()
}

fn local(name: &str) -> Tool {
    Tool::builder(name)
        .function(|_, _| async { Ok("done") })
        .open()
}

#[tokio::test]
async fn checked_draft_keeps_defaults_and_every_overlapping_skill() -> anyhow::Result<()> {
    let catalog = AgentCatalog::builder()
        .model("daily", "scripted", "guide")
        .tool_group(ToolGroup::new("map", "Maps", vec![local("search")]))
        .toolset_provider("routes", |_| async {
            Err::<Option<ScriptedToolset>, _>(ResolveError::new("provider called"))
        })
        .skill(skill("commute", &["routes__trains", "routes__buses"]))
        .skill(skill("tour", &["routes__trains", "routes__buses"]))
        .skill(skill("plain", &[]))
        .build()?;
    let spec = AgentSpec::from_yaml(
        "key: guide
model: daily
instructions: Plan a trip.
tools: [map]
toolsets: [{use: routes, tools: [trains], approval: true}]
skills: [commute, {use: tour, preload: true}, plain]",
    )?;
    let tools = catalog.tool_requirements(&spec)?;
    assert_eq!(tools.uses, catalog.check(&spec)?);
    assert_eq!(
        tools.defaults.tools,
        names(["map__search", "routes__trains"])
    );
    assert_eq!(tools.defaults.members["routes"], Some(names(["trains"])));
    assert_eq!(
        tools.uses.members["routes"],
        Some(names(["trains", "buses"]))
    );
    assert_eq!(tools.uses.preloaded_skills, names(["tour"]));
    assert_eq!(tools.uses.approval_required, names(["routes__*"]));
    for name in ["commute", "tour"] {
        let skill = &tools.by_skill[name];
        assert_eq!(skill.tools, names(["routes__trains", "routes__buses"]));
        assert_eq!(skill.members["routes"], Some(names(["trains", "buses"])));
    }
    assert_eq!(
        tools.by_skill["plain"],
        stonetread::ToolSelection::default()
    );

    let validator = Runtime::builder()
        .catalog(catalog)
        .model_provider(ScriptedProvider::new())
        .build_validator()
        .await?;
    let checked = validator.check_with_candidates(spec, vec![]).await?;
    assert_eq!(checked.uses(), &tools.uses);
    assert_eq!(checked.tool_requirements(), Some(&tools));
    Ok(())
}

#[test]
fn explicit_empty_and_whole_sets_are_distinct_from_local_names() -> anyhow::Result<()> {
    let catalog = AgentCatalog::builder()
        .model("daily", "scripted", "guide")
        .toolset(ScriptedToolset::new("full"))
        .toolset(ScriptedToolset::new("empty"))
        .skill_tool(local("local__road"))
        .skill_toolset(
            SkillToolset::new(skill("tour", &["local__road", "maps__stops"]))
                .tool(local("format"))
                .toolset(ScriptedToolset::new("all_maps")),
        )
        .skill_toolset_source(ScriptedToolset::new("maps"))
        .build()?;
    let spec = AgentSpec::from_yaml(
        "key: guide
model: daily
instructions: Plan a trip.
toolsets: [full, {use: empty, tools: []}]
skills: [tour]",
    )?;
    let tools = catalog.tool_requirements(&spec)?;
    assert_eq!(tools.uses, catalog.check(&spec)?);
    assert_eq!(tools.defaults.members["full"], None);
    assert_eq!(tools.defaults.members["empty"], Some(names([])));
    assert!(tools.defaults.tools.is_empty());
    let tour = &tools.by_skill["tour"];
    assert_eq!(tour.members["all_maps"], None);
    assert_eq!(tour.members["maps"], Some(names(["stops"])));
    assert!(!tour.members.contains_key("local"));
    assert_eq!(tour.tools, names(["local__road", "maps__stops", "format"]));
    Ok(())
}

#[test]
fn invalid_mixed_sets_cannot_be_previewed() -> anyhow::Result<()> {
    let catalog = AgentCatalog::builder()
        .model("daily", "scripted", "guide")
        .toolset_provider("routes", |_| async { Ok(None::<ScriptedToolset>) })
        .skill(skill("tour", &["routes__trains"]))
        .build()?;
    let spec = AgentSpec::from_yaml(
        "key: guide\nmodel: daily\ninstructions: test\ntoolsets: [routes]\nskills: [tour]",
    )?;
    assert_eq!(
        catalog
            .tool_requirements(&spec)
            .expect_err("unrestricted tools")
            .issues,
        catalog.check(&spec).expect_err("unrestricted tools").issues
    );
    Ok(())
}

#[test]
fn resource_summary_keeps_the_original_wire_format_and_imports() -> anyhow::Result<()> {
    let original = serde_json::json!({
        "model": "daily",
        "tools": ["calendar__list"],
        "toolsets": ["calendar", "contacts", "events"],
        "accounts": ["branch"],
        "connections": {"calendar":"branch"},
        "approval_required": ["calendar__*"],
        "members": {"calendar":["list"], "contacts":null, "events":[]},
        "preloaded_skills": ["reminder"],
        "skills": ["reminder"],
        "subagents": ["helper"]
    });
    let parsed: AgentResources = serde_json::from_value(original.clone())?;
    let facade: &stonetread::AgentResources = &parsed;
    let old: &AgentUses = facade;
    let sdk: &stonetread::AgentUses = old;
    let definition: &stonetread::definition::AgentUses = sdk;
    let core: &stonetread_core::definition::AgentUses = definition;
    assert_eq!(serde_json::to_value(core)?, original);
    Ok(())
}

#[tokio::test]
async fn policy_sees_layer_skill_members_before_connecting() -> anyhow::Result<()> {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    for (deny, mixed) in [(true, false), (false, false), (false, true)] {
        let calls = Arc::new(AtomicUsize::new(0));
        let connected = calls.clone();
        let catalog = AgentCatalog::builder()
            .model("daily", "scripted", "guide")
            .toolset_provider("routes", move |_| {
                connected.fetch_add(1, Ordering::SeqCst);
                async {
                    Ok(Some(
                        ScriptedToolset::new("routes")
                            .account("branch")
                            .tool("train", "Train times")
                            .tool("bus", "Bus times")
                            .policy(ToolsetPolicy::closed("unknown").open(["train", "bus"])),
                    ))
                }
            })
            .skill(skill("rail", &["routes__train"]))
            .build()?;
        let roles = MemoryAgents::new();
        let model = ScriptedProvider::new();
        let model = if deny { model } else { model.then_text("ok") };
        let seen = Arc::new(Mutex::new(Vec::new()));
        let policies = seen.clone();
        let rt = Runtime::builder()
            .model_provider(model.clone())
            .store(MemoryStore::new())
            .catalog(catalog)
            .agent_source(roles.clone())
            .agent_layer(|_, _| async {
                Ok(AgentLayer::new().skill(skill("bus", &["routes__bus"]).preload()))
            })
            .agent_policy(move |_, resources| {
                let blocked = deny && resources.tools.contains("routes__bus");
                policies.lock().expect("policy").push(resources);
                async move {
                    if blocked {
                        return Err(ResolveError::new("only rail"));
                    }
                    Ok(())
                }
            })
            .build()
            .await?;
        let mut yaml =
            String::from("key: desk\nmodel: daily\ninstructions: Advise\nskills: [rail]\n");
        if mixed {
            yaml.push_str("toolsets: [{use: routes, tools: [train]}]");
        }
        let by = Author::user("editor");
        roles
            .create(rt.check_agent(AgentSpec::from_yaml(yaml)?).await?, &by)
            .await?;
        let result = rt
            .run(RunRequest::threadless("desk").message(Message::user("go")))
            .await?
            .wait()
            .await?;
        let checks = seen.lock().expect("policy").clone();
        assert_eq!(checks[0].members["routes"], Some(names(["train"])));
        assert!(checks.len() >= 2);
        for step in &checks[1..] {
            assert_eq!(step.members["routes"], Some(names(["train", "bus"])));
            assert!(step.tools.contains("routes__bus"));
            assert!(step.preloaded_skills.contains("bus"));
        }
        if deny {
            assert!(matches!(result.outcome, Outcome::Failed(_)));
            assert_eq!(calls.load(Ordering::SeqCst), 0);
        } else {
            assert_eq!(result.text(), "ok");
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            // The layer cannot expand an explicitly narrowed connection.
            assert_eq!(
                model.requests()[0].tool_names().contains(&"routes__bus"),
                !mixed
            );
        }
        model.assert_done();
        rt.shutdown().await;
    }
    Ok(())
}
