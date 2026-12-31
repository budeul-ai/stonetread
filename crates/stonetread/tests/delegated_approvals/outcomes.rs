//! The result belongs to the task and original turn even if another task reuses its journal.
use super::*;
use stonetread::testing::Pause;
use stonetread::{ErrorCode, ToolOutcomeReason, task::TaskToolOutcome};

fn wait() -> Reply {
    Reply::call(
        "wait_agent",
        json!({"tasks":[],"mode":"all","timeout_ms":30_000}),
    )
}

fn record() -> Tool {
    Tool::builder("record")
        .description("Record a change.")
        .input_schema(json!({"type":"object"}))
        .function(|_, _| async move { Ok::<_, ToolError>("private tool output") })
        .gate(|args, _| match args["value"].as_str() {
            Some("private first argument") => PermissionDecision::approval("Record?"),
            Some("private second argument") => PermissionDecision::deny("private policy reason"),
            _ => PermissionDecision::Open,
        })
}

async fn per_call_and_per_assignment(app: App) {
    let paused = Pause::new();
    app.script(
        "lead",
        [
            Reply::call("spawn_agent", json!({"agent":"writer","task":"First"})),
            wait(),
        ],
    );
    app.script(
        "writer",
        [
            Reply::call("record", json!({"value":"private first argument"}))
                .and_call("record", json!({"value":"private second argument"})),
            Reply::text("First finished.").pause_after(0, paused.clone()),
            Reply::call("record", json!({})),
            Reply::text("Second finished."),
        ],
    );
    let rt = app
        .builder(&app.store)
        .delegated_approvals(false)
        .agent(
            agent("lead")
                .collaboration(Collaboration::new())
                .subagent(Subagent::new("writer").description("Record changes."))
                .build()
                .unwrap(),
        )
        .agent(agent("writer").tool(record()).build().unwrap())
        .build()
        .await
        .unwrap();
    let root = rt
        .start_task(stonetread::TaskRequest::new(
            &app.thread,
            "lead",
            &app.user,
            "first",
            "Record",
        ))
        .await
        .unwrap();
    paused.entered().await;
    support::wait_until("lead waiting", || async {
        root.snapshot().await.unwrap().status == TaskStatus::Waiting
    })
    .await;
    let original = rt
        .tasks(&app.thread)
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.parent_id.is_some())
        .unwrap();
    let first = rt.task_handle(&app.thread, &original.id).await.unwrap();
    let earlier = first.tool_outcomes(&app.user).await.unwrap();
    assert_eq!(earlier.len(), 2);
    assert!(earlier.iter().all(|c| {
        c.status == ToolCallStatus::Denied
            && c.origin.thread.as_ref() == Some(&app.thread)
            && c.origin.task.as_ref() == Some(&original.id)
            && c.origin.path == ["lead", "writer"]
    }));
    assert_ne!(earlier[0].tool_call_id, earlier[1].tool_call_id);
    assert_eq!(earlier[0].run_id, earlier[1].run_id);
    assert!(earlier[0].tool_call_id < earlier[1].tool_call_id);
    for reason in [
        ToolOutcomeReason::QuestionsDisabled,
        ToolOutcomeReason::PolicyDenied,
    ] {
        assert!(
            earlier.iter().any(|c| c.reason == Some(reason)),
            "{earlier:?}"
        );
    }
    app.script(
        "lead",
        [
            Reply::call(
                "followup_task",
                json!({"instance_id":original.instance_id,"task":"Second"}),
            ),
            wait(),
            Reply::text("Done."),
        ],
    );
    paused.release();
    completed(&root).await;
    check_reuse(&app, &rt, &root, &original, &earlier).await;
    rt.shutdown().await;
    app.model.assert_done();
}

async fn check_reuse(
    app: &App,
    rt: &Runtime,
    root: &TaskHandle,
    original: &TaskSnapshot,
    earlier: &[TaskToolOutcome],
) {
    let followup = rt
        .tasks(&app.thread)
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.instance_id == original.instance_id && t.id != original.id)
        .unwrap();
    let other = app.builder(&app.peer).build().await.unwrap();
    let previous = other.task_handle(&app.thread, &original.id).await.unwrap();
    let next = other.task_handle(&app.thread, &followup.id).await.unwrap();
    assert_eq!(previous.tool_outcomes(&app.user).await.unwrap(), earlier);
    let later = next.tool_outcomes(&app.user).await.unwrap();
    assert_eq!(later.len(), 1);
    assert_eq!(later[0].status, ToolCallStatus::Succeeded);
    assert_eq!(later[0].reason, None);
    assert_eq!(later[0].origin.task.as_ref(), Some(&followup.id));
    assert_ne!(earlier[0].run_id, later[0].run_id);
    let all = root.tool_outcomes(&app.user).await.unwrap();
    assert_eq!(
        all.iter()
            .filter(|c| c.tool == "record")
            .collect::<Vec<_>>(),
        earlier.iter().chain(&later).collect::<Vec<_>>()
    );
    assert!(!serde_json::to_string(&all).unwrap().contains("private"));
    let denied = next
        .tool_outcomes(&Author::user("stranger"))
        .await
        .unwrap_err();
    assert_eq!(denied.code(), ErrorCode::InvalidArgument);
    rt.delete_thread(&app.thread).await.unwrap();
    assert!(next.tool_outcomes(&app.user).await.is_err());
    other.shutdown().await;
}

