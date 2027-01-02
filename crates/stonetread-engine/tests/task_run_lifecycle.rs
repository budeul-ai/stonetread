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

#[tokio::test]
async fn unsupported_keyed_steering_leaves_the_mailbox_untouched() {
    use stonetread_engine::TaskInputKey;
    use stonetread_model_provider::scripted::Pause;
    let pause = Pause::new();
    let model =
        ScriptedProvider::new().script("lead", [Reply::text("Done").pause_after(0, pause.clone())]);
    let h = Harness::agents(1, parts(&model)).await;
    let by = person("sam");
    let task = h
        .a()
        .engine
        .start_task(stonetread_engine::TaskRequest::new(
            "room", "lead", &by, "one", "work",
        ))
        .await
        .unwrap();
    tokio::time::timeout(PATIENCE, pause.entered())
        .await
        .unwrap();
    // The test wrapper accepts ordinary revisions but cannot bind a key.
    let rejected = task.steer_once(&by, "key", "new message").await;
    pause.release();
    assert_eq!(rejected.unwrap_err().code(), ErrorCode::InvalidArgument);
    assert!(
        task.input_receipt(&by, TaskInputKey::steer("key"))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(task.wait().await.unwrap().status, TaskStatus::Completed);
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
        .start_task(stonetread_engine::TaskRequest::new(
            t,
            "lead",
            &by,
            "one",
            "private request",
        ))
        .await
        .unwrap();
    let result = tokio::time::timeout(PATIENCE, task.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.status, TaskStatus::Completed);
    let root = RunId::from(result.instance_id);
    let private = RunRef::new(ExecutionScope::standalone(&root), root);
    let run = engine.run_handle(&private);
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
    deleted(engine.run_handle(&private).current_status().await);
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
        .start_task(stonetread_engine::TaskRequest::new(
            t,
            "lead",
            &person("sam"),
            "late",
            "wait",
        ))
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

async fn progress_checks_deletion_after_the_last_question_read(backend: Backend) {
    let Some(h) = Harness::on(backend, 2).await else {
        return;
    };
    let scope = thread("progress");
    let by = person("sam");
    h.body
        .script("a", vec![end(stonetread_core::RunStatus::Succeeded)]);
    let run = h
        .a()
        .engine
        .run(ask(&scope, "a").requested_by(&by))
        .await
        .unwrap();
    run.wait().await.unwrap();
    h.a().store.forget();
    let hold = Hold::new();
    h.a()
        .store
        .fault_next("questions", Fault::HoldReply(hold.clone()));
    let reader = tokio::spawn(async move { run.progress(&by).await });
    hold.entered().await;
    h.b().engine.delete_thread(&scope).await.unwrap();
    hold.release();
    deleted(reader.await.unwrap());
    assert_eq!(h.a().store.count("run"), 1);
    assert_eq!(h.a().store.count("questions"), 1);
    assert_eq!(h.a().store.count("thread_heads"), 1);
}
both!(progress_checks_deletion_after_the_last_question_read);

async fn completed_task() -> (Harness, stonetread_engine::TaskHandle, ScriptedProvider) {
    let model = ScriptedProvider::new().script("lead", [Reply::text("Done.")]);
    let h = Setup::new(2)
        .agents(parts(&model))
        .engine_settings(1, |s| {
            s.worker.store_write_timeout = std::time::Duration::from_millis(50);
        })
        .memory()
        .await;
    let task = h
        .a()
        .engine
        .start_task(stonetread_engine::TaskRequest::new(
            "room",
            "lead",
            &person("sam"),
            "one",
            "work",
        ))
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

fn lookup_parts(model: &ScriptedProvider) -> Parts {
    use stonetread_core::{Tool, ToolEffect, ToolError};
    let tool = Tool::builder("lookup")
        .effect(ToolEffect::ReadOnly)
        .description("Look up an item")
        .function(|_, _| async { Ok::<_, ToolError>("private item") })
        .open();
    Parts::new(model).agent(
        agent_own("desk")
            .collaboration(Collaboration::new())
            .tool(tool)
            .build()
            .unwrap(),
    )
}

// A background task's private journal remains physically present while the
// parent is being purged. Both the contents and relationship graph are private.
async fn task_result_and_relationships_recheck_the_parent_at_return(backend: Backend) {
    let model = ScriptedProvider::new().script(
        "desk",
        [Reply::call("lookup", json!({})), Reply::text("done")],
    );
    let Some(h) = Harness::agents_on(backend, 2, lookup_parts(&model)).await else {
        return;
    };
    let scope = thread("parent");
    let t = scope.validate_conversation().unwrap();
    let by = person("reader");
    let task = h
        .a()
        .engine
        .start_task(stonetread_engine::TaskRequest::new(
            t, "desk", &by, "hold", "find",
        ))
        .await
        .unwrap();
    assert_eq!(task.wait().await.unwrap().status, TaskStatus::Completed);
    let call = task.tool_outcomes(&by).await.unwrap().remove(0);
    let pointer = task
        .tool_result(&by, &call)
        .await
        .unwrap()
        .unwrap()
        .reference;
    let run = h.a().engine.run_handle(&pointer.run);
    h.b().engine.archive_thread(&scope).await.unwrap();
    assert!(pointer.resolve(&run, Some(&by)).await.unwrap().is_some());
    assert_eq!(
        run.relations()
            .await
            .unwrap()
            .ancestors(&run.run_id)
            .unwrap()
            .len(),
        1
    );
    h.a().store.forget();
    assert!(task.tool_result(&person("other"), &call).await.is_err());
    assert!(pointer.resolve(&run, Some(&person("other"))).await.is_err());
    assert_eq!(h.a().store.count("messages"), 0);
    h.a().store.fault_next("thread_heads", Fault::Before);
    assert_eq!(
        task.tool_result(&by, &call).await.unwrap_err().code(),
        ErrorCode::StoreFailed
    );
    assert_eq!(h.a().store.count("messages"), 0);

    let response = Hold::new();
    let graph = Hold::new();
    h.a()
        .store
        .fault_later("messages", 1, Fault::HoldReply(response.clone()));
    h.a()
        .store
        .fault_next("runs", Fault::HoldReply(graph.clone()));
    let read = {
        let task = task.clone();
        let call = call.clone();
        let by = by.clone();
        tokio::spawn(async move { task.tool_result(&by, &call).await })
    };
    let links = {
        let run = run.clone();
        tokio::spawn(async move { run.relations().await })
    };
    tokio::time::timeout(PATIENCE, async {
        response.entered().await;
        graph.entered().await;
    })
    .await
    .unwrap();
    h.b().store.fault_next("purge_thread", Fault::Before);
    assert_eq!(
        h.b().engine.delete_thread(&scope).await.unwrap_err().code(),
        ErrorCode::StoreFailed
    );
    response.release();
    graph.release();
    deleted(read.await.unwrap());
    deleted(links.await.unwrap());
    deleted(task.tool_outcomes(&by).await);
    deleted(run.tool_call(&call.tool_call_id).await);
    deleted(pointer.resolve(&run, Some(&by)).await);
    h.b().engine.delete_thread(&scope).await.unwrap();
    assert!(
        run.relations().await.is_err(),
        "a purged private handle cannot describe a new, empty graph"
    );
    model.assert_done();
}
both!(task_result_and_relationships_recheck_the_parent_at_return);

async fn named_deletion_during_lookup_keeps_an_unrelated_standalone_run(backend: Backend) {
    use stonetread_core::RunRequest;
    let model = ScriptedProvider::new().script(
        "desk",
        [
            Reply::call("lookup", json!({})),
            Reply::text("first"),
            Reply::call("lookup", json!({})),
            Reply::text("second"),
        ],
    );
    let Some(h) = Harness::agents_on(backend, 2, lookup_parts(&model)).await else {
        return;
    };
    let scope = thread("shared-id");
    let by = person("reader");
    let named = h
        .a()
        .engine
        .run(
            ask(&scope, "desk")
                .run_id("named")
                .requested_by(by.clone())
                .message(said("reader", "read")),
        )
        .await
        .unwrap();
    named.wait().await.unwrap();
    let own = h
        .a()
        .engine
        .run(
            RunRequest::threadless("desk")
                .run_id("shared-id")
                .requested_by(by.clone())
                .message(said("reader", "read")),
        )
        .await
        .unwrap();
    own.wait().await.unwrap();
    let id = h.calls(&scope).await.remove(0).tool_call_id;
    let independent = h.calls(&own.scope).await.remove(0).tool_call_id;
    let held = Hold::new();
    h.a()
        .store
        .fault_next("messages", Fault::HoldReply(held.clone()));
    let reader = {
        let by = by.clone();
        tokio::spawn(async move { named.tool_result(&id, Some(&by)).await })
    };
    tokio::time::timeout(PATIENCE, held.entered())
        .await
        .unwrap();
    h.b().engine.delete_thread(&scope).await.unwrap();
    held.release();
    deleted(reader.await.unwrap());
    assert!(
        own.tool_result(&independent, Some(&by))
            .await
            .unwrap()
            .is_some()
    );
    let links = own.relations().await.unwrap();
    assert_eq!(links.ancestors(&own.run_id).unwrap(), [own.run_id]);
    model.assert_done();
}
both!(named_deletion_during_lookup_keeps_an_unrelated_standalone_run);

async fn subagent_tool_metadata_follows_its_conversation_during_purge(backend: Backend) {
    use stonetread_core::Subagent;
    let model = ScriptedProvider::new()
        .script(
            "counter",
            [
                Reply::call("delegate_task", json!({"agent":"desk","task":"Find"})),
                Reply::text("Done"),
            ],
        )
        .script(
            "desk",
            [Reply::call("lookup", json!({})), Reply::text("Found")],
        );
    let parts = lookup_parts(&model).agent(
        agent_own("counter")
            .subagent(Subagent::new("desk").description("Find"))
            .build()
            .unwrap(),
    );
    let Some(h) = Harness::agents_on(backend, 2, parts).await else {
        return;
    };
    let scope = thread("request");
    let by = person("reader");
    ran(
        &h,
        ask(&scope, "counter")
            .requested_by(by.clone())
            .message(said("reader", "Find")),
    )
    .await;
    let id = h
        .questions(&scope)
        .await
        .into_iter()
        .find_map(|q| q.body.subagent)
        .unwrap()
        .run_id;
    let run = h.a().engine.run_handle(&RunRef::threadless(id));
    let call = h.calls(&run.scope).await.remove(0).tool_call_id;
    h.b().engine.archive_thread(&scope).await.unwrap();
    assert!(run.tool_result(&call, Some(&by)).await.unwrap().is_some());
    let held = Hold::new();
    h.a()
        .store
        .fault_next("tool_calls", Fault::HoldReply(held.clone()));
    let reader = tokio::spawn(async move { run.tool_call(&call).await });
    tokio::time::timeout(PATIENCE, held.entered())
        .await
        .unwrap();
    h.b().engine.delete_thread(&scope).await.unwrap();
    held.release();
    deleted(reader.await.unwrap());
    model.assert_done();
}
both!(subagent_tool_metadata_follows_its_conversation_during_purge);

#[tokio::test]
async fn outcomes_report_parent_deletion_between_authorization_and_journal_read() {
    let (h, task, _) = completed_task().await;
    let journal = h.b().store.hold_next("task_journal");
    let outcomes = tokio::spawn(async move { task.tool_outcomes(&person("sam")).await });
    tokio::time::timeout(PATIENCE, journal.entered())
        .await
        .unwrap();
    h.a().engine.delete_thread(&thread("room")).await.unwrap();
    journal.release();
    deleted(outcomes.await.unwrap());
}
