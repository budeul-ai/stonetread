//! Direct candidate resolution and exact, active version reads.
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use stonetread::{
    Outcome, ResolveError, RunStart, RunStatus, SubagentContext,
    definition::{
        AgentRead, AgentSource, AgentStore, CandidateRef, MemoryAgents, RunDefinition,
        RunDefinitionRead, StoredAgent,
    },
};
use stonetread::{
    Store,
    prelude::*,
    testing::{Pause, Reply, ScriptedProvider, run_start},
};
use stonetread_store::testing::TestDatabase;

fn row(key: &str, children: serde_json::Value) -> StoredAgent {
    let mut value = json!({"key": key, "model": "local", "instructions": "chair"});
    value["subagents"] = children;
    let mut spec = AgentSpec::from_value(value).expect("fixture");
    spec.description = Some(format!("{key} 🦀"));
    StoredAgent {
        spec,
        revision: "1".into(),
    }
}

async fn check_store(store: impl AgentStore + Clone) -> anyhow::Result<()> {
    let author = Author::user("publisher");
    let model = ScriptedProvider::new().then_text("first");
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .catalog(
            AgentCatalog::builder()
                .model("local", "scripted", "desk")
                .build()?,
        )
        .agent_source(store.clone())
        .build()
        .await?;
    let lead = row(
        "desk",
        json!([{"key":"guide"},{"key":"Guide","description":"group tours"}]),
    );
    let guide = row("guide", json!([]));
    let mut group = row("Guide", json!([]));
    group.spec.description = None;
    for record in [&guide, &group, &lead] {
        store
            .create(rt.validator()?.check(record.spec.clone()).await?, &author)
            .await?;
    }
    let start = run_start("desk", &"room".into());
    let selected = store
        .get_for_run(&start)
        .await
        .map_err(stonetread::Error::from)?
        .expect("desk");
    assert_eq!(selected.agent, lead);
    let mut refs = selected.candidates.expect("batch");
    refs.sort_by(|a, b| a.key.cmp(&b.key));
    assert_eq!(
        refs,
        [
            candidate("Guide", None),
            candidate("guide", Some("guide 🦀"))
        ]
    );
    let request = || RunRequest::threadless("desk").message(Message::user("hello"));
    assert_eq!(rt.run(request()).await?.wait().await?.text(), "first");

    let key = guide.spec.key.clone();
    let mut updated = guide.spec.clone();
    updated.instructions = "new".into();
    let second = store
        .update(rt.validator()?.check(updated).await?, "1", &author)
        .await?;
    let pins = [
        (key.clone(), "2".into()),
        ("Guide".into(), "1".into()),
        (key.clone(), "1".into()),
        (key.clone(), "9".into()),
        ("missing".into(), "1".into()),
        (key.clone(), "2".into()),
    ];
    assert_eq!(
        store.active_revisions(&[]).await?,
        [] as [Option<StoredAgent>; 0]
    );
    assert_eq!(
        store.active_revisions(&pins).await?,
        [
            Some(second.clone()),
            Some(group.clone()),
            Some(guide),
            None,
            None,
            Some(second)
        ]
    );
    for invalid in ["", "1.0", "01", "0", "18446744073709551616"] {
        assert!(
            store
                .active_revisions(&[(key.clone(), invalid.into())])
                .await
                .is_err()
        );
    }
    store.delete(&key, "2", &author).await?;
    assert_eq!(
        store.active_revisions(&pins).await?,
        [None, Some(group), None, None, None, None]
    );
    assert!(matches!(
        rt.run(request()).await?.wait().await?.outcome,
        Outcome::Failed(_)
    ));
    assert_eq!(model.requests().len(), 1);
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn memory_candidates() -> anyhow::Result<()> {
    Box::pin(check_store(MemoryAgents::new())).await
}

#[tokio::test]
async fn mysql_candidates() -> anyhow::Result<()> {
    let Some(db) = TestDatabase::create("candidate").await else {
        return Ok(());
    };
    Box::pin(check_store(db.store().agents())).await
}

fn candidate(key: &str, text: Option<&str>) -> CandidateRef {
    CandidateRef {
        key: key.into(),
        revision: "1".into(),
        description: text.map(str::to_owned),
    }
}

#[derive(Default)]
struct Source(AtomicUsize, tokio::sync::Notify);
impl AgentSource for Source {
    fn get<'a>(&'a self, key: &'a AgentKey) -> AgentRead<'a> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move { Ok((key != "fixed").then(|| row(key.as_str(), json!([])))) })
    }
    fn get_for_run<'a>(&'a self, start: &'a RunStart) -> RunDefinitionRead<'a> {
        Box::pin(async move {
            let mut refs = vec![
                candidate("b", Some("secondary")),
                candidate("a", Some("primary")),
            ];
            let key = start.agent().as_str();
            match key {
                "missing" => refs.truncate(1),
                "extra" => refs.push(candidate("fixed", None)),
                "duplicate" => refs[0] = refs[1].clone(),
                "other" => refs[0].key = "c".into(),
                "revision" => refs[0].revision.clear(),
                "description" => refs[0].description = None,
                "bad" => return Err(ResolveError::new("denied")),
                "timeout" => {
                    self.1.notify_one();
                    return std::future::pending().await;
                }
                "panic" => panic!("broken source"),
                _ => {}
            }
            let agent = row(
                key,
                json!([{"key":"a","description":"override","timeout":"3m","context":"conversation"},{"key":"fixed","description":"fixed"},{"key":"b"}]),
            );
            Ok(Some(RunDefinition {
                agent,
                candidates: (key != "individual").then_some(refs),
            }))
        })
    }
}

