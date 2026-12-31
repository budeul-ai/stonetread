//! Fixed host invocations are separate from model messages and share the
//! ordinary permissions, questions, grants, cancellation and recovery paths.
#![allow(clippy::unwrap_used)]
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use stonetread::{
    Agent, AllowedBy, Answer, Author, ErrorCode, MemoryStore, PermissionDecision, Remember, RunRef,
    RunRequest, RunStatus, Runtime, Store, ThreadId, Tool, ToolCallStatus, ToolEffect, ToolError,
    ToolInvocation, ToolOutcomeReason,
    testing::{ScriptedProvider, ScriptedToolset},
};
use stonetread_store::testing::TestDatabase;

// All writes use the real store. Fail one read during takeover or alter just
// one element of a completed journal as seen by the result verifier.
struct FaultyStore {
    inner: FaultyReads,
}

struct FaultyReads {
    store: Arc<dyn Store>,
    interrupted: Arc<AtomicBool>,
    change: Option<Changed>,
}

#[derive(Clone, Copy)]
enum Changed {
    Arguments,
    ReplyRun,
    Approver,
}

impl std::ops::Deref for FaultyReads {
    type Target = dyn Store;
    fn deref(&self) -> &Self::Target {
        self.store.as_ref()
    }
}

impl FaultyReads {
    fn tool_calls<'a>(
        &'a self,
        query: &'a stonetread::store::ToolCallQuery,
    ) -> stonetread::store::StoreFuture<'a, Vec<stonetread::store::ToolCallRecord>> {
        use ToolCallStatus::{Approved, Pending, Running};
        if query.statuses == [Pending, Approved, Running]
            && !self.interrupted.swap(true, Ordering::SeqCst)
        {
            return Box::pin(async { Err(stonetread::Error::store("transient closing read")) });
        }
        self.store.tool_calls(query)
    }

    fn messages<'a>(
        &'a self,
        query: &'a stonetread::store::MessageQuery,
    ) -> stonetread::store::StoreFuture<'a, Vec<stonetread::StoredMessage>> {
        use stonetread::Role;
        Box::pin(async move {
            let mut rows = self.store.messages(query).await?;
            for row in &mut rows {
                match (self.change, row.role) {
                    (Some(Changed::Arguments), Role::Assistant) => {
                        if let Some(call) = row.message.tool_calls.first_mut() {
                            call.arguments = "{}".into();
                        }
                    }
                    (Some(Changed::ReplyRun), Role::Tool) => {
                        row.run_id = Some("unrelated".into());
                    }
                    (Some(Changed::Approver), Role::Tool) => {
                        row.message.approved_by = Some(requester());
                    }
                    _ => {}
                }
            }
            Ok(rows)
        })
    }
}

impl Store for FaultyStore {
    stonetread::forward_store_methods!((inner);
        event_writes, run_state, sweeps, observers, grants, thread_admin, reads,
        maintenance, event_pages
    );
}

fn interrupt_once(store: Arc<dyn Store>, interrupted: &Arc<AtomicBool>) -> Arc<dyn Store> {
    Arc::new(FaultyStore {
        inner: FaultyReads {
            store,
            interrupted: interrupted.clone(),
            change: None,
        },
    })
}

fn requester() -> Author {
    Author::user("applicant")
}
fn owner() -> Author {
    Author::user("curator")
}

async fn pending(
    rt: &Runtime,
    handle: &stonetread::RunHandle,
    viewer: &Author,
) -> stonetread::PendingQuestion {
    let result = handle.wait().await.unwrap();
    assert!(
        matches!(result.outcome, stonetread::Outcome::Interrupted(ref questions) if questions.is_empty())
    );
    assert_eq!(result.pending_questions.len(), 0);
    assert_eq!(result.messages.len(), 0);
    assert_eq!(result.client_tool_calls.len(), 0);
    rt.tool_invocation(handle.standalone_root().unwrap(), viewer)
        .await
        .unwrap()
        .question
        .unwrap()
}

