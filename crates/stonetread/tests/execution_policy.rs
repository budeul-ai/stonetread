//! The same per-attempt resource boundary for fixed, stored and custom agents.
use serde_json::json;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use stonetread::{
    Outcome, ResolveError, RunStart, ToolConnection, ToolInvocation,
    callbacks::agent_resolver_fn,
    definition::{AgentLayer, AgentStore, MemoryAgents, ModelRef},
    prelude::*,
    testing::{Reply, ScriptedProvider, ScriptedToolset},
};

fn counter(calls: &Arc<AtomicUsize>) -> Tool {
    let calls = calls.clone();
    Tool::builder("issue")
        .function(move |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            async { Ok("issued") }
        })
        .open()
}

async fn ask(rt: &Runtime, key: &str) -> stonetread::Result<RunResult> {
    rt.run(RunRequest::threadless(key).message(Message::user("visit")))
        .await?
        .wait()
        .await
}

#[tokio::test]
async fn fixed_and_dynamic_share_one_policy() -> anyhow::Result<()> {
    for custom in [false, true] {
        let model = ScriptedProvider::new().then_text("ok").then_text("ok");
        let calls = Arc::new(AtomicUsize::new(0));
        let tool = counter(&calls)
            .require_approval()
            .with_connection(ToolConnection::new("staff", None)?);
        let agent = |key: &str| {
            Agent::builder(key)
                .model("scripted:guide")
                .tool(tool.clone())
                .build()
        };
        let seen = Arc::new(Mutex::new(vec![]));
        let allow = Arc::new(AtomicBool::new(false));
        let checks = seen.clone();
        let flag = allow.clone();
        let rt = Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(model.clone())
            .agent(agent("fixed")?)
            .agent_policy(move |start, resources| {
                checks
                    .lock()
                    .expect("policy log")
                    .push((start.agent().clone(), resources));
                let ok = flag.load(Ordering::SeqCst);
                async move {
                    if ok {
                        Ok(())
                    } else {
                        Err(ResolveError::not_found(start.agent()))
                    }
                }
            });
        let rows = MemoryAgents::new();
        let rt = if custom {
            let dynamic = agent("dynamic")?;
            rt.agent_resolver(agent_resolver_fn(move |_: &RunStart| {
                let dynamic = dynamic.clone();
                async move { Ok(dynamic) }
            }))
        } else {
            let catalog = AgentCatalog::builder()
                .model("guide", "scripted", "guide")
                .tool(tool)
                .build()?;
            rt.catalog(catalog).agent_source(rows.clone())
        }
        .build()
        .await?;
        if !custom {
            let spec = AgentSpec::from_yaml(
                "key: dynamic\nmodel: guide\ninstructions: Guide\ntools: [issue]",
            )?;
            rows.create(rt.validator()?.check(spec).await?, &Author::user("editor"))
                .await?;
        }
        for key in ["fixed", "dynamic"] {
            assert!(
                matches!(ask(&rt, key).await?.outcome, Outcome::Failed(e) if e.code()==stonetread::ErrorCode::AgentNotFound)
            );
        }
        assert!(model.requests().is_empty());
        allow.store(true, Ordering::SeqCst);
        for key in ["fixed", "dynamic"] {
            assert_eq!(ask(&rt, key).await?.text(), "ok");
        }
        let records = seen.lock().expect("checks").clone();
        assert_eq!(records.len(), 4);
        for (i, (key, r)) in records.iter().enumerate() {
            assert_eq!(key.as_str(), ["fixed", "dynamic"][i % 2]);
            assert!(
                matches!(&r.model, Some(ModelRef::Named{provider,name}) if provider=="scripted" && name=="guide")
            );
            assert_eq!(r.local_connections["issue"], "staff");
            assert!(r.approval_required.contains("issue"));
            assert_eq!(r, &records[0].1);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        model.assert_done();
        rt.shutdown().await;
    }
    Ok(())
}

#[tokio::test]
async fn recheck_changed_resources_before_dispatch() -> anyhow::Result<()> {
    for stop in 1..=4 {
        let rows = MemoryAgents::new();
        let seen = Arc::new(Mutex::new(Vec::<AgentResources>::new()));
        let checks = seen.clone();
        let model = ScriptedProvider::new().then_text("ok");
        let opens = Arc::new(AtomicUsize::new(0));
        let reached = opens.clone();
        let local_calls = Arc::new(AtomicUsize::new(0));
        let layer = counter(&local_calls);
        let role = AgentSpec::from_yaml(
            "key: guide\nmodel: guide\ninstructions: help\ntoolsets: [{use: map, tools: [read]}]",
        )?;
        let rt = Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(model.clone())
            .catalog(
                AgentCatalog::builder()
                    .model("guide", "scripted", "guide")
                    .toolset_provider("map", move |_| {
                        reached.fetch_add(1, Ordering::SeqCst);
                        async {
                            Ok(Some(
                                ScriptedToolset::new("map")
                                    .account("active")
                                    .tool("read", "Read the map"),
                            ))
                        }
                    })
                    .build()?,
            )
            .agent_source(rows.clone())
            .source_layer(move |_, _| {
                let layer = layer.clone();
                async move { Ok(AgentLayer::new().tool(layer)) }
            })
            .agent_policy(move |_, resources| {
                let mut seen = checks.lock().expect("checks");
                seen.push(resources);
                let blocked = seen.len() == stop;
                async move {
                    if blocked {
                        Err(ResolveError::new("closed"))
                    } else {
                        Ok(())
                    }
                }
            })
            .build()
            .await?;
        rows.create(rt.validator()?.check(role).await?, &Author::user("editor"))
            .await?;
        let result = ask(&rt, "guide").await?;
        assert_eq!(opens.load(Ordering::SeqCst), usize::from(stop > 2));
        assert_eq!(model.requests().len(), usize::from(stop == 4));
        assert_eq!(result.outcome == Outcome::Succeeded, stop == 4);
        let seen = seen.lock().expect("checks").clone();
        assert_eq!(seen.len(), stop.min(3));
        for (index, r) in seen.iter().enumerate() {
            assert_eq!(r.tools.contains("issue"), index > 0);
            assert_eq!(r.connections.contains_key("map"), index > 1);
            assert!(r.members["map"].allows_only(|name| name == "read"));
        }
        assert_eq!(local_calls.load(Ordering::SeqCst), 0);
        rt.shutdown().await;
    }
    Ok(())
}

#[tokio::test]
async fn tool_only_checks_before_execution() -> anyhow::Result<()> {
    let calls = Arc::new(AtomicUsize::new(0));
    let tool = counter(&calls);
    let observed = Arc::new(AtomicUsize::new(0));
    let checks = observed.clone();
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .agent(
            Agent::builder("fixed")
                .tool_only()
                .tool(tool.clone())
                .build()?,
        )
        .tool_only_resolver(agent_resolver_fn(move |start: &RunStart| {
            let key = start.agent().clone();
            let tool = tool.clone();
            async move { Ok(Agent::builder(key).tool_only().tool(tool).build()?) }
        }))
        .agent_policy(move |start, r| {
            checks.fetch_add(1, Ordering::SeqCst);
            async move {
                assert!(r.model.is_none());
                assert!(r.tools.contains("issue"));
                let request = start.tool_invocation().expect("host invocation");
                assert_eq!(request.tool(), "issue");
                if request.requested_by() == &Author::user("editor") {
                    Ok(())
                } else {
                    Err(ResolveError::new("closed"))
                }
            }
        })
        .build()
        .await?;
    for key in ["fixed", "dynamic"] {
        for user in ["reader", "editor"] {
            let request = ToolInvocation::new(
                &format!("{key}-{user}"),
                key,
                Author::user(user),
                "issue",
                json!({}),
            )?;
            let result = rt.invoke_tool(request).await?.wait().await?;
            assert_eq!(result.outcome == Outcome::Succeeded, user == "editor");
        }
    }
    assert_eq!(observed.load(Ordering::SeqCst), 4);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn approval_does_not_reuse_resource_authorization() -> anyhow::Result<()> {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::new(AtomicUsize::new(0));
    let count = seen.clone();
    let model = ScriptedProvider::new().then_call("issue", json!({}));
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("desk")
                .model("scripted")
                .tool(counter(&calls).require_approval())
                .build()?,
        )
        .agent_policy(move |_, _| {
            let first = count.fetch_add(1, Ordering::SeqCst) == 0;
            async move {
                if first {
                    Ok(())
                } else {
                    Err(ResolveError::new("revoked"))
                }
            }
        })
        .build()
        .await?;
    let who = Author::user("visitor");
    let thread = ThreadId::generate();
    let first = rt
        .run(
            RunRequest::new(&thread, "desk")
                .message(Message::user("issue"))
                .requested_by(who.clone()),
        )
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(q) = first.outcome else {
        anyhow::bail!("missing approval")
    };
    let second = rt
        .answer(&thread, [Answer::approve(&q[0].id)], &who)
        .await?
        .wait()
        .await?;
    assert!(matches!(second.outcome, Outcome::Failed(_)));
    assert_eq!(seen.load(Ordering::SeqCst), 2);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn delegated_fixed_agent_is_checked_as_a_child() -> anyhow::Result<()> {
    let model = ScriptedProvider::new().script(
        "desk",
        [
            Reply::call(
                "spawn_agent",
                json!({"agent":"archive","task":"Check the archive."}),
            ),
            Reply::call(
                "wait_agent",
                json!({"tasks":[],"mode":"all","timeout_ms":30000}),
            ),
            Reply::text("Unavailable."),
        ],
    );
    let checks = Arc::new(AtomicUsize::new(0));
    let child_checks = checks.clone();
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("desk")
                .model("scripted:desk")
                .subagent(Subagent::new("archive").description("Find an edition."))
                .collaboration(Collaboration::new())
                .build()?,
        )
        .agent(
            Agent::builder("archive")
                .model("scripted:archive")
                .build()?,
        )
        .agent_policy(move |start, r| {
            let child_checks = child_checks.clone();
            async move {
                let link = start.team().expect("team");
                if link.task != link.root {
                    assert_eq!(start.agent().as_str(), "archive");
                    child_checks.fetch_add(1, Ordering::SeqCst);
                    return Err(ResolveError::new("archive closed"));
                }
                assert!(r.subagents.contains("archive"));
                Ok(())
            }
        })
        .build()
        .await?;
    let task = rt
        .start_task(TaskRequest::new(
            "visit",
            "desk",
            &Author::user("reader"),
            "one",
            "Find an edition.",
        ))
        .await?;
    task.wait().await?;
    assert_eq!(checks.load(Ordering::SeqCst), 1);
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_fixed_agent_rechecks_the_model_pinned_before_takeover() -> anyhow::Result<()> {
    use std::time::Duration;
    use stonetread::{ClockOffset, testing::Pause};
    let clock = ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    let pause = Pause::new();
    let model = ScriptedProvider::new().then(Reply::text("old").pause_after(0, pause.clone()));
    let build = || {
        Runtime::builder()
            .store(store.clone())
            .clock(clock.clone())
            .manual_ticks()
            .model_provider(model.clone())
    };
    let first = build()
        .agent(Agent::builder("desk").model("scripted:old").build()?)
        .build()
        .await?;
    let second = build()
        .agent(Agent::builder("desk").model("scripted:new").build()?)
        .agent_policy(|start, r| async move {
            assert_eq!(start.restored_model(), Some("scripted:old"));
            if matches!(r.model,Some(ModelRef::Named{name,..}) if name=="old") {
                return Err(ResolveError::new("old provider revoked"));
            }
            Ok(())
        })
        .build()
        .await?;
    let handle = first
        .run(RunRequest::new("t", "desk").message(Message::user("visit")))
        .await?;
    tokio::time::timeout(Duration::from_secs(10), pause.entered()).await?;
    first.test_control().tick_flush().await;
    first.test_control().kill().await;
    pause.release();
    clock.advance(Duration::from_secs(17));
    second.test_control().tick_sweep().await;
    let result = tokio::time::timeout(Duration::from_secs(10), handle.wait()).await??;
    assert!(
        matches!(result.outcome,Outcome::Failed(e) if e.message().contains("old provider revoked"))
    );
    assert_eq!(model.requests().len(), 1);
    second.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn local_and_remote_connections_with_the_same_name_stay_distinct() -> anyhow::Result<()> {
    let calls = Arc::new(AtomicUsize::new(0));
    let tool = counter(&calls)
        .require_approval()
        .with_connection(ToolConnection::new("staff", None)?);
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(ScriptedProvider::new())
        .agent(
            Agent::builder("desk")
                .model("scripted")
                .tool(tool)
                .toolset(
                    ScriptedToolset::new("issue")
                        .account("supplier")
                        .tool("read", "Read"),
                )
                .build()?,
        )
        .agent_policy(|_, r| async move {
            assert_eq!(r.connections["issue"], "supplier");
            assert_eq!(r.local_connections["issue"], "staff");
            assert!(r.approval_required.contains("issue"));
            assert_eq!(r.members["issue"], ToolsetSelection::All);
            Err(ResolveError::new("supplier denied"))
        })
        .build()
        .await?;
    let result = ask(&rt, "desk").await?;
    assert!(matches!(result.outcome,Outcome::Failed(e)if e.message().contains("supplier denied")));
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn fixed_skills_keep_exact_members_and_local_double_underscores() -> anyhow::Result<()> {
    use std::collections::BTreeSet;
    let agent = Agent::builder("guide")
        .model("scripted")
        .tool(
            Tool::builder("map__origin")
                .function(|_, _| async { Ok("here") })
                .open(),
        )
        .tool(
            Tool::builder("unused")
                .function(|_, _| async { Ok("unused") })
                .open(),
        )
        .skill_only("unused")
        .toolset(ScriptedToolset::new("map").tool("read", "Read"))
        .skill_only("map")
        .toolset(ScriptedToolset::new("empty"))
        .skill_only("empty")
        .skill(
            Skill::builder("directions")
                .description("Find a route")
                .body("Find")
                .tool_refs(["map__origin", "map__read"])
                .build(),
        )
        .build()?;
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(ScriptedProvider::new())
        .agent(agent)
        .agent_policy(|_, r| async move {
            assert!(!r.tools.contains("unused"));
            assert!(r.local_tools().any(|name| name == "map__origin"));
            assert_eq!(
                r.members["map"],
                ToolsetSelection::Selected(BTreeSet::from(["read".to_string()]))
            );
            assert_eq!(
                r.members["empty"],
                ToolsetSelection::Selected(BTreeSet::new())
            );
            Err(ResolveError::new("stop before listing"))
        })
        .build()
        .await?;
    let result = ask(&rt, "guide").await?;
    assert!(
        matches!(result.outcome,Outcome::Failed(e) if e.message().contains("stop before listing"))
    );
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn wrapping_a_narrowed_set_in_arc_keeps_the_exact_selection() -> anyhow::Result<()> {
    use std::collections::BTreeSet;
    use stonetread::{Toolset, testing::run_start};
    let catalog = AgentCatalog::builder()
        .model("guide", "scripted", "desk")
        .toolset(
            ScriptedToolset::new("map")
                .tool("read", "Read")
                .tool("write", "Write"),
        )
        .build()?;
    let spec = AgentSpec::from_yaml(
        "key: direct\nmodel: guide\ninstructions: Help\ntoolsets: [{use: map, tools: [read]}]",
    )?;
    let direct = catalog
        .assemble_for_resolver(&spec, &run_start("direct", &"tour".into()))
        .await
        .map_err(stonetread::Error::from)?
        .build()?;
    let set = direct.toolsets()[0].clone();
    let selected = BTreeSet::from(["read".to_string()]);
    assert_eq!(set.as_ref().selected_members().as_ref(), Some(&selected));
    assert_eq!(set.selected_members().as_ref(), Some(&selected));
    // Register the restricted set in another catalog without narrowing it further.
    let catalog = AgentCatalog::builder()
        .model("guide", "scripted", "desk")
        .toolset(set.clone())
        .build()?;
    let spec =
        AgentSpec::from_yaml("key: nested\nmodel: guide\ninstructions: Help\ntoolsets: [map]")?;
    let nested = catalog
        .assemble_for_resolver(&spec, &run_start("nested", &"tour".into()))
        .await
        .map_err(stonetread::Error::from)?
        .build()?;
    let shared = Agent::builder("shared")
        .model("scripted:desk")
        .toolset(Arc::new(set))
        .build()?;
    let seen = Arc::new(Mutex::new(vec![]));
    let checks = seen.clone();
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(ScriptedProvider::new())
        .agent(direct)
        .agent(shared)
        .agent(nested)
        .agent_policy(move |_, resources| {
            checks.lock().expect("checks").push(resources);
            async { Err(ResolveError::new("stop before listing")) }
        })
        .build()
        .await?;
    for key in ["direct", "shared", "nested"] {
        let result = ask(&rt, key).await?;
        assert!(
            matches!(result.outcome,Outcome::Failed(e)if e.message().contains("stop before listing"))
        );
    }
    let records = seen.lock().expect("checks").clone();
    assert_eq!(records.len(), 3);
    assert_eq!(records[0], records[1]);
    assert_eq!(records[0], records[2]);
    assert_eq!(
        records[0].members["map"],
        ToolsetSelection::Selected(selected)
    );
    rt.shutdown().await;
    Ok(())
}