#[tokio::test]
async fn only_an_absent_batch_falls_back_to_get() -> anyhow::Result<()> {
    let source = Arc::new(Source::default());
    let model = ScriptedProvider::new().then_text("one").then_text("two");
    let store = MemoryStore::new();
    let rt = Runtime::builder()
        .store(store.clone())
        .model_provider(model.clone())
        .catalog(
            AgentCatalog::builder()
                .model("local", "scripted", "desk")
                .build()?,
        )
        .agent(Agent::builder("fixed").model("scripted:desk").build()?)
        .agent_source(source.clone())
        .limits(stonetread::ExecutionLimits {
            hook_timeout: Some(Duration::from_millis(200)),
            ..stonetread::ExecutionLimits::default()
        })
        .build()
        .await?;
    let run = async |key: &'static str| -> anyhow::Result<RunResult> {
        Ok(rt
            .run(RunRequest::threadless(key).message(Message::user("list")))
            .await?
            .wait()
            .await?)
    };
    assert_eq!(source.0.load(Ordering::SeqCst), 1); // static key collision check
    for name in [
        "missing",
        "extra",
        "duplicate",
        "other",
        "revision",
        "description",
        "bad",
        "timeout",
        "panic",
    ] {
        assert!(
            matches!(run(name).await?.outcome, Outcome::Failed(_)),
            "{name}"
        );
    }
    assert!(model.requests().is_empty());
    let batch = rt
        .run(RunRequest::threadless("batch").message(Message::user("list")))
        .await?;
    assert_eq!(batch.wait().await?.text(), "one");
    let snapshot = store
        .run(&batch.run_ref())
        .await?
        .expect("stored")
        .agent_snapshot
        .expect("prepared");
    let children = &snapshot.subagents;
    assert_eq!(
        children
            .iter()
            .map(|s| (s.key.as_str(), s.description.as_str()))
            .collect::<Vec<_>>(),
        [("a", "override"), ("fixed", "fixed"), ("b", "secondary")]
    );
    assert_eq!(children[0].timeout(), Duration::from_secs(180));
    assert_eq!(children[0].context, SubagentContext::Conversation);
    assert_eq!(source.0.load(Ordering::SeqCst), 1);
    assert_eq!(run("individual").await?.text(), "two");
    assert_eq!(source.0.load(Ordering::SeqCst), 3);
    // Publication and administrative reads still use get.
    rt.validator()?
        .check(row("draft", json!([{"key":"a"}])).spec)
        .await?;
    rt.lookup_agent(&"a".into()).await?;
    assert_eq!(source.0.load(Ordering::SeqCst), 5);
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn cancelled_lookup_does_not_retry_individual_candidates() -> anyhow::Result<()> {
    let source = Arc::new(Source::default());
    let model = ScriptedProvider::new();
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .agent_source(source.clone())
        .model_provider(model.clone())
        .build()
        .await?;
    let handle = rt
        .run(RunRequest::new("t", "timeout").message(Message::user("start")))
        .await?;
    tokio::time::timeout(Duration::from_secs(10), source.1.notified()).await?;
    handle.cancel().await?;
    let result = tokio::time::timeout(Duration::from_secs(10), handle.wait()).await??;
    assert!(matches!(result.outcome, Outcome::Cancelled));
    assert_eq!(source.0.load(Ordering::SeqCst), 0);
    assert!(model.requests().is_empty());
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn selected_child_is_resolved_again_after_the_roster_read() -> anyhow::Result<()> {
    let roles = MemoryAgents::new();
    let pause = Pause::new();
    let model = ScriptedProvider::new().then(
        Reply::call("delegate_task", json!({"agent":"child","task":"read"}))
            .pause_after(0, pause.clone()),
    );
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .catalog(
            AgentCatalog::builder()
                .model("local", "scripted", "desk")
                .build()?,
        )
        .agent_source(roles.clone())
        .model_provider(model.clone())
        .build()
        .await?;
    let by = Author::user("publisher");
    for role in [
        row("child", json!([])),
        row("lead", json!([{"key":"child"}])),
    ] {
        roles
            .create(rt.validator()?.check(role.spec).await?, &by)
            .await?;
    }
    let thread = ThreadId::generate();
    let handle = rt
        .run(RunRequest::new(&thread, "lead").message(Message::user("help")))
        .await?;
    tokio::time::timeout(Duration::from_secs(10), pause.entered()).await?;
    roles.delete(&"child".into(), "1", &by).await?;
    pause.release();
    // Both child and returning parent must resolve the now-retired reference.
    let done = handle.wait().await?;
    assert!(matches!(done.outcome, Outcome::Failed(_)));
    let children = rt.subagent_runs(&thread).await?;
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].status, Some(RunStatus::Failed));
    assert_eq!(model.requests().len(), 1);
    rt.shutdown().await;
    Ok(())
}
