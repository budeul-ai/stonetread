//! A policy change may close one offered approval, never the rest of a turn.
#![allow(clippy::unwrap_used)]
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use stonetread::prelude::*;
use stonetread::testing::{Reply, ScriptedProvider, ScriptedToolset};
use stonetread::{ErrorCode, QuestionStatus, Store, ToolCallStatus};
use stonetread::{
    GrantQuery, NewGrant, PendingQuestion, RunStatus, TaskStatus, ToolEffect, ToolInvocation,
    ToolOutcomeReason,
    dispatch::{DispatchPlan, DispatchStatus},
};
use stonetread_store::testing::TestDatabase;

const PRIVATE: &str = "folio-unavailable-1729";
const OPEN: &str = "folio-open-2025";

fn reader() -> Author {
    Author::user("registrar")
}

fn owner() -> Author {
    Author::user("curator")
}

fn collection() -> ScriptedToolset {
    ScriptedToolset::new("catalogue")
        .tool("release", "Release one folio")
        .account("collection")
        .account_owner(owner())
        .effect("release", ToolEffect::ExternalChange)
        .returns("release", json!("released"))
}

fn batch() -> ScriptedProvider {
    ScriptedProvider::new()
        .then(
            Reply::call("catalogue__release", json!({"id": PRIVATE}))
                .and_call("catalogue__release", json!({"id": OPEN})),
        )
        .then_text("One item released")
}

async fn host(
    store: Arc<dyn Store>,
    model: &ScriptedProvider,
    set: &ScriptedToolset,
) -> stonetread::Result<Runtime> {
    Runtime::builder()
        .store(store)
        .model_provider(model.clone())
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(3),
            ..stonetread::WorkerSettings::default()
        })
        .delegated_approvals(true)
        .agent(
            Agent::builder("desk")
                .model("scripted")
                .collaboration(Collaboration::new())
                .toolset(set.clone())
                .build()?,
        )
        .build()
        .await
}

fn cards(cards: &[PendingQuestion]) -> (&PendingQuestion, &PendingQuestion) {
    assert_eq!(cards.len(), 2);
    let pick = |id: &str| {
        cards
            .iter()
            .find(|q| q.arguments.as_deref().unwrap().contains(id))
            .unwrap()
    };
    (pick(PRIVATE), pick(OPEN))
}

async fn original(
    rt: &Runtime,
    thread: &ThreadId,
) -> stonetread::Result<(RunHandle, Vec<PendingQuestion>)> {
    let handle = rt
        .run(
            RunRequest::new(thread, "desk")
                .requested_by(reader())
                .message(Message::user("Release both folios").author(reader())),
        )
        .await?;
    let wait = handle.wait().await?;
    Ok((handle, wait.pending_questions))
}

async fn stale_cards(rt: &Runtime, run: &RunRef, q: &PendingQuestion) -> anyhow::Result<()> {
    let handle = rt.run_handle(run).await?;
    let mut stale = q.clone();
    stale.account_owner = Some(reader());
    assert!(!handle.withdraw_approval(&stale).await?);
    let mut stale = q.clone();
    stale.account = Some("new-collection".into());
    assert!(!handle.withdraw_approval(&stale).await?);
    let mut stale = q.clone();
    stale.arguments = Some("{}".into());
    assert!(!handle.withdraw_approval(&stale).await?);
    let mut stale = q.clone();
    stale.requested_by = Some(owner());
    assert!(!handle.withdraw_approval(&stale).await?);
    let mut stale = q.clone();
    stale.origin.thread = Some(ThreadId::generate());
    assert!(!handle.withdraw_approval(&stale).await?);
    assert!(
        rt.run_handle(&RunRef::new(&run.scope, "other"))
            .await
            .is_err()
    );
    assert!(
        rt.run_handle(&RunRef::new(ThreadId::generate(), &run.run_id))
            .await
            .is_err()
    );
    Ok(())
}

