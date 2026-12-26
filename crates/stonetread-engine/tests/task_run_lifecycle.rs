//! A deleted conversation can still have task and run rows between purge chunks.
#![allow(clippy::unwrap_used)]
mod support;

use serde_json::json;
use stonetread_core::{Collaboration, ErrorCode, ExecutionScope, RunId, RunRef, TaskStatus};
use stonetread_model_provider::scripted::{Reply, ScriptedProvider};
use support::*;

fn parts(model: &ScriptedProvider) -> Parts {
    Parts::new(model).agent(
        agent_own("lead")
            .collaboration(Collaboration::new())
            .build()
            .unwrap(),
    )
}

fn deleted<T>(result: stonetread_core::Result<T>) {
    assert_eq!(
        result.err().map(|e| e.code()),
        Some(ErrorCode::ThreadDeleted)
    );
}

async fn task_reads_stop_at_deletion_before_purge(backend: Backend) {
    let model = ScriptedProvider::new().script("lead", [Reply::text("private answer")]);
    let Some(h) = Harness::agents_on(backend, 2, parts(&model)).await else {
        return;
    };
    let scope = thread("room");
    let t = scope.validate_conversation().unwrap();
    let by = person("sam");
    let engine = &h.a().engine;
    let task = engine
        .start_task(t, "lead".into(), &by, "one", "private request")
        .await
        .unwrap();
    let result = tokio::time::timeout(PATIENCE, task.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.status, TaskStatus::Completed);
    let root = RunId::from(result.instance_id);
    let private = RunRef::new(ExecutionScope::standalone(&root), root);
    let run = engine.run_handle(&private).await.unwrap();
    h.b().engine.archive_thread(&scope).await.unwrap();
    assert_eq!(
        task.snapshot().await.unwrap().result.as_deref(),
        Some("private answer")
    );
    assert_eq!(run.wait().await.unwrap().text(), "private answer");
    h.b().store.fault_next("purge_thread", Fault::Before);
    assert_eq!(
        h.b().engine.delete_thread(&scope).await.unwrap_err().code(),
        ErrorCode::StoreFailed
    );
    assert!(
        h.base
            .team_store()
            .unwrap()
            .team(task.id())
            .await
            .unwrap()
            .is_some()
    );
    deleted(task.snapshot().await);
    deleted(task.wait().await);
    deleted(engine.task_handle(t, task.id()).await);
    deleted(engine.tasks(t).await);
    deleted(engine.wait_tasks(t, &[task.id().into()], &by).await);
    deleted(run.wait().await);
    deleted(run.current_status().await);
    deleted(engine.run_handle(&private).await);
    h.b().engine.delete_thread(&scope).await.unwrap();
    assert!(
        h.base
            .team_store()
            .unwrap()
            .team(task.id())
            .await
            .unwrap()
            .is_none()
    );
}
both!(task_reads_stop_at_deletion_before_purge);

async fn delete_retry_purges_a_task_admitted_after_the_stop_scan(backend: Backend) {
    let model = ScriptedProvider::new().script(
        "lead",
        [Reply::call(
            "wait_agent",
            json!({"tasks":[],"mode":"any","timeout_ms":60000}),
        )],
    );
    let Some(h) = Harness::agents_on(backend, 2, parts(&model)).await else {
        return;
    };
    let scope = thread("late");
    let t = scope.validate_conversation().unwrap();
    h.a().engine.append(&scope, vec![]).await.unwrap();
    let hold = h.a().store.hold_next("delete_thread");
    h.a().store.fault_next("purge_thread", Fault::Before);
    let owner = h.a().engine.clone();
    let deleting = scope.clone();
    let delete = tokio::spawn(async move { owner.delete_thread(&deleting).await });
    hold.entered().await;
    let task = h
        .b()
        .engine
        .start_task(t, "lead".into(), &person("sam"), "late", "wait")
        .await
        .unwrap();
    wait_until("task to park", || async {
        task.snapshot().await.unwrap().status == TaskStatus::Waiting
    })
    .await;
    hold.release();
    assert_eq!(
        delete.await.unwrap().unwrap_err().code(),
        ErrorCode::StoreFailed
    );
    let teams = h.base.team_store().unwrap();
    assert!(teams.team(task.id()).await.unwrap().unwrap().active);
    h.b().engine.delete_thread(&scope).await.unwrap();
    assert!(teams.team(task.id()).await.unwrap().is_none());
    let private = ExecutionScope::standalone(&RunId::from(task.id()));
    assert_empty(&h.runs(&private).await);
    assert_empty(&h.messages(&private).await);
}
both!(delete_retry_purges_a_task_admitted_after_the_stop_scan);

