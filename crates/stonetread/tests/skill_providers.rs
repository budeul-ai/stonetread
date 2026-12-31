//! A dynamically resolved skill source follows the same activation and approval rules as
//! a fixed source. No account, tool list or credential is needed to validate a definition.

use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use stonetread::definition::AgentCatalogBuilder;
use stonetread::definition::AgentStore;
use stonetread::prelude::*;
use stonetread::testing::{Reply, ScriptedProvider, ScriptedToolset};
use stonetread::{
    Outcome, ResolveError, SkillToolset, ToolsetPolicy,
    definition::{AgentLayer, MemoryAgents},
};

const SPEC: &str = r"
key: desk
model: local
instructions: Check or reserve a meeting room.
skills: [lookup, booking]
";

fn mixed() -> anyhow::Result<AgentSpec> {
    Ok(AgentSpec::from_yaml(format!(
        "{SPEC}toolsets: [{{use: calendar, tools: [free]}}]"
    ))?)
}

fn desk(revision: &str) -> AgentCatalogBuilder {
    let skill = |name, members: &[&str]| {
        Skill::builder(name)
            .body(format!("Instructions for {name} {revision}"))
            .description(name)
            .tool_refs(members.iter().copied())
            .build()
    };
    AgentCatalog::builder()
        .model("local", "scripted", "desk")
        .skill(skill("lookup", &["calendar__free"]))
        .skill(skill("booking", &["calendar__free", "calendar__book"]))
}

fn calendar() -> ScriptedToolset {
    ScriptedToolset::new("calendar")
        .tool("free", "Available rooms")
        .tool("book", "Reserve a room")
        .tool("remove", "Cancel a reservation")
        .account("first")
        .account_owner(Author::user("sam"))
}

#[test]
fn references_reserve_one_skill_namespace_without_connecting() -> anyhow::Result<()> {
    let provider = || {
        desk("v1").toolset_provider("calendar", |_| async {
            Err::<Option<ScriptedToolset>, _>(ResolveError::new(
                "definition validation invoked a provider",
            ))
        })
    };
    let registry = provider().build()?;
    let spec = AgentSpec::from_yaml(SPEC)?;
    let uses = registry.check(&spec)?;
    assert!(uses.selectors.is_empty() && uses.connections.is_empty());
    assert_eq!(uses.toolsets().collect::<Vec<_>>(), ["calendar"]);
    assert_eq!(
        uses.tools.into_iter().collect::<Vec<_>>(),
        ["calendar__book", "calendar__free"]
    );
    assert_eq!(
        uses.members["calendar"],
        ToolsetSelection::Selected(["book".into(), "free".into()].into())
    );
    let both = AgentSpec::from_yaml(format!("{SPEC}toolsets: [calendar]"))?;
    assert_eq!(
        registry.check(&both).expect_err("mixed source").issues[0].code,
        "DUPLICATE_TOOLSET"
    );
    let mixed = mixed()?;
    assert_eq!(registry.check(&mixed)?.members, uses.members);
    let unbounded = AgentSpec::from_yaml(format!(
        "{SPEC}toolsets: [{{use: calendar, account: first}}]"
    ))?;
    assert!(registry.check(&unbounded).is_err());
    assert!(desk("v1").build()?.check(&spec).is_err());
    assert!(provider().toolset(calendar()).build().is_err());
    let legacy = Skill::builder("all")
        .description("Full access")
        .body("Full calendar")
        .build();
    let registry = provider()
        .skill(SkillToolset::new(legacy).toolset(calendar()))
        .build()?;
    let collision = AgentSpec::from_yaml(SPEC.replace("lookup, booking", "all, lookup"))?;
    assert_eq!(
        registry.check(&collision).expect_err("two bindings").issues[0].code,
        "DUPLICATE_TOOLSET"
    );
    Ok(())
}

#[tokio::test]
async fn an_unavailable_source_cannot_fall_back_to_a_client_or_another_layer() -> anyhow::Result<()>
{
    for (spec, add_layer) in [
        (AgentSpec::from_yaml(SPEC)?, false),
        (mixed()?, false),
        (mixed()?, true),
    ] {
        let registry = desk("v1")
            .toolset_provider("calendar", |_| async { Ok(None::<ScriptedToolset>) })
            .build()?;
        let model = if add_layer {
            ScriptedProvider::new()
        } else {
            ScriptedProvider::new().then_text("unavailable")
        };
        let roles = MemoryAgents::new();
        let runtime = Runtime::builder()
            .model_provider(model.clone())
            .store(MemoryStore::new())
            .catalog(registry)
            .agent_source(roles.clone())
            .source_layer(move |_, _| async move {
                let layer = AgentLayer::new();
                Ok(if add_layer {
                    layer.toolset(calendar())
                } else {
                    layer
                })
            })
            .build()
            .await?;
        roles
            .create(
                runtime.validator()?.check(spec).await?,
                &Author::user("sam"),
            )
            .await?;
        let proposed = stonetread::model::ToolSpec::builder("calendar__free")
            .parameters(json!({"type":"object"}))
            .build();
        let done = runtime
            .run(
                RunRequest::new("room", "desk")
                    .skill("booking")
                    .client_tools([proposed]),
            )
            .await?
            .wait()
            .await?;
        if add_layer {
            assert!(matches!(done.outcome, Outcome::Failed(_)));
            assert_eq!(model.requests().len(), 0);
        } else {
            assert_eq!(done.text(), "unavailable");
            assert!(!model.requests()[0].tool_names().contains(&"calendar__free"));
        }
        model.assert_done();
        runtime.shutdown().await;
    }
    Ok(())
}

