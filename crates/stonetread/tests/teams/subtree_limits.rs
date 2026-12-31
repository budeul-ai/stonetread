//! Limits belong to a delegated task, not to the agent name or the shared journal.
use super::{
    Arc, ClockOffset, Duration, Pause, Reply, ScriptedProvider, Shared, TaskHandle, TaskStatus,
    TestDatabase, author, last_tool_result, model_input, spawn, wait,
};
use serde_json::json;
use stonetread::prelude::*;

/// Read a restricted manuscript.
#[tool]
async fn manuscript() -> ToolResult<String> {
    Ok("Approved copy".into())
}

async fn runtime(store: Shared, clock: &ClockOffset, model: &ScriptedProvider) -> Runtime {
    let role = |name: &str| Agent::builder(name).model(format!("scripted:{name}"));
    let desk = |name: &str| Subagent::new(name).description("Help a reader.");
    Runtime::builder()
        .store(store)
        .clock(clock.clone())
        .model_provider(model.clone())
        .delegated_approvals(true)
        .agent(
            role("lead")
                .collaboration(
                    Collaboration::new()
                        .max_tasks(16)
                        .max_depth(4)
                        .peer_messaging(true)
                        .shared_tasks(true),
                )
                .subagent(desk("desk"))
                .subagent(desk("peer"))
                .build()
                .unwrap(),
        )
        .agent(
            role("desk")
                .subagent(desk("reader"))
                .subagent(desk("editor"))
                .build()
                .unwrap(),
        )
        .agent(
            role("reader")
                .tool(manuscript().approval())
                .subagent(desk("editor"))
                .build()
                .unwrap(),
        )
        .agent(role("peer").subagent(desk("editor")).build().unwrap())
        .agent(role("editor").build().unwrap())
        .build()
        .await
        .unwrap()
}

async fn begin(rt: &Runtime, thread: &ThreadId, options: TaskOptions) -> TaskHandle {
    rt.start_task(
        stonetread::TaskRequest::new(thread, "lead", &author(), "one", "Prepare a guide")
            .options(options),
    )
    .await
    .unwrap()
}

fn first_branch() -> ScriptedProvider {
    ScriptedProvider::new().script("lead", [spawn("desk"), wait("all"), Reply::text("Done")])
}

async fn size_includes_finished_tasks_and_blocks_followups(store: Shared, clock: ClockOffset) {
    let paused = Pause::new();
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                spawn("desk"),
                spawn("peer"),
                wait("all"),
                Reply::text("Done"),
            ],
        )
        .script(
            "peer",
            [spawn("editor"), wait("all"), Reply::text("Edited")],
        )
        .script("editor", [Reply::text("Checked")])
        .script(
            "desk",
            [
                spawn("reader").and_call("spawn_agent", json!({"agent":"editor","task":"Extra"})),
                wait("all"),
            ],
        )
        .script(
            "reader",
            [Reply::text("Read").pause_after(0, paused.clone())],
        );
    let rt = runtime(store, &clock, &model).await;
    let thread = ThreadId::generate();
    let options = TaskOptions::new().subtree_limits("desk", Collaboration::new().max_tasks(2));
    let root = begin(&rt, &thread, options).await;
    paused.entered().await;
    let worker = rt
        .tasks(&thread)
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.agent == "reader")
        .unwrap();
    model.queue_for(
        "desk",
        Reply::call(
            "followup_task",
            json!({
                "instance_id":worker.instance_id,"task":"Read again"
            }),
        )
        .allow_unoffered(),
    );
    model.queue_for("desk", Reply::text("First report"));
    paused.release();
    assert_eq!(root.wait().await.unwrap().status, TaskStatus::Completed);
    let tasks = rt.tasks(&thread).await.unwrap();
    assert_eq!(tasks.len(), 5);
    let peer = tasks.iter().find(|t| t.agent == "peer").unwrap();
    assert!(
        tasks
            .iter()
            .any(|t| t.agent == "editor" && t.parent_id.as_ref() == Some(&peer.id))
    );
    assert!(tasks.iter().all(|t| t.status == TaskStatus::Completed));
    assert!(model_input(&model, "desk", 1).contains(&worker.instance_id));
    for request in model.requests_for("desk").iter().skip(1) {
        assert!(!request.tool_names().contains(&"spawn_agent"));
        assert!(!request.tool_names().contains(&"followup_task"));
        assert!(request.tool_names().contains(&"interrupt_agent"));
        assert!(request.tool_names().contains(&"close_agent"));
        assert!(request.tool_names().contains(&"wait_agent"));
    }
    assert!(last_tool_result(&model, "desk", 3).contains("limit"));
    rt.shutdown().await;
    model.assert_done();
}

