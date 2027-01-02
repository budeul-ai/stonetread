//! A role's private model conversation and a host-selected display room.
mod support;

use anyhow::{Context, Result};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use stonetread::{
    FinishedTask, ObserverError, Outcome, Store, TaskObserver, TaskStatus,
    callbacks::BoxFuture,
    prelude::*,
    task::{BackgroundAction, BackgroundDecision},
    testing::{Reply, ScriptedProvider},
};
use stonetread_store::testing::TestDatabase;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

/// Read the approved catalogue.
#[tool(approval)]
async fn inspect_catalogue(section: String) -> ToolResult<String> {
    Ok(section)
}

#[derive(Clone)]
struct Publish {
    notices: UnboundedSender<String>,
    delivered: Arc<std::sync::atomic::AtomicBool>,
}

impl TaskObserver for Publish {
    fn task_finished<'a>(
        &'a self,
        runtime: &'a Runtime,
        event: &'a FinishedTask,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            if event.task.status != TaskStatus::Completed {
                return Ok(());
            }
            let by = Author::user("sam");
            let admitted = runtime.task_handle(&event.thread, &event.task.id).await?;
            assert_eq!(
                event.origin.as_deref(),
                admitted.origin(&by).await?.as_ref()
            );
            assert_eq!(event.context_agents, admitted.context_agents(&by).await?);
            if admitted.origin(&by).await?.is_none() {
                return Ok(());
            }
            let message = admitted.publish_result(&by).await?;
            let _ = self.notices.send(message.to_string());
            if !self
                .delivered
                .swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                return Err(ObserverError::new("lost acknowledgement"));
            }
            Ok(())
        })
    }
}

fn private_desk(
    store: Arc<dyn Store>,
    model: &ScriptedProvider,
) -> Result<stonetread::RuntimeBuilder> {
    Ok(Runtime::builder()
        .store(store)
        .worker(support::test_worker())
        .model_provider(model.clone())
        .delegated_approvals(true)
        .agent(
            Agent::builder("desk")
                .model("scripted:desk")
                .background_agent("catalogue")
                .tool(inspect_catalogue)
                .build()?,
        )
        .agent(
            Agent::builder("catalogue")
                .model("scripted:catalogue")
                .collaboration(Collaboration::new())
                .tool(inspect_catalogue)
                .build()?,
        ))
}

fn open(
    store: Arc<dyn Store>,
    model: &ScriptedProvider,
    room: ThreadId,
    observer: Publish,
) -> Result<stonetread::RuntimeBuilder> {
    Ok(private_desk(store, model)?
        .background_task_policy(move |call| {
            let room = room.clone();
            async move {
                let BackgroundAction::Start { instruction } = call.action else {
                    return Ok(None);
                };
                let Some(source) = call.origin.source else {
                    return Ok(None);
                };
                Ok(Some(BackgroundDecision::start(
                    TaskRequest::new(
                        room,
                        "catalogue",
                        &call.requested_by,
                        source.message_id.as_str(),
                        &instruction,
                    )
                    .reply_to(1),
                )))
            }
        })
        .task_observer("notice", observer))
}

fn script() -> ScriptedProvider {
    ScriptedProvider::new()
        .script(
            "desk",
            [
                Reply::call("inspect_catalogue", json!({"section": "permission"})),
                Reply::call(
                    "start_task",
                    json!({"instruction":"check the index privately"}),
                ),
                Reply::text("Checking."),
            ],
        )
        .script(
            "catalogue",
            [
                Reply::call("inspect_catalogue", json!({"section":"index"})),
                Reply::text("Found."),
                Reply::text("Explicit."),
            ],
        )
}

