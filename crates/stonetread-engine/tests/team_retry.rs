//! A worker can lose ownership between the start of a collaboration command,
//! the committed change to its task tree and the result in the journal.
#![allow(clippy::unwrap_used)]

mod support;

use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use stonetread_core::{
    Collaboration, ExecutionScope, Message, Outcome, PermissionDecision, RunId, Subagent,
    ToolCallStatus,
};
use stonetread_model_provider::scripted::{Reply, ScriptedProvider};
use support::*;

const PAST_LEASE: Duration = Duration::from_secs(17);

fn launch_parts(model: &ScriptedProvider) -> Parts {
    Parts::new(model)
        .agent(agent_own("chat").background_agent("lead").build().unwrap())
        .agent(
            agent_own("lead")
                .collaboration(Collaboration::new())
                .build()
                .unwrap(),
        )
}

fn launch_script() -> ScriptedProvider {
    ScriptedProvider::new().script(
        "chat",
        [
            Reply::call("start_task", json!({"instruction":"Research."})),
            Reply::text("Acknowledged."),
        ],
    )
}

async fn launch(backend: Backend, after_commit: bool, revoke: bool) {
    let model = launch_script();
    if !revoke {
        model.queue_for("lead", Reply::text("Private answer."));
    }
    let denied = Arc::new(AtomicBool::new(false));
    let changed = denied.clone();
    let parts = launch_parts(&model).gate(move |call, _| {
        assert_eq!(call.name, "start_task");
        Ok(if changed.load(Ordering::SeqCst) {
            PermissionDecision::deny("no longer permitted")
        } else {
            PermissionDecision::Open
        })
    });
    let Some(h) = Harness::agents_on(backend, 2, parts).await else {
        return;
    };
    let scope = thread("chat");
    let id = scope.validate_conversation().unwrap();
    let paused = Hold::new();
    let (method, fault) = if after_commit {
        ("update_tool_calls", Fault::Hold(paused.clone()))
    } else {
        ("start_tool_calls", Fault::HoldReply(paused.clone()))
    };
    h.a().store.fault_next(method, fault);
    let handle = h
        .a()
        .engine
        .run(ask(&scope, "chat").message(Message::user("Run it.").author(person("sam"))))
        .await
        .unwrap();
    paused.entered().await;
    let before = h.b().engine.tasks(id).await.unwrap();
    assert_eq!(before.len(), usize::from(after_commit));
    if after_commit {
        // The write committed but the foreground tool result is still missing.
        let retry = h.b().engine.run_handle(&handle.run_ref());
        let linked = retry.launched_tasks(id, &person("sam")).await.unwrap();
        assert_eq!(linked.len(), 1);
        assert_eq!(linked[0].id(), before[0].id);
        let origin = linked[0].origin(&person("sam")).await.unwrap().unwrap();
        assert_eq!(origin.run, handle.run_ref());
        assert_eq!(origin.source.unwrap().seq, 1);
        h.a()
            .sweep_until("original task completed", || async {
                h.a().engine.tasks(id).await.unwrap()[0]
                    .status
                    .is_terminal()
            })
            .await;
    }
    denied.store(revoke, Ordering::SeqCst);
    h.a().kill();
    h.advance(PAST_LEASE);
    h.b().tick_sweep().await;
    let task = h.b().engine.run_handle(&handle.run_ref());
    let outcome = tokio::time::timeout(PATIENCE, task.wait())
        .await
        .unwrap()
        .unwrap();
    paused.release();
    assert_eq!(outcome.outcome, Outcome::Succeeded);
    let row = calls_named(&h, &scope, "start_task").await.remove(0);
    let tasks = h.b().engine.tasks(id).await.unwrap();
    let recovered = task.launched_tasks(id, &person("sam")).await.unwrap();
    assert_eq!(recovered.len(), tasks.len());
    if let Some(root) = recovered.first() {
        let origin = root.origin(&person("sam")).await.unwrap().unwrap();
        assert_eq!(origin.call, row.tool_call_id);
    }
    let seen = results(&model.requests_for("chat")[1]);
    let answer = &seen[0].1;
    if revoke {
        assert_empty(&tasks);
        assert_eq!((row.status, row.retries), (ToolCallStatus::Unknown, 0));
        assert!(answer.contains("no longer permitted"), "{answer}");
    } else {
        assert_eq!(
            (row.status, row.retries),
            (ToolCallStatus::Succeeded, 1),
            "{answer}"
        );
        assert_eq!(tasks.len(), 1);
        if let Some(old) = before.first() {
            assert_eq!(tasks[0].id, old.id);
        }
        assert!(answer.contains(&tasks[0].id), "{answer}");
        assert!(!answer.contains("Private answer."));
        h.b()
            .sweep_until("background completion", || async {
                h.b().engine.tasks(id).await.unwrap()[0]
                    .status
                    .is_terminal()
            })
            .await;
    }
    model.assert_done();
}

