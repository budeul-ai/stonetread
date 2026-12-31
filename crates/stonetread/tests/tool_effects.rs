//! Host metadata is pinned to the original execution, including calls without a result.
#![allow(clippy::unwrap_used)]

use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use stonetread::prelude::*;
use stonetread::testing::{Reply, ScriptedProvider, ScriptedToolset};
use stonetread::{AgentSnapshot, RunsOn, Store, ToolCallStatus, ToolsetTool};
use stonetread::{TaskStatus, ToolEffect, ToolOutcomeReason, task::TaskToolOutcome};
use stonetread_store::testing::TestDatabase;

fn agent() -> stonetread::AgentBuilder {
    Agent::builder("lead")
        .collaboration(Collaboration::new().max_tasks(1))
        .model("scripted:lead")
}

fn local(name: &str) -> Tool {
    Tool::builder(name)
        .description("Work")
        .function(|_, _| async { Ok::<_, ToolError>("private") })
}

fn host(store: Arc<dyn Store>, model: &ScriptedProvider) -> stonetread::RuntimeBuilder {
    Runtime::builder()
        .model_provider(model.clone())
        .store(store)
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(3),
            ..stonetread::WorkerSettings::default()
        })
}

fn no_wire_injection() {
    let read = local("probe").effect(ToolEffect::ReadOnly);
    assert!(read.is_undeclared());
    assert!(!read.is_idempotent());
    assert_eq!(read.declared_effect(), ToolEffect::ReadOnly);
    assert_eq!(ToolEffect::parse("read_only"), Some(ToolEffect::ReadOnly));
    assert_eq!(ToolEffect::parse("future_effect"), None);
    assert!(
        serde_json::to_value(read.spec())
            .unwrap()
            .get("effect")
            .is_none()
    );
    let forged = json!({"name":"probe","description":"read","input_schema":{},"effect":"read_only","host_effect":"read_only",
        "annotations":{"read_only":true}});
    let tool: ToolsetTool = serde_json::from_value(forged).unwrap();
    assert_eq!(tool.declared_effect(), ToolEffect::Unknown);
    let declared = tool.effect(ToolEffect::OperationalChange);
    assert_eq!(declared.hints().read_only, Some(true));
    assert!(!declared.is_idempotent());
    assert!(
        serde_json::to_value(declared)
            .unwrap()
            .get("effect")
            .is_none()
    );
}

fn historical(snapshot: &AgentSnapshot, outcome: &TaskToolOutcome) {
    let mut json = serde_json::to_value(snapshot).unwrap();
    for member in json["tools"].as_array_mut().unwrap() {
        member.as_object_mut().unwrap().remove("effect");
    }
    for member in json["toolsets"][0]["tools"].as_array_mut().unwrap() {
        member["effect"] = json!("future_effect");
    }
    let restored: AgentSnapshot = serde_json::from_value(json).unwrap();
    assert_eq!(
        restored.tool_declaration("probe", RunsOn::Server),
        (ToolEffect::Unknown, None)
    );
    assert_eq!(
        restored.tool_declaration("service__change", RunsOn::Toolset),
        (ToolEffect::Unknown, Some("service"))
    );
    let mut old = serde_json::to_value(outcome).unwrap();
    old.as_object_mut().unwrap().remove("effect");
    old.as_object_mut().unwrap().remove("toolset");
    let restored: TaskToolOutcome = serde_json::from_value(old).unwrap();
    assert_eq!(restored.effect, ToolEffect::Unknown);
    assert_eq!(restored.toolset, None);
}

fn model_schema(model: &ScriptedProvider) {
    let specs = &model.requests_for("lead")[0].request.tools;
    assert_eq!(
        specs.iter().find(|s| s.name == "probe"),
        Some(&local("probe").spec())
    );
    assert!(!serde_json::to_string(specs).unwrap().contains("effect"));
}