fn order(key: &str) -> ToolInvocation {
    ToolInvocation::new(
        key,
        "archive",
        requester(),
        "collection__release",
        json!({"edition":"A"}),
    )
    .unwrap()
    .for_account("catalogue", owner())
    .binding("folio-7")
}
fn collection() -> ScriptedToolset {
    ScriptedToolset::new("collection")
        .tool("release", "Release one edition")
        .effect("release", ToolEffect::ExternalChange)
        .returns("release", json!("accepted"))
        .account("catalogue")
        .account_owner(owner())
}
fn host(store: Arc<dyn Store>, set: ScriptedToolset, revision: &str) -> stonetread::RuntimeBuilder {
    Runtime::builder()
        .store(store)
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(4),
            ..stonetread::WorkerSettings::default()
        })
        .agent(
            Agent::builder("archive")
                .tool_only()
                .definition_revision(revision)
                .toolset(set)
                .build()
                .unwrap(),
        )
}
async fn restart(store: Arc<dyn Store>, peer: Arc<dyn Store>) {
    let set = collection();
    let deadline = store.now().await.unwrap() + Duration::from_mins(2);
    let rt = host(store, set.clone(), "folio-7").build().await.unwrap();
    let input = order("request-1").expires_at(deadline + Duration::from_nanos(123));
    let root = input.root_id().clone();
    let (first, again) = tokio::join!(rt.invoke_tool(input.clone()), rt.invoke_tool(input.clone()));
    let first = first.unwrap();
    assert_eq!(first.run_ref(), again.unwrap().run_ref());
    assert_eq!(first.run_ref(), RunRef::threadless(&root));
    let question = pending(&rt, &first, &owner()).await;
    assert_eq!(set.calls().len(), 0);
    assert!(
        !rt.thread_exists(&ThreadId::from(root.as_str()))
            .await
            .unwrap()
    );
    assert_eq!(
        rt.tool_invocation(&root, &requester())
            .await
            .unwrap_err()
            .code(),
        ErrorCode::RunNotFound
    );
    let saved = rt.tool_invocation(&root, &owner()).await.unwrap();
    assert_eq!(saved.question.unwrap().id, question.id);
    assert_eq!(question.expires_at, Some(deadline));
    assert_eq!(question.tool_call_id, Some(input.tool_call_id()));
    assert_eq!(question.requested_by, Some(requester()));
    assert_eq!(question.account_owner, Some(owner()));
    assert_eq!(question.account.as_deref(), Some("catalogue"));
    assert_eq!(saved.status, RunStatus::Interrupted);
    assert_eq!(saved.call.unwrap().status, ToolCallStatus::AwaitingApproval);
    assert_eq!(
        rt.run_handle(&saved.run)
            .await
            .unwrap()
            .answer([Answer::approve(&question.id)], &requester())
            .await
            .unwrap_err()
            .code(),
        ErrorCode::AnswerNotAllowed
    );
    assert!(
        rt.invoke_tool(input.clone().binding("folio-8"))
            .await
            .is_err()
    );
    rt.shutdown().await;

    let rt = host(peer.clone(), set.clone(), "folio-7")
        .build()
        .await
        .unwrap();
    let restored = rt.tool_invocation(&root, &owner()).await.unwrap();
    assert_eq!(restored.question.unwrap().id, question.id);
    let by = owner();
    let reopened = rt.run_handle(&saved.run).await.unwrap();
    let (left, right) = tokio::join!(
        reopened.answer([Answer::approve(&question.id)], &by),
        reopened.answer([Answer::approve(&question.id)], &by),
    );
    assert_ne!(left.is_ok(), right.is_ok());
    let resumed = left.or(right).unwrap();
    resumed.wait().await.unwrap();
    let state = rt.tool_invocation(&root, &by).await.unwrap();
    assert_eq!(state.run, resumed.run_ref());
    assert_ne!(state.run.run_id, root);
    assert_eq!(state.status, RunStatus::Succeeded);
    assert_eq!(state.result.as_deref(), Some("accepted"));
    assert_eq!(state.allowed_by, Some(AllowedBy::Approval));
    assert_eq!(state.approved_by, Some(by.clone()));
    assert_eq!(state.answered_by, Some(by));
    assert!(state.question.is_none());
    let call = state.call.unwrap();
    assert_eq!(call.status, ToolCallStatus::Succeeded);
    assert_eq!(call.toolset.as_deref(), Some("collection"));
    assert_eq!(call.effect, ToolEffect::ExternalChange);
    assert_eq!(call.tool_call_id, input.tool_call_id());
    assert_eq!(call.run_id, root);
    let handle = rt.invoke_tool(input.clone()).await.unwrap();
    handle.wait().await.unwrap();
    assert_private_and_purge(&rt, peer.as_ref(), &handle, input, &resumed.run_ref()).await;
    assert_eq!(set.calls().len(), 1);
    rt.shutdown().await;
}

