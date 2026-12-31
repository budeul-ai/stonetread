//! Declarative task tools use the existing foreground path and execution policy.
use anyhow::{Result, ensure};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use stonetread::{
    definition::AgentLayer,
    dispatch::DispatchPlan,
    prelude::*,
    task::{BackgroundAction, BackgroundDecision},
    testing::{Pause, Reply, ScriptedProvider},
};

const CHAT: &str = "key: librarian\nmodel: desk\ninstructions: Help visitors.\n";
const BACKGROUND: &str = "background_agent: research\n";
const COMMANDS: [&str; 4] = ["cancel_task", "list_tasks", "start_task", "steer_task"];

fn catalog() -> Result<AgentCatalog> {
    Ok(AgentCatalog::builder()
        .model("desk", "scripted", "chat")
        .background_agent("research")
        .build()?)
}

fn request(thread: &ThreadId) -> RunRequest {
    let by = Author::user("visitor");
    RunRequest::new(thread, "librarian")
        .message(Message::user("Check a title.").author(by.clone()))
        .requested_by(by)
}

fn research() -> Result<Agent> {
    Ok(Agent::builder("research")
        .model("scripted:research")
        .collaboration(Collaboration::new())
        .background_agent("research")
        .build()?)
}

#[tokio::test]
async fn background_agent_is_explicit_and_unambiguous() -> Result<()> {
    let c = catalog()?;
    assert!(c.inventory().background_agents.contains("research"));
    let simple = AgentSpec::from_yaml(CHAT)?;
    assert!(c.check(&simple)?.background_agent.is_none());
    assert!(
        serde_json::to_value(&simple)?
            .get("background_agent")
            .is_none()
    );
    assert!(AgentSpec::from_yaml(format!("{CHAT}background_agent: ''")).is_err());
    assert!(
        AgentCatalog::builder()
            .background_agent("x")
            .background_agent("x")
            .build()
            .is_err()
    );
    let unknown = AgentSpec::from_yaml(format!("{CHAT}background_agent: unknown"))?;
    let validator = Runtime::builder()
        .model_provider(ScriptedProvider::new())
        .catalog(c)
        .build_validator()
        .await?;
    let error = validator
        .check(unknown)
        .await
        .expect_err("unregistered lead");
    assert!(error.issues.iter().any(|i| i.path == "background_agent"));
    let spec = AgentSpec::from_yaml(format!(
        "{CHAT}{BACKGROUND}tool_call_limits: {{start_task: 1}}"
    ))?;
    let checked = validator.check(spec).await?;
    assert_eq!(
        checked.resources().background_agent,
        Some("research".into())
    );
    assert!(checked.resources().subagents.is_empty());
    assert_eq!(
        checked.resources().background_agent,
        checked.spec().declared_resources().background_agent
    );
    let base = Agent::builder("chat")
        .model("scripted:chat")
        .background_agent("research");
    assert!(
        AgentLayer::new()
            .background_agent("other")
            .apply(base.clone())
            .build()
            .is_err()
    );
    for name in COMMANDS {
        let local = Tool::builder(name)
            .function(|_, _| async { Ok("unexpected") })
            .open();
        assert!(base.clone().tool(local).build().is_err());
    }
    Ok(())
}

fn library_model(pause: Pause) -> ScriptedProvider {
    ScriptedProvider::new()
        .script(
            "chat",
            [
                Reply::text("Open today."),
                Reply::call("start_task", json!({"instruction":"Search the archives."})),
                Reply::text("Started."),
                Reply::call(
                    "delegate_task",
                    json!({"agent":"reader","task":"Check the title."}),
                ),
                Reply::text("Checked."),
            ],
        )
        .script("research", [Reply::text("Found.").pause_after(0, pause)])
        .script("reader", [Reply::text("Verified.")])
}

