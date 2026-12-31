//! Stopping a task closes it before a running tool has finished cancellation.
#![allow(clippy::unwrap_used)]

mod support;

use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use stonetread::TaskStatus;
use stonetread::prelude::*;
use stonetread::testing::{Reply, ScriptedProvider};
use stonetread::{ClockOffset, Store, Usage};
use stonetread_store::testing::TestDatabase;
use tokio::sync::Notify;

#[derive(Clone, Default)]
struct Hold {
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

impl Hold {
    fn tool(&self) -> Tool {
        let hold = self.clone();
        Tool::builder("hold")
            .description("Stop during this tool call.")
            .input_schema(json!({"type":"object"}))
            .function(move |cx, _args| {
                let hold = hold.clone();
                async move {
                    hold.entered.notify_one();
                    cx.cancelled().await;
                    hold.release.notified().await;
                    Err::<String, _>(stonetread::ToolError::stopped(""))
                }
            })
    }
}

fn worker() -> Reply {
    Reply::call("hold", json!({})).usage(Usage::new(70, 30))
}

fn script() -> ScriptedProvider {
    ScriptedProvider::new()
        .script(
            "lead",
            [
                Reply::call(
                    "spawn_agent",
                    json!({"agent":"worker","task":"Collect facts."}),
                )
                .usage(Usage::new(5, 3)),
                Reply::call(
                    "wait_agent",
                    json!({"tasks":[],"mode":"all","timeout_ms":90_000}),
                )
                .usage(Usage::new(5, 3)),
                Reply::text("This call would exceed the budget."),
            ],
        )
        .script("worker", [worker()])
}

async fn stopped_child(store: Arc<dyn Store>, clock: &ClockOffset, expire: bool) {
    let hold = Hold::default();
    let model = script();
    let rt = Runtime::builder()
        .store(store)
        .clock(clock.clone())
        .worker(crate::support::test_worker())
        .limits(stonetread::ExecutionLimits {
            operation_max_tokens: Some(110),
            ..stonetread::ExecutionLimits::default()
        })
        .model_provider(model.clone())
        .agent(
            Agent::builder("lead")
                .model("scripted:lead")
                .collaboration(Collaboration::new())
                .subagent(
                    Subagent::new("worker")
                        .description("Collect facts.")
                        .timeout(Duration::from_secs(5)),
                )
                .build()
                .unwrap(),
        )
        .agent(
            Agent::builder("worker")
                .model("scripted:worker")
                .tool(hold.tool())
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let thread = ThreadId::generate();
    let owner = Author::user("owner");
    let root = rt
        .start_task(stonetread::TaskRequest::new(
            &thread,
            "lead",
            &owner,
            "one",
            "Research.",
        ))
        .await
        .unwrap();
    hold.entered.notified().await;
    support::wait_until("the lead to wait", || async {
        root.snapshot().await.unwrap().status == TaskStatus::Waiting
    })
    .await;
    let child = rt
        .tasks(&thread)
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.agent == "worker")
        .unwrap();
    let task = rt.task_handle(&thread, &child.id).await.unwrap();
    let expected = if expire {
        clock.advance(Duration::from_secs(6));
        rt.test_control().tick_sweep().await;
        TaskStatus::Expired
    } else {
        task.cancel().await.unwrap();
        TaskStatus::Cancelled
    };
    assert_eq!(task.wait().await.unwrap().status, expected);
    hold.release.notify_one();
    let done = root.wait().await.unwrap();
    support::wait_until("the final usage", || async {
        !rt.thread_usage(&thread, &owner).await.unwrap().active
    })
    .await;
    let view = task.snapshot().await.unwrap();
    let usage = task.usage(&owner).await.unwrap().usage;
    assert_eq!(usage, Usage::new(70, 30));
    assert_eq!(
        (
            model.requests_for("lead").len(),
            view.input_tokens,
            view.output_tokens
        ),
        (2, usage.input_tokens, usage.output_tokens)
    );
    assert_eq!(done.status, TaskStatus::Failed, "{done:?}");
    assert!(done.error.unwrap().contains("team token"));
    rt.shutdown().await;
}

#[tokio::test]
async fn stopped_child_counts_before_resuming_in_memory() {
    for expire in [false, true] {
        let clock = ClockOffset::new();
        let store = Arc::new(MemoryStore::with_clock(clock.clone()));
        tokio::time::timeout(
            Duration::from_secs(30),
            Box::pin(stopped_child(store, &clock, expire)),
        )
        .await
        .unwrap();
    }
}

#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
#[tokio::test]
async fn stopped_child_counts_before_resuming_in_mysql() {
    for expire in [false, true] {
        let clock = ClockOffset::new();
        let Some(db) = TestDatabase::create_with_clock("st_stop_usage", clock.clone()).await else {
            return;
        };
        tokio::time::timeout(
            Duration::from_secs(60),
            Box::pin(stopped_child(Arc::new(db.store()), &clock, expire)),
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn cancelling_the_root_notifies_its_watcher_when_usage_arrives() {
    let hold = Hold::default();
    let model = ScriptedProvider::new().script("lead", [worker()]);
    let rt = support::builder(&MemoryStore::new(), &model)
        .agent(
            Agent::builder("lead")
                .model("scripted:lead")
                .collaboration(Collaboration::new())
                .tool(hold.tool())
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let thread = ThreadId::generate();
    let owner = Author::user("owner");
    let root = rt
        .start_task(stonetread::TaskRequest::new(
            &thread,
            "lead",
            &owner,
            "one",
            "Research.",
        ))
        .await
        .unwrap();
    support::within("tool entry", hold.entered.notified()).await;
    root.cancel().await.unwrap();
    let mut watch = rt.watch_tasks(&thread, &owner).await.unwrap();
    let initial = watch.next().await.unwrap().unwrap();
    assert_eq!(initial[0].status, TaskStatus::Cancelled);
    assert_eq!(initial[0].input_tokens, 0);
    hold.release.notify_one();
    let updated = support::within("the final totals", watch.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated[0].status, TaskStatus::Cancelled);
    assert_eq!(
        (updated[0].input_tokens, updated[0].output_tokens),
        (70, 30)
    );
    rt.shutdown().await;
    model.assert_done();
}

#[tokio::test]
async fn a_failure_already_settled_is_not_charged_twice() {
    let model = ScriptedProvider::new().script(
        "lead",
        [Reply::call("list_agents", json!({})).usage(Usage::new(70, 30))],
    );
    let store = MemoryStore::new();
    let rt = support::builder(&store, &model)
        .agent(
            Agent::builder("lead")
                .model("scripted:lead")
                .collaboration(Collaboration::new().max_steps(1))
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let thread = ThreadId::generate();
    let owner = Author::user("owner");
    let root = rt
        .start_task(stonetread::TaskRequest::new(
            &thread,
            "lead",
            &owner,
            "one",
            "Research.",
        ))
        .await
        .unwrap();
    assert_eq!(
        support::within("budget failure", root.wait())
            .await
            .unwrap()
            .status,
        TaskStatus::Failed
    );
    support::wait_until("the final usage", || async {
        !rt.thread_usage(&thread, &owner).await.unwrap().active
    })
    .await;
    let view = root.snapshot().await.unwrap();
    assert_eq!((view.input_tokens, view.output_tokens), (70, 30));

    // Older workers saved the settled failure before clearing its stop.
    // Recreate that committed revision, then recover it on the next sweep.
    let teams = store.team_store().unwrap();
    let mut row = teams.team(root.id()).await.unwrap().unwrap();
    assert!(!row.active);
    row.active = true;
    row.state["stops"] = json!([root.id()]);
    assert!(teams.save_team(row, vec![], &|_| vec![]).await.unwrap());
    rt.test_control().tick_sweep().await;
    support::wait_until("the recovered stop to drain", || async {
        !teams.team(root.id()).await.unwrap().unwrap().active
    })
    .await;
    let recovered = root.snapshot().await.unwrap();
    assert_eq!(recovered, view);
    rt.shutdown().await;
    model.assert_done();
}