async fn assert_private_and_purge(
    rt: &Runtime,
    peer: &dyn Store,
    handle: &stonetread::RunHandle,
    input: ToolInvocation,
    resumed: &RunRef,
) {
    let root = input.root_id().clone();
    // A standard result reader must not bypass the account owner's view.
    assert!(rt.tool_invocation(&root, &requester()).await.is_err());
    for run in [&RunRef::threadless(&root), resumed] {
        let opened = rt.run_handle(run).await.unwrap();
        assert!(matches!(
            opened.messages().await,
            Err(error) if error.code() == ErrorCode::RunNotFound
        ));
        let wait = opened.wait().await.unwrap();
        assert_eq!(wait.messages.len(), 0);
        assert_eq!(wait.pending_questions.len(), 0);
        assert_eq!(wait.client_tool_calls.len(), 0);
    }
    assert!(
        handle
            .tool_call(&input.tool_call_id())
            .await
            .unwrap()
            .is_none()
    );
    let reference: stonetread::ToolResultRef = serde_json::from_value(json!({
        "run": handle.run_ref(),
        "tool_call_id": input.tool_call_id(),
        "message_seq": 1, "result_seq": 2,
        "result_run_id": resumed.run_id, "revision": "untrusted"
    }))
    .unwrap();
    for viewer in [Some(requester()), Some(owner()), None] {
        assert!(
            handle
                .tool_result(&input.tool_call_id(), viewer.as_ref())
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            reference
                .resolve(handle, viewer.as_ref())
                .await
                .unwrap()
                .is_none()
        );
    }
    // The very first purge batch hides both the original receipt and its
    // continuation. No partial cleanup or replay may recreate the scope.
    let cutoff = peer.now().await.unwrap() + Duration::from_secs(1);
    assert!(rt.purge_standalone(&root, cutoff, 1).await.unwrap());
    assert!(rt.tool_invocation(&root, &owner()).await.is_err());
    assert!(rt.invoke_tool(input.clone()).await.is_err());
    let tombstone = peer
        .thread_heads(&[handle.run_ref().scope])
        .await
        .unwrap()
        .remove(0);
    assert!(tombstone.deleted_at.is_some());
    while rt.purge_standalone(&root, cutoff, 1).await.unwrap() {}
    assert!(rt.invoke_tool(input).await.is_err());
    assert!(rt.tool_invocation(&root, &owner()).await.is_err());
}

#[tokio::test]
async fn the_owner_cannot_read_a_reply_without_its_exact_source_and_approval() {
    let store = Arc::new(MemoryStore::new());
    let set = collection();
    let rt = host(store.clone(), set.clone(), "folio-7")
        .build()
        .await
        .unwrap();
    let input = order("verify-source");
    let run = rt.invoke_tool(input.clone()).await.unwrap();
    let q = pending(&rt, &run, &owner()).await;
    run.answer([Answer::approve(q.id)], &owner())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(
        rt.tool_invocation(input.root_id(), &owner())
            .await
            .unwrap()
            .result
            .as_deref(),
        Some("accepted")
    );
    rt.shutdown().await;
    for change in [Changed::Arguments, Changed::ReplyRun, Changed::Approver] {
        let damaged = Arc::new(FaultyStore {
            inner: FaultyReads {
                store: store.clone(),
                interrupted: Arc::new(AtomicBool::new(true)),
                change: Some(change),
            },
        });
        let view = host(damaged, set.clone(), "folio-7").build().await.unwrap();
        assert!(
            view.tool_invocation(input.root_id(), &owner())
                .await
                .is_err()
        );
        view.shutdown().await;
    }
    assert_eq!(set.calls().len(), 1);
}

#[tokio::test]
async fn a_shared_observer_only_receives_status_for_private_calls() {
    use stonetread::{FinishedRun, Outcome, callbacks::run_observer_fn};
    let visible = Arc::new(AtomicBool::new(true));
    let read = visible.clone();
    let observed = Arc::new(std::sync::Mutex::new(Vec::new()));
    let received = observed.clone();
    let rt = host(Arc::new(MemoryStore::new()), collection(), "folio-7")
        .may_view_question(move |_, _| std::future::ready(read.load(Ordering::SeqCst)))
        .observer(
            "status",
            run_observer_fn(move |_: &Runtime, run: &FinishedRun| {
                let received = received.clone();
                let row = run.clone();
                async move {
                    received.lock().unwrap().push(row);
                    Ok(())
                }
            }),
        )
        .build()
        .await
        .unwrap();
    let input = order("observer");
    let handle = rt.invoke_tool(input.clone()).await.unwrap();
    let q = pending(&rt, &handle, &owner()).await;
    let resumed = handle
        .answer([Answer::approve(q.id)], &owner())
        .await
        .unwrap();
    assert_eq!(resumed.wait().await.unwrap().messages.len(), 0);
    let stale = order("changed").binding("secret-host-detail");
    let failed = rt.invoke_tool(stale).await.unwrap().wait().await.unwrap();
    assert!(
        matches!(failed.outcome, Outcome::Failed(ref e) if e.message() == "private tool invocation failed")
    );
    stonetread::testing::observers_delivered(&rt).await.unwrap();
    let seen = std::mem::take(&mut *observed.lock().unwrap());
    assert_eq!(seen.len(), 3);
    assert!(
        seen.iter()
            .all(|row| row.messages().is_empty() && row.run_summary.is_none())
    );
    assert!(
        seen.iter()
            .any(|row| matches!(&row.outcome, Outcome::Interrupted(q) if q.is_empty()))
    );
    assert!(seen.iter().any(|row| {
        matches!(&row.outcome, Outcome::Failed(e) if e.message() == "private tool invocation failed")
    }));
    assert!(
        seen.iter()
            .any(|row| matches!(&row.outcome, Outcome::Succeeded))
    );
    assert_eq!(
        rt.tool_invocation(input.root_id(), &owner())
            .await
            .unwrap()
            .result
            .as_deref(),
        Some("accepted")
    );
    visible.store(false, Ordering::SeqCst);
    assert!(rt.tool_invocation(input.root_id(), &owner()).await.is_err());
    assert!(handle.messages().await.is_err());
    assert_eq!(resumed.wait().await.unwrap().messages.len(), 0);
    rt.shutdown().await;
}

