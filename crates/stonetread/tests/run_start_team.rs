//! The host can restrict a listing to the exact task that requested it.
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use stonetread::model::{ModelError, ModelRequest, ModelStream, ModelToolContext};
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use stonetread::{ClockOffset, ModelProvider, TeamLink};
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

#[derive(Clone)]
struct Recorder {
    script: ScriptedProvider,
    links: Arc<Mutex<Vec<Option<TeamLink>>>>,
}

impl ModelProvider for Recorder {
    fn name(&self) -> &str {
        self.script.name()
    }

    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        self.script.stream(request)
    }

    fn stream_with_tools(
        &self,
        request: ModelRequest,
        context: ModelToolContext,
    ) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        self.links.lock().unwrap().push(context.team().cloned());
        self.script.stream_with_tools(request, context)
    }
}

fn inventory_script(pause: Pause) -> ScriptedProvider {
    ScriptedProvider::new()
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
        .script("catalog", [Reply::text("Available.").pause_after(0, pause)])
}

async fn team_links(store: impl Store + 'static) {
    let calls = Inventory::default();
    let links = Arc::default();
    let pause = Pause::new();
    let model = inventory_script(pause.clone());
    let rt = Runtime::builder()
        .store(store)
        .flush_interval(Duration::from_millis(2))
        .model_provider(Recorder {
            script: model.clone(),
            links: Arc::clone(&links),
        })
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
    let observed = links.lock().unwrap().clone();
    assert_eq!(observed.len(), 6);
    assert_eq!(&observed[..2], &[None, None]);
    // A model may call the provider more than once in the same run.
    for (start, expected) in [(&starts[2], 3), (&starts[3], 1)] {
        assert_eq!(
            observed
                .iter()
                .filter(|item| item.as_ref() == start.team())
                .count(),
            expected
        );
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

#[tokio::test]
async fn taking_over_the_same_task_preserves_the_provider_link() {
    let paused = Pause::new();
    let model = Recorder {
        script: ScriptedProvider::new()
            .then(Reply::text("discarded").pause_after(0, paused.clone()))
            .then_text("recovered"),
        links: Arc::default(),
    };
    let clock = ClockOffset::new();
    let store = Arc::new(MemoryStore::with_clock(clock.clone()));
    let host = async || {
        Runtime::builder()
            .store(store.clone())
            .clock(clock.clone())
            .model_provider(model.clone())
            .agent(
                Agent::builder("desk")
                    .model("scripted:desk")
                    .collaboration(Collaboration::new())
                    .build()
                    .unwrap(),
            )
            .build()
            .await
            .unwrap()
    };
    let old = host().await;
    let room = ThreadId::generate();
    let original = old
        .start_task(&room, "desk", &Author::user("sam"), "key", "Check stock")
        .await
        .unwrap();
    let id = original.id().to_owned();
    tokio::time::timeout(Duration::from_secs(10), paused.entered())
        .await
        .unwrap();
    old.test_control().kill().await;
    paused.release();
    drop(original);
    drop(old);
    clock.advance(Duration::from_secs(17));
    let next = host().await;
    let task = next.task_handle(&room, &id).await.unwrap();
    next.test_control().tick_sweep().await;
    let result = tokio::time::timeout(Duration::from_secs(15), task.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.result.as_deref(), Some("recovered"));
    let links = model.links.lock().unwrap().clone();
    assert_eq!(links.len(), 2);
    assert_eq!(links[0], links[1]);
    let actual = links[1].as_ref().unwrap();
    assert_eq!(actual.task, id);
    assert_eq!(actual.root, id);
    assert_eq!(actual.instance, result.instance_id);
    assert_eq!(actual.thread, room);
    next.shutdown().await;
    model.script.assert_done();
}
