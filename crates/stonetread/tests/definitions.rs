//! The definition lifecycle, with the same SDK for application sources and built-in stores.
use serde_json::json;
use std::{
    fs,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use stonetread::prelude::*;
use stonetread::{
    ErrorCode, Instruction, Outcome, PermissionMode, ResolveError, RunStart, ToolGroup,
    ToolsetPolicy,
    callbacks::BoxFuture,
    definition::{
        AgentDir, AgentLayer, AgentRead, AgentSource, AgentStore, MemoryAgents, StoredAgent,
    },
    store::MysqlStore,
};
use stonetread::{Store, testing::ScriptedProvider};
use stonetread_core::{
    Toolset, ToolsetCall, ToolsetCallError, ToolsetListing, ToolsetOutput, ToolsetTool,
};
use stonetread_store::testing::TestDatabase;

fn spec(text: &str) -> AgentSpec {
    AgentSpec::from_value(json!({"key":"devops","model":"balanced","instructions":text}))
        .expect("valid spec")
}
fn catalog() -> AgentCatalogBuilder {
    AgentCatalog::builder().model("balanced", "scripted", "local")
}
use stonetread::definition::AgentCatalogBuilder;

#[test]
fn strict_input_and_errors() -> anyhow::Result<()> {
    let yaml = "key: devops\nmodel: balanced\ninstructions: hello\n";
    let agent = AgentSpec::from_yaml(yaml)?;
    assert_eq!(agent, spec("hello"));
    assert_eq!(agent, AgentSpec::from_json(serde_json::to_vec(&agent)?)?);
    for extra in [
        "key: two",
        "foo: true",
        "metadata: {x: 1, x: 2}",
        "skills: [&a hi,*a]",
        "skills: &a [hi]",
        "---\nkey: other",
        "tools: [{use: tool, unknown: true}]",
        "params: {extra: {}}",
        "max_steps: 0",
        "subagents: [{key: demo, timeout: 2w}]",
        "metadata: {1: x}",
    ] {
        assert!(
            AgentSpec::from_yaml(format!("{yaml}{extra}")).is_err(),
            "{extra}"
        );
    }
    assert!(
        AgentSpec::from_json(
            br#"{"key":"a","model":"m","instructions":"i","metadata":{"a":1,"a":2}}"#
        )
        .is_err()
    );
    assert!(AgentSpec::from_yaml(yaml.replace("hello", "{file: secrets}")).is_err());
    assert!(AgentSpec::from_yaml(yaml.replace("hello", &"a".repeat(262_145))).is_err());
    let s = AgentSpec::from_yaml(format!("{yaml}tools: [unknown]\nskills: [missing]"))?;
    let err = catalog().build()?.check(&s).expect_err("unregistered");
    assert_eq!(err.issues.len(), 2);
    assert_eq!(err.issues[0].path, "tools[0]");
    assert_eq!(err.issues[1].path, "skills[0]");
    Ok(())
}

async fn test_runtime(
    reader: impl AgentSource,
) -> anyhow::Result<(Runtime, MemoryStore, ScriptedProvider)> {
    let model = ScriptedProvider::new()
        .then_text("first")
        .then_text("second");
    let runtime_store = MemoryStore::new();
    let rt = Runtime::builder()
        .model_provider(model.clone())
        .store(runtime_store.clone())
        .catalog(catalog().build()?)
        .agent_source(reader)
        .source_layer(|_, _| async {
            Ok(AgentLayer::new().instruction(Instruction::new("project", "additional")))
        })
        .build()
        .await?;
    Ok((rt, runtime_store, model))
}

async fn check_revision(store: &dyn AgentStore, version: &StoredAgent) -> anyhow::Result<()> {
    let row = store
        .get_revision(&version.spec.key, &version.revision)
        .await?
        .expect("edition");
    assert_eq!(row.revision, version.revision);
    assert_eq!(row.spec.as_ref(), Some(&version.spec));
    Ok(())
}

async fn check_retired(
    store: &dyn AgentStore,
    key: &AgentKey,
    editor: &Author,
) -> anyhow::Result<()> {
    let history = store.history(key, None, 10).await?;
    assert_eq!(history.len(), 3);
    assert!(history[0].spec.is_none());
    assert_eq!(history[1].changed_by, editor.id());
    assert_eq!(store.history(key, Some("2"), 10).await?[0].revision, "1");
    for row in history {
        let found = store
            .get_revision(key, &row.revision)
            .await?
            .expect("stored revision");
        assert_eq!(found.key, *key);
        assert_eq!(found.revision, row.revision);
        assert_eq!(found.spec, row.spec);
        assert_eq!(found.changed_by, row.changed_by);
        assert_eq!(found.changed_at, row.changed_at);
    }
    assert!(store.get_revision(&"another".into(), "1").await?.is_none());
    assert!(store.get_revision(key, "4").await?.is_none());
    assert!(
        store
            .get_revision(key, &u64::MAX.to_string())
            .await?
            .is_none()
    );
    for invalid in ["", "0", "01", "-1", "v1", "18446744073709551616"] {
        let error = store
            .get_revision(key, invalid)
            .await
            .expect_err("invalid revision");
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
    }
    Ok(())
}

async fn lifecycle(store: impl AgentStore, peer: impl AgentStore) -> anyhow::Result<()> {
    // The publisher retains its handle, even when the runtime has a different pool.
    let peer = Arc::new(peer);
    let reader: Arc<dyn AgentSource> = peer.clone();
    let (rt, runtime_store, model) = test_runtime(reader).await?;
    let key = AgentKey::from("devops");
    let editor = Author::user("editor");
    let v1 = rt.check_agent(spec("original")).await?;
    assert!(rt.lookup_agent(&key).await?.is_none());
    let one = peer.create(v1.clone(), &editor).await?;
    let found = rt.lookup_agent(&key).await?.expect("published agent");
    assert_eq!(found.spec, one.spec);
    assert_eq!(found.revision, one.revision);
    assert_eq!(
        store
            .create(v1.clone(), &editor)
            .await
            .expect_err("duplicate")
            .code(),
        ErrorCode::AgentAlreadyExists
    );
    let thread = ThreadId::from("t");
    assert!(!rt.thread_exists(&thread).await?);
    rt.append(&thread, []).await?;
    assert!(rt.thread_exists(&thread).await?);
    let handle = rt
        .run(RunRequest::new("t", &key).message(Message::user("hi")))
        .await?;
    assert_eq!(handle.wait().await?.text(), "first");
    let view = rt.run_snapshot(&thread, &handle.run_id).await?;
    assert_eq!(view.definition_revision.as_deref(), Some("1"));
    assert_eq!(view.text, "first");
    let snapshot = runtime_store
        .run(&handle.run_ref())
        .await?
        .expect("stored")
        .agent_snapshot
        .expect("prepared");
    assert_eq!(snapshot.definition_revision.as_deref(), Some("1"));
    assert_eq!(
        one,
        store
            .get(&key)
            .await
            .map_err(stonetread::Error::from)?
            .expect("found")
    );
    let v2 = rt.check_agent(spec("updated")).await?;
    let (a, b) = tokio::join!(
        store.update(v2.clone(), "1", &editor),
        peer.update(v2, "1", &editor)
    );
    let (Ok(next), Err(stale)) = (if a.is_ok() { (a, b) } else { (b, a) }) else {
        panic!("exactly one writer")
    };
    assert_eq!(stale.code(), ErrorCode::AgentRevisionConflict);
    assert_eq!(next.revision, "2");
    check_revision(peer.as_ref(), &one).await?;
    check_revision(peer.as_ref(), &next).await?;
    assert_eq!(store.list(None, 1).await?, [next]);
    assert_eq!(
        store.list(Some(&key), 5).await?,
        [] as [stonetread::definition::StoredAgent; 0]
    );
    assert_eq!(
        rt.run(RunRequest::threadless(&key).message(Message::user("other")))
            .await?
            .wait()
            .await?
            .text(),
        "second"
    );
    let requests = model.requests();
    assert!(requests[0].instructions().contains("original"));
    assert!(requests[1].instructions().contains("updated"));
    assert!(requests[1].instructions().contains("additional"));
    store.delete(&key, "2", &editor).await?;
    assert!(
        store
            .get(&key)
            .await
            .map_err(stonetread::Error::from)?
            .is_none()
    );
    check_retired(peer.as_ref(), &key, &editor).await?;
    assert_eq!(
        store.create(v1, &editor).await.expect_err("retired").code(),
        ErrorCode::AgentAlreadyExists
    );
    let missing = rt.run(RunRequest::new("t", key)).await?.wait().await?;
    assert!(matches!(missing.outcome,Outcome::Failed(e) if e.code()==ErrorCode::AgentNotFound));
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn published_agent_accepts_tasks_by_opt_in_and_retains_reply_links() -> anyhow::Result<()> {
    let store = MemoryStore::new();
    let source = store.agents();
    let model = ScriptedProvider::new()
        .then_text("North")
        .then_text("South")
        .then_text("Summary")
        .then_text("Run");
    let builder = || {
        Runtime::builder()
            .store(store.clone())
            .model_provider(model.clone())
    };
    let enabled = || {
        builder()
            .catalog(catalog().build().expect("catalog"))
            .agent_source(source.clone())
            .task_lead("devops", Collaboration::new().max_tasks(1))
    };
    let rt = enabled().build().await?;
    let sam = Author::user("sam");
    let lee = Author::user("lee");
    let thread = ThreadId::generate();
    source
        .create(rt.check_agent(spec("original")).await?, &sam)
        .await?;
    let options = TaskOptions::new().inherit_context(true);
    let a = rt
        .start_task(
            stonetread::TaskRequest::for_message(
                &thread,
                "devops",
                &sam,
                Message::user("A").id("first"),
            )
            .options(options.clone()),
        )
        .await?;
    assert_eq!(a.wait().await?.result.as_deref(), Some("North"));
    let b = rt
        .start_task(
            stonetread::TaskRequest::for_message(
                &thread,
                "devops",
                &lee,
                Message::user("B").id("second"),
            )
            .options(options.clone()),
        )
        .await?;
    assert_eq!(b.wait().await?.result.as_deref(), Some("South"));
    // Publish in reverse. No model should infer the recipient from row order.
    b.publish_result(&lee).await?;
    a.publish_result(&sam).await?;
    source
        .update(rt.check_agent(spec("updated")).await?, "1", &sam)
        .await?;
    rt.shutdown().await;
    let rt = enabled().build().await?;
    let c = rt
        .start_task(
            stonetread::TaskRequest::for_message(
                &thread,
                "devops",
                &sam,
                Message::user("Combine").id("third"),
            )
            .options(options),
        )
        .await?;
    assert_eq!(c.wait().await?.result.as_deref(), Some("Summary"));
    assert_eq!(
        rt.run(RunRequest::new(&thread, "devops").message(Message::user("Again").author(&sam)))
            .await?
            .wait()
            .await?
            .text(),
        "Run"
    );
    for request in &model.requests()[2..] {
        assert!(request.instructions().contains("updated"));
        let sentences = request
            .messages()
            .iter()
            .map(stonetread::model::ChatMessage::text)
            .collect::<Vec<_>>();
        assert_eq!(
            &sentences[..4],
            [
                "[user:sam] A",
                "[user:lee] B",
                "(reply to [user:lee]) South",
                "(reply to [user:sam]) North"
            ]
        );
    }
    let public = rt.stored_messages(&thread).await?;
    assert_eq!(public[2].text(), "South");
    assert_eq!(public[3].text(), "North");
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn task_lead_policy_checks_definitions_published_after_startup() -> anyhow::Result<()> {
    let source = MemoryAgents::new();
    let registry = source.clone();
    let model = ScriptedProvider::new().then_text("Done");
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .catalog(catalog().build()?)
        .agent_source(source.clone())
        .task_lead_policy(move |_, key, by| {
            let registry = registry.clone();
            async move {
                let allowed = by == Author::user("sam") && registry.get(&key).await?.is_some();
                Ok(allowed.then(|| Collaboration::new().max_tasks(1)))
            }
        })
        .build()
        .await?;
    let thread = ThreadId::generate();
    let by = Author::user("sam");
    let submit = |id| {
        rt.start_task(stonetread::TaskRequest::new(
            &thread, "devops", &by, id, "Read",
        ))
    };
    assert!(submit("first").await.is_err());
    let row = source
        .create(rt.check_agent(spec("published")).await?, &by)
        .await?;
    let task = submit("first").await?;
    assert_eq!(task.wait().await?.result.as_deref(), Some("Done"));
    assert!(model.requests()[0].instructions().contains("published"));
    source.delete(&row.spec.key, &row.revision, &by).await?;
    assert!(submit("next").await.is_err());
    assert_eq!(rt.tasks(&thread).await?.len(), 1);
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn task_leads_require_one_resolver_and_a_unique_key() -> anyhow::Result<()> {
    let base = || {
        Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(ScriptedProvider::new())
            .task_lead("devops", Collaboration::new())
    };
    let with_source = || {
        base()
            .catalog(catalog().build().expect("catalog"))
            .agent_source(MemoryAgents::new())
    };
    for builder in [
        base(),
        with_source().agent(Agent::builder("devops").model("scripted").build()?),
        with_source().task_lead("devops", Collaboration::new()),
        with_source().task_lead("other", Collaboration::new().max_tasks(0)),
    ] {
        assert!(matches!(builder.build().await,Err(e) if e.code()==ErrorCode::InvalidArgument));
    }
    Ok(())
}

#[tokio::test]
async fn memory_lifecycle() -> anyhow::Result<()> {
    let store = MemoryStore::new();
    Box::pin(lifecycle(store.agents(), store.clone().agents())).await
}
#[tokio::test]
async fn mysql_lifecycle() -> anyhow::Result<()> {
    let Some(db) = TestDatabase::create("defs").await else {
        return Ok(());
    };
    let peer = MysqlStore::connect(&db.url()).await?;
    Box::pin(lifecycle(db.store().agents(), peer.agents())).await
}

#[derive(Clone)]
struct Remote {
    calls: Arc<AtomicUsize>,
    id: String,
    policy: ToolsetPolicy,
}
impl Toolset for Remote {
    fn name(&self) -> &'static str {
        "github"
    }
    fn account(&self) -> Option<&str> {
        Some(&self.id)
    }
    fn declared_policy(&self) -> Option<&ToolsetPolicy> {
        Some(&self.policy)
    }
    fn list_tools<'a>(
        &'a self,
        _: &'a RunStart,
    ) -> BoxFuture<'a, Result<ToolsetListing, ToolsetCallError>> {
        Box::pin(async {
            Ok(ToolsetListing::new(
                ["search", "delete"]
                    .map(|name| {
                        ToolsetTool::builder(name)
                            .input_schema(json!({"type":"object"}))
                            .build()
                    })
                    .to_vec(),
            ))
        })
    }
    fn call<'a>(
        &'a self,
        _: ToolsetCall,
        _: &'a ToolContext,
    ) -> BoxFuture<'a, Result<ToolsetOutput, ToolsetCallError>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(ToolsetOutput::new("done"))
        })
    }
}

