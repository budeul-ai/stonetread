use super::*;
use stonetread::Outcome;
use stonetread::{ErrorCode, RunRef};

const RETURN: &str = "register__receive";

pub(super) struct Register(pub Arc<AtomicUsize>, pub Author);

impl Toolset for Register {
    fn name(&self) -> &'static str {
        "register"
    }
    fn allows_unknown_retry(&self) -> bool {
        false
    }
    fn account_owner(&self) -> Option<&Author> {
        Some(&self.1)
    }
    fn account(&self) -> Option<&'static str> {
        Some("reading-room")
    }
    fn list_tools<'a>(
        &'a self,
        start: &'a RunStart,
    ) -> BoxFuture<'a, Result<ToolsetListing, ToolsetCallError>> {
        Box::pin(async {
            let tools = [
                "receive",
                "ordinary",
                "final",
                "automatic",
                "remember",
                "hold",
                "changed",
            ]
            .map(|name| {
                let tool = ToolsetTool::builder(name)
                    .input_schema(loan_schema())
                    .effect(ToolEffect::ExternalChange);
                let withdrawn =
                    name == "changed" && start.standalone_root() != Some(start.run_id());
                let tool = if name == "ordinary" || withdrawn {
                    tool
                } else {
                    tool.observe_only_on_unknown()
                };
                // Even an idempotent member cannot send again.
                tool.build().idempotent(true)
            });
            Ok(ToolsetListing::new(tools))
        })
    }
    fn gate(&self, tool: &ToolsetTool, _: &Value, _: &ToolContext) -> PermissionDecision {
        match tool.name() {
            "automatic" => PermissionDecision::Open,
            "remember" => PermissionDecision::approval("Return?")
                .remember("returns")
                .upto(Remember::Thread),
            _ => PermissionDecision::approval("Return?"),
        }
    }
    fn call<'a>(
        &'a self,
        call: ToolsetCall,
        cx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<ToolsetOutput, ToolsetCallError>> {
        Box::pin(async move {
            if call.tool == "final" {
                cx.forbid_unknown_retry();
            }
            self.0.fetch_add(1, Ordering::SeqCst);
            if call.tool == "hold" {
                return std::future::pending().await;
            }
            Err(ToolsetCallError::Unknown("disconnected".into()))
        })
    }
}

#[tokio::test]
async fn cancelling_a_pending_check_does_not_resolve_the_first_attempt() -> Result<()> {
    let app = Fixture::new();
    Box::pin(check_cancellation(&app, app.builder()?.build().await?)).await
}

#[tokio::test]
#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
async fn cancelling_a_pending_check_preserves_the_unknown_result_on_mysql() -> Result<()> {
    let Some(db) = stonetread_store::testing::TestDatabase::create("st_retry_cancel").await else {
        return Ok(());
    };
    let app = Fixture::new();
    let rt = app.builder()?.store(db.store()).build().await?;
    Box::pin(check_cancellation(&app, rt)).await
}

async fn check_cancellation(app: &Fixture, rt: Runtime) -> Result<()> {
    let (task, target) = app.pending(&rt, "stop", RETURN).await?;
    assert!(target.retry.is_observation_only());
    let pending = task.tool_outcomes(&app.owner).await?.remove(0);
    assert_eq!(pending.effect, ToolEffect::ExternalChange);
    assert_eq!(
        Some(&pending.tool_call_id),
        target.retry.tool_call_id.as_ref()
    );
    assert_eq!(pending.status, ToolCallStatus::AwaitingApproval);
    assert_eq!(pending.reason, Some(ToolOutcomeReason::ResultUnknown));
    task.cancel().await?;
    assert_eq!(task.snapshot().await?.status, TaskStatus::Cancelled);
    // The call may still be awaiting cleanup when task cancellation commits.
    let stopped = task.tool_outcomes(&app.owner).await?.remove(0);
    assert_eq!(stopped.tool_call_id, pending.tool_call_id);
    assert_eq!(stopped.reason, pending.reason);
    assert!(task.tool_observation(&app.owner, &stopped).await?.is_none());
    assert_eq!(app.calls.load(Ordering::SeqCst), 1);
    rt.shutdown().await;
    app.model.assert_done();
    Ok(())
}