#[tokio::test]
async fn an_answer_committed_during_visibility_check_reloads_the_view_without_reexecution() {
    // Suspend only the reader. The writer can still check the same question and
    // commit its response and the entire continuation before the reader returns.
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let once = Arc::new(AtomicBool::new(false));
    let set = collection();
    let check = {
        let (entered, release, once) = (entered.clone(), release.clone(), once.clone());
        move |_: stonetread::PendingQuestion, _: Author| {
            let (entered, release, once) = (entered.clone(), release.clone(), once.clone());
            async move {
                if once.swap(false, Ordering::SeqCst) {
                    entered.notify_one();
                    release.notified().await;
                }
                true
            }
        }
    };
    let rt = host(Arc::new(MemoryStore::new()), set.clone(), "folio-7")
        .may_view_question(check)
        .build()
        .await
        .unwrap();
    let request = order("overlap");
    let run = rt.invoke_tool(request.clone()).await.unwrap();
    let q = pending(&rt, &run, &owner()).await;
    once.store(true, Ordering::SeqCst);
    let by = owner();
    let (view, committed) = Box::pin(tokio::time::timeout(Duration::from_secs(12), async {
        tokio::join!(rt.tool_invocation(request.root_id(), &by), async {
            entered.notified().await;
            let next = run.answer([Answer::approve(q.id)], &by).await.unwrap();
            next.wait().await.unwrap();
            release.notify_one();
            next.run_ref()
        })
    }))
    .await
    .unwrap();
    let view = view.unwrap();
    assert_eq!(view.run, committed);
    assert_eq!(view.status, RunStatus::Succeeded);
    assert!(view.question.is_none());
    assert_eq!(view.call.unwrap().status, ToolCallStatus::Succeeded);
    assert_eq!(view.result.as_deref(), Some("accepted"));
    assert_eq!(set.calls().len(), 1);
    rt.shutdown().await;
}

#[tokio::test]
async fn one_authenticated_call_survives_a_restart() {
    let s = Arc::new(MemoryStore::new());
    tokio::time::timeout(Duration::from_secs(30), Box::pin(restart(s.clone(), s)))
        .await
        .unwrap();
}

#[tokio::test]
#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
async fn one_authenticated_call_survives_mysql_reconnection() {
    let Some(db) = TestDatabase::create("stduration_qa_invocation").await else {
        return;
    };
    tokio::time::timeout(
        Duration::from_secs(60),
        Box::pin(restart(
            Arc::new(db.store()),
            Arc::new(db.second_store().await),
        )),
    )
    .await
    .unwrap();
}

fn local(key: &str) -> ToolInvocation {
    ToolInvocation::new(key, "worker", requester(), "inspect", json!({"value":7})).unwrap()
}

fn builder(store: impl stonetread::IntoStore, tool: Tool) -> stonetread::RuntimeBuilder {
    Runtime::builder()
        .store(store)
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(3),
            ..stonetread::WorkerSettings::default()
        })
        .agent(
            Agent::builder("worker")
                .tool_only()
                .tool(tool)
                .build()
                .unwrap(),
        )
}

fn action(count: Arc<AtomicUsize>) -> Tool {
    Tool::builder("inspect")
        .description("Inspect a folio")
        .input_schema(
            json!({"type":"object","properties":{"value":{"type":"integer"}},"required":["value"]}),
        )
        .effect(ToolEffect::ReadOnly)
        .function(move |cx, args| {
            let count = count.clone();
            async move {
                assert_eq!(cx.requested_by(), Some(&requester()));
                assert_eq!(args["value"], 7);
                cx.recheck_grant().await?;
                count.fetch_add(1, Ordering::SeqCst);
                Ok::<_, ToolError>("private-output")
            }
        })
}

#[tokio::test]
async fn invocation_on_a_regular_agent_cannot_fall_through_to_the_model() {
    let count = Arc::new(AtomicUsize::new(0));
    let model = ScriptedProvider::new();
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("worker")
                .model("scripted")
                .tool(action(count.clone()).open())
                .build()
                .unwrap(),
        )
        .build()
        .await
        .unwrap();
    let input = local("host");
    let run = rt.invoke_tool(input.clone()).await.unwrap();
    let result = run.wait().await.unwrap();
    assert_eq!(result.pending_questions.len(), 0);
    let snapshot = rt
        .tool_invocation(input.root_id(), &requester())
        .await
        .unwrap();
    assert_eq!(snapshot.allowed_by, Some(AllowedBy::Gate));
    assert!(snapshot.approved_by.is_none());
    assert_eq!(snapshot.result.as_deref(), Some("private-output"));
    assert!(!format!("{snapshot:?}").contains("private-output"));
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert!(
        rt.run(RunRequest::threadless("worker").run_id(input.root_id()))
            .await
            .is_err()
    );
    assert!(
        rt.tool_invocation(&"other-run".into(), &requester())
            .await
            .is_err()
    );
    assert!(model.requests().is_empty());
    rt.shutdown().await;
    model.assert_done();
}

