//! A Task can span multiple Run IDs, and different Tasks can share a journal.
use super::{counting, one, support::*};
use serde_json::json;
use stonetread_core::{
    Collaboration, ExecutionScope, ModelSpec, Subagent, TaskStatus,
    ToolCallStatus::{Denied, Succeeded},
    Usage,
};
use stonetread_engine::{TaskEvent, TaskHandle, TaskOptions};
use stonetread_model_provider::scripted::{Pause, Reply, ScriptedProvider};

fn wait_for_event() -> Reply {
    Reply::call(
        "wait_agent",
        json!({"tasks":[],"mode":"any","timeout_ms":60_000}),
    )
}

async fn wake_on_peer(h: &Harness, task: &TaskHandle) -> TaskHandle {
    wait_until("first turn to park", || async {
        task.snapshot().await.unwrap().status == TaskStatus::Waiting
    })
    .await;
    h.a().kill();
    let other = h
        .b()
        .engine
        .task_handle(task.thread_id(), task.id())
        .await
        .unwrap();
    other
        .deliver_event(
            &person("sam"),
            TaskEvent::new("checks", "result", "ready").unwrap(),
        )
        .await
        .unwrap();
    other
}

crate::both!(task_tool_limits_span_event_turns_on_another_worker);
async fn task_tool_limits_span_event_turns_on_another_worker(backend: Backend) {
    let (save, saves) = counting("save");
    let (read, reads) = counting("read");
    let model = ScriptedProvider::new().script(
        "lead",
        [
            Reply::call("save", json!({})),
            wait_for_event(),
            Reply::call("save", json!({}))
                .and_call("read", json!({}))
                .and_call("read", json!({})),
            Reply::text("done"),
        ],
    );
    let lead = agent_own("lead")
        .tools([save, read])
        .collaboration(Collaboration::new())
        .max_tool_calls(4)
        .tool_call_limit("save", 1)
        .build()
        .unwrap();
    let Some(h) = Harness::agents_on(backend, 2, one(&model, lead)).await else {
        return;
    };
    let first = h
        .a()
        .engine
        .start_task(stonetread_engine::TaskRequest::new(
            &"limits".into(),
            "lead",
            &person("sam"),
            "first",
            "work",
        ))
        .await
        .unwrap();
    let resumed = wake_on_peer(&h, &first).await;
    let done = tokio::time::timeout(PATIENCE, resumed.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done.result.as_deref(), Some("done"));
    // save and wait_agent spent two slots. A second save is refused by
    // name but spends the third slot, leaving room for only one read.
    assert_eq!((saves.get(), reads.get()), (1, 1));
    let calls = h
        .calls(&ExecutionScope::standalone(&done.instance_id.into()))
        .await;
    assert_eq!(
        calls.iter().map(|c| c.status).collect::<Vec<_>>(),
        [Succeeded, Succeeded, Denied, Succeeded, Denied]
    );
    assert!(
        calls
            .iter()
            .filter(|c| c.status == Denied)
            .all(|c| c.started_at.is_none())
    );
}

crate::both!(task_limits_share_one_history_read);
async fn task_limits_share_one_history_read(backend: Backend) {
    let started = Pause::new();
    let (save, saves) = counting("save");
    let model = ScriptedProvider::new().script(
        "lead",
        [
            Reply::call("save", json!({})).usage(Usage::new(10, 4)),
            wait_for_event().usage(Usage::new(5, 2)),
            Reply::call("save", json!({}))
                .usage(Usage::new(3, 1))
                .pause_after(0, started.clone()),
            Reply::text("Done.").usage(Usage::new(2, 1)),
        ],
    );
    let lead = agent_own("lead")
        .tool(save)
        .collaboration(Collaboration::new())
        .tool_call_limit("save", 1)
        .build()
        .unwrap();
    let Some(h) = Setup::new(2)
        .agents(one(&model, lead))
        .settings(|s| {
            s.limits.operation_max_tokens = Some(28);
            s.limits.operation_timeout = Some(std::time::Duration::from_mins(5));
        })
        .on(backend)
        .await
    else {
        return;
    };
    let first = h
        .a()
        .engine
        .start_task(stonetread_engine::TaskRequest::new(
            &"usage".into(),
            "lead",
            &person("sam"),
            "aa",
            "work",
        ))
        .await
        .unwrap();
    h.b().store.forget();
    let resumed = wake_on_peer(&h, &first).await;
    // Measure assembly before the summary and the next queue scan.
    started.entered().await;
    assert_eq!(
        h.b().store.count("runs"),
        1,
        "one history selection for all limits"
    );
    assert_eq!(
        h.b().store.count("model_calls"),
        0,
        "token totals are already on finished turns"
    );
    started.release();
    let done = tokio::time::timeout(PATIENCE, resumed.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done.result.as_deref(), Some("Done."), "{done:?}");
    assert_eq!((done.input_tokens, done.output_tokens), (20, 8));
    assert_eq!(saves.get(), 1);
}