#[test]
fn toolset_inventory_applies_the_approval_override_only_to_open_rules() -> anyhow::Result<()> {
    let registry = catalog()
        .toolset(Remote {
            calls: Arc::default(),
            id: "me".into(),
            policy: ToolsetPolicy::closed("blocked")
                .open(["search"])
                .approval(["write"], Approval::new().remember_by_name())
                .deny(["delete"], "blocked"),
        })
        .build()?;
    for (require, expected) in [
        (false, PermissionMode::Open),
        (true, PermissionMode::Approval),
    ] {
        let spec = AgentSpec::from_yaml(format!(
            "key: devops\nmodel: balanced\ninstructions: hello\ntoolsets: [{{use: github, approval: {require}}}]"
        ))?;
        let inventory = registry.prepare(&spec, None)?.0.build()?.permissions();
        let find = |name: &str| {
            inventory
                .iter()
                .find(|entry| entry.name == name)
                .expect("rule")
        };
        assert_eq!(find("github__search").mode, expected);
        assert!(find("github__search").remember.is_none());
        assert_eq!(find("github__delete").mode, PermissionMode::Deny);
        assert_eq!(find("github__*").mode, PermissionMode::Deny);
        assert_eq!(find("github__write").mode, PermissionMode::Approval);
        assert_eq!(
            find("github__write").remember.as_ref().expect("offer").key,
            "github__write"
        );
    }
    Ok(())
}