async fn descendant_depth_is_relative_and_cannot_be_relaxed(store: Shared, clock: ClockOffset) {
    let model = first_branch()
        .script("desk", [spawn("reader"), wait("all"), Reply::text("Done")])
        .script(
            "reader",
            [spawn("editor").allow_unoffered(), Reply::text("Read")],
        );
    let rt = runtime(store, &clock, &model).await;
    let thread = ThreadId::generate();
    let options = TaskOptions::new()
        .subtree_limits("desk", Collaboration::new().max_depth(1))
        .subtree_limits("reader", Collaboration::new().max_depth(3));
    let root = begin(&rt, &thread, options).await;
    assert_eq!(root.wait().await.unwrap().status, TaskStatus::Completed);
    assert_eq!(rt.tasks(&thread).await.unwrap().len(), 3);
    for request in model.requests_for("reader") {
        let tools = request.tool_names();
        for tool in [
            "spawn_agent",
            "followup_task",
            "interrupt_agent",
            "close_agent",
        ] {
            assert!(!tools.contains(&tool));
        }
        for tool in ["wait_agent", "send_message", "list_agents", "create_work"] {
            assert!(tools.contains(&tool));
        }
    }
    assert!(last_tool_result(&model, "reader", 1).contains("depth"));
    rt.shutdown().await;
    model.assert_done();
}

async fn followup_is_a_new_child_within_the_original_parent_budget(
    store: Shared,
    clock: ClockOffset,
) {
    let paused = Pause::new();
    let model = first_branch()
        .script("desk", [spawn("reader"), wait("all")])
        .script(
            "reader",
            [
                Reply::text("First edition").pause_after(0, paused.clone()),
                Reply::text("Second edition"),
            ],
        );
    let rt = runtime(store, &clock, &model).await;
    let thread = ThreadId::generate();
    let opts = TaskOptions::new()
        .subtree_limits("desk", Collaboration::new().max_tasks(3).max_steps(8))
        .subtree_limits("reader", Collaboration::new().max_steps(1));
    let root = begin(&rt, &thread, opts).await;
    paused.entered().await;
    let reader = rt
        .tasks(&thread)
        .await
        .unwrap()
        .into_iter()
        .find(|t| t.agent == "reader")
        .unwrap();
    let followup = || {
        Reply::call(
            "followup_task",
            json!({
                "instance_id":reader.instance_id,"task":"Read the next edition"
            }),
        )
    };
    for turn in [
        followup(),
        wait("all"),
        followup().allow_unoffered(),
        Reply::text("Both read"),
    ] {
        model.queue_for("desk", turn);
    }
    paused.release();
    assert_eq!(root.wait().await.unwrap().status, TaskStatus::Completed);
    let tasks = rt.tasks(&thread).await.unwrap();
    let reads = tasks
        .iter()
        .filter(|t| t.agent == "reader")
        .collect::<Vec<_>>();
    assert_eq!(reads.len(), 2);
    assert_ne!(reads[0].id, reads[1].id);
    assert_eq!(reads[0].instance_id, reads[1].instance_id);
    assert!(tasks.iter().all(|t| t.status == TaskStatus::Completed));
    assert_eq!(model.requests_for("reader").len(), 2);
    assert!(last_tool_result(&model, "desk", 5).contains("limit"));
    rt.shutdown().await;
    model.assert_done();
}

async fn a_single_step_is_shared_under_contention(store: Shared, clock: ClockOffset) {
    // The two children race for the only remaining step in their subtree.
    let model = first_branch()
        .script(
            "desk",
            [spawn("reader")
                .and_call("spawn_agent", json!({"agent":"editor","task":"Edit"}))
                .and_call(
                    "wait_agent",
                    json!({"tasks":[],"mode":"all","timeout_ms":90_000}),
                )],
        )
        .then_text("Last step");
    let rt = runtime(store, &clock, &model).await;
    let thread = ThreadId::generate();
    let options = TaskOptions::new().subtree_limits("desk", Collaboration::new().max_steps(2));
    let root = begin(&rt, &thread, options).await;
    assert_eq!(root.wait().await.unwrap().status, TaskStatus::Completed);
    let tasks = rt.tasks(&thread).await.unwrap();
    assert_eq!(tasks.len(), 4);
    assert_eq!(
        model.requests_for("reader").len() + model.requests_for("editor").len(),
        1
    );
    assert_eq!(
        tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Failed)
            .count(),
        2
    );
    assert!(
        tasks
            .iter()
            .filter_map(|t| t.error.as_ref())
            .all(|e| e.contains("subtree model step"))
    );
    rt.shutdown().await;
    model.assert_done();
}

