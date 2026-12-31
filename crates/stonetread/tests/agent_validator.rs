//! Publication validates a caller-provided candidate set without starting workers.
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use stonetread::definition::AgentStore;
use stonetread::{
    Compaction, ContextPolicy,
    definition::{AgentRead, AgentSource, CandidateRef, MemoryAgents, StoredAgent},
};
use stonetread::{prelude::*, testing::ScriptedProvider};

fn draft(key: &str) -> AgentSpec {
    AgentSpec::from_value(json!({"key": key, "model": "local", "instructions":"Plan a visit."}))
        .expect("valid draft")
}

#[derive(Default)]
struct Roster(AtomicUsize);

impl AgentSource for Roster {
    fn get<'a>(&'a self, key: &'a AgentKey) -> AgentRead<'a> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move {
            let mut spec = draft(key.as_str());
            spec.description = Some("Draft a tour".into());
            Ok((key != "fixed").then_some(StoredAgent {
                spec,
                revision: "1".into(),
            }))
        })
    }
}

#[tokio::test]
async fn publication_uses_only_the_authorized_batch() -> anyhow::Result<()> {
    let source = Arc::new(Roster::default());
    let model = ScriptedProvider::new();
    let validator = Runtime::builder()
        .catalog(
            AgentCatalog::builder()
                .model("local", "scripted", "demo")
                .build()?,
        )
        .model_provider(model.clone())
        .agent_source(source.clone())
        .agent(Agent::builder("fixed").model("scripted").build()?)
        .build_validator()
        .await?;
    let mut candidates = Vec::new();
    let mut children = vec![json!({"key":"fixed", "description":"Local guide"})];
    for i in 0..31 {
        let key = format!("guide{i}");
        children.push(json!({"key":key}));
        candidates.push(CandidateRef {
            key: key.into(),
            revision: "1".into(),
            description: Some("Draft a tour".into()),
        });
    }
    let mut spec = draft("desk");
    spec.subagents = serde_json::from_value(json!(children))?;
    let check = |rows| validator.check_with_candidates(spec.clone(), rows);
    candidates.reverse();
    let checked = check(candidates.clone()).await?;
    assert_eq!(checked.spec(), &spec); // Inherited descriptions are temporary.
    assert_eq!(checked.resources().subagents.len(), 32);
    assert_eq!(&checked.tool_requirements().resources, checked.resources());
    for invalid in [
        "empty",
        "missing",
        "duplicate",
        "fixed",
        "extra",
        "revision",
        "description",
        "long",
    ] {
        let mut rows = candidates.clone();
        match invalid {
            "empty" => rows.clear(),
            "missing" => rows.truncate(30),
            "duplicate" => rows.push(rows[0].clone()),
            "fixed" => rows.push(CandidateRef::new("fixed", "1")),
            "extra" => rows.push(CandidateRef::new("other", "1")),
            "revision" => rows[0].revision.clear(),
            "description" => rows[0].description = None,
            "long" => rows[0].description = Some("x".repeat(1025)),
            _ => unreachable!(),
        }
        assert!(check(rows).await.is_err(), "{invalid}");
    }
    assert!(validator.check(draft("fixed")).await.is_err());
    // The only source call so far checks the static key collision during setup.
    assert_eq!(source.0.load(Ordering::Relaxed), 1);
    let ordinary = validator.check(spec.clone()).await?;
    assert_eq!(source.0.load(Ordering::Relaxed), 32);
    assert_eq!(ordinary.resources(), checked.resources());
    let saved = MemoryAgents::new()
        .create(checked, &Author::user("editor"))
        .await?;
    assert_eq!(saved.spec, spec);
    assert!(model.requests().is_empty());
    Ok(())
}

/// Read hours from a registered calendar.
#[tool]
async fn hours(calendar: Data<String>) -> ToolResult<String> {
    Ok(calendar.to_string())
}

#[tokio::test]
async fn publication_reuses_the_runtime_checks() -> anyhow::Result<()> {
    let model = ScriptedProvider::new();
    let catalog = AgentCatalog::builder()
        .model("local", "scripted", "demo")
        .tool(hours)
        .build()?;
    let build = || {
        Runtime::builder()
            .catalog(catalog.clone())
            .model_provider(model.clone())
            .agent_source(MemoryAgents::new())
    };
    let spec = AgentSpec::from_yaml("key: desk\nmodel: local\ninstructions: Help\ntools: [hours]")?;
    for (cfg, expected) in [
        (build(), "MISSING_DATA"),
        (
            build().data(String::new()).require_declared_permissions(),
            "UNDECLARED_PERMISSION",
        ),
    ] {
        let validator = cfg.build_validator().await?;
        let e = validator
            .check_with_candidates(spec.clone(), vec![])
            .await
            .expect_err("invalid");
        assert!(e.issues.iter().any(|i| i.code == expected));
    }
    let validator = build().data(String::new()).build_validator().await?;
    let runtime = build()
        .data(String::new())
        .store(MemoryStore::new())
        .build()
        .await?;
    let draft = validator.check(spec.clone()).await?;
    assert_eq!(
        draft.resources(),
        runtime.validator()?.check(spec.clone()).await?.resources()
    );
    assert_eq!(
        draft.resources(),
        runtime
            .validator()?
            .check_with_candidates(spec, vec![])
            .await?
            .resources()
    );
    let bad = AgentSpec::from_yaml(
        "key: desk\nmodel: {provider: typo, name: local}\ninstructions: Help\ntools: [missing]",
    )?;
    let e = validator
        .check(bad.clone())
        .await
        .expect_err("unregistered");
    assert!(e.issues.iter().any(|i| i.code == "UNKNOWN_PROVIDER"));
    assert!(e.issues.iter().any(|i| i.code == "UNKNOWN_TOOL"));
    assert_eq!(
        e.issues,
        runtime
            .validator()?
            .check(bad)
            .await
            .expect_err("invalid")
            .issues
    );
    assert!(model.requests().is_empty());
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn invalid_static_delegates_and_summary_models_fail_during_setup() -> anyhow::Result<()> {
    let provider = ScriptedProvider::new();
    let catalog = AgentCatalog::builder()
        .model("local", "scripted", "demo")
        .build()?;
    let invalid_summary =
        ContextPolicy::new().compaction(Compaction::auto().summary_model("typo:missing"));
    let base = || {
        Runtime::builder()
            .catalog(catalog.clone())
            .model_provider(provider.clone())
    };
    let fixed = || Agent::builder("fixed").model("scripted:demo");
    let tool = fixed().tool(hours).build()?;
    for (agent, strict, global) in [
        (
            Agent::builder("fixed").model("typo:missing").build()?,
            false,
            false,
        ),
        (tool.clone(), false, false),
        (tool, true, false),
        (
            fixed().context_policy(invalid_summary.clone()).build()?,
            false,
            false,
        ),
        (fixed().build()?, false, true),
    ] {
        let build = || {
            let mut cfg = base().agent(agent.clone());
            if strict {
                cfg = cfg.data(String::new()).require_declared_permissions();
            }
            if global {
                cfg = cfg.context_policy(invalid_summary.clone());
            }
            cfg
        };
        let worker = build()
            .store(MemoryStore::new())
            .build()
            .await
            .expect_err("invalid static registration");
        let Err(validator) = build().build_validator().await else {
            anyhow::bail!("accepted an invalid static registration");
        };
        assert_eq!(validator.message(), worker.message());
    }
    assert!(provider.requests().is_empty());
    Ok(())
}
