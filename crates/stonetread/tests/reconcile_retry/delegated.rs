//! The reader asks, the register owner approves, the service checks the receipt.
use super::*;
use stonetread::RetryAccess;
use stonetread_store::testing::TestDatabase;

const CONNECTION: &str = "reading-room";

fn access<'a>(reader: &'a Author, app: &'a Fixture) -> RetryAccess<'a> {
    RetryAccess::delegated(reader, &app.owner, CONNECTION)
}

fn lead() -> Result<Agent> {
    Ok(Agent::builder("lead")
        .model("scripted:lead")
        .collaboration(Collaboration::new())
        .subagent(Subagent::new("desk").description("Check loans"))
        .build()?)
}

async fn request(
    app: &Fixture,
    rt: &Runtime,
    reader: &Author,
    child: bool,
) -> Result<(TaskHandle, TaskHandle, PendingQuestion)> {
    let owner = &app.owner;
    if child {
        app.model.queue_for(
            "lead",
            Reply::call(
                "spawn_agent",
                json!({"agent":"desk","task":"Check the return"}),
            ),
        );
        app.model.queue_for(
            "lead",
            Reply::call(
                "wait_agent",
                json!({"tasks":[],"mode":"all","timeout_ms":30000}),
            ),
        );
    }
    app.model
        .queue(Reply::call("register__receive", json!({"loan":PRIVATE})));
    let agent = if child { "lead" } else { "desk" };
    let root = rt
        .start_task(stonetread::TaskRequest::new(
            &app.thread,
            agent,
            reader,
            "ask",
            "Check the loan",
        ))
        .await?;
    let approval = timeout(WAIT, root.wait_for_questions(owner))
        .await??
        .context("missing approval")?
        .remove(0);
    assert_eq!(approval.kind, QuestionKind::Approval);
    assert_eq!(approval.requested_by.as_ref(), Some(reader));
    assert_eq!(approval.account_owner.as_ref(), Some(owner));
    let id = approval.origin.task.as_deref().context("actual task")?;
    assert_eq!(id != root.id(), child);
    let task = rt.task_handle(&app.thread, id).await?;
    let initial = task.tool_outcomes(reader).await?.remove(0);
    assert_eq!(initial.status, ToolCallStatus::AwaitingApproval);
    assert_eq!(initial.reason, None);
    assert!(
        rt.answer(&app.thread, [Answer::approve(&approval.id)], reader)
            .await
            .is_err()
    );
    rt.answer(&app.thread, [Answer::approve(&approval.id)], owner)
        .await?;
    let q = app.question(&task, QuestionKind::Retry).await?;
    assert!(q.is_observation_only());
    assert_eq!(q.origin, approval.origin);
    assert_eq!(q.tool_call_id, approval.tool_call_id);
    let pending = task.tool_outcomes(reader).await?.remove(0);
    assert_eq!(pending.tool_call_id, initial.tool_call_id);
    assert_eq!(pending.status, ToolCallStatus::AwaitingApproval);
    assert_eq!(pending.reason, Some(ToolOutcomeReason::ResultUnknown));
    assert_eq!(app.calls.load(Ordering::SeqCst), 1);
    Ok((root, task, q))
}