async fn restart(store: Arc<dyn Store>, peer: Arc<dyn Store>) -> anyhow::Result<()> {
    let (model, set) = (batch(), collection());
    let thread = ThreadId::generate();
    let rt = host(store.clone(), &model, &set).await?;
    let (handle, offered) = original(&rt, &thread).await?;
    let (first, second) = cards(&offered);
    let run = handle.run_ref();
    stale_cards(&rt, &run, first).await?;
    assert_eq!(rt.questions_for(&thread, &owner()).await?.len(), 2);
    assert!(handle.withdraw_approval(first).await?);
    assert_eq!(
        rt.questions_for(&thread, &owner()).await?,
        std::slice::from_ref(second)
    );
    assert_eq!(model.requests().len(), 1);
    assert_eq!(set.calls().len(), 0);
    assert_eq!(handle.current_status().await?, RunStatus::Interrupted);
    let id = first.tool_call_id.as_ref().unwrap();
    let pending = handle.tool_call(id).await?.unwrap();
    assert_eq!(pending.status, ToolCallStatus::Denied);
    assert_eq!(pending.reason, Some(ToolOutcomeReason::PolicyDenied));
    assert_eq!(
        handle
            .answer([Answer::approve(&first.id)], &owner())
            .await
            .unwrap_err()
            .code(),
        ErrorCode::QuestionNotPending
    );
    assert!(
        handle
            .answer([Answer::approve(&second.id)], &reader())
            .await
            .is_err()
    );
    let q = store
        .questions(&stonetread::store::QuestionQuery::new(&thread).ids([&first.id]))
        .await?;
    assert_eq!(q[0].status, QuestionStatus::Cancelled);
    assert!(q[0].answered_at.is_none() && q[0].answered_by.is_none() && q[0].answer.is_none());
    let candidate = store
        .first_continuation(&run.scope, &first.agent, &run.run_id)
        .await?
        .unwrap();
    drop(handle);
    rt.shutdown().await;
    let rt = host(peer.clone(), &model, &set).await?;
    let reopened = rt.run_handle(&run).await?;
    assert!(reopened.withdraw_approval(first).await?);
    assert_eq!(
        rt.questions_for(&thread, &owner()).await?,
        std::slice::from_ref(second)
    );
    // The first answer reserved a run, but the second is still open.
    assert_eq!(reopened.progress(&reader()).await?.current.run_ref(), run);
    let reserved = rt
        .run_handle(&RunRef::new(&thread, &candidate))
        .await?
        .progress(&reader())
        .await?;
    assert_eq!(reserved.origin, run);
    assert_eq!(reserved.current.run_ref(), run);
    let resumed = reopened
        .answer([Answer::approve(&second.id)], &owner())
        .await?;
    assert_eq!(resumed.run_id, candidate);
    assert_eq!(resumed.wait().await?.text(), "One item released");
    assert_eq!(
        reopened.progress(&reader()).await?.current.run_id,
        candidate
    );
    assert_eq!(set.calls().len(), 1);
    assert_eq!(set.calls()[0].arguments, json!({"id":OPEN}));
    assert!(reopened.withdraw_approval(first).await?);
    assert!(!reopened.withdraw_approval(second).await?);
    let blocked = reopened.tool_call(id).await?.unwrap();
    assert_eq!(blocked.reason, Some(ToolOutcomeReason::PolicyDenied));
    assert!(reopened.tool_result(id, Some(&reader())).await?.is_none());
    let replies: Vec<_> = rt
        .stored_messages(&thread)
        .await?
        .into_iter()
        .filter(|m| m.tool_call_id.as_ref() == Some(id))
        .collect();
    assert_eq!(replies.len(), 1);
    assert!(!replies[0].content.contains(PRIVATE));
    assert!(replies[0].approved_by.is_none() && replies[0].allowed_by.is_none());
    assert_eq!(
        peer.runs(&stonetread::store::RunQuery::new(&thread))
            .await?
            .len(),
        2
    );
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn one_withdrawal_preserves_the_other_approval_across_restart() -> anyhow::Result<()> {
    let store = Arc::new(MemoryStore::new());
    Box::pin(restart(store.clone(), store)).await
}

#[tokio::test]
#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
async fn mysql_reconnect_preserves_the_original_owner_and_call() -> anyhow::Result<()> {
    let Some(db) = TestDatabase::create("stduration_qa_withdraw").await else {
        return Ok(());
    };
    let left: Arc<dyn Store> = Arc::new(db.store());
    let right: Arc<dyn Store> = Arc::new(db.second_store().await);
    Box::pin(restart(left.clone(), right.clone())).await?;
    Box::pin(race(left.clone(), right.clone())).await?;
    delegated(left.clone(), right.clone()).await?;
    tokio::time::timeout(
        Duration::from_secs(40),
        Box::pin(unobserved_pause(left, right, db.clock().clone(), false)),
    )
    .await??;
    Ok(())
}

#[tokio::test]
async fn a_delegated_withdrawal_is_not_a_task_stop_or_a_user_rejection() -> anyhow::Result<()> {
    let store = Arc::new(MemoryStore::new());
    delegated(store.clone(), store).await
}

async fn delegated(store: Arc<dyn Store>, peer: Arc<dyn Store>) -> anyhow::Result<()> {
    let (model, set) = (batch(), collection());
    let thread = ThreadId::generate();
    let rt = host(store, &model, &set).await?;
    let task = rt
        .start_task(stonetread::TaskRequest::new(
            &thread,
            "desk",
            &reader(),
            "release",
            "Issue copies",
        ))
        .await?;
    let offered = tokio::time::timeout(Duration::from_secs(15), task.wait_for_questions(&owner()))
        .await??
        .unwrap();
    let (first, second) = cards(&offered);
    let run = RunRef::standalone_child(task.snapshot().await?.instance_id, &first.run_id);
    assert!(rt.run_handle(&run).await?.withdraw_approval(first).await?);
    assert_eq!(
        rt.questions_for(&thread, &owner()).await?,
        std::slice::from_ref(second)
    );
    assert_eq!(task.snapshot().await?.status, TaskStatus::WaitingInput);
    assert_eq!(set.calls().len(), 0);
    let id = task.id().to_owned();
    rt.shutdown().await;
    let rt = host(peer, &model, &set).await?;
    let task = rt.task_handle(&thread, &id).await?;
    assert!(rt.run_handle(&run).await?.withdraw_approval(first).await?);
    rt.answer(&thread, [Answer::approve(&second.id)], &owner())
        .await?;
    let done = tokio::time::timeout(Duration::from_secs(15), task.wait()).await??;
    assert_eq!(done.status, TaskStatus::Completed);
    assert_eq!(set.calls().len(), 1);
    assert_eq!(set.calls()[0].arguments, json!({"id": OPEN}));
    let outcomes = task.tool_outcomes(&reader()).await?;
    assert_eq!(outcomes.len(), 2);
    assert!(
        outcomes.iter().any(|c| c.status == ToolCallStatus::Denied
            && c.reason == Some(ToolOutcomeReason::PolicyDenied))
    );
    assert!(
        outcomes
            .iter()
            .any(|c| c.status == ToolCallStatus::Succeeded)
    );
    assert!(!serde_json::to_string(&outcomes)?.contains(PRIVATE));
    assert!(!serde_json::to_string(&rt.snapshot(&thread).await?)?.contains(PRIVATE));
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn policy_and_submit_race_on_one_question_without_rewriting_an_approval() -> anyhow::Result<()>
{
    let store = Arc::new(MemoryStore::new());
    Box::pin(race(store.clone(), store)).await
}

async fn race(store: Arc<dyn Store>, peer: Arc<dyn Store>) -> anyhow::Result<()> {
    let blocked = Arc::new(AtomicBool::new(false));
    let current = blocked.clone();
    let model = batch();
    let set = collection().gate(move |_, args, _| {
        if args["id"] == PRIVATE && current.load(Ordering::SeqCst) {
            PermissionDecision::deny("folio under conservation")
        } else {
            PermissionDecision::approval("Release?")
        }
    });
    let rt = host(store.clone(), &model, &set).await?;
    let remote = host(peer, &model, &set).await?;
    let grant = rt
        .grant(
            NewGrant::new("desk", "unrelated")
                .account("collection")
                .requested_by(reader())
                .granted_by(owner())
                .every_thread(),
        )
        .await?;
    let thread = ThreadId::generate();
    let (handle, offered) = original(&rt, &thread).await?;
    let (first, second) = cards(&offered);
    let run = handle.run_ref();
    let curator = owner();
    blocked.store(true, Ordering::SeqCst);
    let peer = remote.run_handle(&run).await?;
    let (approval, withdrawal) = tokio::join!(
        peer.answer([Answer::approve(&first.id)], &curator),
        handle.withdraw_approval(first)
    );
    let withdrawn = withdrawal?;
    assert_ne!(withdrawn, approval.is_ok());
    if let Err(error) = approval {
        assert_eq!(error.code(), ErrorCode::QuestionNotPending);
    }
    assert_eq!(
        rt.run_handle(&run).await?.withdraw_approval(first).await?,
        withdrawn
    );
    assert_eq!(
        rt.questions_for(&thread, &curator).await?,
        std::slice::from_ref(second)
    );
    let next = remote
        .run_handle(&run)
        .await?
        .answer([Answer::approve(&second.id)], &curator)
        .await?;
    tokio::time::timeout(Duration::from_secs(15), next.wait()).await??;
    assert_eq!(set.calls().len(), 1);
    assert_eq!(set.calls()[0].arguments, json!({"id": OPEN}));
    let rows = store
        .questions(&stonetread::store::QuestionQuery::new(&thread).ids([&first.id]))
        .await?;
    if withdrawn {
        assert_eq!(rows[0].status, QuestionStatus::Cancelled);
        assert_eq!(rows[0].answered_by, None);
    } else {
        assert_eq!(rows[0].status, QuestionStatus::Answered);
        assert_eq!(rows[0].answered_by, Some(curator));
    }
    assert_eq!(
        rt.grants(GrantQuery::new().include_revoked()).await?,
        [grant]
    );
    assert_eq!(
        store
            .runs(&stonetread::store::RunQuery::new(&thread))
            .await?
            .len(),
        2
    );
    remote.shutdown().await;
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn an_approval_only_dispatch_can_resume_after_both_policies_change() -> anyhow::Result<()> {
    let store = Arc::new(MemoryStore::new());
    let (model, set) = (batch(), collection());
    let thread = ThreadId::generate();
    let rt = host(store.clone(), &model, &set).await?;
    let job = rt
        .dispatch(
            &thread,
            Message::user("Issue copies").id("loan").author(reader()),
            DispatchPlan::start("desk"),
        )
        .await?;
    assert_eq!(job.wait().await?.status, DispatchStatus::WaitingInput);
    let offered = rt.questions_for(&thread, &owner()).await?;
    let (first, second) = cards(&offered);
    let run = RunRef::new(&thread, &first.run_id);
    let handle = rt.run_handle(&run).await?;
    let (a, b) = tokio::join!(
        handle.withdraw_approval(first),
        handle.withdraw_approval(first)
    );
    assert!(a? && b?);
    assert_eq!(job.snapshot().await?.status, DispatchStatus::WaitingInput);
    assert!(rt.run_handle(&run).await?.withdraw_approval(second).await?);
    let done = tokio::time::timeout(Duration::from_secs(15), job.wait()).await??;
    assert_eq!(done.status, DispatchStatus::Succeeded);
    assert_eq!(set.calls().len(), 0);
    assert_eq!(
        store
            .runs(&stonetread::store::RunQuery::new(&thread))
            .await?
            .len(),
        2
    );
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_fixed_approval_can_close_without_a_model_or_personal_decision() -> anyhow::Result<()> {
    let store = MemoryStore::new();
    let set = collection();
    let rt = Runtime::builder()
        .store(store.clone())
        .agent(
            Agent::builder("desk")
                .tool_only()
                .toolset(set.clone())
                .build()?,
        )
        .build()
        .await?;
    let request = ToolInvocation::new(
        "release",
        "desk",
        reader(),
        "catalogue__release",
        json!({"id": PRIVATE}),
    )?
    .for_account("collection", owner());
    let handle = rt.invoke_tool(request.clone()).await?;
    handle.wait().await?;
    let pending = rt.tool_invocation(request.root_id(), &owner()).await?;
    let expected = pending.question.unwrap();
    assert!(
        rt.run_handle(&pending.run)
            .await?
            .withdraw_approval(&expected)
            .await?
    );
    let next = store
        .first_continuation(&pending.run.scope, &expected.agent, &pending.run.run_id)
        .await?
        .unwrap();
    let resumed = RunRef::new(&pending.run.scope, next);
    let next = rt.run_handle(&resumed).await?;
    tokio::time::timeout(Duration::from_secs(15), next.wait()).await??;
    let final_state = rt.tool_invocation(request.root_id(), &owner()).await?;
    assert!(final_state.answered_by.is_none() && final_state.answered_at.is_none());
    assert!(final_state.allowed_by.is_none() && final_state.grant_id.is_none());
    assert!(final_state.question.is_none() && final_state.result.is_none());
    let closed = final_state.call.unwrap();
    assert_eq!(closed.status, ToolCallStatus::Denied);
    assert_eq!(closed.reason, Some(ToolOutcomeReason::PolicyDenied));
    assert!(
        rt.tool_invocation(request.root_id(), &reader())
            .await
            .is_err()
    );
    assert!(
        rt.run_handle(&pending.run)
            .await?
            .withdraw_approval(&expected)
            .await?
    );
    rt.invoke_tool(request).await?.wait().await?;
    assert_eq!(set.calls().len(), 0);
    rt.shutdown().await;
    Ok(())
}

struct InterruptedWorker {
    inner: LostReply,
}

struct LostReply(Arc<dyn Store>, Option<Arc<tokio::sync::Notify>>);

impl std::ops::Deref for LostReply {
    type Target = dyn Store;
    fn deref(&self) -> &Self::Target {
        self.0.as_ref()
    }
}

impl LostReply {
    // Leave the real question commit intact, but prevent the first worker
    // from observing the interrupted run in its team scheduler.
    fn run<'a>(
        &'a self,
        run: &'a RunRef,
    ) -> stonetread::store::StoreFuture<'a, Option<stonetread::store::RunRecord>> {
        Box::pin(async move {
            let record = self.0.run(run).await?;
            if let Some(lost) = &self.1
                && record
                    .as_ref()
                    .is_some_and(|r| r.status == RunStatus::Interrupted)
            {
                lost.notify_one();
                return Err(stonetread::Error::store(
                    "worker stopped after question commit",
                ));
            }
            Ok(record)
        })
    }

    fn withdraw_approval<'a>(
        &'a self,
        run: &'a RunRef,
        expected: &'a PendingQuestion,
        timeout: Duration,
        plan: stonetread::event::EventPlan<'a>,
    ) -> stonetread::store::StoreFuture<'a, (bool, Option<stonetread::store::RunRecord>)> {
        Box::pin(async move {
            let result = self
                .0
                .withdraw_approval(run, expected, timeout, plan)
                .await?;
            if self.1.is_none() && result.1.is_some() {
                return Err(stonetread::Error::store("response lost after commit"));
            }
            Ok(result)
        })
    }
}

