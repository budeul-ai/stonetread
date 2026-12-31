//! Public execution reports across one delegated request and a multi-turn team.
#![allow(clippy::unwrap_used)]

mod support;

use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use stonetread::{CacheWrites, Store, Usage};
use stonetread::{Outcome, RunKind, RunStatus, TaskStatus};
use stonetread_store::testing::TestDatabase;

fn tokens(n: u64) -> Usage {
    Usage::new(10 * n, 5 * n)
        .cached_tokens(3 * n)
        .cache_writes(CacheWrites::default().with(Some(1800), n).with(None, n))
        .reasoning_tokens(n)
}

fn wait(n: u64) -> Reply {
    Reply::call(
        "wait_agent",
        json!({"tasks":[],"mode":"all","timeout_ms":90_000}),
    )
    .usage(tokens(n))
}

fn provider(pause: &Pause) -> ScriptedProvider {
    let args = json!({"agent":"worker","task":"sensitive assignment"});
    ScriptedProvider::new()
        .script(
            "lead",
            [
                Reply::call("delegate_task", args.clone()).usage(tokens(1)),
                Reply::text("sensitive answer").usage(tokens(3)),
                Reply::call("spawn_agent", args).usage(tokens(4)),
                wait(5),
            ],
        )
        .script(
            "worker",
            [
                Reply::text("sensitive synchronous output").usage(tokens(2)),
                Reply::text("sensitive asynchronous output")
                    .usage(tokens(6))
                    .pause_after(0, pause.clone()),
                Reply::text("sensitive followup output").usage(tokens(10)),
            ],
        )
        .script("other", [Reply::text("private").usage(tokens(70))])
}

async fn build(store: Arc<dyn Store>, model: &ScriptedProvider) -> Runtime {
    let agent = |key: &str| Agent::builder(key).model(format!("scripted:{key}"));
    Runtime::builder()
        .store(store)
        .model_provider(model.clone())
        .worker(crate::support::test_worker())
        .agent(
            agent("lead")
                .subagent(Subagent::new("worker").description("Collect facts."))
                .collaboration(Collaboration::new())
                .build()
                .unwrap(),
        )
        .agent(agent("worker").build().unwrap())
        .agent(
            agent("other")
                .collaboration(Collaboration::new())
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap()
}

async fn check(store: Arc<dyn Store>) {
    let pause = Pause::new();
    let model = provider(&pause);
    let rt = build(store, &model).await;
    let thread = ThreadId::generate();
    let owner = Author::user("sam");
    let handle = rt
        .run(
            RunRequest::new(&thread, "lead")
                .message(Message::user("sensitive request").author(owner.clone())),
        )
        .await
        .unwrap();
    assert_eq!(handle.wait().await.unwrap().outcome, Outcome::Succeeded);
    let direct = rt.thread_usage(&thread, &owner).await.unwrap();
    assert!(!direct.active);
    assert_eq!(direct.usage, tokens(6));
    let parent = handle.progress(&owner).await.unwrap();
    assert_eq!(parent.origin, handle.run_ref());
    assert_ne!(parent.current.run_id, handle.run_id);
    assert_eq!(parent.usage, tokens(4)); // the two parent runs only
    assert_eq!(direct.runs.len(), 3);
    assert_eq!(direct.runs[1].kind, RunKind::Subagent);
    assert_eq!(direct.runs[1].parent_run_id.as_ref(), Some(&handle.run_id));
    assert_eq!(direct.runs[1].usage, Some(tokens(2)));

    let root = rt
        .start_task(stonetread::TaskRequest::new(
            &thread,
            "lead",
            &owner,
            "r-1",
            "sensitive team",
        ))
        .await
        .unwrap();
    pause.entered().await;
    support::wait_until("the root task to yield", || async {
        root.snapshot().await.unwrap().status == TaskStatus::Waiting
    })
    .await;
    let pending = rt.thread_usage(&thread, &owner).await.unwrap();
    assert!(pending.active);
    assert_eq!(pending.usage, tokens(15));
    assert_eq!(pending.tasks.len(), 2);
    let instance = &pending.tasks[1].instance_id;
    let running = pending
        .runs
        .iter()
        .find(|r| r.status == RunStatus::Running)
        .unwrap();
    assert_eq!(running.kind, RunKind::Team);
    assert_eq!(running.usage, None);
    assert_eq!(running.task_id.as_deref(), Some(instance.as_str()));

    model.queue_for(
        "lead",
        Reply::call(
            "followup_task",
            json!({"instance_id":instance,"task":"sensitive followup"}),
        )
        .usage(tokens(8)),
    );
    model.queue_for("lead", wait(9));
    model.queue_for("lead", Reply::text("sensitive final").usage(tokens(11)));
    pause.release();
    assert_eq!(root.wait().await.unwrap().status, TaskStatus::Completed);
    let other = Author::user("another");
    let separate = rt
        .start_task(stonetread::TaskRequest::new(
            &thread, "other", &other, "r-2", "private",
        ))
        .await
        .unwrap();
    separate.wait().await.unwrap();
    assert!(separate.usage(&owner).await.is_err());
    assert_eq!(
        rt.thread_usage(&thread, &other).await.unwrap().usage,
        tokens(70)
    );
    let report = rt.thread_usage(&thread, &owner).await.unwrap();
    assert!(!report.active);
    assert_eq!(report.usage, tokens(59));
    assert_eq!(report.runs.len(), 8);
    assert_eq!(report.tasks.len(), 3);
    let tree = root.usage(&owner).await.unwrap();
    assert_eq!(tree.status, TaskStatus::Completed);
    assert_eq!(tree.usage, tokens(37));
    assert_eq!(tree.subtree_usage, tokens(53));
    assert_eq!(tree.run_ids.len(), 3);
    let children = &report.tasks[1..];
    assert_eq!(children[0].instance_id, children[1].instance_id);
    assert_ne!(children[0].task_id, children[1].task_id);
    assert_eq!(children[0].usage, tokens(6));
    assert_eq!(children[1].usage, tokens(10));
    let output = serde_json::to_string(&report).unwrap();
    assert!(!output.contains("sensitive"));
    assert!(!output.contains(separate.id()));
    rt.shutdown().await;
    assert_eq!(rt.thread_usage(&thread, &owner).await.unwrap(), report);
    model.assert_done();
}

#[tokio::test]
async fn thread_and_task_usage_in_memory() {
    tokio::time::timeout(
        Duration::from_secs(30),
        Box::pin(check(Arc::new(MemoryStore::new()))),
    )
    .await
    .unwrap();
}

#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
#[tokio::test]
async fn thread_and_task_usage_in_mysql() {
    let Some(database) = TestDatabase::create("st_usage").await else {
        return;
    };
    tokio::time::timeout(
        Duration::from_secs(60),
        Box::pin(check(Arc::new(database.store()))),
    )
    .await
    .unwrap();
}