#[tokio::test]
async fn restart_rejects_every_resend_and_accepts_one_host_read() -> Result<()> {
    let app = Fixture::new();
    let owner = &app.owner;
    let first = app.builder()?.build().await?;
    let (task, target) = app.pending(&first, "one", RETURN).await?;
    let question = &target.retry;
    assert!(!target.approval.is_observation_only());
    assert!(question.is_observation_only());
    assert!(question.message.contains("cannot be sent again"));
    assert!(question.remember.is_none());
    let id = task.id().to_owned();
    first.shutdown().await;
    drop((first, task));

    let next = app
        .builder()?
        .may_view_question(|_, _| std::future::ready(true))
        .may_answer(|_, _, _| std::future::ready(true))
        .build()
        .await?;
    let task = next.task_handle(&app.thread, &id).await?;
    let run = RunRef::new(&target.run.scope, &question.run_id);
    let admin = Author::user("admin");
    for by in [owner, &admin] {
        for answer in [
            Answer::approve(&question.id),
            Answer::reply(&question.id, json!({"approved":true})),
        ] {
            let refused = next.answer(&app.thread, [answer.clone()], by).await;
            assert_eq!(
                refused.err().context("resend allowed")?.code(),
                ErrorCode::InvalidArgument
            );
            assert!(
                next.run_handle(&run)
                    .await
                    .unwrap()
                    .answer([answer], by)
                    .await
                    .is_err()
            );
        }
    }
    assert_eq!(app.question(&task, QuestionKind::Retry).await?, *question);
    let read = observed()?;
    assert!(task.reconcile_retry(&admin, &target, &read).await.is_err());
    let mut forged = target.clone();
    forged.retry.response_schema = None;
    assert!(!task.reconcile_retry(owner, &forged, &read).await?);
    assert_eq!(
        task.retry_target(owner, question).await?.as_ref(),
        Some(&target)
    );
    app.model.queue(Reply::text(FINAL));
    assert!(task.reconcile_retry(owner, &target, &read).await?);
    assert!(task.reconcile_retry(owner, &target, &read).await?);
    app.completed(&task).await?;
    assert!(
        next.answer(&app.thread, [Answer::approve(&question.id)], owner)
            .await
            .is_err()
    );
    let call = task.tool_outcomes(owner).await?.remove(0);
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert_eq!(call.reason, Some(ToolOutcomeReason::ResultUnknown));
    assert!(task.tool_result(owner, &call).await?.is_none());
    let verified = task.tool_observation(owner, &call).await?.context("read")?;
    assert_eq!(verified.observation, read);
    check_records(&app, &verified).await?;
    check_model_input(&app, question)?;
    assert_eq!(app.calls.load(Ordering::SeqCst), 1);
    next.shutdown().await;
    app.model.assert_done();
    Ok(())
}

#[tokio::test]
async fn only_the_marked_one_time_owner_approval_can_wait() -> Result<()> {
    let app = Fixture::new();
    let rt = app.builder()?.build().await?;
    let owner = &app.owner;
    for (key, tool) in [
        ("unmarked", "register__ordinary"),
        ("veto", "register__final"),
        ("open", "register__automatic"),
        ("remember", "register__remember"),
        ("grant", "register__remember"),
    ] {
        app.model.queue(Reply::call(tool, json!({"loan":PRIVATE})));
        app.model.queue(Reply::text("Not verified"));
        let task = rt
            .start_task(
                stonetread::TaskRequest::new(&app.thread, "desk", owner, key, "Return")
                    .options(TaskOptions::new().reuse_thread_grants(true)),
            )
            .await?;
        if !matches!(key, "grant" | "open") {
            let q = app.question(&task, QuestionKind::Approval).await?;
            let answer = Answer::approve(&q.id);
            let answer = if key == "remember" {
                answer.remember(Remember::Thread)
            } else {
                answer
            };
            rt.answer(&app.thread, [answer], owner).await?;
        }
        assert!(
            timeout(WAIT, task.wait_for_questions(owner))
                .await??
                .is_none()
        );
        let call = task.tool_outcomes(owner).await?.remove(0);
        assert_eq!(call.status, ToolCallStatus::Unknown);
        assert!(task.tool_observation(owner, &call).await?.is_none());
    }
    assert_eq!(app.calls.load(Ordering::SeqCst), 5);
    rt.shutdown().await;
    app.model.assert_done();
    Ok(())
}