#[tokio::test]
async fn binding_removal_owner_change_and_policy_recheck_prevent_dispatch() {
    for case in ["owner", "account", "edition", "effect", "current_gate"] {
        let store = Arc::new(MemoryStore::new());
        let first = host(store.clone(), collection(), "folio-7")
            .build()
            .await
            .unwrap();
        let input = order(case);
        let handle = first.invoke_tool(input.clone()).await.unwrap();
        let question = pending(&first, &handle, &owner()).await;
        first.shutdown().await;
        let changed = match case {
            "owner" => collection().account_owner(requester()),
            "account" => collection().account("different"),
            "effect" => collection().effect("release", ToolEffect::ReadOnly),
            _ => collection(),
        };
        let interrupted = Arc::new(AtomicBool::new(false));
        let second = host(
            interrupt_once(store, &interrupted),
            changed.clone(),
            if case == "edition" {
                "folio-8"
            } else {
                "folio-7"
            },
        )
        .gate(move |_, _| async move {
            if case == "current_gate" {
                PermissionDecision::deny("access withdrawn")
            } else {
                PermissionDecision::Open
            }
        })
        .build()
        .await
        .unwrap();
        let next = second
            .run_handle(&handle.run_ref())
            .await
            .unwrap()
            .answer([Answer::approve(question.id)], &owner())
            .await
            .unwrap();
        let _ = next.wait().await.unwrap();
        if case == "edition" {
            assert!(interrupted.load(Ordering::SeqCst));
        }
        assert!(changed.calls().is_empty(), "{case}");
        let state = second
            .tool_invocation(input.root_id(), &owner())
            .await
            .unwrap();
        assert!(state.result.is_none());
        let call = state.call.unwrap();
        assert!(
            matches!(call.status, ToolCallStatus::Denied | ToolCallStatus::Failed),
            "{case}: {call:?}"
        );
        assert_eq!(
            call.reason,
            Some(ToolOutcomeReason::RecheckFailed),
            "{case}"
        );
        second.shutdown().await;
    }
}

#[tokio::test]
async fn a_remembered_grant_is_explicit_revocable_and_cannot_bypass_the_gate() {
    let count = Arc::new(AtomicUsize::new(0));
    let tool = action(count.clone()).gate(|_, _| {
        PermissionDecision::approval("Inspect?")
            .remember("folio-7")
            .upto(Remember::Always)
    });
    let rt = builder(MemoryStore::new(), tool).build().await.unwrap();
    let by = requester();
    let first = rt.invoke_tool(local("one")).await.unwrap();
    let question = pending(&rt, &first, &by).await;
    first
        .answer(
            [Answer::approve(question.id).remember(Remember::Always)],
            &by,
        )
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let second = local("two");
    rt.invoke_tool(second.clone())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let snapshot = rt.tool_invocation(second.root_id(), &by).await.unwrap();
    assert_eq!(snapshot.allowed_by, Some(AllowedBy::Grant));
    assert_eq!(snapshot.approved_by.as_ref(), Some(&by));
    rt.revoke_grant(snapshot.grant_id.unwrap(), &by)
        .await
        .unwrap();
    let third = rt.invoke_tool(local("three")).await.unwrap();
    let question = pending(&rt, &third, &by).await;
    third
        .answer([Answer::reject(question.id)], &by)
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let rejected = rt.tool_invocation(&third.run_id, &by).await.unwrap();
    assert!(rejected.result.is_none() && rejected.approved_by.is_none());
    assert_eq!(rejected.call.unwrap().status, ToolCallStatus::Rejected);
    assert_eq!(count.load(Ordering::SeqCst), 2);
    rt.shutdown().await;
}

#[tokio::test]
async fn no_retry_after_unknown_even_if_the_tool_usually_allows_retries() {
    Box::pin(unknown_effect(false)).await;
}

#[tokio::test]
async fn a_running_invocation_must_recheck_its_exact_grant_before_sending() {
    let sent = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    let (writes, ready, go) = (sent.clone(), started.clone(), resume.clone());
    let tool = Tool::builder("inspect")
        .description("Request one scan")
        .function(move |cx, _| {
            let (writes, ready, go) = (writes.clone(), ready.clone(), go.clone());
            async move {
                cx.recheck_grant().await?;
                ready.notify_one();
                go.notified().await;
                cx.recheck_grant().await?;
                writes.fetch_add(1, Ordering::SeqCst);
                Ok::<_, ToolError>("sent")
            }
        })
        .gate(|_, _| PermissionDecision::approval("Scan?").remember("scan"));
    let rt = builder(MemoryStore::new(), tool).build().await.unwrap();
    let grant = || {
        stonetread::NewGrant::new("worker", "scan")
            .every_thread()
            .requested_by(requester())
            .granted_by(requester())
    };
    let saved = rt.grant(grant()).await.unwrap();
    let input = local("grant-replaced");
    let handle = rt.invoke_tool(input.clone()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), started.notified())
        .await
        .unwrap();
    rt.revoke_grant(saved.id, &requester()).await.unwrap();
    let replacement = rt.grant(grant()).await.unwrap();
    assert_ne!(saved.id, replacement.id);
    resume.notify_one();
    handle.wait().await.unwrap();
    let state = rt
        .tool_invocation(input.root_id(), &requester())
        .await
        .unwrap();
    assert_eq!(state.grant_id, Some(saved.id));
    assert_eq!(state.call.unwrap().status, ToolCallStatus::Failed);
    assert!(state.result.is_none());
    assert_eq!(sent.load(Ordering::SeqCst), 0);
    rt.shutdown().await;
}