async fn verify_reopened(
    app: &Fixture,
    first: Arc<dyn Store>,
    second: Arc<dyn Store>,
    child: bool,
) -> Result<()> {
    let reader = Author::user("reader");
    let owner = &app.owner;
    let other = Author::user("stranger");
    let by = access(&reader, app);
    let start = app.builder()?.store(first).agent(lead()?).build().await?;
    let (root, task, q) = request(app, &start, &reader, child).await?;
    let target = task.retry_target(by, &q).await?.context("missing target")?;
    assert_eq!(target.approved_by, *owner);
    assert_eq!(target.approval.requested_by, Some(reader.clone()));
    assert_eq!(
        start
            .questions_for(&reader)
            .thread(&app.thread)
            .await?
            .items,
        []
    );
    assert_eq!(
        start.questions_for(&other).thread(&app.thread).await?.items,
        []
    );
    let (root_id, task_id) = (root.id().to_owned(), task.id().to_owned());
    start.shutdown().await;
    drop((root, task, start));

    let next = app.builder()?.store(second).agent(lead()?).build().await?;
    let root = next.task_handle(&app.thread, &root_id).await?;
    let task = next.task_handle(&app.thread, &task_id).await?;
    assert_eq!(app.question(&task, QuestionKind::Retry).await?, q);
    assert_eq!(task.retry_target(by, &q).await?.as_ref(), Some(&target));
    let read = observed()?;
    assert!(task.retry_target(&reader, &q).await?.is_none());
    assert!(task.retry_target(owner, &q).await.is_err());
    assert!(task.tool_outcomes(owner).await.is_err());
    assert!(!task.reconcile_retry(&reader, &target, &read).await?);
    assert!(task.retry_target(access(&other, app), &q).await.is_err());
    for wrong in [
        RetryAccess::delegated(&reader, &other, CONNECTION),
        RetryAccess::delegated(&reader, owner, "west-reading-room"),
    ] {
        assert!(task.retry_target(wrong, &q).await?.is_none());
        assert!(!task.reconcile_retry(wrong, &target, &read).await?);
    }
    if child {
        assert!(root.retry_target(by, &q).await?.is_none());
        assert!(!root.reconcile_retry(by, &target, &read).await?);
        app.model.queue_for("lead", Reply::text("Finished."));
    }
    assert!(
        next.answer(&app.thread, [Answer::approve(&q.id)], owner)
            .await
            .is_err()
    );
    app.model.queue(Reply::text("Please ask at the desk."));
    let (first, duplicate) = tokio::join!(
        task.reconcile_retry(by, &target, &read),
        task.reconcile_retry(by, &target, &read),
    );
    assert!(first? && duplicate?);
    assert_eq!(
        timeout(WAIT, root.wait()).await??.status,
        TaskStatus::Completed
    );
    assert!(task.reconcile_retry(by, &target, &read).await?);
    let other_read = ToolObservation::new("other", "Other return")?;
    assert!(!task.reconcile_retry(by, &target, &other_read).await?);
    let calls = task.tool_outcomes(&reader).await?;
    let [entry] = calls.as_slice() else {
        anyhow::bail!("expected one call")
    };
    assert_eq!(entry.status, ToolCallStatus::Unknown);
    let evidence = task
        .tool_observation(by, entry)
        .await?
        .context("host evidence")?;
    assert_eq!(evidence.target, target);
    assert_eq!(evidence.observation, read);
    assert!(task.tool_observation(&reader, entry).await?.is_none());
    assert!(task.tool_dispatch(&reader, entry).await.is_err());
    assert!(task.tool_dispatch(owner, entry).await.is_err());
    assert!(task.tool_observation(owner, entry).await.is_err());
    assert!(
        task.tool_observation(RetryAccess::delegated(&reader, owner, "new"), entry)
            .await?
            .is_none()
    );
    for req in app.model.requests().iter().skip(1) {
        assert_private_call_absent(&req.request, &target)?;
    }
    assert_eq!(app.calls.load(Ordering::SeqCst), 1);
    assert_eq!(next.stored_messages(&app.thread).await?, []);
    next.shutdown().await;
    app.model.assert_done();
    Ok(())
}

#[tokio::test]
async fn only_the_original_parties_can_verify_a_root_or_child_after_restart() -> Result<()> {
    for child in [false, true] {
        let app = Fixture::new();
        let store = Arc::new(app.store.clone());
        Box::pin(verify_reopened(&app, store.clone(), store, child)).await?;
    }
    Ok(())
}

