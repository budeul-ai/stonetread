//! The host can restrict a listing to the exact task that requested it.
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use stonetread::{Store, Toolset, ToolsetCall, ToolsetCallError, ToolsetListing, ToolsetOutput};
use stonetread_store::testing::TestDatabase;

#[derive(Clone, Default)]
struct Inventory(Arc<Mutex<Vec<RunStart>>>);

impl Toolset for Inventory {
    fn name(&self) -> &'static str {
        "collection"
    }

    fn list_tools<'a>(
        &'a self,
        start: &'a RunStart,
    ) -> BoxFuture<'a, Result<ToolsetListing, ToolsetCallError>> {
        self.0.lock().unwrap().push(start.clone());
        Box::pin(async { Ok(ToolsetListing::new([])) })
    }

    fn call<'a>(
        &'a self,
        _: ToolsetCall,
        _: &'a ToolContext,
    ) -> BoxFuture<'a, Result<ToolsetOutput, ToolsetCallError>> {
        Box::pin(async { Err(ToolsetCallError::NotSent("empty listing".into())) })
    }
}

async fn team_links(store: impl Store + 'static) {
    let calls = Inventory::default();
    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "desk",
            [
                Reply::text("Public."),
                Reply::text("Independent."),
                Reply::call(
                    "spawn_agent",
                    json!({"agent":"catalog","task":"Look up the book."}),
                ),
                Reply::call(
                    "wait_agent",
                    json!({"tasks":[],"mode":"all","timeout_ms":30_000}),
                ),
                Reply::text("Collected."),
            ],
        )
        .script(
            "catalog",
            [Reply::text("Available.").pause_after(0, pause.clone())],
        );
    let rt = Runtime::builder()
        .store(store)
        .flush_interval(Duration::from_millis(2))
        .model_provider(model.clone())
        .agent(
            Agent::builder("desk")
                .model("scripted:desk")
                .subagent(Subagent::new("catalog").description("Check the catalog."))
                .toolset(calls.clone())
                .collaboration(Collaboration::new())
                .build()
                .unwrap(),
        )
        .agent(
            Agent::builder("catalog")
                .model("scripted:catalog")
                .toolset(calls.clone())
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let by = Author::user("visitor");
    let thread = ThreadId::from("room");
    for request in [
        RunRequest::new(&thread, "desk"),
        RunRequest::threadless("desk"),
    ] {
        let task = rt
            .run(request.message(Message::user("Hello").author(&by)))
            .await
            .unwrap();
        assert_eq!(task.wait().await.unwrap().outcome, Outcome::Succeeded);
    }
    let root = rt
        .start_task(&thread, "desk", &by, "visit", "Find a book.")
        .await
        .unwrap();
    pause.entered().await;
    while root.snapshot().await.unwrap().status != TaskStatus::Waiting {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    pause.release();
    assert_eq!(root.wait().await.unwrap().status, TaskStatus::Completed);
    let tasks = rt.tasks(&thread).await.unwrap();
    let starts = calls.0.lock().unwrap().clone();
    assert_eq!(starts.len(), 5);
    assert!(starts[0].team().is_none() && starts[0].conversation_id() == Some(&thread));
    assert!(starts[1].team().is_none() && starts[1].standalone_root().is_some());
    for start in &starts[2..] {
        let link = start.team().unwrap();
        let task = tasks.iter().find(|task| task.id == link.task).unwrap();
        assert_eq!(start.requested_by(), Some(&by));
        assert_eq!(link.thread, thread);
        assert_eq!(link.root, root.id());
        assert_eq!(link.instance, task.instance_id);
        assert_eq!(start.agent().as_str(), task.agent);
        assert_eq!(start.standalone_root().unwrap().as_str(), link.instance);
        assert!(start.conversation_id().is_none());
        assert!(start.subagent_parent().is_none());
    }
    assert_ne!(starts[2].team(), starts[3].team());
    assert_eq!(starts[2].team(), starts[4].team());
    rt.shutdown().await;
    model.assert_done();
}

#[tokio::test]
async fn task_listings_distinguish_the_lead_and_children() {
    tokio::time::timeout(Duration::from_secs(30), team_links(MemoryStore::new()))
        .await
        .unwrap();
}

#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
#[tokio::test]
async fn task_listings_distinguish_the_lead_and_children_mysql() {
    let Some(db) = TestDatabase::create("st_team_start").await else {
        return;
    };
    tokio::time::timeout(Duration::from_secs(60), team_links(db.store()))
        .await
        .unwrap();
}