#[tokio::test]
async fn published_chat_uses_the_declared_lead() -> Result<()> {
    let pause = Pause::new();
    let model = library_model(pause.clone());
    let roles = MemoryAgents::new();
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .catalog(catalog()?)
        .agent_source(roles.clone())
        .model_provider(model.clone())
        .agent(research()?)
        .agent(
            Agent::builder("reader")
                .model("scripted:reader")
                .background_agent("research")
                .build()?,
        )
        .background_task_policy(|request| async move {
            let BackgroundAction::Start { instruction } = request.action else {
                return Ok(None);
            };
            let Some(thread) = request.origin.run.conversation_id() else {
                return Ok(None);
            };
            if request.origin.lead.as_str() != "research"
                || request.requested_by != Author::user("visitor")
            {
                return Ok(None);
            }
            Ok(Some(BackgroundDecision::start(TaskRequest::new(
                thread,
                "research",
                &request.requested_by,
                &request.request_id,
                &instruction,
            ))))
        })
        .build()
        .await?;
    let draft = AgentSpec::from_yaml(format!(
        "{CHAT}{BACKGROUND}subagents: [{{key: reader, description: Check a title.}}]"
    ))?;
    let checked = rt.validator()?.check(draft).await?;
    let row = roles.create(checked, &Author::user("editor")).await?;
    assert_eq!(row.spec.background_agent, Some("research".into()));
    let room = ThreadId::generate();
    assert_eq!(
        rt.run(request(&room)).await?.wait().await?.text(),
        "Open today."
    );
    assert_eq!(rt.tasks(&room).await?.len(), 0);
    assert_eq!(
        rt.run(request(&room)).await?.wait().await?.text(),
        "Started."
    );
    let tasks = rt.tasks(&room).await?;
    ensure!(tasks.len() == 1);
    tokio::time::timeout(std::time::Duration::from_secs(10), pause.entered()).await?;
    let task = rt.task_handle(&room, &tasks[0].id).await?;
    assert_eq!(
        rt.run(request(&room)).await?.wait().await?.text(),
        "Checked."
    );
    assert!(!task.snapshot().await?.status.is_terminal());
    for call in model.requests_for("chat") {
        let mut names = call.tool_names();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "cancel_task",
                "delegate_task",
                "list_tasks",
                "start_task",
                "steer_task"
            ]
        );
    }
    for role in ["reader", "research"] {
        let calls = model.requests_for(role);
        assert_eq!(calls.len(), 1);
        assert!(
            calls[0]
                .tool_names()
                .iter()
                .all(|name| !COMMANDS.contains(name))
        );
    }
    pause.release();
    assert_eq!(task.wait().await?.status, TaskStatus::Completed);
    assert_eq!(rt.tasks(&room).await?.len(), 1);
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn host_layer_requires_current_authorization() -> Result<()> {
    let allowed = Arc::new(AtomicBool::new(true));
    let live = allowed.clone();
    let model = ScriptedProvider::new().then_text("Open.");
    let roles = MemoryAgents::new();
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .catalog(
            AgentCatalog::builder()
                .model("desk", "scripted", "chat")
                .build()?,
        )
        .agent_source(roles.clone())
        .source_layer(|_, _| async { Ok(AgentLayer::new().background_agent("private")) })
        .agent_policy(move |_, resources| {
            let granted = live.load(Ordering::SeqCst);
            async move {
                if resources.background_agent.is_some() && !granted {
                    return Err(ResolveError::new("lead revoked"));
                }
                Ok(())
            }
        })
        .background_task_policy(|_| async { Ok(None) })
        .build()
        .await?;
    let spec = AgentSpec::from_yaml(CHAT)?;
    roles
        .create(rt.validator()?.check(spec).await?, &Author::user("editor"))
        .await?;
    let room = ThreadId::generate();
    assert_eq!(rt.run(request(&room)).await?.wait().await?.text(), "Open.");
    let requests = model.requests();
    let mut names = requests[0].tool_names();
    names.sort_unstable();
    assert_eq!(names, COMMANDS);
    allowed.store(false, Ordering::SeqCst);
    let outcome = rt.run(request(&room)).await?.wait().await?.outcome;
    assert!(matches!(outcome, Outcome::Failed(e) if e.message().contains("lead revoked")));
    assert_eq!(rt.tasks(&room).await?.len(), 0);
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn unsupported_turns_and_missing_admission_never_offer_commands() -> Result<()> {
    for enabled in [false, true] {
        let roles = MemoryAgents::new();
        let model = ScriptedProvider::new()
            .then_text("One")
            .then_text("Two")
            .then_text("Three");
        let builder = Runtime::builder()
            .store(MemoryStore::new())
            .catalog(catalog()?)
            .model_provider(model.clone())
            .agent_source(roles.clone())
            // Permission for explicit Task submissions alone must not enable chat commands.
            .task_lead_policy(|_, _, _| async { Ok(Some(Collaboration::new())) })
            .agent(research()?);
        let builder = if enabled {
            builder.background_task_policy(|_| async { Ok(None) })
        } else {
            builder
        };
        let rt = builder.build().await?;
        let spec = AgentSpec::from_yaml(format!("{CHAT}{BACKGROUND}"))?;
        roles
            .create(rt.validator()?.check(spec).await?, &Author::user("editor"))
            .await?;
        let room = ThreadId::generate();
        let by = Author::user("visitor");
        let turn = if enabled {
            RunRequest::new(&room, "librarian").message(Message::user("No requester"))
        } else {
            request(&room)
        };
        rt.run(turn).await?.wait().await?;
        let once = RunRequest::threadless("librarian")
            .requested_by(by.clone())
            .message(Message::user("Once").author(by.clone()));
        rt.run(once).await?.wait().await?;
        rt.dispatch(
            &room,
            Message::user("Plan").id("plan").author(by),
            DispatchPlan::start("librarian"),
        )
        .await?
        .wait()
        .await?;
        assert!(
            model
                .requests()
                .iter()
                .all(|call| call.tool_names().is_empty())
        );
        assert_eq!(rt.tasks(&room).await?.len(), 0);
        model.assert_done();
        rt.shutdown().await;
    }
    Ok(())
}

#[tokio::test]
async fn takeover_rejects_a_changed_host_binding_on_the_same_revision() -> Result<()> {
    use std::time::Duration;
    use stonetread::ClockOffset;

    let pause = Pause::new();
    let model = ScriptedProvider::new().then(Reply::text("pending").pause_after(0, pause.clone()));
    let clock = ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    let roles = store.agents();
    let catalog = catalog()?;
    let host = |lead: &'static str| {
        Runtime::builder()
            .clock(clock.clone())
            .manual_ticks()
            .store(store.clone())
            .catalog(catalog.clone())
            .agent_source(roles.clone())
            .model_provider(model.clone())
            .source_layer(move |_, _| async move { Ok(AgentLayer::new().background_agent(lead)) })
            .background_task_policy(|_| async { Ok(None) })
    };
    let first = host("first").build().await?;
    let next = host("changed").build().await?;
    let published = first
        .validator()?
        .check(AgentSpec::from_yaml(CHAT)?)
        .await?;
    roles.create(published, &Author::user("editor")).await?;
    let room = ThreadId::generate();
    let handle = first.run(request(&room)).await?;
    tokio::time::timeout(Duration::from_secs(10), pause.entered()).await?;
    first.test_control().tick_flush().await;
    first.test_control().kill().await;
    pause.release();
    clock.advance(Duration::from_secs(17));
    next.test_control().tick_sweep().await;
    let result = tokio::time::timeout(Duration::from_secs(10), handle.wait()).await??;
    assert!(
        matches!(result.outcome, Outcome::Failed(e) if e.message().contains("background agent binding changed"))
    );
    assert_eq!(model.requests().len(), 1);
    assert_eq!(next.tasks(&room).await?.len(), 0);
    next.shutdown().await;
    Ok(())
}