async fn a_launch_started_before_takeover_is_retried(backend: Backend) {
    launch(backend, false, false).await;
}
both!(a_launch_started_before_takeover_is_retried);

async fn a_committed_launch_is_reattached_once(backend: Backend) {
    launch(backend, true, false).await;
}
both!(a_committed_launch_is_reattached_once);

// Both decisions are individually permitted. Neither can substitute a new
// destination for a call whose task committed before the worker lost its lease.
async fn a_committed_launch_cannot_be_retargeted(backend: Backend) {
    use stonetread_engine::{BackgroundDecision, TaskRequest};
    for changed in [("elsewhere", "lead"), ("display", "replacement")] {
        let model = launch_script();
        model.queue_for("lead", Reply::text("Private answer."));
        let takeover = Arc::new(AtomicBool::new(false));
        let second = takeover.clone();
        let mut parts = Parts::new(&model)
            .agent(agent_own("chat").background_agent("desk").build().unwrap())
            .resolver(TestResolver::with(vec![
                agent_own("lead").build().unwrap(),
                agent_own("replacement").build().unwrap(),
            ]));
        parts.lead_policy = Some(Arc::new(|_, _, _| {
            Box::pin(async { Ok(Some(Collaboration::new().max_tasks(1))) })
        }));
        parts.background = Some(Arc::new(move |call| {
            let (thread, lead) = if second.load(Ordering::SeqCst) {
                changed
            } else {
                ("display", "lead")
            };
            Box::pin(async move {
                Ok(Some(BackgroundDecision::start(TaskRequest::new(
                    thread,
                    lead,
                    &call.requested_by,
                    "visit",
                    "Research.",
                ))))
            })
        }));
        let Some(h) = Harness::agents_on(backend, 2, parts).await else {
            return;
        };
        let paused = Hold::new();
        h.a()
            .store
            .fault_next("update_tool_calls", Fault::Hold(paused.clone()));
        let scope = thread("chat");
        let by = person("sam");
        let run = h
            .a()
            .engine
            .run(ask(&scope, "chat").message(Message::user("Run it.").author(&by)))
            .await
            .unwrap();
        paused.entered().await;
        let display = stonetread_core::ThreadId::from("display");
        let submitted = h
            .b()
            .engine
            .task_for_request(&display, "visit", &by)
            .await
            .unwrap()
            .unwrap();
        h.a()
            .sweep_until("original task completed", || async {
                submitted.snapshot().await.unwrap().status.is_terminal()
            })
            .await;
        let origin = submitted.origin(&by).await.unwrap().unwrap();
        assert_eq!(origin.run, run.run_ref());
        takeover.store(true, Ordering::SeqCst);
        h.a().kill();
        h.advance(PAST_LEASE);
        h.b().tick_sweep().await;
        let recovered = h.b().engine.run_handle(&run.run_ref());
        let answer = tokio::time::timeout(PATIENCE, recovered.wait())
            .await
            .unwrap()
            .unwrap();
        paused.release();
        assert_eq!(answer.outcome, Outcome::Succeeded);
        let call = calls_named(&h, &scope, "start_task").await.remove(0);
        assert_eq!(call.tool_call_id, origin.call);
        assert_eq!((call.status, call.retries), (ToolCallStatus::Failed, 1));
        let roots = recovered.launched_tasks(&display, &by).await.unwrap();
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].id(), submitted.id());
        assert_eq!(roots[0].snapshot().await.unwrap().agent, "lead");
        assert_eq!(h.b().engine.tasks(&display).await.unwrap().len(), 1);
        assert_empty(&h.b().engine.tasks(&"elsewhere".into()).await.unwrap());
        assert_eq!(model.requests_for("lead").len(), 1);
        assert!(model.requests_for("replacement").is_empty());
        model.assert_done();
    }
}
both!(a_committed_launch_cannot_be_retargeted);

