//! A lost acknowledgement and a later host read are distinct records.
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;
use stonetread::model::{ChatMessage, ModelRequest};
use stonetread::prelude::*;
use stonetread::store::{MessageQuery, QuestionQuery, ToolCallQuery};
use stonetread::testing::{Reply, ScriptedProvider};
use stonetread::{
    AllowedBy, ClockOffset, QuestionStatus, Role, RuntimeBuilder, Store, ToolCallStatus, Toolset,
    ToolsetCall, ToolsetCallError, ToolsetListing, ToolsetOutput, ToolsetTool,
    store::{RetryTarget, ToolObservation, VerifiedToolObservation},
};
use stonetread::{
    GrantQuery, PendingQuestion, QuestionKind, Remember, RunStart, TaskSnapshot, TaskStatus,
    ToolCallId, ToolEffect, ToolOutcomeReason, callbacks::BoxFuture,
};
use tokio::time::timeout;

#[path = "reconcile_retry/delegated.rs"]
mod delegated;
#[path = "reconcile_retry/observe_only.rs"]
mod observe_only;

const WAIT: Duration = Duration::from_secs(15);
const OBSERVATION: &str = "Return R-462 is in the register";
const FINAL: &str = "The register lists R-462. The original reply was lost.";
const PRIVATE: &str = "private return routing note";
const NOTICE: &str = "The original reply is unknown. Do not repeat the action. \
                      The host checked this current state:\n";

fn loan_schema() -> Value {
    json!({"type":"object","properties":{"loan":{"type":"string"}},"required":["loan"]})
}

struct Fixture {
    store: MemoryStore,
    clock: ClockOffset,
    model: ScriptedProvider,
    thread: ThreadId,
    owner: Author,
    calls: Arc<AtomicUsize>,
}

impl Fixture {
    fn new() -> Self {
        let clock = ClockOffset::new();
        Self {
            store: MemoryStore::with_clock(clock.clone()),
            clock,
            model: ScriptedProvider::new(),
            thread: ThreadId::generate(),
            owner: Author::user("librarian"),
            calls: Arc::default(),
        }
    }

    fn builder(&self) -> Result<RuntimeBuilder> {
        self.builder_for(&self.owner)
    }

    fn builder_for(&self, requester: &Author) -> Result<RuntimeBuilder> {
        let calls = self.calls.clone();
        let tool = Tool::builder("check_in")
            .description("Check in a folio")
            .input_schema(loan_schema())
            .effect(ToolEffect::ExternalChange)
            .function(move |cx, _| {
                assert!(cx.approved_by().is_some());
                assert_eq!(cx.requested_by(), cx.approved_by());
                calls.fetch_add(1, Ordering::SeqCst);
                std::future::ready(Err::<String, _>(ToolError::unknown("reader disconnected")))
            })
            .gate(|_, _| {
                PermissionDecision::approval("File return?")
                    .remember("register")
                    .upto(Remember::Thread)
            });
        Ok(Runtime::builder()
            .store(self.store.clone())
            .clock(self.clock.clone())
            .model_provider(self.model.clone())
            .worker(stonetread::WorkerSettings {
                flush_interval: Duration::from_millis(2),
                ..stonetread::WorkerSettings::default()
            })
            .limits(stonetread::ExecutionLimits {
                operation_timeout: Some(Duration::from_secs(300)),
                question_timeout: Some(Duration::from_secs(60)),
                ..stonetread::ExecutionLimits::default()
            })
            .delegated_approvals(true)
            .agent(
                Agent::builder("desk")
                    .model("scripted")
                    .collaboration(Collaboration::new())
                    .tool(tool)
                    .toolset(Kiosk {
                        calls: self.calls.clone(),
                        owner: self.owner.clone(),
                        requester: requester.clone(),
                    })
                    .toolset(observe_only::Register(
                        self.calls.clone(),
                        self.owner.clone(),
                    ))
                    .build()?,
            ))
    }

    async fn question(&self, task: &TaskHandle, kind: QuestionKind) -> Result<PendingQuestion> {
        let batch = timeout(WAIT, task.wait_for_questions(&self.owner))
            .await??
            .context("task ended before its question")?;
        let [q] = batch.as_slice() else {
            anyhow::bail!("expected one question")
        };
        assert_eq!(q.kind, kind);
        assert_eq!(q.origin.task.as_deref(), Some(task.id()));
        assert_eq!(task.snapshot().await?.status, TaskStatus::WaitingInput);
        Ok(q.clone())
    }