#[tokio::test]
async fn the_approval_cannot_outlive_a_changed_host_policy() -> Result<()> {
    let app = Fixture::new();
    let rt = app.builder()?.build().await?;
    app.model
        .queue(Reply::call("register__changed", json!({"loan":PRIVATE})));
    app.model.queue(Reply::text("Check the updated policy."));
    let task = rt
        .start_task(stonetread::TaskRequest::new(
            &app.thread,
            "desk",
            &app.owner,
            "old",
            "Return",
        ))
        .await?;
    let q = app.question(&task, QuestionKind::Approval).await?;
    rt.answer(&app.thread, [Answer::approve(&q.id)], &app.owner)
        .await?;
    assert!(
        timeout(WAIT, task.wait_for_questions(&app.owner))
            .await??
            .is_none()
    );
    let call = task.tool_outcomes(&app.owner).await?.remove(0);
    assert_eq!(call.status, ToolCallStatus::Denied);
    assert_eq!(app.calls.load(Ordering::SeqCst), 0);
    rt.shutdown().await;
    app.model.assert_done();
    Ok(())
}

#[tokio::test]
async fn an_ordinary_conversation_cannot_park_a_private_observation() -> Result<()> {
    let app = Fixture::new();
    let rt = app.builder()?.build().await?;
    app.model
        .queue(Reply::call(RETURN, json!({"loan":PRIVATE})));
    app.model.queue(Reply::text("Check manually."));
    let request = RunRequest::new(&app.thread, "desk")
        .requested_by(app.owner.clone())
        .message(Message::user("Return the folio").author(app.owner.clone()));
    let Outcome::Interrupted(asks) = rt.run(request).await?.wait().await?.outcome else {
        anyhow::bail!("expected initial approval")
    };
    assert_eq!(asks[0].kind, QuestionKind::Approval);
    let carrier = rt
        .answer(&app.thread, [Answer::approve(&asks[0].id)], &app.owner)
        .await?;
    assert_eq!(carrier.wait().await?.outcome, Outcome::Succeeded);
    assert_eq!(app.calls.load(Ordering::SeqCst), 1);
    rt.shutdown().await;
    app.model.assert_done();
    Ok(())
}