// A batch has no unique input. Never pick the most recent message.
async fn ambiguous(store: Arc<dyn Store>) -> Result<()> {
    let model = ScriptedProvider::new()
        .script(
            "desk",
            [
                Reply::call("start_task", json!({"instruction": "Private"})),
                Reply::text("Started."),
            ],
        )
        .script(
            "catalogue",
            [Reply::call("inspect_catalogue", json!({"section":"index"}))],
        );
    let rt = Runtime::builder()
        .store(store)
        .worker(support::test_worker())
        .model_provider(model.clone())
        .delegated_approvals(true)
        .agent(
            Agent::builder("desk")
                .model("scripted:desk")
                .background_agent("catalogue")
                .build()?,
        )
        .agent(
            Agent::builder("catalogue")
                .model("scripted:catalogue")
                .collaboration(Collaboration::new())
                .tool(inspect_catalogue)
                .build()?,
        )
        .build()
        .await?;
    let by = Author::user("sam");
    let thread = ThreadId::generate();
    let message = |id: &str| json!({"role":"user", "id":id, "content":"Find it"});
    let request = stonetread::agui::decode(json!({
        "threadId":thread.as_str(), "runId":"batch", "state":{}, "context":[], "forwardedProps":{}, "tools":[],
        "messages":[message("one"), message("two")],
    }).to_string().as_bytes())?;
    let runs = stonetread::agui::accept_with(
        &rt,
        &thread,
        "desk",
        &request,
        &by,
        stonetread::agui::AguiRunOptions::new(),
    )
    .await?;
    let run = rt.run_handle(&RunRef::new(&thread, &runs[0]));
    assert_eq!(run.wait().await?.text(), "Started.");
    let admitted = run
        .launched_tasks(&thread, &by)
        .await?
        .pop()
        .context("admitted task")?;
    admitted
        .wait_for_questions(&by)
        .await?
        .context("task awaiting approval")?;
    let origin = admitted.origin(&by).await?.context("unbound launch")?;
    assert!(origin.source.is_none());
    admitted.cancel().await?;
    assert_eq!(admitted.wait().await?.status, TaskStatus::Cancelled);
    assert_eq!(admitted.origin(&by).await?, Some(origin));
    assert!(admitted.publish_result(&by).await.is_err());
    rt.delete_thread(&thread).await?;
    assert!(admitted.origin(&by).await.is_err());
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

struct RunLinks(UnboundedSender<stonetread::FinishedRun>);

impl stonetread::RunObserver for RunLinks {
    fn run_finished<'a>(
        &'a self,
        _: &'a Runtime,
        run: &'a stonetread::FinishedRun,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            if run.agent == "desk" && !run.task_roots.is_empty() {
                let _ = self.0.send(run.clone());
            }
            Ok(())
        })
    }
}

async fn request_consent(
    first: &Runtime,
    source: &ThreadId,
    room: &ThreadId,
    by: &Author,
) -> Result<(stonetread::RunHandle, stonetread::RunHandle)> {
    first
        .append(
            room,
            [Message::user("Look up a book").id("shown").author(by)],
        )
        .await?;
    let request = first
        .run(
            RunRequest::new(source, "desk")
                .requested_by(by)
                .message(Message::user("Search the index").id("input").author(by)),
        )
        .await?;
    let Outcome::Interrupted(questions) = request.wait().await?.outcome else {
        anyhow::bail!("foreground consent")
    };
    let turn = request
        .answer([Answer::approve(&questions[0].id)], by)
        .await?;
    assert_eq!(turn.wait().await?.text(), "Checking.");
    Ok((request, turn))
}

async fn origins(store: Arc<dyn Store>, peer: Arc<dyn Store>) -> Result<()> {
    ambiguous(store.clone()).await?;
    let model = script();
    let (send, mut notices) = unbounded_channel();
    let observer = Publish {
        notices: send,
        delivered: Arc::default(),
    };
    let (source, room) = (ThreadId::generate(), ThreadId::generate());
    let by = Author::user("sam");
    let (links, mut deliveries) = unbounded_channel();
    let first = open(store, &model, room.clone(), observer.clone())?
        .observer("links", RunLinks(links))
        .build()
        .await?;
    let (request, turn) = request_consent(&first, &source, &room, &by).await?;
    let admitted = request
        .launched_tasks(&room, &by)
        .await?
        .pop()
        .context("admitted task")?;
    let approval = admitted
        .wait_for_questions(&by)
        .await?
        .context("task consent")?;
    let origin = admitted.origin(&by).await?.context("origin")?;
    let event = deliveries.recv().await.context("observed launch")?;
    assert_eq!(event.run_id, turn.run_id);
    assert_eq!(event.request, Some(request.run_ref()));
    assert_eq!(event.task_roots, [admitted.id()]);
    assert!(request.progress(&by).await?.has_task_launch);
    let progress = first
        .run_progress(&[
            (request.run_ref(), by.clone()),
            (turn.run_ref(), by.clone()),
            (turn.run_ref(), Author::user("pat")),
        ])
        .await?;
    assert!(
        progress[..2]
            .iter()
            .all(|p| p.as_ref().is_some_and(|p| p.has_task_launch))
    );
    assert!(progress[2].is_none());
    assert_eq!(origin.run, turn.run_ref());
    assert_eq!(origin.request, request.run_ref());
    let input = origin.source.as_ref().context("exact input")?;
    assert_eq!((input.message_id.as_str(), input.seq), ("input", 1));
    assert_eq!(origin.launcher.as_str(), "desk");
    assert_eq!(origin.lead.as_str(), "catalogue");
    assert!(admitted.origin(&Author::user("pat")).await.is_err());
    assert!(
        request
            .launched_tasks(&room, &Author::user("pat"))
            .await
            .is_err()
    );
    assert_eq!(request.launched_tasks(&source, &by).await?.len(), 0);
    assert_eq!(first.stored_messages(&room).await?.len(), 1);
    first.shutdown().await;

    // The replacement worker recovers by run and room without reading tool output.
    let next = open(peer, &model, room.clone(), observer)?.build().await?;
    let turn = next.run_handle(&origin.run);
    let tasks = turn.launched_tasks(&room, &by).await?;
    assert_eq!(tasks.len(), 1);
    let recovered = &tasks[0];
    assert_eq!(recovered.id(), admitted.id());
    assert_eq!(recovered.origin(&by).await?, Some(origin));
    assert_eq!(
        next.task_for_request(&room, "input", &by)
            .await?
            .context("key")?
            .id(),
        admitted.id()
    );
    next.answer(&room, [Answer::approve(&approval[0].id)], &by)
        .await?;
    assert_eq!(recovered.wait().await?.result.as_deref(), Some("Found."));
    for _ in 0..2 {
        let id = notices.recv().await.context("publication")?;
        assert_eq!(id, recovered.result_message_id().as_str());
    }
    let rows = next.stored_messages(&room).await?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].metadata.get("replyTo"), Some(&json!("shown")));
    assert_eq!(model.requests_for("catalogue").len(), 2);
    let explicit = next
        .start_task(TaskRequest::new(&room, "catalogue", &by, "other", "Manual"))
        .await?;
    assert!(explicit.origin(&by).await?.is_none());
    assert_eq!(explicit.wait().await?.request_id.as_deref(), Some("other"));
    assert_eq!(turn.launched_tasks(&room, &by).await?.len(), 1);
    next.delete_thread(&source).await?;
    assert!(turn.launched_tasks(&room, &by).await.is_err());
    assert!(recovered.origin(&by).await.is_err());
    next.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn memory_origins() -> Result<()> {
    let store = Arc::new(MemoryStore::new());
    tokio::time::timeout(
        Duration::from_secs(20),
        Box::pin(origins(store.clone(), store)),
    )
    .await?
}

