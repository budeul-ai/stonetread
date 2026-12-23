//! The result belongs to the task and original turn even if another task reuses its journal.
use super::*;
use stonetread::testing::Pause;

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
        .start_task(&app.thread, "lead", &app.user, "first", "Record")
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