    async fn pending(
        &self,
        rt: &Runtime,
        key: &str,
        tool: &str,
    ) -> Result<(TaskHandle, RetryTarget)> {
        self.model.queue(Reply::call(tool, json!({"loan":PRIVATE})));
        let task = rt
            .start_task(TaskRequest::new(
                &self.thread,
                "desk",
                &self.owner,
                key,
                "Check in",
            ))
            .await?;
        let approval = self.question(&task, QuestionKind::Approval).await?;
        assert!(task.retry_target(&self.owner, &approval).await?.is_none());
        let continuation = rt
            .answer(&self.thread, [Answer::approve(&approval.id)], &self.owner)
            .await?;
        let retry = self.question(&task, QuestionKind::Retry).await?;
        assert_eq!(retry.run_id, continuation.run_id);
        assert_ne!(approval.run_id, retry.run_id);
        assert_eq!(approval.origin, retry.origin);
        assert_eq!(approval.tool_call_id, retry.tool_call_id);
        assert_ne!(approval.id, retry.id);
        assert_eq!(approval.arguments, retry.arguments);
        let target = task
            .retry_target(&self.owner, &retry)
            .await?
            .context("missing target")?;
        assert_eq!(target.approval, approval);
        assert_eq!(target.retry, retry);
        assert_eq!(target.run.run_id, approval.run_id);
        assert_eq!(target.approved_by, self.owner);
        assert!(target.approved_at <= target.started_at && target.started_at <= target.reported_at);
        assert!(!format!("{target:?}").contains(PRIVATE));
        Ok((task, target))
    }

    async fn completed(&self, task: &TaskHandle) -> Result<TaskSnapshot> {
        let view = timeout(WAIT, task.wait()).await??;
        assert_eq!(view.status, TaskStatus::Completed);
        assert_eq!(view.result.as_deref(), Some(FINAL));
        assert!(task.wait_for_questions(&self.owner).await?.is_none());
        Ok(view)
    }
}

struct Kiosk {
    calls: Arc<AtomicUsize>,
    owner: Author,
    requester: Author,
}
impl Toolset for Kiosk {
    fn name(&self) -> &'static str {
        "kiosk"
    }
    fn account(&self) -> Option<&'static str> {
        Some("room-a")
    }
    fn account_owner(&self) -> Option<&Author> {
        Some(&self.owner)
    }
    fn list_tools<'a>(
        &'a self,
        _: &'a RunStart,
    ) -> BoxFuture<'a, Result<ToolsetListing, ToolsetCallError>> {
        Box::pin(async {
            Ok(ToolsetListing::new([ToolsetTool::builder("receive")
                .description("Receive the folio at the desk")
                .effect(ToolEffect::ExternalChange)
                .input_schema(loan_schema())
                .build()]))
        })
    }
    fn call<'a>(
        &'a self,
        call: ToolsetCall,
        cx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<ToolsetOutput, ToolsetCallError>> {
        Box::pin(async move {
            assert_eq!(call.tool, "receive");
            assert_eq!(cx.requested_by(), Some(&self.requester));
            assert_eq!(cx.approved_by(), Some(&self.owner));
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(ToolsetCallError::Unknown("kiosk offline".into()))
        })
    }
}

fn observed() -> Result<ToolObservation> {
    Ok(ToolObservation::new("register:42.v1", OBSERVATION)?)
}

async fn check_records(app: &Fixture, verified: &VerifiedToolObservation) -> Result<()> {
    let target = &verified.target;
    let call = target.retry.tool_call_id.as_ref().context("call")?;
    let scope = &target.run.scope;
    let questions = app
        .store
        .questions(&QuestionQuery::new(scope).tool_call(call))
        .await?;
    assert_eq!(questions.len(), 2);
    let first = questions
        .iter()
        .find(|q| q.question_id == target.approval.id)
        .context("approval")?;
    let second = questions
        .iter()
        .find(|q| q.question_id == target.retry.id)
        .context("retry")?;
    assert_eq!(first.status, QuestionStatus::Answered);
    assert_eq!(first.answered_by.as_ref(), Some(&app.owner));
    assert_eq!(first.answered_at, Some(target.approved_at));
    assert_eq!(second.status, QuestionStatus::Cancelled);
    assert!(
        second.answer.is_none() && second.answered_by.is_none() && second.answered_at.is_none()
    );
    let calls = app
        .store
        .tool_calls(&ToolCallQuery::new(scope).ids([call]))
        .await?;
    let [entry] = calls.as_slice() else {
        anyhow::bail!("expected one persisted call")
    };
    assert_eq!(entry.retries, 0);
    assert_eq!(entry.allowed_by, Some(AllowedBy::Approval));
    assert_eq!(entry.status, ToolCallStatus::Unknown);
    assert_eq!(entry.result_seq, Some(verified.result_seq));
    assert!(verified.result_seq > entry.message_seq);
    let messages = app
        .store
        .messages(&MessageQuery::new(scope).roles([Role::Tool]))
        .await?;
    let [message] = messages.as_slice() else {
        anyhow::bail!("expected one observation")
    };
    assert_eq!(message.seq, verified.result_seq);
    assert_eq!(message.tool_call_id.as_ref(), Some(call));
    assert_eq!(message.content, format!("{NOTICE}{OBSERVATION}"));
    assert!(!message.visible);
    assert!(message.run_id.is_none());
    Ok(())
}