#[tokio::test]
#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
async fn delegated_reconciliation_survives_reopening_mysql() -> Result<()> {
    let Some(db) = TestDatabase::create("st_retry_host").await else {
        return Ok(());
    };
    for child in [false, true] {
        let app = Fixture::new();
        Box::pin(verify_reopened(
            &app,
            Arc::new(db.store()),
            Arc::new(db.second_store().await),
            child,
        ))
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn an_ordinary_cross_owner_retry_can_also_be_checked_without_resending() -> Result<()> {
    let app = Fixture::new();
    let reader = Author::user("reader");
    let by = RetryAccess::delegated(&reader, &app.owner, "room-a");
    let runtime = app.builder_for(&reader)?.build().await?;
    app.model
        .queue(Reply::call("kiosk__receive", json!({"loan":PRIVATE})));
    let task = runtime
        .start_task(stonetread::TaskRequest::new(
            &app.thread,
            "desk",
            &reader,
            "audit",
            "Check",
        ))
        .await?;
    let q = app.question(&task, QuestionKind::Approval).await?;
    runtime
        .answer(&app.thread, [Answer::approve(&q.id)], &app.owner)
        .await?;
    let q = app.question(&task, QuestionKind::Retry).await?;
    assert!(!q.is_observation_only());
    let target = task
        .retry_target(by, &q)
        .await?
        .context("missing ordinary target")?;
    app.model.queue(Reply::text("Ask at the desk."));
    assert!(task.reconcile_retry(by, &target, &observed()?).await?);
    assert_eq!(
        timeout(WAIT, task.wait()).await??.status,
        TaskStatus::Completed
    );
    assert_private_call_absent(&app.model.requests()[1].request, &target)?;
    assert_eq!(app.calls.load(Ordering::SeqCst), 1);
    runtime.shutdown().await;
    app.model.assert_done();
    Ok(())
}

#[tokio::test]
async fn revocation_or_cancellation_stops_the_host_read() -> Result<()> {
    let app = Fixture::new();
    let reader = Author::user("reader");
    let by = access(&reader, &app);
    let current = Arc::new(AtomicBool::new(true));
    let allowed = current.clone();
    let runtime = app
        .builder()?
        .may_view_question(move |q, by| {
            std::future::ready(
                q.default_may_answer(&by)
                    && (q.kind != QuestionKind::Approval || allowed.load(Ordering::SeqCst)),
            )
        })
        .build()
        .await?;
    let (_, task, q) = request(&app, &runtime, &reader, false).await?;
    let target = task.retry_target(by, &q).await?.context("initial access")?;
    current.store(false, Ordering::SeqCst);
    assert!(task.retry_target(by, &q).await?.is_none());
    assert!(!task.reconcile_retry(by, &target, &observed()?).await?);
    current.store(true, Ordering::SeqCst);
    task.cancel().await?;
    assert!(task.retry_target(by, &q).await?.is_none());
    assert!(!task.reconcile_retry(by, &target, &observed()?).await?);
    assert_eq!(app.calls.load(Ordering::SeqCst), 1);
    runtime.shutdown().await;
    app.model.assert_done();
    Ok(())
}

#[tokio::test]
async fn access_to_just_one_card_does_not_expose_the_observation_to_the_requester() -> Result<()> {
    for visible in [QuestionKind::Approval, QuestionKind::Retry] {
        let app = Fixture::new();
        let reader = Author::user("reader");
        let by = access(&reader, &app);
        let runtime = app
            .builder()?
            .may_view_question(move |q, by| {
                std::future::ready(
                    q.default_may_answer(&by)
                        || (q.kind == visible && q.requested_by.as_ref() == Some(&by)),
                )
            })
            .build()
            .await?;
        let (_, task, q) = request(&app, &runtime, &reader, false).await?;
        let target = task.retry_target(by, &q).await?.context("missing target")?;
        app.model.queue(Reply::text("Ask at the desk."));
        assert!(task.reconcile_retry(by, &target, &observed()?).await?);
        assert_eq!(
            timeout(WAIT, task.wait()).await??.status,
            TaskStatus::Completed
        );
        assert_private_call_absent(&app.model.requests()[1].request, &target)?;
        assert_eq!(app.calls.load(Ordering::SeqCst), 1);
        runtime.shutdown().await;
        app.model.assert_done();
    }
    Ok(())
}

#[tokio::test]
async fn even_explicit_view_permission_only_applies_to_the_original_child() -> Result<()> {
    let app = Fixture::new();
    let reader = Author::user("reader");
    let by = access(&reader, &app);
    let runtime = app
        .builder()?
        .agent(lead()?)
        .may_view_question(|q, by| {
            std::future::ready(q.default_may_answer(&by) || q.requested_by.as_ref() == Some(&by))
        })
        .build()
        .await?;
    let (root, task, q) = request(&app, &runtime, &reader, true).await?;
    let original = task.snapshot().await?.instance_id;
    let target = task.retry_target(by, &q).await?.context("child target")?;
    for reply in [
        Reply::call(
            "followup_task",
            json!({"instance_id":original,"task":"Opening hours?"}),
        ),
        Reply::call("spawn_agent", json!({"agent":"desk","task":"Which floor?"})),
    ] {
        app.model.queue_for("lead", reply);
        app.model.queue_for(
            "lead",
            Reply::call(
                "wait_agent",
                json!({"tasks":[],"mode":"all","timeout_ms":30000}),
            ),
        );
    }
    app.model.queue_for("lead", Reply::text("Finished."));
    for reply in ["Please ask the owner.", "Ten to six.", "Ground floor."] {
        app.model.queue(Reply::text(reply));
    }
    assert!(task.reconcile_retry(by, &target, &observed()?).await?);
    assert_eq!(
        timeout(WAIT, root.wait()).await??.status,
        TaskStatus::Completed
    );
    let item = task.tool_outcomes(&reader).await?.remove(0);
    let mut same_instance = Vec::new();
    for view in runtime.tasks(&app.thread).await? {
        if view.parent_id.is_none() || view.id == task.id() {
            continue;
        }
        same_instance.push(view.instance_id == original);
        let different = runtime.task_handle(&app.thread, &view.id).await?;
        assert!(different.tool_observation(by, &item).await?.is_none());
        assert!(!different.reconcile_retry(by, &target, &observed()?).await?);
    }
    same_instance.sort_unstable();
    assert_eq!(same_instance, [false, true]);
    let requests = app.model.requests();
    let mut desk = requests.iter().filter(|r| r.request.model != "lead");
    let initial = desk.nth(1).context("private reply to the reader")?;
    let wire = serde_json::to_string(&initial.request)?;
    assert!(wire.contains(OBSERVATION) && wire.contains(PRIVATE));
    for other in desk.chain(requests.iter().filter(|r| r.request.model == "lead")) {
        assert_private_call_absent(&other.request, &target)?;
    }
    assert_eq!(app.calls.load(Ordering::SeqCst), 1);
    runtime.shutdown().await;
    app.model.assert_done();
    Ok(())
}
