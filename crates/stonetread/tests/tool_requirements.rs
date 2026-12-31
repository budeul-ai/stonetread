//! Inspect sources without listing tools, resolving a connection or loading skill text.
use std::collections::BTreeSet;
use stonetread::prelude::*;
use stonetread::testing::{ScriptedProvider, ScriptedToolset};
use stonetread::{
    Outcome, ResolveError, SkillToolset, ToolGroup, ToolsetPolicy,
    definition::{AgentLayer, AgentStore, MemoryAgents},
};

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
    assert_eq!(tools.resources, catalog.check(&spec)?);
    assert_eq!(
        tools.defaults.tools,
        names(["map__search", "routes__trains"])
    );
    assert_eq!(
        tools.defaults.members["routes"],
        ToolsetSelection::Selected(names(["trains"]))
    );
    assert_eq!(
        tools.resources.members["routes"],
        ToolsetSelection::Selected(names(["trains", "buses"]))
    );
    assert_eq!(tools.resources.preloaded_skills, names(["tour"]));
    assert_eq!(tools.resources.approval_required, names(["routes__*"]));
    for name in ["commute", "tour"] {
        let skill = &tools.by_skill[name];
        assert_eq!(skill.tools, names(["routes__trains", "routes__buses"]));
        assert_eq!(
            skill.members["routes"],
            ToolsetSelection::Selected(names(["trains", "buses"]))
        );
    }
    assert_eq!(
        tools.by_skill["plain"],
        stonetread::definition::ToolSelection::default()
    );

    let validator = Runtime::builder()
        .catalog(catalog)
        .model_provider(ScriptedProvider::new())
        .build_validator()
        .await?;
    let checked = validator.check_with_candidates(spec, vec![]).await?;
    assert_eq!(checked.resources(), &tools.resources);
    assert_eq!(checked.tool_requirements(), &tools);
    Ok(())
}

#[test]
fn explicit_empty_and_whole_sets_are_distinct_from_local_names() -> anyhow::Result<()> {
    let catalog = AgentCatalog::builder()
        .model("daily", "scripted", "guide")
        .toolset(ScriptedToolset::new("full"))
        .toolset(ScriptedToolset::new("empty"))
        .tool(local("local__road"))
        .skill_only("local__road")
        .skill(
            SkillToolset::new(skill("tour", &["local__road", "maps__stops"]))
                .tool(local("format"))
                .toolset(ScriptedToolset::new("all_maps")),
        )
        .toolset(ScriptedToolset::new("maps"))
        .skill_only("maps")
        .build()?;
    let spec = AgentSpec::from_yaml(
        "key: guide
model: daily
instructions: Plan a trip.
toolsets: [full, {use: empty, tools: []}]
skills: [tour]",
    )?;
    let tools = catalog.tool_requirements(&spec)?;
    assert_eq!(tools.resources, catalog.check(&spec)?);
    assert_eq!(tools.defaults.members["full"], ToolsetSelection::All);
    assert_eq!(
        tools.defaults.members["empty"],
        ToolsetSelection::Selected(names([]))
    );
    assert!(tools.defaults.tools.is_empty());
    let tour = &tools.by_skill["tour"];
    assert_eq!(tour.members["all_maps"], ToolsetSelection::All);
    assert_eq!(
        tour.members["maps"],
        ToolsetSelection::Selected(names(["stops"]))
    );
    assert!(!tour.members.contains_key("local"));
    assert_eq!(
        tools.resources.local_tools().collect::<Vec<_>>(),
        ["format", "local__road"]
    );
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
fn declarations_distinguish_selectors_missing_empty_and_all() -> anyhow::Result<()> {
    let spec = AgentSpec::from_yaml(
        "key: desk\nmodel: daily\ninstructions: Help\ntoolsets: [full, {use: empty, tools: []}, {use: books, account: east, tools: [find]}]",
    )?;
    let declared = spec.declared_resources();
    assert_eq!(declared.selectors["books"], "east");
    assert!(declared.connections.is_empty());
    assert!(declared.connection_ids().is_empty());
    assert!(!declared.members.contains_key("missing"));
    assert!(!declared.members["full"].allows_only(|_| true));
    assert!(declared.members["empty"].allows_only(|_| false));
    assert!(declared.members["books"].allows_only(|s| s == "find"));
    assert!(!declared.members["books"].allows_only(|s| s == "lend"));
    let wire = serde_json::to_value(&declared)?;
    assert_eq!(
        wire["members"],
        serde_json::json!({
            "full": {"kind":"all"},
            "empty": {"kind":"selected", "members":[]},
            "books": {"kind":"selected", "members":["find"]}
        })
    );
    assert!(wire.get("toolsets").is_none() && wire.get("accounts").is_none());
    assert_eq!(serde_json::from_value::<AgentResources>(wire)?, declared);
    Ok(())
}

#[tokio::test]
async fn selector_becomes_a_connection_only_after_host_binding() -> anyhow::Result<()> {
    use std::sync::{Arc, Mutex};
    let spec = AgentSpec::from_yaml(
        "key: desk\nmodel: daily\ninstructions: Help\ntoolsets: [{use: books, account: east, tools: [find]}]",
    )?;
    let catalog = AgentCatalog::builder()
        .model("daily", "scripted", "guide")
        .toolset_provider("books", |request| async move {
            assert_eq!(request.account(), Some("east"));
            Ok(Some(
                ScriptedToolset::new("books")
                    .account("east")
                    .tool("find", "Find a book")
                    .policy(ToolsetPolicy::ask().open(["find"])),
            ))
        })
        .build()?;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let history = seen.clone();
    let roles = MemoryAgents::new();
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .catalog(catalog)
        .agent_source(roles.clone())
        .model_provider(ScriptedProvider::new().then_text("ok"))
        .agent_policy(move |_, resources| {
            history.lock().expect("history").push(resources);
            async { Ok(()) }
        })
        .build()
        .await?;
    let checked = rt.validator()?.check(spec).await?;
    assert_eq!(checked.resources().selectors["books"], "east");
    assert!(checked.resources().connections.is_empty());
    roles.create(checked, &Author::user("editor")).await?;
    let run = rt
        .run(RunRequest::threadless("desk").message(Message::user("go")))
        .await?;
    assert_eq!(run.wait().await?.text(), "ok");
    rt.shutdown().await;
    let policies = seen.lock().expect("history");
    assert!(
        policies
            .first()
            .expect("before binding")
            .connections
            .is_empty()
    );
    let confirmed = policies.last().expect("confirmed");
    assert_eq!(confirmed.connections["books"], "east");
    assert_eq!(confirmed.connection_ids(), BTreeSet::from(["east"]));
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
            .source_layer(|_, _| async {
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
            .create(
                rt.validator()?.check(AgentSpec::from_yaml(yaml)?).await?,
                &by,
            )
            .await?;
        let result = rt
            .run(RunRequest::threadless("desk").message(Message::user("go")))
            .await?
            .wait()
            .await?;
        let checks = seen.lock().expect("policy").clone();
        assert_eq!(
            checks[0].members["routes"],
            ToolsetSelection::Selected(names(["train"]))
        );
        assert!(checks.len() >= 2);
        for step in &checks[1..] {
            assert_eq!(
                step.members["routes"],
                ToolsetSelection::Selected(names(["train", "bus"]))
            );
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