async fn run_wait_rechecks_deletion_after_reading_the_result(backend: Backend) {
    let model = ScriptedProvider::new().script("lead", [Reply::text("old answer")]);
    let Some(h) = Harness::agents_on(backend, 2, parts(&model)).await else {
        return;
    };
    let scope = thread("race");
    let run = h
        .a()
        .engine
        .run(ask(&scope, "lead").message(said("sam", "work")))
        .await
        .unwrap();
    assert_eq!(run.wait().await.unwrap().text(), "old answer");
    h.a().store.forget();
    let hold = Hold::new();
    h.a()
        .store
        .fault_next("messages", Fault::HoldReply(hold.clone()));
    let waiter = tokio::spawn(async move { run.wait().await });
    hold.entered().await;
    h.b().engine.delete_thread(&scope).await.unwrap();
    hold.release();
    deleted(waiter.await.unwrap());
    assert_eq!(h.a().store.count("questions"), 1);
}
both!(run_wait_rechecks_deletion_after_reading_the_result);

async fn completed_task() -> (Harness, stonetread_engine::TaskHandle, ScriptedProvider) {
    let model = ScriptedProvider::new().script("lead", [Reply::text("Done.")]);
    let h = Setup::new(2)
        .agents(parts(&model))
        .engine_settings(1, |s| {
            s.store_write_timeout = std::time::Duration::from_millis(50);
        })
        .memory()
        .await;
    let task = h
        .a()
        .engine
        .start_task(&"room".into(), "lead".into(), &person("sam"), "one", "work")
        .await
        .unwrap();
    assert_eq!(task.wait().await.unwrap().status, TaskStatus::Completed);
    let reader = h
        .b()
        .engine
        .task_handle(task.thread_id(), task.id())
        .await
        .unwrap();
    (h, reader, model)
}

#[tokio::test]
async fn a_stalled_task_read_is_dropped_and_retried() {
    let (h, task, _) = completed_task().await;
    let held = h.b().store.hold_next("team");
    let result = tokio::time::timeout(std::time::Duration::from_secs(3), task.wait())
        .await
        .expect("stalled task read never retried")
        .unwrap();
    assert!(held.was_entered());
    assert_eq!(result.status, TaskStatus::Completed);
}

#[tokio::test]
async fn a_transient_task_read_failure_does_not_abort_a_dependent_run() {
    let (h, task, model) = completed_task().await;
    model.queue_for("lead", Reply::text("Follow-up."));
    let reader = h.b();
    reader.store.fault_next("team", Fault::Before);
    let ids = [task.id().to_owned()];
    let by = person("sam");
    let seen = reader
        .engine
        .wait_tasks(task.thread_id(), &ids, &by)
        .await
        .unwrap();
    assert_eq!(seen[0].id, task.id());
    reader.store.fault_next("team", Fault::Before);
    let request = ask(&thread("room"), "lead")
        .message(said("sam", "Follow up"))
        .wait_for([&task]);
    let run = reader.engine.run(request).await.unwrap();
    assert_eq!(run.wait().await.unwrap().text(), "Follow-up.");
    assert_eq!(reader.store.count("request_run"), 1);
}

#[tokio::test]
async fn shutdown_releases_a_dependency_wait_stuck_in_the_store() {
    let (h, task, _) = completed_task().await;
    let held = h.b().store.hold_next("team");
    let engine = h.b().engine.clone();
    let request = ask(&thread("room"), "lead")
        .requested_by(person("sam"))
        .wait_for([&task]);
    let waiter = tokio::spawn(async move { engine.run(request).await });
    held.entered().await;
    h.b().engine.shutdown().await;
    let error = tokio::time::timeout(std::time::Duration::from_secs(3), waiter)
        .await
        .expect("stalled wait outlived shutdown")
        .unwrap()
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::ShutDown);
    assert_eq!(h.b().store.count("request_run"), 0);
}

#[tokio::test]
async fn question_wait_retries_a_stalled_team_read() {
    let (h, task, _) = completed_task().await;
    let held = h.b().store.hold_next("team");
    let answer = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        task.wait_for_questions(&person("sam")),
    )
    .await
    .expect("question wait did not retry")
    .unwrap();
    assert!(held.was_entered());
    assert!(answer.is_none());
}

#[tokio::test]
async fn task_wait_does_not_reread_completed_roots_when_visibility_check_fails() {
    let (h, task, _) = completed_task().await;
    let reader = h.b();
    reader.store.forget();
    reader.store.fault_next("thread_heads", Fault::Before);
    let ids = [task.id().to_owned()];
    let by = person("sam");
    let seen = reader
        .engine
        .wait_tasks(task.thread_id(), &ids, &by)
        .await
        .unwrap();
    assert_eq!(seen[0].id, task.id());
    assert_eq!(reader.store.count("team"), 1);
    assert_eq!(reader.store.count("thread_heads"), 2);
}