#[tokio::test]
async fn panic_after_dispatch_is_unknown_and_never_retried() {
    Box::pin(unknown_effect(true)).await;
}

async fn unknown_effect(crash: bool) {
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    let tool = Tool::builder("inspect")
        .description("Save a label")
        .function(move |_, _| {
            seen.fetch_add(1, Ordering::SeqCst);
            async move {
                assert!(!crash, "response handler panicked after committing");
                Err::<String, _>(ToolError::unknown("response lost"))
            }
        })
        .effect(ToolEffect::WorkspaceChange)
        .approval()
        .idempotent();
    let rt = builder(MemoryStore::new(), tool).build().await.unwrap();
    let original = local("lost");
    let run = rt.invoke_tool(original.clone()).await.unwrap();
    let question = pending(&rt, &run, &requester()).await;
    run.answer([Answer::approve(question.id)], &requester())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let snapshot = rt
        .tool_invocation(original.root_id(), &requester())
        .await
        .unwrap();
    assert!(snapshot.result.is_none() && snapshot.question.is_none());
    let call = snapshot.call.unwrap();
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert_eq!(call.reason, Some(ToolOutcomeReason::ResultUnknown));
    rt.invoke_tool(original)
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
    rt.shutdown().await;
}

#[tokio::test]
async fn visibility_is_required_and_a_permissive_hook_cannot_replace_the_account_owner() {
    let visible = Arc::new(AtomicBool::new(true));
    let read = visible.clone();
    let set = collection();
    let rt = host(Arc::new(MemoryStore::new()), set.clone(), "folio-7")
        .may_view_question(move |_, _| std::future::ready(read.load(Ordering::SeqCst)))
        .may_answer(|_, _, _| std::future::ready(true))
        .build()
        .await
        .unwrap();
    let input = order("visible");
    let root = rt.invoke_tool(input.clone()).await.unwrap();
    let q = pending(&rt, &root, &owner()).await;
    assert!(
        root.answer([Answer::approve(&q.id)], &requester())
            .await
            .is_err()
    );
    visible.store(false, Ordering::SeqCst);
    assert!(rt.tool_invocation(input.root_id(), &owner()).await.is_err());
    assert!(root.messages().await.is_err());
    let reopened = rt
        .run_handle(&root.run_ref())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert!(
        matches!(reopened.outcome, stonetread::Outcome::Interrupted(ref questions) if questions.is_empty())
    );
    assert_eq!(reopened.pending_questions.len(), 0);
    assert_eq!(reopened.messages.len(), 0);
    assert!(
        root.answer([Answer::approve(&q.id)], &owner())
            .await
            .is_err()
    );
    visible.store(true, Ordering::SeqCst);
    root.cancel().await.unwrap();
    assert!(
        root.answer([Answer::approve(q.id)], &owner())
            .await
            .is_err()
    );
    assert_eq!(set.calls().len(), 0);
    rt.shutdown().await;
}

#[tokio::test]
async fn the_original_absolute_deadline_and_retention_survive_replay() {
    let clock = stonetread::ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    let count = Arc::new(AtomicUsize::new(0));
    let rt = builder(store.clone(), action(count.clone()).approval())
        .clock(clock.clone())
        .build()
        .await
        .unwrap();
    let deadline = store.now().await.unwrap() + Duration::from_secs(15);
    let input = local("ttl").expires_at(deadline);
    let root = rt.invoke_tool(input.clone()).await.unwrap();
    let q = pending(&rt, &root, &requester()).await;
    assert_eq!(q.expires_at, Some(deadline));
    clock.advance(Duration::from_secs(16));
    assert!(
        root.answer([Answer::approve(q.id)], &requester())
            .await
            .is_err()
    );
    assert!(
        rt.invoke_tool(local("stale").expires_at(deadline))
            .await
            .is_err()
    );
    rt.test_control().tick_sweep().await;
    assert!(
        rt.tool_invocation(input.root_id(), &requester())
            .await
            .unwrap()
            .question
            .is_none()
    );
    assert_eq!(count.load(Ordering::SeqCst), 0);
    let ok = local("purge");
    let handle = rt.invoke_tool(ok.clone()).await.unwrap();
    let ask = pending(&rt, &handle, &requester()).await;
    handle
        .answer([Answer::reject(ask.id)], &requester())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    clock.advance(Duration::from_mins(2));
    let cutoff = store.now().await.unwrap();
    while rt
        .purge_standalone(ok.root_id(), cutoff, 100)
        .await
        .unwrap()
    {}
    assert!(
        rt.tool_invocation(ok.root_id(), &requester())
            .await
            .is_err()
    );
    assert!(rt.invoke_tool(ok).await.is_err());
    rt.shutdown().await;
}