fn check_model_input(app: &Fixture, question: &PendingQuestion) -> Result<()> {
    let requests = app.model.requests();
    assert_eq!(requests.len(), 2);
    let messages = requests[1].messages();
    assert_eq!(
        messages
            .iter()
            .filter(|m| matches!(m, ChatMessage::Tool { .. }))
            .count(),
        1
    );
    for m in messages {
        if let ChatMessage::User { content, .. } = m {
            assert!(!content.contains(OBSERVATION) && !content.contains(NOTICE));
        }
    }
    let Some(ChatMessage::Tool {
        content,
        tool_call_id,
        ..
    }) = messages.last()
    else {
        anyhow::bail!("expected private tool message")
    };
    assert_eq!(content, &format!("{NOTICE}{OBSERVATION}"));
    assert_eq!(
        tool_call_id,
        question.tool_call_id.as_ref().context("call id")?.as_str()
    );
    Ok(())
}

// Inspect the whole wire request, including tool-call arguments, hidden user
// messages and instructions. A tool result check alone misses those channels.
fn assert_private_call_absent(request: &ModelRequest, target: &RetryTarget) -> Result<()> {
    let raw = serde_json::to_string(request)?;
    let note = observed()?;
    for marker in [
        PRIVATE,
        OBSERVATION,
        NOTICE.trim_end(),
        &target.revision,
        &note.revision,
    ] {
        assert!(
            !raw.contains(marker),
            "private call reached another context"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_pending_retry_survives_restart_and_yields_one_private_observation() -> Result<()> {
    let app = Fixture::new();
    let owner = &app.owner;
    let first = app.builder()?.build().await?;
    let (task, target) = app.pending(&first, "loan", "check_in").await?;
    let pending = task.tool_outcomes(owner).await?.remove(0);
    assert_eq!(pending.status, ToolCallStatus::AwaitingApproval);
    assert_eq!(pending.reason, Some(ToolOutcomeReason::ResultUnknown));
    assert!(task.tool_observation(owner, &pending).await?.is_none());
    let sent = task
        .tool_dispatch(owner, &pending)
        .await?
        .context("initial submission")?;
    assert_eq!(sent.approved_by.as_ref(), Some(owner));
    assert_eq!(Some(&sent.arguments), target.approval.arguments.as_ref());
    let id = task.id().to_owned();
    first.shutdown().await;
    drop((first, task));

    let next = app.builder()?.build().await?;
    let task = next.task_handle(&app.thread, &id).await?;
    let question = app.question(&task, QuestionKind::Retry).await?;
    assert_eq!(
        next.questions_for(owner).thread(&app.thread).await?.items,
        std::slice::from_ref(&question)
    );
    assert_eq!(
        task.retry_target(owner, &question).await?.as_ref(),
        Some(&target)
    );
    app.model.queue(Reply::text(FINAL));
    let note = observed()?;
    assert!(task.reconcile_retry(owner, &target, &note).await?);
    assert!(task.reconcile_retry(owner, &target, &note).await?);
    let done = app.completed(&task).await?;
    assert_eq!(done.id, id);
    assert_eq!(
        next.questions_for(owner).thread(&app.thread).await?.items,
        []
    );
    assert_eq!(
        next.grants(GrantQuery::new().thread(&app.thread)).await?,
        []
    );
    assert!(task.retry_target(owner, &question).await?.is_none());
    assert!(
        next.answer(&app.thread, [Answer::approve(&question.id)], owner)
            .await
            .is_err()
    );
    let usage = task.usage(owner).await?;
    let [made, attempt, report] = usage.run_ids.as_slice() else {
        anyhow::bail!("expected three turns")
    };
    assert_eq!(made, &target.run.run_id);
    assert_eq!(attempt, &question.run_id);
    assert!(report != made && report != attempt);
    check_model_input(&app, &question)?;
    let outcome = task.tool_outcomes(owner).await?.remove(0);
    assert_eq!(outcome.run_id, *made);
    assert_eq!(outcome.status, ToolCallStatus::Unknown);
    assert_eq!(outcome.reason, Some(ToolOutcomeReason::ResultUnknown));
    assert!(task.tool_result(owner, &outcome).await?.is_none());
    assert!(task.tool_observation(owner, &pending).await?.is_none());
    let proof = task
        .tool_observation(owner, &outcome)
        .await?
        .context("observation")?;
    assert_eq!(proof.target, target);
    assert_eq!(proof.observation, note);
    for hidden in [PRIVATE, OBSERVATION, &note.revision] {
        assert!(!format!("{proof:?}").contains(hidden));
        assert!(!serde_json::to_string(&outcome)?.contains(hidden));
    }
    check_records(&app, &proof).await?;
    assert_eq!(next.stored_messages(&app.thread).await?, []);
    let message = task.publish_result(owner).await?;
    next.shutdown().await;
    drop((task, next));

    let reopened = app.builder()?.build().await?;
    let task = reopened.task_handle(&app.thread, &id).await?;
    assert!(task.reconcile_retry(owner, &target, &note).await?);
    let last = task
        .tool_observation(owner, &outcome)
        .await?
        .context("restored observation")?;
    assert_eq!(last.revision, proof.revision);
    assert_eq!(last.result_seq, proof.result_seq);
    assert_eq!(last.target, target);
    assert_eq!(task.publish_result(owner).await?, message);
    let rows = reopened.stored_messages(&app.thread).await?;
    let [row] = rows.as_slice() else {
        anyhow::bail!("expected one report")
    };
    assert_eq!(row.id, message);
    assert_eq!(row.content, FINAL);
    assert_eq!(task.usage(owner).await?.run_ids, usage.run_ids);
    assert_eq!(app.calls.load(Ordering::SeqCst), 1);
    reopened.shutdown().await;
    app.model.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_different_owner_run_arguments_or_task_cannot_close_the_retry() -> Result<()> {
    let app = Fixture::new();
    let rt = app.builder()?.build().await?;
    let owner = &app.owner;
    let (task, target) = app.pending(&rt, "archive-a", "check_in").await?;
    let (other, second) = app.pending(&rt, "archive-b", "check_in").await?;
    let stranger = Author::user("reader");
    let proof = observed()?;
    assert!(task.retry_target(&stranger, &target.retry).await.is_err());
    assert!(
        task.reconcile_retry(&stranger, &target, &proof)
            .await
            .is_err()
    );
    assert!(task.retry_target(owner, &second.retry).await?.is_none());
    assert!(!task.reconcile_retry(owner, &second, &proof).await?);
    assert!(!other.reconcile_retry(owner, &target, &proof).await?);
    let mut wrong = target.retry.clone();
    wrong.run_id = RunId::generate();
    assert!(task.retry_target(owner, &wrong).await?.is_none());
    let mut wrong = target.retry.clone();
    wrong.arguments = Some(json!({"loan":"another-copy"}).to_string());
    assert!(task.retry_target(owner, &wrong).await?.is_none());
    let mut attempts = vec![target.clone(); 7];
    attempts[0].run.run_id = RunId::generate();
    attempts[1].run.scope = second.run.scope.clone();
    attempts[2].approval.arguments = wrong.arguments;
    attempts[3].retry = second.retry.clone();
    attempts[4].approved_by = stranger.clone();
    attempts[5].revision.push('0');
    attempts[6].approval.origin.task = Some(other.id().to_owned());
    for altered in attempts {
        assert!(!task.reconcile_retry(owner, &altered, &proof).await?);
    }
    // Both fields are readable by a host. Mutating a valid object must not
    // bypass the constructor's checks when a store commits the observation.
    let mut invalid = proof.clone();
    invalid.content.clear();
    assert!(
        task.reconcile_retry(owner, &target, &invalid)
            .await
            .is_err()
    );
    let mut invalid = proof.clone();
    invalid.revision.push('/');
    assert!(
        task.reconcile_retry(owner, &target, &invalid)
            .await
            .is_err()
    );
    assert_eq!(
        app.question(&task, QuestionKind::Retry).await?,
        target.retry
    );
    assert_eq!(
        app.question(&other, QuestionKind::Retry).await?,
        second.retry
    );
    assert_eq!(
        rt.questions_for(owner)
            .thread(&app.thread)
            .await?
            .items
            .len(),
        2
    );
    app.model.queue(Reply::text(FINAL));
    assert!(task.reconcile_retry(owner, &target, &proof).await?);
    app.completed(&task).await?;
    assert_eq!(
        app.question(&other, QuestionKind::Retry).await?,
        second.retry
    );
    let outcome = task.tool_outcomes(owner).await?.remove(0);
    assert!(other.tool_observation(owner, &outcome).await?.is_none());
    assert!(task.tool_observation(&stranger, &outcome).await.is_err());
    let mut selectors = vec![outcome.clone(); 5];
    selectors[0].origin.path.clear();
    selectors[1].run_id = RunId::generate();
    selectors[2].tool_call_id = ToolCallId::from("other-call");
    selectors[3].effect = ToolEffect::ReadOnly;
    selectors[4].toolset = Some("kiosk".into());
    for wrong in selectors {
        assert!(task.tool_observation(owner, &wrong).await?.is_none());
    }
    other.cancel().await?;
    assert_eq!(app.calls.load(Ordering::SeqCst), 2);
    rt.shutdown().await;
    app.model.assert_done();
    Ok(())
}

#[tokio::test]
async fn concurrent_hosts_keep_one_observation_and_do_not_overwrite_it() -> Result<()> {
    let app = Fixture::new();
    let owner = &app.owner;
    let rt = app.builder()?.build().await?;
    let peer = app.builder()?.build().await?;
    let (task, target) = app.pending(&rt, "room-a", "kiosk__receive").await?;
    assert_eq!(target.approval.account.as_deref(), Some("room-a"));
    assert_eq!(target.approval.account_owner.as_ref(), Some(owner));
    assert_eq!(target.retry.toolset.as_deref(), Some("kiosk"));
    let second = peer.task_handle(&app.thread, task.id()).await?;
    let a = observed()?;
    let b = ToolObservation::new(&a.revision, "Another entry")?;
    let c = ToolObservation::new("new-revision", &a.content)?;
    let mut forged = target.clone();
    forged.approval.account = Some("room-b".into());
    assert!(!second.reconcile_retry(owner, &forged, &a).await?);
    app.model.queue(Reply::text(FINAL));
    let (left, right) = tokio::join!(
        task.reconcile_retry(owner, &target, &a),
        second.reconcile_retry(owner, &target, &a)
    );
    assert!(left? && right?);
    app.completed(&second).await?;
    for unmatched in [b, c] {
        assert!(!second.reconcile_retry(owner, &target, &unmatched).await?);
    }
    let call = task.tool_outcomes(owner).await?.remove(0);
    assert_eq!(call.toolset.as_deref(), Some("kiosk"));
    let saved = second
        .tool_observation(owner, &call)
        .await?
        .context("toolset observation")?;
    assert_eq!(saved.observation, a);
    assert_eq!(saved.target, target);
    assert!(task.tool_result(owner, &call).await?.is_none());
    check_records(&app, &saved).await?;
    assert_eq!(app.calls.load(Ordering::SeqCst), 1);
    peer.shutdown().await;
    rt.shutdown().await;
    app.model.assert_done();
    Ok(())
}

#[tokio::test]
async fn expired_cancelled_and_declined_retries_never_become_observations() -> Result<()> {
    for action in ["expired", "cancelled", "declined"] {
        let app = Fixture::new();
        let rt = app.builder()?.manual_ticks().build().await?;
        let owner = &app.owner;
        let (task, target) = app.pending(&rt, action, "check_in").await?;
        let note = observed()?;
        match action {
            "expired" => {
                app.clock.advance(Duration::from_secs(90));
                assert!(task.retry_target(owner, &target.retry).await?.is_none());
                assert!(!task.reconcile_retry(owner, &target, &note).await?);
                task.cancel().await?;
            }
            "cancelled" => task.cancel().await?,
            _ => {
                app.model.queue(Reply::text("Check manually."));
                rt.answer(&app.thread, [Answer::reject(&target.retry.id)], owner)
                    .await?;
            }
        }
        let done = timeout(WAIT, task.wait()).await??;
        if action == "declined" {
            assert_eq!(done.result.as_deref(), Some("Check manually."));
        } else {
            assert!(matches!(
                done.status,
                TaskStatus::Cancelled | TaskStatus::Expired
            ));
        }
        assert!(!task.reconcile_retry(owner, &target, &note).await?);
        assert!(task.retry_target(owner, &target.retry).await?.is_none());
        assert_eq!(rt.questions_for(owner).thread(&app.thread).await?.items, []);
        let call = task.tool_outcomes(owner).await?.remove(0);
        assert_eq!(call.reason, Some(ToolOutcomeReason::ResultUnknown));
        assert!(task.tool_observation(owner, &call).await?.is_none());
        assert!(task.tool_result(owner, &call).await?.is_none());
        assert_eq!(app.calls.load(Ordering::SeqCst), 1);
        rt.shutdown().await;
        app.model.assert_done();
    }
    Ok(())
}

#[tokio::test]
async fn an_explicit_retry_decision_cannot_be_replaced_by_a_late_observation() -> Result<()> {
    let app = Fixture::new();
    let rt = app.builder()?.build().await?;
    let owner = &app.owner;
    let (task, target) = app.pending(&rt, "manual", "check_in").await?;
    app.model.queue(Reply::text("Both replies were lost."));
    rt.answer(&app.thread, [Answer::approve(&target.retry.id)], owner)
        .await?;
    assert!(!task.reconcile_retry(owner, &target, &observed()?).await?);
    let done = timeout(WAIT, task.wait()).await??;
    assert_eq!(done.result.as_deref(), Some("Both replies were lost."));
    let call = task.tool_outcomes(owner).await?.remove(0);
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert!(task.tool_observation(owner, &call).await?.is_none());
    // An ordinary unresolved retry still has a model-facing tool message.
    // Hiding host observations must leave this warning in its original block.
    let stored = app
        .store
        .messages(&MessageQuery::new(&target.run.scope).roles([Role::Tool]))
        .await?;
    let [warning] = stored.as_slice() else {
        anyhow::bail!("expected the second attempt's warning")
    };
    assert!(warning.visible && warning.run_id.is_some());
    assert!(warning.content.contains("reader disconnected"));
    let requests = app.model.requests();
    assert_eq!(requests.len(), 2);
    let delivered: Vec<_> = requests[1]
        .messages()
        .iter()
        .filter_map(|message| match message {
            ChatMessage::Tool {
                content,
                tool_call_id,
                ..
            } if tool_call_id == call.tool_call_id.as_str() => Some(content),
            _ => None,
        })
        .collect();
    assert_eq!(delivered, [&warning.content]);
    assert!(!task.reconcile_retry(owner, &target, &observed()?).await?);
    assert_eq!(app.calls.load(Ordering::SeqCst), 2);
    rt.shutdown().await;
    app.model.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_remembered_grant_is_not_a_one_time_owner_decision() -> Result<()> {
    let app = Fixture::new();
    let rt = app.builder()?.build().await?;
    for key in ["remember", "reuse"] {
        app.model
            .queue(Reply::call("check_in", json!({"loan":PRIVATE})));
        let task = rt
            .start_task(
                TaskRequest::new(&app.thread, "desk", &app.owner, key, "Return")
                    .reuse_thread_grants(true),
            )
            .await?;
        if key == "remember" {
            let approval = app.question(&task, QuestionKind::Approval).await?;
            assert!(approval.remember.is_some());
            rt.answer(
                &app.thread,
                [Answer::approve(&approval.id).remember(Remember::Thread)],
                &app.owner,
            )
            .await?;
        }
        let retry = app.question(&task, QuestionKind::Retry).await?;
        assert!(task.retry_target(&app.owner, &retry).await?.is_none());
        let call = task.tool_outcomes(&app.owner).await?.remove(0);
        assert_eq!(call.status, ToolCallStatus::AwaitingApproval);
        assert_eq!(call.reason, Some(ToolOutcomeReason::ResultUnknown));
        let sent = task
            .tool_dispatch(&app.owner, &call)
            .await?
            .context("dispatched")?;
        if key == "remember" {
            assert_eq!(sent.admission.allowed_by, AllowedBy::Approval);
            assert_eq!(sent.approved_by.as_ref(), Some(&app.owner));
        } else {
            assert_eq!(sent.admission.allowed_by, AllowedBy::Grant);
            assert!(sent.admission.grant_id.is_some());
            assert!(sent.approved_by.is_none());
        }
        task.cancel().await?;
    }
    assert_eq!(app.calls.load(Ordering::SeqCst), 2);
    rt.shutdown().await;
    app.model.assert_done();
    Ok(())
}

#[test]
fn a_host_observation_has_a_bounded_safe_revision_and_utf8_payload() -> Result<()> {
    let max_content = "한".repeat(2730) + "ok";
    let ok = ToolObservation::new("Aa09_:-.".repeat(16), &max_content)?;
    assert_eq!(ok.content.len(), 8192);
    assert_eq!(ok.revision.len(), 128);
    for id in ["", "a b", "not/a/version", "가", "a\nb", &"v".repeat(129)] {
        assert!(ToolObservation::new(id, "current").is_err());
    }
    for content in ["", "  ", "\0", "a\u{1f}b", &(max_content + "a")] {
        assert!(ToolObservation::new("rev", content).is_err());
    }
    Ok(())
}

#[tokio::test]
async fn closing_one_retry_in_a_batch_does_not_answer_or_resume_its_sibling() -> Result<()> {
    let app = Fixture::new();
    let rt = app.builder()?.build().await?;
    let owner = &app.owner;
    app.model.queue(
        Reply::call("check_in", json!({"loan":"A"})).and_call("check_in", json!({"loan":"B"})),
    );
    let task = rt
        .start_task(TaskRequest::new(
            &app.thread,
            "desk",
            owner,
            "two",
            "Two returns",
        ))
        .await?;
    let approvals = timeout(WAIT, task.wait_for_questions(owner))
        .await??
        .context("approvals")?;
    assert_eq!(approvals.len(), 2);
    let answers = approvals
        .iter()
        .map(|q| Answer::approve(&q.id))
        .collect::<Vec<_>>();
    rt.answer(&app.thread, answers, owner).await?;
    let retries = timeout(WAIT, task.wait_for_questions(owner))
        .await??
        .context("retries")?;
    let [one, two] = retries.as_slice() else {
        anyhow::bail!("expected two retries")
    };
    assert_eq!(one.run_id, two.run_id);
    let target = task
        .retry_target(owner, one)
        .await?
        .context("first retry")?;
    let other = task
        .retry_target(owner, two)
        .await?
        .context("second retry")?;
    let mut mixed = target.clone();
    mixed.retry = other.retry.clone();
    assert!(!task.reconcile_retry(owner, &mixed, &observed()?).await?);
    assert!(task.reconcile_retry(owner, &target, &observed()?).await?);
    assert_eq!(app.question(&task, QuestionKind::Retry).await?, *two);
    assert_eq!(
        rt.questions_for(owner).thread(&app.thread).await?.items,
        std::slice::from_ref(two)
    );
    assert_eq!(app.model.requests().len(), 1);
    assert_eq!(app.calls.load(Ordering::SeqCst), 2);
    app.model.queue(Reply::text(FINAL));
    rt.answer(&app.thread, [Answer::reject(&two.id)], owner)
        .await?;
    app.completed(&task).await?;
    assert!(!task.reconcile_retry(owner, &other, &observed()?).await?);
    let calls = task.tool_outcomes(owner).await?;
    assert_eq!(calls.len(), 2);
    for call in calls {
        assert_eq!(call.reason, Some(ToolOutcomeReason::ResultUnknown));
        let checked = task.tool_observation(owner, &call).await?;
        assert_eq!(
            checked.is_some(),
            Some(&call.tool_call_id) == one.tool_call_id.as_ref()
        );
    }
    assert_eq!(app.calls.load(Ordering::SeqCst), 2);
    rt.shutdown().await;
    app.model.assert_done();
    Ok(())
}

#[tokio::test]
async fn lost_visibility_of_the_original_approval_blocks_a_later_read_and_write() -> Result<()> {
    let app = Fixture::new();
    let visible = Arc::new(AtomicBool::new(true));
    let access = visible.clone();
    let rt = app
        .builder()?
        .may_view_question(move |q, by| {
            let allowed = q.default_may_answer(&by)
                && (q.kind != QuestionKind::Approval || access.load(Ordering::SeqCst));
            std::future::ready(allowed)
        })
        .build()
        .await?;
    let owner = &app.owner;
    let (task, target) = app.pending(&rt, "visibility", "check_in").await?;
    visible.store(false, Ordering::SeqCst);
    assert!(task.retry_target(owner, &target.retry).await?.is_none());
    assert!(!task.reconcile_retry(owner, &target, &observed()?).await?);
    assert_eq!(
        app.question(&task, QuestionKind::Retry).await?,
        target.retry
    );
    visible.store(true, Ordering::SeqCst);
    app.model.queue(Reply::text(FINAL));
    assert!(task.reconcile_retry(owner, &target, &observed()?).await?);
    app.completed(&task).await?;
    let call = task.tool_outcomes(owner).await?.remove(0);
    assert!(task.tool_observation(owner, &call).await?.is_some());
    visible.store(false, Ordering::SeqCst);
    assert!(task.tool_observation(owner, &call).await?.is_none());
    assert!(!task.reconcile_retry(owner, &target, &observed()?).await?);
    assert_eq!(app.calls.load(Ordering::SeqCst), 1);
    rt.shutdown().await;
    app.model.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_followup_on_the_same_instance_cannot_read_the_previous_toolset_observation() -> Result<()>
{
    let app = Fixture::new();
    let owner = &app.owner;
    let lead = Agent::builder("lead")
        .model("scripted:lead")
        .collaboration(Collaboration::new())
        .subagent(Subagent::new("desk").description("Look up loans"))
        .build()?;
    let rt = app.builder()?.agent(lead).build().await?;
    let wait = || {
        Reply::call(
            "wait_agent",
            json!({"tasks":[],"mode":"all","timeout_ms":30000}),
        )
    };
    app.model.queue_for(
        "lead",
        Reply::call(
            "spawn_agent",
            json!({"agent":"desk","task":"Check a return"}),
        ),
    );
    app.model.queue_for("lead", wait());
    app.model
        .queue(Reply::call("kiosk__receive", json!({"loan":PRIVATE})));
    let request = TaskRequest::new(&app.thread, "lead", owner, "visit", "Check the desk");
    let root = rt.start_task(request).await?;
    let approval = timeout(WAIT, root.wait_for_questions(owner))
        .await??
        .context("child approval")?
        .remove(0);
    assert_eq!(approval.kind, QuestionKind::Approval);
    let id = approval.origin.task.as_deref().context("desk task")?;
    let original = rt.task_handle(&app.thread, id).await?;
    let instance = original.snapshot().await?.instance_id;
    rt.answer(&app.thread, [Answer::approve(&approval.id)], owner)
        .await?;
    let retry = app.question(&original, QuestionKind::Retry).await?;
    let target = original
        .retry_target(owner, &retry)
        .await?
        .context("desk target")?;
    app.model.queue_for(
        "lead",
        Reply::call(
            "followup_task",
            json!({"instance_id":instance,"task":"Report desk hours"}),
        ),
    );
    app.model.queue_for("lead", wait());
    app.model.queue_for("lead", Reply::text("Finished"));
    app.model.queue(Reply::text("Return checked."));
    app.model.queue(Reply::text("Open until six."));
    assert!(
        original
            .reconcile_retry(owner, &target, &observed()?)
            .await?
    );
    let done = timeout(WAIT, root.wait()).await??;
    assert_eq!(done.result.as_deref(), Some("Finished"));
    let followup = rt
        .tasks(&app.thread)
        .await?
        .into_iter()
        .find(|task| task.instance_id == instance && task.id != id)
        .context("second task on the same desk instance")?;
    assert_eq!(followup.result.as_deref(), Some("Open until six."));
    let later = rt.task_handle(&app.thread, &followup.id).await?;
    let past = original.tool_outcomes(owner).await?.remove(0);
    assert_eq!(past.toolset.as_deref(), Some("kiosk"));
    assert!(original.tool_observation(owner, &past).await?.is_some());
    assert!(later.tool_observation(owner, &past).await?.is_none());
    assert!(later.tool_dispatch(owner, &past).await.is_err());
    let sent = root
        .tool_dispatch(owner, &past)
        .await?
        .context("child dispatch")?;
    assert_eq!(sent.approved_by.as_ref(), Some(owner));
    let mut reassigned = past.clone();
    reassigned.origin.task = Some(later.id().to_owned());
    assert!(root.tool_dispatch(owner, &reassigned).await.is_err());
    assert_eq!(later.tool_outcomes(owner).await?, []);

    let requests = app.model.requests();
    let mut desk = requests.iter().filter(|r| r.request.model != "lead");
    let first = desk.nth(1).context("original observation request")?;
    let first_body = serde_json::to_string(&first.request)?;
    assert!(first_body.contains(OBSERVATION) && first_body.contains(PRIVATE));
    let next = &desk.next().context("followup request")?.request;
    assert!(serde_json::to_string(next)?.contains("Report desk hours"));
    assert_private_call_absent(next, &target)?;
    assert!(desk.next().is_none());
    for request in app.model.requests_for("lead") {
        assert_private_call_absent(&request.request, &target)?;
    }
    assert_eq!(app.calls.load(Ordering::SeqCst), 1);
    rt.shutdown().await;
    app.model.assert_done();
    Ok(())
}

#[tokio::test]
async fn losing_access_at_commit_hides_the_observation_and_arguments_before_model_dispatch()
-> Result<()> {
    for (hidden, tool) in [
        (QuestionKind::Approval, "check_in"),
        (QuestionKind::Retry, "kiosk__receive"),
    ] {
        let app = Fixture::new();
        let owner = &app.owner;
        let watch = Arc::new(OnceLock::<QuestionQuery>::new());
        let watched = watch.clone();
        let store = app.store.clone();
        // Access to just one card ends at the same transaction that closes the
        // retry. No timer or race between the caller and the next run is needed.
        let rt = app
            .builder()?
            .may_view_question(move |question, by| {
                let store = store.clone();
                let watched = watched.clone();
                async move {
                    if !question.default_may_answer(&by) {
                        return false;
                    }
                    let Some(query) = watched.get() else {
                        return true;
                    };
                    if question.kind != hidden {
                        return true;
                    }
                    store
                        .questions(query)
                        .await
                        .is_ok_and(|rows| rows.len() == 1)
                }
            })
            .build()
            .await?;
        let (task, target) = app.pending(&rt, "private", tool).await?;
        let query = QuestionQuery::new(&target.run.scope)
            .ids([&target.retry.id])
            .status(QuestionStatus::Pending);
        assert!(watch.set(query).is_ok());
        app.model.queue(Reply::text("Ask the librarian to check."));
        assert!(task.reconcile_retry(owner, &target, &observed()?).await?);
        let done = timeout(WAIT, task.wait()).await??;
        assert_eq!(done.result.as_deref(), Some("Ask the librarian to check."));
        let requests = app.model.requests();
        assert_eq!(requests.len(), 2);
        assert_private_call_absent(&requests[1].request, &target)?;
        let stored = app
            .store
            .messages(&MessageQuery::new(&target.run.scope).roles([Role::Tool]))
            .await?;
        let [row] = stored.as_slice() else {
            anyhow::bail!("expected one private observation")
        };
        assert!(!row.visible);
        assert_eq!(row.content, format!("{NOTICE}{OBSERVATION}"));
        let call = task.tool_outcomes(owner).await?.remove(0);
        assert_eq!(row.tool_call_id.as_ref(), Some(&call.tool_call_id));
        assert_eq!(call.status, ToolCallStatus::Unknown);
        assert!(task.tool_observation(owner, &call).await?.is_none());
        assert_eq!(app.calls.load(Ordering::SeqCst), 1);
        rt.shutdown().await;
        app.model.assert_done();
    }
    Ok(())
}