both!(per_call_and_per_assignment);

/// An exhausted carrier leaves an Unknown call with no result. Reusing
/// the private journal grants access to history, never to that old action.
async fn followup_never_retries_an_earlier_task(app: App) {
    reused_after_failure(app, true).await;
}

async fn followup_never_prompts_for_an_earlier_task(app: App) {
    reused_after_failure(app, false).await;
}

async fn reused_after_failure(app: App, idempotent: bool) {
    let (tx, mut started) = tokio::sync::mpsc::unbounded_channel();
    let tool = Tool::builder("publish")
        .description("Publish a notice.")
        .function(move |cx, _| {
            tx.send(cx.tool_call_id().clone()).unwrap();
            std::future::pending::<ToolResult<String>>()
        })
        .approval();
    let writer = agent("writer")
        .tool(if idempotent { tool.idempotent() } else { tool })
        .build()
        .unwrap();
    let lead = agent("lead")
        .collaboration(Collaboration::new())
        .subagent(Subagent::new("writer").description("Write notices."))
        .build()
        .unwrap();
    let builder = |store| {
        app.builder(store)
            .agent(lead.clone())
            .agent(writer.clone())
            .worker(stonetread::WorkerSettings {
                max_attempts: 1,
                ..crate::support::test_worker()
            })
    };
    app.script(
        "lead",
        [
            Reply::call("spawn_agent", json!({"agent":"writer","task":"Publish"})),
            wait(),
        ],
    );
    app.script(
        "writer",
        [Reply::call("publish", json!({})), Reply::text("Drafted")],
    );
    let old = builder(&app.store).build().await.unwrap();
    let request = TaskRequest::new(&app.thread, "lead", &app.user, "notices", "Start");
    let root = old.start_task(request).await.unwrap();
    let first = app.question(&root).await;
    let original = first.origin.task.as_ref().unwrap();
    let initial = old.task_handle(&app.thread, original).await.unwrap();
    let prior = initial.snapshot().await.unwrap();
    support::wait_until("lead waits for the original assignment", || async {
        root.snapshot().await.unwrap().status == TaskStatus::Waiting
    })
    .await;
    app.script(
        "lead",
        [
            Reply::call(
                "followup_task",
                json!({"instance_id":prior.instance_id,"task":"Only draft"}),
            ),
            wait(),
            Reply::text("Done"),
        ],
    );
    app.answer(&old, Answer::approve(first.id)).await;
    let call = started.recv().await.unwrap();
    old.test_control().kill().await;
    // Dropping the runtime first would explicitly hand over the lease and
    // bypass the failed-attempt limit. Let the peer observe a real lapse.
    let rt = builder(&app.peer).build().await.unwrap();
    app.clock.advance(Duration::from_secs(17));
    let recovered = rt.task_handle(&app.thread, root.id()).await.unwrap();
    rt.test_control().tick_sweep().await;
    let previous = rt.task_handle(&app.thread, original).await.unwrap();
    let failed = previous.wait().await.unwrap();
    assert_eq!(failed.status, TaskStatus::Failed);
    assert!(
        failed
            .error
            .as_deref()
            .unwrap()
            .starts_with(ErrorCode::TooManyAttempts.as_str())
    );
    tokio::select! {
        repeated = started.recv() => panic!("retried old task in follow-up: {repeated:?}"),
        questions = recovered.wait_for_questions(&app.user) => assert_eq!(questions.unwrap(), None),
    }
    completed(&recovered).await;
    let calls = previous.tool_outcomes(&app.user).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].tool_call_id, call);
    assert_eq!(calls[0].status, ToolCallStatus::Unknown);
    let next = rt
        .tasks(&app.thread)
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.instance_id == prior.instance_id && t.id != prior.id)
        .unwrap();
    assert_eq!(next.status, TaskStatus::Completed);
    assert_eq!(next.result.as_deref(), Some("Drafted"));
    assert!(started.try_recv().is_err());
    app.finish(rt).await;
}

both!(
    followup_never_retries_an_earlier_task,
    followup_never_prompts_for_an_earlier_task
);