#[derive(Clone, Copy)]
enum Recovery {
    SameAgent,
    RemovedAgent,
    AttemptLimit,
}

async fn interrupted_dispatch(
    store: Arc<dyn Store>,
    peer: Arc<dyn Store>,
    clock: stonetread::ClockOffset,
    recovery: Recovery,
) {
    let count = Arc::new(AtomicUsize::new(0));
    let issued = Arc::new(tokio::sync::Notify::new());
    let action = || {
        let (sent, count) = (issued.clone(), count.clone());
        Tool::builder("inspect")
            .description("Send once")
            .function(move |_, _| {
                count.fetch_add(1, Ordering::SeqCst);
                sent.notify_one();
                std::future::pending::<Result<String, ToolError>>()
            })
            .approval()
            .idempotent()
    };
    let input = local("crash");
    let first = builder(store, action())
        .clock(clock.clone())
        .build()
        .await
        .unwrap();
    let root = first.invoke_tool(input.clone()).await.unwrap();
    let q = pending(&first, &root, &requester()).await;
    let next = first
        .run_handle(&root.run_ref())
        .await
        .unwrap()
        .answer([Answer::approve(q.id)], &requester())
        .await
        .unwrap();
    issued.notified().await;
    let carrying = next.run_ref();
    first.test_control().kill().await;
    // Dropping the last runtime can hand the lease over gracefully. Keep the
    // killed process around until its lease has actually lapsed and been taken.
    clock.advance(Duration::from_secs(20));
    let interrupted = Arc::new(AtomicBool::new(false));
    let next_host = match recovery {
        Recovery::RemovedAgent => Runtime::builder()
            .store(interrupt_once(peer, &interrupted))
            .agent(Agent::builder("other").tool_only().build().unwrap()),
        Recovery::AttemptLimit => builder(interrupt_once(peer, &interrupted), action()).worker(
            stonetread::WorkerSettings {
                max_attempts: 1,
                flush_interval: Duration::from_millis(3),
                ..stonetread::WorkerSettings::default()
            },
        ),
        Recovery::SameAgent => builder(peer, action()),
    };
    let second = next_host.clock(clock).build().await.unwrap();
    second.test_control().tick_sweep().await;
    second
        .run_handle(&carrying)
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let state = second
        .tool_invocation(input.root_id(), &requester())
        .await
        .unwrap();
    drop(first);
    assert_eq!(state.run, carrying);
    assert_eq!(
        interrupted.load(Ordering::SeqCst),
        !matches!(recovery, Recovery::SameAgent)
    );
    if !matches!(recovery, Recovery::SameAgent) {
        assert_eq!(state.status, RunStatus::Failed);
    }
    let call = state.call.unwrap();
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert_eq!(call.reason, Some(ToolOutcomeReason::ResultUnknown));
    assert!(state.result.is_none() && state.question.is_none());
    second
        .invoke_tool(input)
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
    second.shutdown().await;
}

