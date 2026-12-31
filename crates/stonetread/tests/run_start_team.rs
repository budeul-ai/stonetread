//! The host can restrict a listing to the exact task that requested it.
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use stonetread::model::{ModelError, ModelRequest, ModelStream, ModelToolContext};
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use stonetread::{ClockOffset, ModelProvider, ModelSpec};
use stonetread::{Compaction, ContextPolicy, Outcome, RunStart, TaskStatus, callbacks::BoxFuture};
use stonetread::{Store, Toolset, ToolsetCall, ToolsetCallError, ToolsetListing, ToolsetOutput};
use stonetread_store::testing::TestDatabase;

mod support;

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
    starts: Arc<Mutex<Vec<RunStart>>>,
}

impl ModelProvider for Recorder {
    fn name(&self) -> &str {
        self.script.name()
    }

    fn model_spec(&self, model: &str) -> Option<ModelSpec> {
        self.script.model_spec(model)
    }

    fn stream(&self, _: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        Box::pin(async { Err(ModelError::Other("missing host context".into())) })
    }

    fn stream_with_tools(
        &self,
        request: ModelRequest,
        context: ModelToolContext,
    ) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        let start = context.run_start().unwrap();
        if context.is_compaction() {
            assert!(context.team().is_none());
            assert!(context.members.is_empty() && context.history.is_empty());
        } else {
            assert_eq!(context.team(), start.team());
        }
        assert_eq!(context.is_compaction(), request.model == "brief");
        self.starts.lock().unwrap().push(start.clone());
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
    let observations = Arc::default();
    let pause = Pause::new();
    let model = inventory_script(pause.clone());
    let rt = Runtime::builder()
        .store(store)
        .worker(crate::support::test_worker())
        .model_provider(Recorder {
            script: model.clone(),
            starts: Arc::clone(&observations),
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
    let request = TaskRequest::new(&thread, "desk", &by, "visit", "Find a book.");
    let root = rt.start_task(request).await.unwrap();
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
    let observed = observations.lock().unwrap().clone();
    assert_eq!(observed.len(), 6);
    for step in &observed {
        let listing = starts
            .iter()
            .find(|s| s.run_id() == step.run_id() && s.scope() == step.scope())
            .unwrap();
        assert_eq!(step.agent(), listing.agent());
        assert_eq!(step.requested_by(), listing.requested_by());
        assert_eq!(step.team(), listing.team());
    }
    // A model may call the provider more than once in the same run.
    for (start, expected) in [(&starts[2], 3), (&starts[3], 1)] {
        assert_eq!(
            observed
                .iter()
                .filter(|item| item.team() == start.team())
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
        starts: Arc::default(),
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
        .start_task(TaskRequest::new(
            &room,
            "desk",
            &Author::user("sam"),
            "key",
            "Check stock",
        ))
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
    let starts = model.starts.lock().unwrap().clone();
    assert_eq!(starts.len(), 2);
    assert_eq!(starts[0].team(), starts[1].team());
    assert_eq!(starts[0].run_id(), starts[1].run_id());
    assert_eq!((starts[0].attempt(), starts[1].attempt()), (1, 2));
    assert!(starts[0].restored_model().is_none());
    assert_eq!(starts[1].restored_model(), Some("scripted:desk"));
    let actual = starts[1].team().unwrap();
    assert_eq!(actual.task, id);
    assert_eq!(actual.root, id);
    assert_eq!(actual.instance, result.instance_id);
    assert_eq!(actual.thread, room);
    next.shutdown().await;
    model.script.assert_done();
}

#[tokio::test]
async fn parallel_runs_and_approval_continuations_keep_their_own_start() {
    let blocked = Pause::new();
    let model = Recorder {
        script: ScriptedProvider::new()
            .then(Reply::text("public").pause_after(0, blocked.clone()))
            .then_call("publish", json!({}))
            .then_text("private"),
        starts: Arc::default(),
    };
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("desk")
                .model("scripted:desk")
                .tool(support::approval_tool("publish"))
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let room = ThreadId::generate();
    let reader = Author::user("hidden-reader");
    let editor = Author::user("hidden-editor");
    let public = rt
        .run(
            RunRequest::new(&room, "desk")
                .requested_by(&reader)
                .run_id("private-run-marker"),
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), blocked.entered())
        .await
        .unwrap();
    let standalone = rt
        .run(
            RunRequest::threadless("desk")
                .requested_by(&editor)
                .run_id("private-run-marker"),
        )
        .await
        .unwrap();
    let q = standalone.wait().await.unwrap().pending_questions.remove(0);
    let next = standalone
        .answer([Answer::approve(&q.id)], &editor)
        .await
        .unwrap();
    assert_eq!(next.wait().await.unwrap().text(), "private");
    blocked.release();
    assert_eq!(public.wait().await.unwrap().text(), "public");
    let observed = model.starts.lock().unwrap().clone();
    assert_eq!(observed.len(), 3);
    for (step, (run, by)) in
        observed
            .iter()
            .zip([(&public, &reader), (&standalone, &editor), (&next, &editor)])
    {
        assert_eq!(step.run_id(), &run.run_ref().run_id);
        assert_eq!(step.scope(), &run.run_ref().scope);
        assert_eq!(step.requested_by(), Some(by));
        assert!(step.team().is_none());
    }
    assert_eq!(observed[1].standalone_root(), observed[2].standalone_root());
    assert_ne!(observed[1].run_id(), observed[2].run_id());
    for entry in model.script.requests() {
        let json = serde_json::to_string(&entry.request).unwrap();
        let debug = format!("{:?}", entry.request);
        for private in [
            room.as_str(),
            "hidden-reader",
            "hidden-editor",
            "private-run-marker",
        ] {
            assert!(!json.contains(private) && !debug.contains(private));
        }
    }
    rt.shutdown().await;
    model.script.assert_done();
}

#[tokio::test]
async fn compaction_checks_the_same_owner_without_attaching_ordinary_input() {
    let model = Recorder {
        script: ScriptedProvider::new()
            .spec(ModelSpec::new().context_window(100))
            .script("brief", [Reply::text("Summary")])
            .script("desk", [Reply::text("Reported")]),
        starts: Arc::default(),
    };
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("desk")
                .model("scripted:desk")
                .context_policy(
                    ContextPolicy::new().compaction(
                        Compaction::auto()
                            .keep_recent(1)
                            .summary_model("scripted:brief"),
                    ),
                )
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let room = ThreadId::generate();
    let by = Author::user("reader");
    let run = rt
        .run(
            RunRequest::new(&room, "desk")
                .requested_by(&by)
                .messages((0..10).map(|_| Message::user("one page ".repeat(24)).author(&by))),
        )
        .await
        .unwrap();
    assert_eq!(run.wait().await.unwrap().text(), "Reported");
    let observed = model.starts.lock().unwrap().clone();
    assert_eq!(observed.len(), 2);
    for start in observed {
        assert_eq!(start.run_id(), &run.run_ref().run_id);
        assert_eq!(start.agent().as_str(), "desk");
        assert_eq!(start.conversation_id(), Some(&room));
        assert_eq!(start.requested_by(), Some(&by));
    }
    rt.shutdown().await;
    model.script.assert_done();
}