impl Store for InterruptedWorker {
    stonetread::forward_store_methods!((inner);
        event_writes, run_state, sweeps, observers, grants, thread_admin, reads,
        maintenance, event_pages
    );
    fn supports_delegated_approvals(&self) -> bool {
        self.inner.supports_delegated_approvals()
    }
    fn team_store(&self) -> Option<&dyn stonetread::store::TeamStore> {
        self.inner.team_store()
    }
}

#[tokio::test]
async fn the_last_withdrawal_survives_a_lost_reply_and_worker_handoff() -> anyhow::Result<()> {
    let store = Arc::new(MemoryStore::new());
    let (model, set) = (batch(), collection());
    let thread = ThreadId::generate();
    let lossy = Arc::new(InterruptedWorker {
        inner: LostReply(store.clone(), None),
    });
    let rt = host(lossy, &model, &set).await?;
    let (handle, offered) = original(&rt, &thread).await?;
    let (first, second) = cards(&offered);
    let run = handle.run_ref();
    let next = rt
        .run_handle(&run)
        .await?
        .answer([Answer::approve(&second.id)], &owner())
        .await?;
    assert_eq!(next.current_status().await?, RunStatus::Queued);
    let error = rt
        .run_handle(&run)
        .await?
        .withdraw_approval(first)
        .await
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::StoreFailed);
    assert!(!error.to_string().contains(PRIVATE));
    rt.test_control().kill().await;
    let recovered = host(store.clone(), &model, &set).await?;
    assert!(
        recovered
            .run_handle(&run)
            .await?
            .withdraw_approval(first)
            .await?
    );
    recovered.test_control().tick_sweep().await;
    let continuation = recovered.run_handle(&next.run_ref()).await?;
    tokio::time::timeout(Duration::from_secs(15), continuation.wait()).await??;
    assert_eq!(set.calls().len(), 1);
    assert_eq!(set.calls()[0].arguments, json!({"id": OPEN}));
    assert_eq!(
        store
            .runs(&stonetread::store::RunQuery::new(&thread))
            .await?
            .len(),
        2
    );
    recovered.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn withdrawal_recovers_an_unobserved_pause_but_never_extends_a_deadline() -> anyhow::Result<()>
{
    for capped in [false, true] {
        let clock = stonetread::ClockOffset::new();
        let store = Arc::new(MemoryStore::with_clock(clock.clone()));
        tokio::time::timeout(
            Duration::from_secs(20),
            Box::pin(unobserved_pause(store.clone(), store, clock, capped)),
        )
        .await??;
    }
    Ok(())
}