#[tokio::test]
async fn toolset_providers_preserve_identity_and_recheck_approval() -> anyhow::Result<()> {
    for change in ["none", "instructions", "account", "remove", "delete"] {
        let calls = Arc::new(AtomicUsize::new(0));
        let connects = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let n = connects.clone();
        let registry = catalog()
            .toolset_provider("github", move |req| {
                assert_eq!(req.requested_by(), Some(&Author::user("me")));
                let changed = n.fetch_add(1, Ordering::SeqCst) > 0 && change == "account";
                let set = Remote {
                    calls: c.clone(),
                    id: if changed { "other" } else { "me" }.into(),
                    policy: ToolsetPolicy::closed("no").open(["search"]),
                };
                async move { Ok(Some(set)) }
            })
            .build()?;
        assert_eq!(registry.inventory()["toolsets"][0]["connector"], true);
        let mut model = ScriptedProvider::new().then_call("github__search", json!({}));
        if change != "delete" {
            model = model.then_text("finished");
        }
        let agents = MemoryAgents::new();
        let rt = Runtime::builder()
            .store(MemoryStore::new())
            .catalog(registry)
            .agent_source(agents.clone())
            .model_provider(model.clone())
            .may_answer(|_, _, _| async { true })
            .build()
            .await?;
        let draft = AgentSpec::from_yaml(
            "key: devops\nmodel: balanced\ninstructions: hello\ntoolsets: [{use: github, tools: [search], approval: true}]",
        )?;
        let me = Author::user("me");
        let initial = agents.create(rt.check_agent(draft).await?, &me).await?;
        assert_eq!(connects.load(Ordering::SeqCst), 0);
        let t = ThreadId::from("approval");
        let run = rt
            .run(
                RunRequest::new(&t, "devops")
                    .message(Message::user("hi"))
                    .requested_by(me.clone()),
            )
            .await?
            .wait()
            .await?;
        let Outcome::Interrupted(asks) = run.outcome else {
            panic!("expected approval: {run:?}")
        };
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(model.requests()[0].tool_names(), ["github__search"]);
        if matches!(change, "instructions" | "remove") {
            let mut revised = spec("updated instructions");
            if change == "instructions" {
                revised.toolsets.clone_from(&initial.spec.toolsets);
            }
            agents
                .update(rt.check_agent(revised).await?, "1", &me)
                .await?;
        }
        if change == "delete" {
            agents.delete(&AgentKey::from("devops"), "1", &me).await?;
        }
        // Inspecting the original edition cannot reinstate a retired tool or agent.
        check_revision(&agents, &initial).await?;
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let result = rt
            .answer(
                &t,
                [Answer::approve(&asks[0].id)],
                &Author::user("approver"),
            )
            .await?
            .wait()
            .await?;
        if change == "delete" {
            assert!(
                matches!(result.outcome,Outcome::Failed(e) if e.code()==ErrorCode::AgentNotFound)
            );
        } else {
            assert_eq!(result.text(), "finished");
        }
        if change == "instructions" {
            assert!(
                model.requests()[1]
                    .instructions()
                    .contains("updated instructions")
            );
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            usize::from(matches!(change, "none" | "instructions"))
        );
        rt.shutdown().await;
    }
    Ok(())
}