#[tokio::test]
async fn inactive_calls_are_blocked_and_two_active_skills_share_a_single_member()
-> anyhow::Result<()> {
    let attempts = Arc::new(AtomicUsize::new(0));
    let service =
        calendar().policy(ToolsetPolicy::closed("blocked").open(["free", "book", "remove"]));
    let source = service.clone();
    let seen = attempts.clone();
    let registry = desk("v1")
        .toolset_provider("calendar", move |request| {
            assert_eq!(request.requested_by(), Some(&Author::user("sam")));
            assert_eq!(request.account(), None);
            seen.fetch_add(1, Ordering::SeqCst);
            let set = source.clone();
            async move { Ok(Some(set)) }
        })
        .build()?;
    let model = ScriptedProvider::new()
        .then(Reply::call("calendar__book", json!({})).allow_unoffered())
        .then_call("read_skill", json!({"name":"lookup"}))
        .then(Reply::call("calendar__book", json!({})).allow_unoffered())
        .then_call("read_skill", json!({"name":"booking"}))
        .then_call("calendar__book", json!({}))
        .then_text("reserved");
    let roles = MemoryAgents::new();
    let by = Author::user("sam");
    let runtime = Runtime::builder()
        .model_provider(model.clone())
        .store(MemoryStore::new())
        .catalog(registry)
        .agent_source(roles.clone())
        .build()
        .await?;
    roles
        .create(
            runtime
                .validator()?
                .check(AgentSpec::from_yaml(SPEC)?)
                .await?,
            &by,
        )
        .await?;
    assert_eq!(attempts.load(Ordering::SeqCst), 0);
    let done = runtime
        .run(
            RunRequest::new("room", "desk")
                .requested_by(&by)
                .message(Message::user("reserve")),
        )
        .await?
        .wait()
        .await?;
    assert_eq!(done.text(), "reserved");
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert_eq!(service.calls().len(), 1);
    for (step, request) in model.requests().iter().enumerate() {
        let mut members = request
            .tool_names()
            .into_iter()
            .filter(|name| name.starts_with("calendar__"))
            .collect::<Vec<_>>();
        members.sort_unstable();
        match step {
            0 | 1 => assert_eq!(members, [] as [&str; 0]),
            2 | 3 => assert_eq!(members, ["calendar__free"]),
            _ => assert_eq!(members, ["calendar__book", "calendar__free"]),
        }
    }
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn explicit_defaults_and_skill_members_share_one_scoped_connection() -> anyhow::Result<()> {
    let by = Author::user("sam");
    let roles = MemoryAgents::new();
    let service =
        calendar().policy(ToolsetPolicy::closed("blocked").open(["free", "book", "remove"]));
    let source = service.clone();
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    let registry = desk("v1")
        .toolset_provider("calendar", move |request| {
            assert_eq!(request.account(), Some("first"));
            seen.fetch_add(1, Ordering::SeqCst);
            let set = source.clone();
            async move { Ok(Some(set)) }
        })
        .build()?;
    let model = ScriptedProvider::new()
        .then_call("calendar__free", json!({}))
        .then(Reply::call("calendar__book", json!({})).allow_unoffered())
        .then_call("read_skill", json!({"name":"booking"}))
        .then(Reply::call("calendar__remove", json!({})).allow_unoffered())
        .then_call("calendar__book", json!({}))
        .then_text("reserved");
    let runtime = Runtime::builder()
        .model_provider(model.clone())
        .store(MemoryStore::new())
        .catalog(registry)
        .agent_source(roles.clone())
        .build()
        .await?;
    let spec = AgentSpec::from_yaml(format!(
        "{SPEC}toolsets: [{{use: calendar, account: first, tools: [free]}}]"
    ))?;
    roles
        .create(runtime.validator()?.check(spec).await?, &by)
        .await?;
    assert_eq!(count.load(Ordering::SeqCst), 0);
    let result = runtime
        .run(RunRequest::new("room", "desk").requested_by(&by))
        .await?
        .wait()
        .await?;
    assert_eq!(result.text(), "reserved");
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert_eq!(
        service
            .calls()
            .iter()
            .map(|c| c.tool.as_str())
            .collect::<Vec<_>>(),
        ["free", "book"]
    );
    for (step, request) in model.requests().iter().enumerate() {
        let mut names = request
            .tool_names()
            .into_iter()
            .filter(|n| n.starts_with("calendar__"))
            .collect::<Vec<_>>();
        names.sort_unstable();
        if step < 3 {
            assert_eq!(names, ["calendar__free"]);
        } else {
            assert_eq!(names, ["calendar__book", "calendar__free"]);
        }
    }
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn an_implicit_connection_is_authorized_before_the_model_request() -> anyhow::Result<()> {
    let roles = MemoryAgents::new();
    let registry = desk("v1")
        .toolset_provider("calendar", |_| async { Ok(Some(calendar())) })
        .build()?;
    let model = ScriptedProvider::new();
    let runtime = Runtime::builder()
        .model_provider(model.clone())
        .store(MemoryStore::new())
        .agent_source(roles.clone())
        .catalog(registry)
        .agent_policy(|_, uses| async move {
            assert!(uses.tools.contains("calendar__book"));
            if uses.connections.contains_key("calendar") {
                return Err(ResolveError::new("account denied"));
            }
            Ok(())
        })
        .build()
        .await?;
    let by = Author::user("sam");
    roles
        .create(
            runtime
                .validator()?
                .check(AgentSpec::from_yaml(SPEC)?)
                .await?,
            &by,
        )
        .await?;
    let done = runtime
        .run(RunRequest::new("room", "desk").requested_by(&by))
        .await?
        .wait()
        .await?;
    assert!(
        matches!(done.outcome, Outcome::Failed(error) if error.message().contains("account denied"))
    );
    assert_eq!(model.requests().len(), 0);
    runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn an_approval_is_bound_to_the_original_account_owner_scope_and_revision()
-> anyhow::Result<()> {
    for variant in [AgentSpec::from_yaml(SPEC)?, mixed()?] {
        Box::pin(check_approval(variant)).await?;
    }
    Ok(())
}

async fn check_approval(variant: AgentSpec) -> anyhow::Result<()> {
    for change in [
        "unchanged",
        "account",
        "target",
        "owner",
        "missing",
        "policy",
        "schema",
        "skill",
    ] {
        let before = calendar();
        let selected = before.clone();
        let model = ScriptedProvider::new()
            .then_call("calendar__book", json!({}))
            .then_text("done");
        let roles = MemoryAgents::new();
        let store = MemoryStore::new();
        let runtime = |catalog| {
            Runtime::builder()
                .model_provider(model.clone())
                .store(store.clone())
                .agent_source(roles.clone())
                .catalog(catalog)
                .build()
        };
        let registry = desk("v1")
            .toolset_provider("calendar", move |_| {
                let set = selected.clone();
                async move { Ok(Some(set)) }
            })
            .build()?;
        let by = Author::user("sam");
        let thread = ThreadId::generate();
        let rt = runtime(registry).await?;
        roles
            .create(rt.validator()?.check(variant.clone()).await?, &by)
            .await?;
        let result = rt
            .run(
                RunRequest::new(&thread, "desk")
                    .requested_by(&by)
                    .skill("booking")
                    .message(Message::user("reserve")),
            )
            .await?
            .wait()
            .await?;
        let Outcome::Interrupted(questions) = result.outcome else {
            panic!("expected approval")
        };
        assert_eq!(before.calls().len(), 0);
        assert_eq!(questions[0].account.as_deref(), Some("first"));
        rt.shutdown().await;

        let current = match change {
            "account" => before.clone().account("second"),
            "owner" => before.clone().account_owner(Author::user("new")),
            "target" => before
                .clone()
                .target(stonetread::ToolTarget::new("calendar", "other")?),
            "policy" => before
                .clone()
                .policy(ToolsetPolicy::closed("blocked").open(["book"])),
            "schema" => ScriptedToolset::new("calendar")
                .tool("free", "Available rooms")
                .tool("book", "Changed contract")
                .tool("remove", "Cancel a reservation")
                .account("first")
                .account_owner(by.clone()),
            _ => before.clone(),
        };
        let offered = current.clone();
        let registry = desk(if change == "skill" { "v2" } else { "v1" })
            .toolset_provider("calendar", move |_| {
                let set = offered.clone();
                async move { Ok((change != "missing").then_some(set)) }
            })
            .build()?;
        let rt = runtime(registry).await?;
        let result = rt
            .answer(&thread, [Answer::approve(&questions[0].id)], &by)
            .await?
            .wait()
            .await?;
        assert_eq!(result.text(), "done");
        assert_eq!(
            current.calls().len(),
            usize::from(change == "unchanged"),
            "{change}"
        );
        assert_eq!(
            before.calls().len(),
            usize::from(change == "unchanged"),
            "{change}"
        );
        model.assert_done();
        rt.shutdown().await;
    }
    Ok(())
}