async fn a_revoked_gate_prevents_replayed_launch(backend: Backend) {
    launch(backend, false, true).await;
}
both!(a_revoked_gate_prevents_replayed_launch);

/// Repeated sweeps signal a busy worker once. Its retry must still run if the
/// original read fails after the last signal and there are no more sweeps.
#[tokio::test]
async fn team_sweeps_coalesce_without_losing_a_wake_up() {
    let model = ScriptedProvider::new().script("lead", [Reply::text("Done.")]);
    let h = Harness::agents(1, launch_parts(&model)).await;
    let first = Hold::new();
    h.a().store.fault_next(
        "run",
        Fault::HoldThenRefuse(first.clone(), stonetread_core::ErrorCode::StoreFailed),
    );
    let root = h
        .a()
        .engine
        .start_task(stonetread_engine::TaskRequest::new(
            "team",
            "lead",
            &person("sam"),
            "request",
            "Start.",
        ))
        .await
        .unwrap();
    first.entered().await;
    let retry = h.a().store.hold_next("run");
    for _ in 0..3 {
        h.a().tick_sweep().await;
        tokio::task::yield_now().await;
    }
    assert!(
        !retry.was_entered(),
        "no concurrent admission check for this root"
    );
    first.release();
    retry.entered().await;
    retry.release();
    let done = tokio::time::timeout(PATIENCE, root.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done.result.as_deref(), Some("Done."));
    model.assert_done();
}

#[tokio::test]
async fn a_stalled_team_worker_cannot_admit_after_shutdown() {
    for immediate in [false, true] {
        let h = Setup::new(1)
            .agents(launch_parts(&ScriptedProvider::new()))
            .settings(|s| s.worker.shutdown_timeout = Duration::from_millis(50))
            .memory()
            .await;
        let held = h.a().store.hold_next("run");
        let task = h
            .a()
            .engine
            .start_task(stonetread_engine::TaskRequest::new(
                "team",
                "lead",
                &person("sam"),
                "request",
                "Start.",
            ))
            .await
            .unwrap();
        held.entered().await;
        if immediate {
            h.a().engine.shutdown_now();
        } else {
            tokio::time::timeout(Duration::from_secs(3), h.a().engine.shutdown())
                .await
                .unwrap();
        }
        held.release();
        tokio::task::yield_now().await;
        let run = stonetread_core::RunRef::threadless(task.id());
        assert!(h.base.run(&run).await.unwrap().is_none());
    }
}

/// A committed start is already leased, even while the team worker still awaits
/// its reply. Shutdown must hand it off without consuming the only allowed attempt.
async fn shutdown_hands_over_a_team_start_with_an_outstanding_reply(backend: Backend) {
    for immediate in [false, true] {
        let model = ScriptedProvider::new().script("lead", [Reply::text("Done.")]);
        let Some(h) = Setup::new(2)
            .agents(launch_parts(&model))
            .settings(|s| {
                s.worker.shutdown_timeout = Duration::from_millis(50);
                s.worker.max_attempts = 1;
            })
            .on(backend)
            .await
        else {
            return;
        };
        let held = Hold::new();
        h.a()
            .store
            .fault_next("start_run", Fault::HoldReply(held.clone()));
        let thread = "team".into();
        let task = h
            .a()
            .engine
            .start_task(stonetread_engine::TaskRequest::new(
                &thread,
                "lead",
                &person("sam"),
                "request",
                "Start.",
            ))
            .await
            .unwrap();
        held.entered().await;
        let run = stonetread_core::RunRef::threadless(task.id());
        assert_eq!(h.run(&run).await.attempt, 1);
        if immediate {
            h.a().engine.shutdown_now();
        } else {
            tokio::time::timeout(Duration::from_secs(3), h.a().engine.shutdown())
                .await
                .expect("shutdown must not wait for the start reply");
        }
        tokio::time::timeout(
            Duration::from_secs(3),
            wait_until("team handover", || async {
                h.run(&run).await.lease_handed_over
            }),
        )
        .await
        .expect("release the committed attempt before its reply arrives");
        h.advance(Duration::from_secs(2));
        h.b().tick_sweep().await;
        held.release();
        let resumed = h.b().engine.task_handle(&thread, task.id()).await.unwrap();
        let result = tokio::time::timeout(PATIENCE, resumed.wait())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.result.as_deref(), Some("Done."));
        let finished = h.run(&run).await;
        assert_eq!((finished.attempt, finished.failed_attempts), (2, 0));
        assert_eq!(model.requests_for("lead").len(), 1);
    }
}
both!(
    shutdown_hands_over_a_team_start_with_an_outstanding_reply,
    threads
);