#[tokio::test]
async fn reload_checks_the_whole_candidate_before_swapping() -> anyhow::Result<()> {
    let dir = std::env::temp_dir().join(format!("st-def-{}", ThreadId::generate()));
    fs::create_dir(&dir)?;
    let file = dir.join("dev.yaml");
    fs::write(
        &file,
        "key: devops\nmodel: balanced\ninstructions: {file: prompt.md}",
    )?;
    fs::write(dir.join("prompt.md"), "original")?;
    let source = AgentDir::open(&dir)?;
    let key = AgentKey::from("devops");
    let before = source
        .get(&key)
        .await
        .map_err(stonetread::Error::from)?
        .expect("agent");
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .catalog(catalog().build()?)
        .agent_source(source.clone())
        .model_provider(ScriptedProvider::new())
        .build()
        .await?;
    fs::write(dir.join("prompt.md"), "updated")?;
    fs::write(
        dir.join("bad.yml"),
        "key: fail\nmodel: unknown\ninstructions: test",
    )?;
    assert!(source.reload(&rt).await.is_err());
    assert_eq!(
        source.get(&key).await.map_err(stonetread::Error::from)?,
        Some(before.clone())
    );
    fs::remove_file(dir.join("bad.yml"))?;
    source.reload(&rt).await?;
    let after = source
        .get(&key)
        .await
        .map_err(stonetread::Error::from)?
        .expect("agent");
    assert_ne!(after.revision, before.revision);
    assert_eq!(after.spec.instructions, "updated");
    fs::write(
        &file,
        "key: devops\nmodel: balanced\ninstructions: {file: ../prompt.md}",
    )?;
    assert!(source.reload(&rt).await.is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.join("prompt.md"), dir.join("link.md"))?;
        fs::write(
            &file,
            "key: devops\nmodel: balanced\ninstructions: {file: link.md}",
        )?;
        assert!(source.reload(&rt).await.is_err());
    }
    fs::remove_file(&file)?;
    source.reload(&rt).await?;
    fs::write(
        &file,
        "key: devops\nmodel: balanced\ninstructions: replacement",
    )?;
    assert_eq!(
        source.reload(&rt).await.expect_err("retired").issues[0].code,
        "AGENT_ALREADY_EXISTS"
    );
    rt.shutdown().await;
    fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn invalid_provider_and_policy_do_not_call_model() -> anyhow::Result<()> {
    let model = ScriptedProvider::new();
    let agents = MemoryAgents::new();
    let registry = catalog()
        .toolset_provider("github", |_| async {
            Err::<Option<Remote>, _>(ResolveError::new(
                "toolset provider was invoked before policy",
            ))
        })
        .build()?;
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent_source(agents.clone())
        .catalog(registry)
        .agent_policy(|_, _| async { Err(ResolveError::new("denied")) })
        .build()
        .await?;
    let bad = AgentSpec::from_yaml(
        "key: a\nmodel: {provider: typo, name: other}\ninstructions: hello\ntools: [missing]",
    )?;
    let err = rt.check_agent(bad).await.expect_err("unknown provider");
    assert!(err.issues.iter().any(|i| i.code == "UNKNOWN_PROVIDER"));
    assert!(err.issues.iter().any(|i| i.code == "UNKNOWN_TOOL"));
    let s = AgentSpec::from_yaml(
        "key: devops\nmodel: balanced\ninstructions: hello\ntoolsets: [github]",
    )?;
    agents
        .create(rt.check_agent(s).await?, &Author::user("me"))
        .await?;
    let r = rt.run(RunRequest::new("t", "devops")).await?.wait().await?;
    assert!(matches!(r.outcome,Outcome::Failed(e) if e.message().contains("denied")));
    assert!(model.requests().is_empty());
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn missing_account_timeout_and_panic_are_scoped_to_one_run() -> anyhow::Result<()> {
    use std::time::Duration;
    let model = ScriptedProvider::new().then_text("healthy");
    let agents = MemoryAgents::new();
    let registry = catalog()
        .toolset_provider("github", |r| async move {
            match r.account() {
                Some("slow") => std::future::pending().await,
                Some("panic") => panic!("test failure"),
                _ => Ok(None::<Remote>),
            }
        })
        .build()?;
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent_source(agents.clone())
        .catalog(registry)
        .limits(stonetread::ExecutionLimits {
            hook_timeout: Some(Duration::from_millis(300)),
            ..stonetread::ExecutionLimits::default()
        })
        .build()
        .await?;
    for account in ["missing", "slow", "panic", "optional"] {
        let selector = if account == "optional" {
            "github".to_owned()
        } else {
            format!("{{use: github, account: {account}}}")
        };
        let s = AgentSpec::from_yaml(format!(
            "key: {account}\nmodel: balanced\ninstructions: hello\ntoolsets: [{selector}]"
        ))?;
        agents
            .create(rt.check_agent(s).await?, &Author::user("me"))
            .await?;
        let result = rt
            .run(RunRequest::new("t", account).message(Message::user("go")))
            .await?
            .wait()
            .await?;
        if account == "optional" {
            assert_eq!(result.text(), "healthy");
        } else {
            assert!(
                matches!(result.outcome,Outcome::Failed(e) if e.code()==ErrorCode::AgentSetupFailed)
            );
        }
    }
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}

#[test]
fn group_and_skill_references_preserve_scope_and_permissions() -> anyhow::Result<()> {
    use stonetread::testing::tool_context;
    let read = Tool::builder("read")
        .function(|_, _| async { Ok("visible") })
        .open();
    let save = Tool::builder("save")
        .function(|_, _| async { Ok("written") })
        .gate(|_, _| PermissionDecision::deny("closed"));
    let group = ToolGroup::new("docs", "files", vec![read.clone(), save]);
    let skill = Skill::builder("notes")
        .description("notes")
        .body("rules")
        .tool_refs(["read"])
        .build();
    let registry = catalog()
        .tool(read)
        .skill_only("read")
        .skill(skill)
        .tool_group(group)
        .build()?;
    let s = AgentSpec::from_yaml(
        "key: a\nmodel: balanced\ninstructions: hello\ntools: [{use: docs, approval: true}]\nskills: [notes]",
    )?;
    let uses = registry.check(&s)?;
    assert_eq!(
        uses.tools.into_iter().collect::<Vec<_>>(),
        ["docs__read", "docs__save", "read"]
    );
    let agent = registry.prepare(&s, None)?.0.build()?;
    let cx = tool_context("a").build();
    assert!(matches!(
        agent.tools()[0].check(&json!({}), &cx),
        PermissionDecision::Approval(_)
    ));
    assert_eq!(
        agent.tools()[1].check(&json!({}), &cx),
        PermissionDecision::deny("closed")
    );
    assert!(agent.is_skill_candidate("read", None));
    assert!(
        registry
            .check(&AgentSpec::from_yaml(
                "key: a\nmodel: balanced\ninstructions: hi\ntools: [read]"
            )?)
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn takeover_reauthorizes_the_original_model_before_any_call() -> anyhow::Result<()> {
    use std::time::Duration;
    use stonetread::{
        ClockOffset,
        definition::ModelRef,
        testing::{Pause, Reply},
    };
    let pause = Pause::new();
    let model = ScriptedProvider::new().then(Reply::text("held").pause_after(0, pause.clone()));
    let clock = ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    let agents = store.agents();
    let registry = catalog().model("replacement", "scripted", "new").build()?;
    let build = || {
        Runtime::builder()
            .clock(clock.clone())
            .manual_ticks()
            .store(store.clone())
            .catalog(registry.clone())
            .agent_source(agents.clone())
            .model_provider(model.clone())
    };
    let a = build().build().await?;
    let b = build()
        .agent_policy(|start, uses| async move {
            assert_eq!(start.restored_model(), Some("scripted:local"));
            if matches!(uses.model,Some(ModelRef::Named{name,..}) if name=="local") {
                return Err(ResolveError::new("revoked original model"));
            }
            Ok(())
        })
        .build()
        .await?;
    let editor = Author::user("editor");
    agents
        .create(a.check_agent(spec("original")).await?, &editor)
        .await?;
    let handle = a
        .run(RunRequest::new("t", "devops").message(Message::user("start")))
        .await?;
    tokio::time::timeout(Duration::from_secs(10), pause.entered()).await?;
    let mut next = spec("updated");
    next.model = ModelRef::Alias("replacement".into());
    agents
        .update(a.check_agent(next).await?, "1", &editor)
        .await?;
    a.test_control().tick_flush().await;
    a.test_control().kill().await;
    pause.release();
    clock.advance(Duration::from_secs(17));
    b.test_control().tick_sweep().await;
    let result = tokio::time::timeout(Duration::from_secs(10), handle.wait()).await??;
    assert!(
        matches!(result.outcome,Outcome::Failed(e) if e.message().contains("revoked original model"))
    );
    assert_eq!(model.requests().len(), 1);
    b.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn static_keys_conflicts_and_wrong_source_results_fail_closed() -> anyhow::Result<()> {
    struct WrongKey;
    impl AgentSource for WrongKey {
        fn get<'a>(&'a self, _: &'a AgentKey) -> AgentRead<'a> {
            Box::pin(async {
                Ok(Some(StoredAgent {
                    spec: spec("other"),
                    revision: "1".into(),
                }))
            })
        }
    }
    let model = ScriptedProvider::new();
    let new = || {
        Runtime::builder()
            .store(MemoryStore::new())
            .model_provider(model.clone())
    };
    let registry = catalog().build()?;
    let rt = new()
        .catalog(registry.clone())
        .agent_source(WrongKey)
        .build()
        .await?;
    let r = rt
        .run(RunRequest::threadless("unknown"))
        .await?
        .wait()
        .await?;
    assert!(matches!(r.outcome,Outcome::Failed(e) if e.code()==ErrorCode::AgentSetupFailed));
    rt.shutdown().await;
    let fixed = Agent::builder("devops").model("scripted").build()?;
    let agents = MemoryAgents::new();
    let app = new()
        .agent(fixed.clone())
        .agent_source(agents.clone())
        .catalog(registry.clone())
        .build()
        .await?;
    assert_eq!(
        app.check_agent(spec("conflict"))
            .await
            .expect_err("reserved")
            .issues[0]
            .code,
        "DUPLICATE_AGENT"
    );
    app.shutdown().await;
    let editor = new()
        .catalog(registry.clone())
        .agent_source(agents.clone())
        .build()
        .await?;
    agents
        .create(
            editor.check_agent(spec("published")).await?,
            &Author::user("editor"),
        )
        .await?;
    editor.shutdown().await;
    assert!(
        new()
            .agent(fixed)
            .catalog(registry)
            .agent_source(agents.clone())
            .build()
            .await
            .is_err()
    );
    assert!(
        new()
            .agent_source(agents.clone())
            .agent_source(agents)
            .build()
            .await
            .is_err()
    );
    assert!(model.requests().is_empty());
    Ok(())
}

#[tokio::test]
async fn a_dynamic_subagent_must_exist_and_supply_a_description() -> anyhow::Result<()> {
    let agents = MemoryAgents::new();
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(ScriptedProvider::new())
        .catalog(catalog().build()?)
        .agent_source(agents.clone())
        .build()
        .await?;
    let parent = AgentSpec::from_yaml(
        "key: lead\nmodel: balanced\ninstructions: plan\nsubagents: [{key: devops, timeout: 10m}]",
    )?;
    let missing = rt.check_agent(parent.clone()).await.expect_err("missing");
    assert_eq!(missing.issues[0].path, "subagents[0].key");
    let editor = Author::user("editor");
    let mut child = spec("work");
    agents
        .create(rt.check_agent(child.clone()).await?, &editor)
        .await?;
    assert_eq!(
        rt.check_agent(parent.clone())
            .await
            .expect_err("no description")
            .issues[0]
            .code,
        "MISSING_DESCRIPTION"
    );
    child.description = Some("handle operations".to_owned());
    agents
        .update(rt.check_agent(child).await?, "1", &editor)
        .await?;
    let checked = rt.check_agent(parent).await?;
    assert!(
        checked
            .resources()
            .subagents
            .contains(&AgentKey::from("devops"))
    );
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn actual_account_is_authorized_before_listing_or_model_execution() -> anyhow::Result<()> {
    let model = ScriptedProvider::new();
    let source = MemoryAgents::new();
    let remote = Remote {
        calls: Arc::default(),
        id: "private".into(),
        policy: ToolsetPolicy::ask(),
    };
    let registry = catalog()
        .toolset_provider("github", move |_| {
            let set = remote.clone();
            async move { Ok(Some(set)) }
        })
        .build()?;
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent_source(source.clone())
        .catalog(registry)
        .agent_policy(|_, uses| async move {
            if uses
                .connections
                .get("github")
                .is_some_and(|id| id == "private")
            {
                return Err(ResolveError::new("wrong account"));
            }
            Ok(())
        })
        .build()
        .await?;
    let yaml = "key: devops\nmodel: balanced\ninstructions: hello\ntoolsets: [{use: github, approval: true}]";
    for key in ["account", "tools"] {
        assert!(
            AgentSpec::from_yaml(yaml.replace("approval: true", &format!("{key}: null"))).is_err()
        );
    }
    let checked = rt.check_agent(AgentSpec::from_yaml(yaml)?).await?;
    assert!(checked.resources().approval_required.contains("github__*"));
    source.create(checked, &Author::user("me")).await?;
    let result = rt
        .run(RunRequest::threadless("devops"))
        .await?
        .wait()
        .await?;
    assert!(matches!(result.outcome,Outcome::Failed(e) if e.message().contains("wrong account")));
    assert!(model.requests().is_empty());
    rt.shutdown().await;
    Ok(())
}