async fn limits_survive_approval_and_restart(store: Shared, clock: ClockOffset) {
    let model = first_branch()
        .script("desk", [spawn("reader"), wait("all")])
        .script(
            "reader",
            [
                Reply::call("manuscript", json!({})),
                Reply::text("Last step"),
            ],
        );
    let thread = ThreadId::generate();
    let options = TaskOptions::new().subtree_limits(
        "desk",
        Collaboration::new().max_tasks(2).max_depth(1).max_steps(4),
    );
    let rt = runtime(store.clone(), &clock, &model).await;
    let root = begin(&rt, &thread, options.clone()).await;
    let question = root
        .wait_for_questions(&author())
        .await
        .unwrap()
        .unwrap()
        .remove(0);
    rt.shutdown().await;
    drop(rt);
    let rt = runtime(store, &clock, &model).await;
    let replay = begin(&rt, &thread, options).await;
    assert_eq!(replay.id(), root.id());
    assert!(
        rt.start_task(stonetread::TaskRequest::new(
            &thread,
            "lead",
            &author(),
            "one",
            "Prepare a guide"
        ))
        .await
        .is_err()
    );
    rt.answer(&thread, [Answer::approve(question.id)], &author())
        .await
        .unwrap();
    assert_eq!(replay.wait().await.unwrap().status, TaskStatus::Completed);
    let tasks = rt.tasks(&thread).await.unwrap();
    let desk = tasks.iter().find(|t| t.agent == "desk").unwrap();
    assert_eq!(desk.status, TaskStatus::Failed);
    assert!(
        desk.error
            .as_deref()
            .unwrap()
            .contains("subtree model step")
    );
    assert_eq!(
        model.requests_for("desk").len() + model.requests_for("reader").len(),
        4
    );
    assert!(
        tasks
            .iter()
            .any(|t| t.agent == "reader" && t.status == TaskStatus::Completed)
    );
    rt.shutdown().await;
    model.assert_done();
}

#[tokio::test]
async fn subtree_options_are_scoped_and_validated_before_admission() {
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                spawn("desk"),
                spawn("desk"),
                wait("all"),
                Reply::text("Filed"),
            ],
        )
        .script("desk", [Reply::text("One"), Reply::text("Two")]);
    let rt = runtime(Arc::new(MemoryStore::new()), &ClockOffset::new(), &model).await;
    let thread = ThreadId::generate();
    let owner = author();
    let submit = |limits| {
        rt.start_task(
            stonetread::TaskRequest::for_message(
                &thread,
                "lead",
                &owner,
                Message::user("Two readers").id("question"),
            )
            .options(limits),
        )
    };
    let limits = Collaboration::new().max_steps(1).max_tasks(1);
    for invalid in [
        limits.clone().max_depth(0),
        limits.clone().max_steps(0),
        limits.clone().max_tasks(0),
        limits.clone().peer_messaging(true),
        limits.clone().shared_tasks(true),
        limits.clone().max_messages(1),
    ] {
        assert!(
            submit(TaskOptions::new().subtree_limits("desk", invalid))
                .await
                .is_err()
        );
    }
    assert!(
        submit(TaskOptions::new().subtree_limits("", limits.clone()))
            .await
            .is_err()
    );
    assert_eq!(rt.tasks(&thread).await.unwrap().len(), 0);
    assert_eq!(rt.stored_messages(&thread).await.unwrap().len(), 0);
    let options = TaskOptions::new().subtree_limits("desk", limits);
    let (a, b) = tokio::try_join!(submit(options.clone()), submit(options)).unwrap();
    assert_eq!(a.id(), b.id());
    assert!(submit(TaskOptions::new()).await.is_err());
    assert_eq!(a.wait().await.unwrap().status, TaskStatus::Completed);
    let tasks = rt.tasks(&thread).await.unwrap();
    assert_eq!(tasks.len(), 3);
    assert!(
        tasks
            .iter()
            .all(|task| task.status == TaskStatus::Completed)
    );
    assert_eq!(model.requests_for("desk").len(), 2);
    rt.shutdown().await;
    model.assert_done();
}

on_both_stores!(
    size_includes_finished_tasks_and_blocks_followups,
    followup_is_a_new_child_within_the_original_parent_budget,
    descendant_depth_is_relative_and_cannot_be_relaxed,
    a_single_step_is_shared_under_contention,
    limits_survive_approval_and_restart,
);