/// Another team write can win between reading a queued task and admitting its run.
/// With no periodic sweeps, the original scheduler must retry that reservation itself.
async fn stale_admission_reloads_the_team_without_a_sweep(backend: Backend) {
    let model = ScriptedProvider::new().script("lead", [Reply::text("Done.")]);
    let Some(h) = Harness::agents_on(backend, 1, launch_parts(&model)).await else {
        return;
    };
    let admission = h.a().store.hold_next("run");
    let root = h
        .a()
        .engine
        .start_task(stonetread_engine::TaskRequest::new(
            "team",
            "lead",
            &person("sam"),
            "request",
            "Start.",
        ))
        .await
        .unwrap();
    admission.entered().await;
    // Advance the revision without changing the reservation or waking a second scheduler.
    let teams = h.base.team_store().unwrap();
    let row = teams.team(root.id()).await.unwrap().unwrap();
    assert!(teams.save_team(row, vec![], &|_| vec![]).await.unwrap());
    admission.release();

    let finished = tokio::time::timeout(PATIENCE, root.wait())
        .await
        .expect("the stale reservation should be retried without a sweep")
        .unwrap();
    assert_eq!(finished.result.as_deref(), Some("Done."));
    assert_eq!(model.requests_for("lead").len(), 1);
}
both!(stale_admission_reloads_the_team_without_a_sweep);

async fn private_spawn_recovers_its_original_child(backend: Backend) {
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                Reply::call("spawn_agent", json!({"agent":"worker","task":"Research."})),
                Reply::call(
                    "wait_agent",
                    json!({"tasks":[],"mode":"all","timeout_ms":60000}),
                ),
                Reply::text("Done."),
            ],
        )
        .script("worker", [Reply::text("Found.")]);
    let parts = Parts::new(&model)
        .agent(
            agent_own("lead")
                .collaboration(Collaboration::new())
                .subagent(Subagent::new("worker").description("Check."))
                .build()
                .unwrap(),
        )
        .agent(agent_own("worker").build().unwrap());
    let Some(h) = Harness::agents_on(backend, 2, parts).await else {
        return;
    };
    let thread = "team".into();
    let paused = h.a().store.hold_next("update_tool_calls");
    let root = h
        .a()
        .engine
        .start_task(stonetread_engine::TaskRequest::new(
            &thread,
            "lead",
            &person("sam"),
            "request",
            "Start.",
        ))
        .await
        .unwrap();
    paused.entered().await;
    let jobs = h.b().engine.tasks(&thread).await.unwrap();
    assert_eq!(jobs.len(), 2);
    let child = jobs.iter().find(|t| t.parent_id.is_some()).unwrap();
    h.a()
        .sweep_until("original child completed", || async {
            h.a()
                .engine
                .tasks(&thread)
                .await
                .unwrap()
                .iter()
                .any(|t| t.id == child.id && t.status.is_terminal())
        })
        .await;
    h.a().kill();
    h.advance(PAST_LEASE);
    h.b()
        .sweep_until("resumed team", || async {
            h.b()
                .engine
                .tasks(&thread)
                .await
                .unwrap()
                .iter()
                .all(|t| t.status.is_terminal())
        })
        .await;
    paused.release();
    let scope = ExecutionScope::standalone(&RunId::from(root.id()));
    let row = calls_named(&h, &scope, "spawn_agent").await.remove(0);
    assert_eq!((row.status, row.retries), (ToolCallStatus::Succeeded, 1));
    let seen = results(&model.requests_for("lead")[1]);
    assert!(seen[0].1.contains(&child.id));
    assert_eq!(h.b().engine.tasks(&thread).await.unwrap().len(), 2);
    model.assert_done();
}
both!(private_spawn_recovers_its_original_child);