#[tokio::test]
async fn mysql_origins() -> Result<()> {
    let Some(db) = TestDatabase::create("origin").await else {
        return Ok(());
    };
    tokio::time::timeout(
        Duration::from_secs(40),
        Box::pin(origins(
            Arc::new(db.store()),
            Arc::new(db.second_store().await),
        )),
    )
    .await?
}

// The foreground run has no conversation. Only the authenticated host can
// pick the team's thread, independently of the model's proposed instruction.
fn authorized(rt: stonetread::RuntimeBuilder) -> stonetread::RuntimeBuilder {
    rt.allow_threadless_tasks(true)
        .background_task_policy(|call| async move {
            if !matches!(call.action, BackgroundAction::Start { .. })
                || call.origin.request != RunRef::threadless("arrival")
                || call.requested_by != Author::user("reader")
            {
                return Ok(None);
            }
            Ok(Some(BackgroundDecision::start(TaskRequest::new(
                "room",
                "catalogue",
                &call.requested_by,
                "letter",
                "host input",
            ))))
        })
}

#[tokio::test]
async fn independent_launch_needs_explicit_policy_and_opt_in() -> Result<()> {
    let model = ScriptedProvider::new().then_text("quick");
    let store = Arc::new(MemoryStore::new());
    assert!(
        private_desk(store.clone(), &model)?
            .allow_threadless_tasks(true)
            .build()
            .await
            .is_err()
    );
    let rt = private_desk(store, &model)?
        .background_task_policy(|_| async { panic!("unexpected launch") })
        .build()
        .await?;
    let by = Author::user("reader");
    let run = rt
        .run(
            RunRequest::threadless("desk")
                .requested_by(&by)
                .message("hello"),
        )
        .await?;
    assert_eq!(run.wait().await?.text(), "quick");
    assert!(!model.requests()[0].tool_names().contains(&"start_task"));
    assert!(run.launched_tasks(&"room".into(), &by).await?.is_empty());
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

async fn independent(store: Arc<dyn Store>, peer: Arc<dyn Store>) -> Result<()> {
    let model = script();
    let rt = authorized(private_desk(store, &model)?).build().await?;
    let by = Author::user("reader");
    let room = ThreadId::from("room");
    let request = rt
        .run(
            RunRequest::threadless("desk")
                .requested_by(&by)
                .run_id("arrival")
                .message(Message::user("help").author(&by)),
        )
        .await?;
    let Outcome::Interrupted(questions) = request.wait().await?.outcome else {
        anyhow::bail!("foreground consent")
    };
    let turn = request
        .answer([Answer::approve(&questions[0].id)], &by)
        .await?;
    assert_eq!(turn.wait().await?.text(), "Checking.");
    for step in model.requests_for("desk") {
        let names = step.tool_names();
        assert!(names.contains(&"start_task"));
        for name in ["list_tasks", "steer_task", "cancel_task"] {
            assert!(!names.contains(&name));
        }
    }
    let task = request
        .launched_tasks(&room, &by)
        .await?
        .pop()
        .context("launch")?;
    assert_eq!(task.snapshot().await?.request_id.as_deref(), Some("letter"));
    let asked = task.wait_for_questions(&by).await?.context("consent")?;
    let source = task.origin(&by).await?.context("missing source")?;
    assert_eq!(source.request, request.run_ref());
    assert_eq!(source.run, turn.run_ref());
    assert!(source.source.is_none());
    let other = Author::user("other");
    assert!(task.origin(&other).await.is_err());
    assert!(request.launched_tasks(&room, &other).await.is_err());
    assert!(
        request
            .launched_tasks(&"elsewhere".into(), &by)
            .await?
            .is_empty()
    );
    rt.shutdown().await;

    let cutoff = peer.now().await? + Duration::from_secs(60);
    let rt = authorized(private_desk(peer, &model)?).build().await?;
    assert!(!rt.purge_standalone(&request.run_id, cutoff, 1).await?);
    let launch = rt.run_handle(&source.request);
    let roots = launch.launched_tasks(&room, &by).await?;
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].origin(&by).await?, Some(source.clone()));
    assert_eq!(
        rt.task_for_request(&room, "letter", &by)
            .await?
            .context("missing root")?
            .id(),
        roots[0].id()
    );
    let mut events = stonetread::agui::subscribe_run_text(&rt, &source.run, &by, None).await?;
    let mut text = String::new();
    while let Some(event) = events.next().await {
        if let stonetread::agui::RunTextEvent::Delta { delta, .. } = event? {
            text.push_str(&delta);
        }
    }
    assert_eq!(text, "Checking.");
    rt.answer(&room, [Answer::approve(&asked[0].id)], &by)
        .await?;
    assert_eq!(roots[0].wait().await?.result.as_deref(), Some("Found."));
    let explicit = rt
        .start_task(TaskRequest::new(
            &room,
            "catalogue",
            &by,
            "explicit",
            "check",
        ))
        .await?;
    assert!(explicit.origin(&by).await?.is_none());
    assert_eq!(
        explicit.wait().await?.request_id.as_deref(),
        Some("explicit")
    );
    rt.delete_thread(&room).await?;
    assert!(launch.launched_tasks(&room, &by).await.is_err());
    assert!(roots[0].origin(&by).await.is_err());
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn memory_independent_origin() -> Result<()> {
    let store = Arc::new(MemoryStore::new());
    tokio::time::timeout(
        Duration::from_secs(20),
        Box::pin(independent(store.clone(), store)),
    )
    .await?
}