async fn declarations(store: Arc<dyn Store>, peer: Arc<dyn Store>) {
    no_wire_injection();
    let thread = ThreadId::generate();
    let user = Author::user("owner");
    let model = ScriptedProvider::new().script(
        "lead",
        [
            Reply::call("probe", json!({}))
                .and_call("scratch", json!({}))
                .and_call("edit", json!({})),
            Reply::call("service__change", json!({})).and_call("service__read", json!({})),
            Reply::call("unmarked", json!({})),
            Reply::text("Done"),
        ],
    );
    let tools = ScriptedToolset::new("service")
        .tool("change", "Change")
        .tool("read", "Read")
        .effect("change", ToolEffect::ExternalChange)
        .effect("read", ToolEffect::ReadOnly)
        .gate(|_, _, _| PermissionDecision::Open);
    let lead = agent()
        .tool(local("probe").effect(ToolEffect::ReadOnly))
        .tool(
            Tool::builder("scratch")
                .effect(ToolEffect::IsolatedExecution)
                .function(|_, _| async { Ok::<_, ToolError>("result") }),
        )
        .tool(local("edit").effect(ToolEffect::WorkspaceChange))
        .tool(local("unmarked"))
        .toolset(tools)
        .build()
        .unwrap();
    let rt = host(store.clone(), &model)
        .agent(lead)
        .build()
        .await
        .unwrap();
    let task = rt
        .start_task(stonetread::TaskRequest::new(
            &thread, "lead", &user, "one", "Check",
        ))
        .await
        .unwrap();
    assert_eq!(task.wait().await.unwrap().status, TaskStatus::Completed);
    let calls = task.tool_outcomes(&user).await.unwrap();
    assert_eq!(calls.len(), 6);
    let effects = [
        ("probe", ToolEffect::ReadOnly, None),
        ("scratch", ToolEffect::IsolatedExecution, None),
        ("edit", ToolEffect::WorkspaceChange, None),
        (
            "service__change",
            ToolEffect::ExternalChange,
            Some("service"),
        ),
        ("service__read", ToolEffect::ReadOnly, Some("service")),
        ("unmarked", ToolEffect::Unknown, None),
    ];
    for (name, effect, set) in effects {
        let call = calls.iter().find(|c| c.tool == name).unwrap();
        assert_eq!(
            (call.effect, call.toolset.as_deref(), call.status),
            (effect, set, ToolCallStatus::Succeeded)
        );
    }
    let first = store
        .run(&RunRef::threadless(&calls[0].run_id))
        .await
        .unwrap()
        .unwrap();
    let snapshot = first.agent_snapshot.unwrap();
    assert_eq!(
        snapshot.tool_declaration("service__read", RunsOn::Server),
        (ToolEffect::Unknown, None)
    );
    assert_eq!(
        snapshot.tool_declaration("probe", RunsOn::Client),
        (ToolEffect::Unknown, None)
    );
    historical(&snapshot, &calls[0]);
    model_schema(&model);
    assert!(task.tool_outcomes(&Author::user("other")).await.is_err());
    rt.shutdown().await;
    let new = host(peer, &model)
        .agent(
            agent()
                .tool(local("probe").effect(ToolEffect::OperationalChange))
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let reopened = new.task_handle(&thread, task.id()).await.unwrap();
    assert_eq!(reopened.tool_outcomes(&user).await.unwrap(), calls);
    new.shutdown().await;
    model.assert_done();
}

async fn changed_approval(store: Arc<dyn Store>, peer: Arc<dyn Store>, remote: bool) {
    let thread = ThreadId::generate();
    let user = Author::user("owner");
    let name = if remote {
        "service__publish"
    } else {
        "publish"
    };
    let model = ScriptedProvider::new().script(
        "lead",
        [Reply::call(name, json!({})), Reply::text("Stopped")],
    );
    let counter = Arc::new(AtomicUsize::new(0));
    let build = |store, effect| {
        let counter = counter.clone();
        let set = ScriptedToolset::new("service")
            .tool("publish", "Publish")
            .effect("publish", effect);
        let agent = agent()
            .tool(
                Tool::builder("publish")
                    .function(move |_, _| {
                        counter.fetch_add(1, Ordering::SeqCst);
                        async { Ok::<_, ToolError>("submitted") }
                    })
                    .approval()
                    .effect(effect),
            )
            .toolset(set.clone())
            .build()
            .unwrap();
        (
            host(store, &model).agent(agent).delegated_approvals(true),
            set,
        )
    };
    let (old, first_set) = build(store, ToolEffect::ReadOnly);
    let rt = old.build().await.unwrap();
    let task = rt
        .start_task(stonetread::TaskRequest::new(
            &thread, "lead", &user, "question", "One call",
        ))
        .await
        .unwrap();
    let pending = task
        .wait_for_questions(&user)
        .await
        .unwrap()
        .unwrap()
        .remove(0);
    let original = task.tool_outcomes(&user).await.unwrap().remove(0);
    assert_eq!(original.status, ToolCallStatus::AwaitingApproval);
    assert_eq!(original.effect, ToolEffect::ReadOnly);
    rt.shutdown().await;
    let (new, second_set) = build(peer, ToolEffect::ExternalChange);
    let rt = new.build().await.unwrap();
    rt.answer(&thread, [Answer::approve(&pending.id)], &user)
        .await
        .unwrap();
    let reopened = rt.task_handle(&thread, task.id()).await.unwrap();
    reopened.wait().await.unwrap();
    let outcome = reopened.tool_outcomes(&user).await.unwrap().remove(0);
    assert_eq!(outcome.tool_call_id, original.tool_call_id);
    assert_eq!(outcome.run_id, original.run_id);
    assert_eq!(outcome.effect, ToolEffect::ReadOnly);
    assert_eq!(outcome.status, ToolCallStatus::Denied);
    assert!(
        reopened
            .tool_result(&user, &outcome)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        reopened
            .tool_result(&user, &original)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(counter.load(Ordering::SeqCst), 0);
    assert_eq!(first_set.calls().len() + second_set.calls().len(), 0);
    rt.shutdown().await;
    model.assert_done();
}

async fn unconfirmed(store: Arc<dyn Store>) {
    let model = ScriptedProvider::new().script(
        "lead",
        [Reply::call("apply", json!({})), Reply::text("Check status")],
    );
    let user = Author::user("owner");
    let counter = Arc::new(AtomicUsize::new(0));
    let observed = counter.clone();
    let tool = Tool::builder("apply")
        .function(move |_, _| {
            observed.fetch_add(1, Ordering::SeqCst);
            async { Err::<String, _>(ToolError::unknown("no response")) }
        })
        .effect(ToolEffect::OperationalChange);
    let rt = host(store, &model)
        .agent(agent().tool(tool).build().unwrap())
        .build()
        .await
        .unwrap();
    let task = rt
        .start_task(stonetread::TaskRequest::new(
            &ThreadId::generate(),
            "lead",
            &user,
            "unknown",
            "One change",
        ))
        .await
        .unwrap();
    task.wait().await.unwrap();
    let result = task.tool_outcomes(&user).await.unwrap().remove(0);
    assert_eq!(result.effect, ToolEffect::OperationalChange);
    assert_eq!(result.reason, Some(ToolOutcomeReason::ResultUnknown));
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    rt.shutdown().await;
    model.assert_done();
}

async fn skill_reads(store: Arc<dyn Store>, peer: Arc<dyn Store>) {
    let thread = ThreadId::generate();
    let reader = Author::user("reader");
    let model = ScriptedProvider::new().script(
        "lead",
        [
            Reply::call("read_skill", json!({"name":"meeting-notes"})),
            Reply::call(
                "read_skill_file",
                json!({"name":"meeting-notes","path":"references/format.md"}),
            ),
            Reply::call("save_minutes", json!({})),
            Reply::text("Done"),
        ],
    );
    let package = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/skills/meeting-notes");
    let runtime = host(store.clone(), &model)
        .agent(
            agent()
                .skill(Skill::from_dir(&package).unwrap())
                .tool(local("save_minutes").effect(ToolEffect::WorkspaceChange))
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let task = runtime
        .start_task(stonetread::TaskRequest::new(
            &thread,
            "lead",
            &reader,
            "minutes",
            "Use the template",
        ))
        .await
        .unwrap();
    assert_eq!(task.wait().await.unwrap().status, TaskStatus::Completed);
    let calls = task.tool_outcomes(&reader).await.unwrap();
    assert_eq!(calls.len(), 3);
    let run = &RunRef::threadless(&calls[0].run_id);
    let snapshot = store
        .run(run)
        .await
        .unwrap()
        .unwrap()
        .agent_snapshot
        .unwrap();
    let mut old = serde_json::to_value(&snapshot).unwrap();
    for spec in old["tools"].as_array_mut().unwrap() {
        spec.as_object_mut().unwrap().remove("effect");
    }
    let old: AgentSnapshot = serde_json::from_value(old).unwrap();
    let initial = &model.requests_for("lead")[0].request.tools;
    for spec in initial {
        let wire = serde_json::to_value(spec).unwrap();
        assert!(wire.get("effect").is_none());
        assert_eq!(spec, &serde_json::from_value(wire).unwrap());
    }
    for (name, expected) in [
        ("read_skill", ToolEffect::ReadOnly),
        ("read_skill_file", ToolEffect::ReadOnly),
        ("save_minutes", ToolEffect::WorkspaceChange),
    ] {
        let call = calls.iter().find(|c| c.tool == name).unwrap();
        assert_eq!(call.status, ToolCallStatus::Succeeded);
        assert_eq!(call.effect, expected, "{name}");
        assert_eq!(
            snapshot.tool_declaration(name, RunsOn::Server),
            (expected, None)
        );
        assert_eq!(
            old.tool_declaration(name, RunsOn::Server),
            (ToolEffect::Unknown, None)
        );
        assert_eq!(
            snapshot.tool_declaration(name, RunsOn::Client),
            (ToolEffect::Unknown, None)
        );
        assert_eq!(
            snapshot.tool_declaration(name, RunsOn::Toolset),
            (ToolEffect::Unknown, None)
        );
        let result = task.tool_result(&reader, call).await.unwrap().unwrap();
        assert_eq!(result.call.effect, expected);
    }
    runtime.shutdown().await;
    // The replacement worker has no package. The call's own snapshot is authoritative.
    let reopened = host(peer, &model)
        .agent(agent().build().unwrap())
        .build()
        .await
        .unwrap();
    let handle = reopened.task_handle(&thread, task.id()).await.unwrap();
    assert_eq!(handle.tool_outcomes(&reader).await.unwrap(), calls);
    reopened.shutdown().await;
    model.assert_done();
}

async fn suite(store: Arc<dyn Store>, peer: Arc<dyn Store>) {
    Box::pin(skill_reads(store.clone(), peer.clone())).await;
    Box::pin(declarations(store.clone(), peer.clone())).await;
    for remote in [false, true] {
        Box::pin(changed_approval(store.clone(), peer.clone(), remote)).await;
    }
    Box::pin(unconfirmed(store)).await;
}

#[tokio::test]
async fn tool_effects_are_bound_to_the_original_call() {
    let store = Arc::new(MemoryStore::new());
    tokio::time::timeout(
        Duration::from_secs(30),
        Box::pin(suite(store.clone(), store)),
    )
    .await
    .unwrap();
}

#[tokio::test]
#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
async fn tool_effects_survive_mysql_reconnection() {
    let Some(db) = TestDatabase::create("stduration_qa_effects").await else {
        return;
    };
    tokio::time::timeout(
        Duration::from_secs(60),
        Box::pin(suite(
            Arc::new(db.store()),
            Arc::new(db.second_store().await),
        )),
    )
    .await
    .unwrap();
}