crate::both!(task_model_budget_counts_compaction_before_an_event_wait);
async fn task_model_budget_counts_compaction_before_an_event_wait(backend: Backend) {
    let model = ScriptedProvider::new()
        .spec(ModelSpec::new().context_window(2_000))
        .script("lead", [Reply::text("summary"), wait_for_event()]);
    let lead = agent_own("lead")
        .collaboration(Collaboration::new())
        .build()
        .unwrap();
    let Some(h) = Setup::new(2)
        .agents(one(&model, lead))
        .settings(|s| s.limits.operation_max_model_calls = Some(2))
        .on(backend)
        .await
    else {
        return;
    };
    let scope = thread("compact");
    let history = (1..=30)
        .map(|i| said("sam", &format!("{i}: {}", "가".repeat(100))))
        .collect();
    h.a().engine.append(&scope, history).await.unwrap();
    let task = h
        .a()
        .engine
        .start_task(
            stonetread_engine::TaskRequest::new(
                &"compact".into(),
                "lead",
                &person("sam"),
                "compact",
                "work",
            )
            .options(TaskOptions::new().inherit_context(true)),
        )
        .await
        .unwrap();
    let resumed = wake_on_peer(&h, &task).await;
    let done = tokio::time::timeout(PATIENCE, resumed.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(
        model.requests()[0]
            .instructions()
            .starts_with("Summarize the conversation")
    );
    assert_eq!(model.requests().len(), 2);
    assert!(
        done.error
            .as_deref()
            .is_some_and(|reason| reason.contains("BUDGET_EXCEEDED")),
        "{done:?}"
    );
}

crate::both!(followup_on_the_same_instance_has_its_own_tool_limit);
async fn followup_on_the_same_instance_has_its_own_tool_limit(backend: Backend) {
    let (save, saves) = counting("save");
    let pause = Pause::new();
    let all = || {
        Reply::call(
            "wait_agent",
            json!({"tasks":[],"mode":"all","timeout_ms":60_000}),
        )
    };
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                Reply::call("spawn_agent", json!({"agent":"worker","task":"First"})),
                all(),
            ],
        )
        .script(
            "worker",
            [
                Reply::call("save", json!({})),
                Reply::text("First saved.").pause_after(0, pause.clone()),
                Reply::call("save", json!({})),
                Reply::text("Second saved."),
            ],
        );
    let lead = agent_own("lead")
        .collaboration(Collaboration::new())
        .subagent(Subagent::new("worker").description("Writes one record."))
        .build()
        .unwrap();
    let worker = agent_own("worker")
        .tool(save)
        .tool_call_limit("save", 1)
        .build()
        .unwrap();
    let Some(h) = Setup::new(1)
        .agents(one(&model, lead).agent(worker))
        .settings(|s| s.limits.operation_max_model_calls = Some(16))
        .on(backend)
        .await
    else {
        return;
    };
    let thread = "followup".into();
    let root = h
        .a()
        .engine
        .start_task(stonetread_engine::TaskRequest::new(
            &thread,
            "lead",
            &person("sam"),
            "one",
            "Save twice",
        ))
        .await
        .unwrap();
    pause.entered().await;
    wait_until("parent to wait", || async {
        root.snapshot().await.unwrap().status == TaskStatus::Waiting
    })
    .await;
    let instance = h
        .a()
        .engine
        .tasks(&thread)
        .await
        .unwrap()
        .into_iter()
        .find(|j| j.agent == "worker")
        .unwrap()
        .instance_id;
    model.queue_for(
        "lead",
        Reply::call(
            "followup_task",
            json!({"instance_id":instance,"task":"Second"}),
        ),
    );
    model.queue_for("lead", all());
    model.queue_for("lead", Reply::text("Done."));
    pause.release();
    let done = tokio::time::timeout(PATIENCE, root.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done.result.as_deref(), Some("Done."));
    let work = h
        .a()
        .engine
        .tasks(&thread)
        .await
        .unwrap()
        .into_iter()
        .filter(|j| j.instance_id == instance)
        .collect::<Vec<_>>();
    assert_eq!(work.len(), 2);
    assert_ne!(work[0].id, work[1].id);
    assert_eq!(saves.get(), 2);
}