#[tokio::test]
async fn mysql_independent_origin() -> Result<()> {
    let Some(db) = TestDatabase::create("independent").await else {
        return Ok(());
    };
    tokio::time::timeout(
        Duration::from_secs(40),
        Box::pin(independent(
            Arc::new(db.store()),
            Arc::new(db.second_store().await),
        )),
    )
    .await?
}

#[tokio::test]
async fn standalone_revocation_at_commit_prevents_admission() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let checks = Arc::new(AtomicUsize::new(0));
    let current = checks.clone();
    let model = ScriptedProvider::new()
        .then_call("start_task", json!({"instruction":"lookup"}))
        .then_text("Access withdrawn.");
    let rt = private_desk(Arc::new(MemoryStore::new()), &model)?
        .allow_threadless_tasks(true)
        .background_task_policy(move |call| {
            let first = current.fetch_add(1, Ordering::Relaxed) == 0;
            async move {
                Ok(first.then(|| {
                    BackgroundDecision::start(TaskRequest::new(
                        "room",
                        "catalogue",
                        &call.requested_by,
                        "record",
                        "check",
                    ))
                }))
            }
        })
        .build()
        .await?;
    let by = Author::user("reader");
    let run = rt
        .run(
            RunRequest::threadless("desk")
                .requested_by(&by)
                .message(Message::user("Check it").author(&by)),
        )
        .await?;
    assert_eq!(run.wait().await?.text(), "Access withdrawn.");
    assert_eq!(checks.load(Ordering::Relaxed), 2);
    let room = ThreadId::from("room");
    assert!(run.launched_tasks(&room, &by).await?.is_empty());
    assert!(rt.task_for_request(&room, "record", &by).await?.is_none());
    model.assert_done();
    rt.shutdown().await;
    Ok(())
}