#[tokio::test]
async fn only_the_approved_child_can_accept_the_host_read_after_restart() -> Result<()> {
    let app = Fixture::new();
    let lead = Agent::builder("lead")
        .model("scripted:lead")
        .collaboration(Collaboration::new())
        .subagent(Subagent::new("desk").description("Check loans"))
        .build()?;
    let rt = app.builder()?.agent(lead.clone()).build().await?;
    app.model.queue_for(
        "lead",
        Reply::call("spawn_agent", json!({"agent":"desk","task":"Return"})),
    );
    app.model.queue_for(
        "lead",
        Reply::call(
            "wait_agent",
            json!({"tasks":[],"mode":"all","timeout_ms":30000}),
        ),
    );
    app.model
        .queue_for("lead", Reply::text("Register checked."));
    app.model
        .queue(Reply::call(RETURN, json!({"loan":PRIVATE})));
    app.model.queue(Reply::text(FINAL));
    let root = rt
        .start_task(stonetread::TaskRequest::new(
            &app.thread,
            "lead",
            &app.owner,
            "child",
            "Check the desk",
        ))
        .await?;
    let q = timeout(WAIT, root.wait_for_questions(&app.owner))
        .await??
        .context("child approval")?
        .remove(0);
    let child_id = q.origin.task.as_deref().context("assigned child")?;
    assert_ne!(child_id, root.id());
    assert_eq!(q.kind, QuestionKind::Approval);
    rt.answer(&app.thread, [Answer::approve(&q.id)], &app.owner)
        .await?;
    let owner = &app.owner;
    let child = rt.task_handle(&app.thread, child_id).await?;
    let wait = app.question(&child, QuestionKind::Retry).await?;
    assert!(wait.is_observation_only());
    assert_eq!(wait.origin, q.origin);
    let target = child.retry_target(owner, &wait).await?.context("target")?;
    let id = root.id().to_owned();
    rt.shutdown().await;
    drop((root, child, rt));

    let next = app.builder()?.agent(lead).build().await?;
    let root = next.task_handle(&app.thread, &id).await?;
    let child = next.task_handle(&app.thread, child_id).await?;
    assert!(
        next.answer(&app.thread, [Answer::approve(&wait.id)], owner)
            .await
            .is_err()
    );
    assert!(root.retry_target(owner, &wait).await?.is_none());
    let read = observed()?;
    assert!(!root.reconcile_retry(owner, &target, &read).await?);
    let mut changed = target.clone();
    changed.retry.origin.task = Some(id);
    assert!(!child.reconcile_retry(owner, &changed, &read).await?);
    assert_eq!(
        child.retry_target(owner, &wait).await?,
        Some(target.clone())
    );
    assert!(child.reconcile_retry(owner, &target, &read).await?);
    assert!(child.reconcile_retry(owner, &target, &read).await?);
    app.completed(&child).await?;
    assert_eq!(
        timeout(WAIT, root.wait()).await??.status,
        TaskStatus::Completed
    );
    let calls = child.tool_outcomes(owner).await?;
    let [call] = calls.as_slice() else {
        anyhow::bail!("expected only the approved call")
    };
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert!(child.tool_result(owner, call).await?.is_none());
    assert_eq!(
        child
            .tool_observation(owner, call)
            .await?
            .context("read")?
            .observation,
        read
    );
    assert!(root.tool_observation(owner, call).await?.is_none());
    assert_eq!(app.calls.load(Ordering::SeqCst), 1);
    next.shutdown().await;
    app.model.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_worker_lost_during_delivery_leaves_the_same_call_for_verification() -> Result<()> {
    let app = Fixture::new();
    let owner = &app.owner;
    let old = app.builder()?.manual_ticks().build().await?;
    app.model
        .queue(Reply::call("register__hold", json!({"loan":PRIVATE})));
    let task = old
        .start_task(stonetread::TaskRequest::new(
            &app.thread,
            "desk",
            owner,
            "handoff",
            "Return",
        ))
        .await?;
    let approval = app.question(&task, QuestionKind::Approval).await?;
    old.answer(&app.thread, [Answer::approve(&approval.id)], owner)
        .await?;
    timeout(WAIT, async {
        while app.calls.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    old.test_control().kill().await;
    drop(old);
    app.clock.advance(Duration::from_secs(20));
    let new = app.builder()?.build().await?;
    let next = new.task_handle(&app.thread, task.id()).await?;
    new.test_control().tick_sweep().await;
    let question = app.question(&next, QuestionKind::Retry).await?;
    assert!(question.is_observation_only());
    let target = next
        .retry_target(owner, &question)
        .await?
        .context("recovered attempt")?;
    assert_eq!(target.approval, approval);
    app.model.queue(Reply::text(FINAL));
    assert!(next.reconcile_retry(owner, &target, &observed()?).await?);
    app.completed(&next).await?;
    assert_eq!(app.calls.load(Ordering::SeqCst), 1);
    new.shutdown().await;
    app.model.assert_done();
    Ok(())
}

#[tokio::test]
async fn revoked_expired_declined_and_cancelled_waits_never_accept_late_evidence() -> Result<()> {
    for action in ["revoked", "expired", "declined", "cancelled"] {
        let app = Fixture::new();
        let owner = &app.owner;
        let visible = Arc::new(AtomicBool::new(true));
        let access = visible.clone();
        let rt = app
            .builder()?
            .manual_ticks()
            .may_view_question(move |q, by| {
                std::future::ready(
                    q.default_may_answer(&by)
                        && (q.kind != QuestionKind::Approval || access.load(Ordering::SeqCst)),
                )
            })
            .build()
            .await?;
        let (task, target) = app.pending(&rt, action, RETURN).await?;
        let question = &target.retry;
        assert!(question.is_observation_only());
        match action {
            "revoked" => {
                visible.store(false, Ordering::SeqCst);
                assert!(task.retry_target(owner, question).await?.is_none());
                assert!(!task.reconcile_retry(owner, &target, &observed()?).await?);
                task.cancel().await?;
            }
            "expired" => {
                app.model.queue(Reply::text("Check manually"));
                app.clock.advance(Duration::from_secs(61));
                assert!(!task.reconcile_retry(owner, &target, &observed()?).await?);
                rt.test_control().tick_sweep().await;
            }
            "declined" => {
                app.model.queue(Reply::text("Check manually"));
                rt.answer(&app.thread, [Answer::reject(&question.id)], owner)
                    .await?;
            }
            _ => task.cancel().await?,
        }
        let done = timeout(WAIT, task.wait()).await??;
        if matches!(action, "expired" | "declined") {
            assert_eq!(done.result.as_deref(), Some("Check manually"));
            let requests = app.model.requests();
            let Some(ChatMessage::Tool { content, .. }) = requests[1].messages().last() else {
                anyhow::bail!("expected original tool result")
            };
            assert!(content.contains("verification") && !content.contains("run it again"));
        }
        assert!(task.retry_target(owner, question).await?.is_none());
        assert!(!task.reconcile_retry(owner, &target, &observed()?).await?);
        let call = task.tool_outcomes(owner).await?.remove(0);
        assert_eq!(call.reason, Some(ToolOutcomeReason::ResultUnknown));
        assert!(task.tool_observation(owner, &call).await?.is_none());
        assert_eq!(app.calls.load(Ordering::SeqCst), 1);
        rt.shutdown().await;
        app.model.assert_done();
    }
    Ok(())
}