#[tokio::test]
async fn a_worker_lost_during_an_approved_effect_never_repeats_it() {
    for recovery in [
        Recovery::SameAgent,
        Recovery::RemovedAgent,
        Recovery::AttemptLimit,
    ] {
        let clock = stonetread::ClockOffset::new();
        let store = Arc::new(MemoryStore::with_clock(clock.clone()));
        tokio::time::timeout(
            Duration::from_secs(30),
            Box::pin(interrupted_dispatch(store.clone(), store, clock, recovery)),
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
async fn a_lost_mysql_worker_keeps_the_same_unknown_effect() {
    let Some(db) = TestDatabase::create("stduration_qa_invocation").await else {
        return;
    };
    tokio::time::timeout(
        Duration::from_secs(60),
        Box::pin(interrupted_dispatch(
            Arc::new(db.store()),
            Arc::new(db.second_store().await),
            db.clock().clone(),
            Recovery::RemovedAgent,
        )),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn server_only_cannot_be_forged_from_a_model_message_or_client_tool() {
    let count = Arc::new(AtomicUsize::new(0));
    let rt = builder(MemoryStore::new(), action(count.clone()).open())
        .build()
        .await
        .unwrap();
    let ordinary = RunRequest::threadless("worker")
        .requested_by(requester())
        .message(
            stonetread::Message::user("inspect")
                .metadata("invocation", json!({"name":"inspect","value":7})),
        );
    if let Ok(handle) = rt.run(ordinary).await {
        handle.wait().await.unwrap();
        assert_eq!(handle.current_status().await.unwrap(), RunStatus::Failed);
        assert!(
            rt.tool_invocation(&handle.run_id, &requester())
                .await
                .is_err()
        );
    }
    let mut forged = serde_json::to_value(local("forged")).unwrap();
    forged["approved_by"] = json!({"id":"user:reader"});
    assert!(serde_json::from_value::<ToolInvocation>(forged).is_err());
    let bad = ToolInvocation::new(
        "bad",
        "worker",
        requester(),
        "inspect",
        json!({"value":"not an integer"}),
    )
    .unwrap();
    rt.invoke_tool(bad.clone())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(
        rt.tool_invocation(bad.root_id(), &requester())
            .await
            .unwrap()
            .call
            .unwrap()
            .status,
        ToolCallStatus::Failed
    );
    assert_eq!(count.load(Ordering::SeqCst), 0);
    rt.shutdown().await;
}

#[tokio::test]
async fn resolver_sees_the_same_target_and_edition_without_a_model_call() {
    use stonetread::{RunStart, ToolTarget, callbacks::agent_resolver_fn};
    let count = Arc::new(AtomicUsize::new(0));
    let target = ToolTarget::new("warehouse", "drawers/7").unwrap();
    let input = local("resolver").target(&target).binding("edition-18");
    let (seen, original) = (count.clone(), input.clone());
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .tool_only_resolver(agent_resolver_fn(move |start: &RunStart| {
            assert_eq!(start.tool_invocation(), Some(&original));
            assert_eq!(start.standalone_root(), Some(original.root_id()));
            assert!(start.conversation_id().is_none());
            let tool = action(seen.clone()).with_target(target.clone()).approval();
            let agent = start.agent().clone();
            async move {
                Ok(Agent::builder(agent)
                    .tool_only()
                    .definition_revision("edition-18")
                    .tool(tool)
                    .build()?)
            }
        }))
        .build()
        .await
        .unwrap();
    let run = rt.invoke_tool(input.clone()).await.unwrap();
    let q = pending(&rt, &run, &requester()).await;
    assert_eq!(q.account.as_deref(), input.account());
    run.answer([Answer::approve(q.id)], &requester())
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let state = rt
        .tool_invocation(input.root_id(), &requester())
        .await
        .unwrap();
    assert_eq!(state.result.as_deref(), Some("private-output"));
    rt.shutdown().await;
}

#[tokio::test]
async fn model_free_resolvers_are_explicit_and_cannot_return_model_agents() {
    use stonetread::{RunStart, callbacks::agent_resolver_fn};
    let calls = Arc::new(AtomicUsize::new(0));
    let executes = Arc::new(AtomicUsize::new(0));
    let resolver = || {
        let (calls, executes) = (calls.clone(), executes.clone());
        agent_resolver_fn(move |_: &RunStart| {
            calls.fetch_add(1, Ordering::SeqCst);
            let tool = action(executes.clone()).open();
            async move {
                Ok(Agent::builder("worker")
                    .model("scripted")
                    .tool(tool)
                    .build()?)
            }
        })
    };
    assert!(
        Runtime::builder()
            .store(MemoryStore::new())
            .agent_resolver(resolver())
            .build()
            .await
            .is_err()
    );
    assert!(
        Runtime::builder()
            .store(MemoryStore::new())
            .agent(
                Agent::builder("ordinary")
                    .model("scripted")
                    .build()
                    .unwrap()
            )
            .tool_only_resolver(resolver())
            .build()
            .await
            .is_err()
    );
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .tool_only_resolver(resolver())
        .build()
        .await
        .unwrap();
    let ordinary = RunRequest::threadless("worker")
        .requested_by(requester())
        .message(stonetread::Message::user("ordinary"));
    if let Ok(handle) = rt.run(ordinary).await {
        handle.wait().await.unwrap();
        assert_eq!(handle.current_status().await.unwrap(), RunStatus::Failed);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let handle = rt.invoke_tool(local("wrong-resolver")).await.unwrap();
    handle.wait().await.unwrap();
    assert_eq!(handle.current_status().await.unwrap(), RunStatus::Failed);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(executes.load(Ordering::SeqCst), 0);
    rt.shutdown().await;
}

#[tokio::test]
async fn a_grant_from_someone_else_cannot_authorize_the_account() {
    let tools =
        collection().gate(|_, _, _| PermissionDecision::approval("Release?").remember("edition-7"));
    let rt = host(Arc::new(MemoryStore::new()), tools.clone(), "folio-7")
        .build()
        .await
        .unwrap();
    rt.grant(
        stonetread::NewGrant::new("archive", "edition-7")
            .with_connection(&stonetread::ToolConnection::new("catalogue", owner()).unwrap())
            .requested_by(requester())
            .granted_by(requester())
            .every_thread(),
    )
    .await
    .unwrap();
    let run = rt.invoke_tool(order("stale-consent")).await.unwrap();
    let _ = pending(&rt, &run, &owner()).await;
    assert_eq!(tools.calls().len(), 0);
    run.cancel().await.unwrap();
    rt.shutdown().await;
}

#[path = "tool_invocation/destinations.rs"]
mod destinations;