/// The first worker is paused, not killed. A late reply to `start_tool_calls`
/// must not let it commit a spawn after its replacement has refused the call.
async fn a_stale_worker_cannot_spawn_after_a_revoked_gate(backend: Backend) {
    let model = ScriptedProvider::new().script(
        "lead",
        [
            Reply::call("spawn_agent", json!({"agent":"worker","task":"Research."})),
            Reply::text("Done."),
        ],
    );
    let revoked = Arc::new(AtomicBool::new(false));
    let changed = revoked.clone();
    let parts = Parts::new(&model)
        .agent(
            agent_own("lead")
                .collaboration(Collaboration::new())
                .subagent(Subagent::new("worker").description("Check."))
                .build()
                .unwrap(),
        )
        .agent(agent_own("worker").build().unwrap())
        .gate(move |call, _| {
            assert_eq!(call.name, "spawn_agent");
            Ok(if changed.load(Ordering::SeqCst) {
                PermissionDecision::deny("no longer permitted")
            } else {
                PermissionDecision::Open
            })
        });
    let Some(h) = Harness::agents_on(backend, 2, parts).await else {
        return;
    };
    let thread = "team".into();
    let paused = Hold::new();
    h.a()
        .store
        .fault_next("start_tool_calls", Fault::HoldReply(paused.clone()));
    let late_result = h.a().store.hold_next("update_tool_calls");
    let replacement = h.b().store.hold_next("begin_step");
    let root = h
        .a()
        .engine
        .start_task(stonetread_engine::TaskRequest::new(
            &thread,
            "lead",
            &person("sam"),
            "request",
            "Start.",
        ))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(15), paused.entered())
        .await
        .unwrap();
    revoked.store(true, Ordering::SeqCst);
    h.advance(PAST_LEASE);
    h.b().tick_sweep().await;
    tokio::time::timeout(Duration::from_secs(15), replacement.entered())
        .await
        .unwrap();
    let scope = ExecutionScope::standalone(&RunId::from(root.id()));
    let row = calls_named(&h, &scope, "spawn_agent").await.remove(0);
    assert_eq!((row.status, row.retries), (ToolCallStatus::Unknown, 0));
    paused.release();
    tokio::time::timeout(Duration::from_secs(15), late_result.entered())
        .await
        .unwrap();
    assert_eq!(h.b().engine.tasks(&thread).await.unwrap().len(), 1);
    late_result.release();
    replacement.release();
    h.b()
        .sweep_until("team completion", || async {
            root.snapshot().await.unwrap().status.is_terminal()
        })
        .await;
    let seen = results(&model.requests_for("lead")[1]);
    assert!(seen[0].1.contains("no longer permitted"));
    model.assert_done();
}
both!(a_stale_worker_cannot_spawn_after_a_revoked_gate);

/// Rebinding an ordinary chat to another team between attempts cannot redirect
/// the original instruction, even if both leads are still registered.
#[tokio::test]
async fn takeover_rejects_a_different_background_lead() {
    let model = ScriptedProvider::new().script(
        "chat",
        [Reply::call(
            "start_task",
            json!({"instruction":"For the original lead."}),
        )],
    );
    let chat = |target: &str| agent_own("chat").background_agent(target).build().unwrap();
    let resolver = TestResolver::with(vec![chat("lead")]);
    let parts = Parts::new(&model)
        .agent(
            agent_own("lead")
                .collaboration(Collaboration::new())
                .build()
                .unwrap(),
        )
        .agent(
            agent_own("other")
                .collaboration(Collaboration::new())
                .build()
                .unwrap(),
        )
        .resolver(resolver.clone());
    let h = Setup::new(2).agents(parts).memory().await;
    let scope = thread("chat");
    let paused = Hold::new();
    h.a()
        .store
        .fault_next("start_tool_calls", Fault::HoldReply(paused.clone()));
    let handle = h
        .a()
        .engine
        .run(ask(&scope, "chat").message(Message::user("Run it.").author(person("sam"))))
        .await
        .unwrap();
    paused.entered().await;
    h.a().kill();
    resolver.set(vec![chat("other")]);
    h.advance(PAST_LEASE);
    h.b().tick_sweep().await;
    let run = h.b().engine.run_handle(&handle.run_ref());
    let result = tokio::time::timeout(PATIENCE, run.wait())
        .await
        .unwrap()
        .unwrap();
    paused.release();
    assert!(matches!(
        result.outcome,
        Outcome::Failed(ref error) if error.code() == stonetread_core::ErrorCode::AgentSetupFailed
    ));
    assert_empty(
        &h.b()
            .engine
            .tasks(scope.validate_conversation().unwrap())
            .await
            .unwrap(),
    );
}