fn timed_host(
    backend: Arc<dyn Store>,
    clock: &stonetread::ClockOffset,
    model: &ScriptedProvider,
    set: &ScriptedToolset,
) -> stonetread::RuntimeBuilder {
    Runtime::builder()
        .store(backend)
        .clock(clock.clone())
        .worker(stonetread::WorkerSettings {
            lease_duration: Duration::from_mins(10),
            flush_interval: Duration::from_millis(3),
            ..stonetread::WorkerSettings::default()
        })
        .limits(stonetread::ExecutionLimits {
            operation_timeout: Some(Duration::from_secs(60)),
            question_timeout: Some(Duration::from_mins(5)),
            ..stonetread::ExecutionLimits::default()
        })
        .delegated_approvals(true)
        .model_provider(model.clone())
        .agent(
            Agent::builder("desk")
                .model("scripted")
                .collaboration(Collaboration::new())
                .toolset(set.clone())
                .build()
                .unwrap(),
        )
}

async fn unobserved_pause(
    store: Arc<dyn Store>,
    peer: Arc<dyn Store>,
    clock: stonetread::ClockOffset,
    capped: bool,
) -> anyhow::Result<()> {
    use stonetread::testing::Pause;
    let pause = Pause::new();
    let lost = Arc::new(tokio::sync::Notify::new());
    let set = collection();
    let model = ScriptedProvider::new()
        .then(
            Reply::call("catalogue__release", json!({"id": PRIVATE}))
                .and_call("catalogue__release", json!({"id": OPEN}))
                .pause_after(0, pause.clone()),
        )
        .then_text("One folio issued");
    let build = |backend| timed_host(backend, &clock, &model, &set);
    let first = build(Arc::new(InterruptedWorker {
        inner: LostReply(store.clone(), Some(lost.clone())),
    }))
    .build()
    .await?;
    let thread = ThreadId::generate();
    let options = if capped {
        TaskOptions::new().task_timeout(Duration::from_secs(60))
    } else {
        TaskOptions::new()
    };
    let task = first
        .start_task(
            stonetread::TaskRequest::new(&thread, "desk", &reader(), "late", "Issue folios")
                .options(options),
        )
        .await?;
    pause.entered().await;
    let id = task.id();
    let teams = store.team_store().unwrap();
    while teams.team(id).await?.unwrap().state["jobs"][id]["view"]["status"] != "running" {
        tokio::task::yield_now().await;
    }
    pause.release();
    lost.notified().await;
    first.test_control().kill().await;
    let before = teams.team(id).await?.unwrap();
    let job = &before.state["jobs"][id];
    assert_eq!(job["view"]["status"], "running");
    assert!(job["pauses"]["since"].is_null());
    let run = RunRef::threadless(id);
    let questions = store
        .questions(&stonetread::store::QuestionQuery::new(&run.scope))
        .await?
        .into_iter()
        .map(|q| q.to_pending())
        .collect::<Vec<_>>();
    let (held, open) = cards(&questions);
    clock.advance(Duration::from_secs(90));
    let now = peer.now().await?;
    assert!(i128::from(job["deadline"].as_i64().unwrap()) * 1_000_000 < now.unix_timestamp_nanos());
    let second = build(peer.clone()).manual_ticks().build().await?;
    let paused = second.run_handle(&run).await?;
    if capped {
        assert!(held.expires_at.is_some_and(|at| at <= now));
        assert!(!paused.withdraw_approval(held).await?);
        assert!(
            peer.first_continuation(&run.scope, &held.agent, &run.run_id)
                .await?
                .is_none()
        );
        assert_eq!(set.calls().len(), 0);
        second.shutdown().await;
        return Ok(());
    }
    assert!(held.expires_at.is_some_and(|at| at > now));
    let mut stale = held.clone();
    stale.arguments = Some("{}".into());
    assert!(!paused.withdraw_approval(&stale).await?);
    assert_eq!(teams.team(id).await?.unwrap().version, before.version);
    assert!(paused.withdraw_approval(held).await?);
    let settled = teams.team(id).await?.unwrap();
    assert!(settled.state["jobs"][id]["pauses"]["since"].is_number());
    assert!(paused.withdraw_approval(held).await?);
    assert_eq!(teams.team(id).await?.unwrap().version, settled.version);
    second.shutdown().await;
    let rt = build(peer).build().await?;
    let reopened = rt.run_handle(&run).await?;
    assert_eq!(
        rt.questions_for(&thread, &owner()).await?,
        std::slice::from_ref(open)
    );
    rt.answer(&thread, [Answer::approve(&open.id)], &owner())
        .await?;
    let finished = rt.task_handle(&thread, id).await?.wait().await?;
    assert_eq!(finished.status, TaskStatus::Completed);
    assert!(reopened.withdraw_approval(held).await?);
    assert!(!reopened.withdraw_approval(open).await?);
    assert_eq!(set.calls().len(), 1);
    assert_eq!(set.calls()[0].arguments, json!({"id": OPEN}));
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}
