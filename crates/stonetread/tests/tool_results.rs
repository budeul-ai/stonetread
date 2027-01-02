//! A verified record belongs to one exact invocation, requester and turn.
#![allow(clippy::unwrap_used)]
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use stonetread::agui;
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider, ScriptedToolset};
use stonetread::{
    ClientToolResult, RunRelations, StoredMessage, TaskStatus, ToolEffect, ToolOutcomeReason,
    ToolResultRef, dispatch::DispatchPlan, task::TaskToolOutcome,
};
use stonetread::{IntoStore, Role, RunsOn, ToolCallStatus};
use stonetread_store::testing::TestDatabase;

const INPUT: &str = "reader-private-5032";
const OUTPUT: &str = "shelf-private-6073";

fn host(
    store: &(impl IntoStore + Clone),
    model: &ScriptedProvider,
    calls: &Arc<AtomicUsize>,
) -> stonetread::RuntimeBuilder {
    let count = calls.clone();
    let hold=Tool::builder("hold")
        .input_schema(json!({"type":"object","properties":{"reader":{"type":"string"}},"required":["reader"]}))
        .description("Place one hold").effect(ToolEffect::ExternalChange)
        .function(move |_,_| {
            count.fetch_add(1,Ordering::SeqCst);
            async {Ok::<_,ToolError>(OUTPUT)}
        }).approval();
    let missing = Tool::builder("notify")
        .description("Send the pickup notice")
        .effect(ToolEffect::ExternalChange)
        .function(|_, _| async { Err::<String, _>(ToolError::unknown("no reply")) })
        .with_target(stonetread::ToolTarget::new("library", "north").unwrap());
    Runtime::builder()
        .store(store.clone())
        .model_provider(model.clone())
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(2),
            ..stonetread::WorkerSettings::default()
        })
        .delegated_approvals(true)
        .agent(
            Agent::builder("desk")
                .model("scripted")
                .collaboration(Collaboration::new())
                .tool(hold)
                .tool(missing)
                .build()
                .unwrap(),
        )
}

fn assert_redacted(data: &str) {
    for secret in [INPUT, OUTPUT, "no reply"] {
        assert!(!data.contains(secret));
    }
}

#[tokio::test]
async fn task_results_follow_approval_and_survive_restart() -> anyhow::Result<()> {
    let store = MemoryStore::new();
    restart(&store, &store).await
}

#[tokio::test]
#[cfg_attr(not(stonetread_test_mysql), ignore = "requires test MySQL")]
async fn mysql_tool_result_revision_survives_a_new_pool_and_runtime() -> anyhow::Result<()> {
    let Some(db) = TestDatabase::create("st_tool_revision").await else {
        return Ok(());
    };
    restart(&db.store(), &db.second_store().await).await
}

async fn restart(
    store: &(impl IntoStore + Clone),
    reopened: &(impl IntoStore + Clone),
) -> anyhow::Result<()> {
    let calls = Arc::new(AtomicUsize::new(0));
    let model = ScriptedProvider::new()
        .then(
            Reply::call("hold", json!({"reader":INPUT}))
                .and_call("hold", json!({"reader":"other"})),
        )
        .then_text("Ready");
    let rt = host(store, &model, &calls).build().await?;
    let thread = ThreadId::generate();
    let owner = Author::user("desk-user");
    let task = rt
        .start_task(TaskRequest::new(
            &thread, "desk", &owner, "batch", "Reserve",
        ))
        .await?;
    let pending = tokio::time::timeout(Duration::from_secs(15), task.wait_for_questions(&owner))
        .await??
        .unwrap();
    assert_eq!(pending.len(), 2);
    let batch = task.tool_results(&owner).await?;
    assert_eq!(batch.len(), 2);
    assert!(batch.iter().all(|(_, proof)| proof.is_none()));
    let pending_calls = task.tool_outcomes(&owner).await?;
    for candidate in &pending_calls {
        assert!(task.tool_result(&owner, candidate).await?.is_none());
        assert!(task.tool_dispatch(&owner, candidate).await?.is_none());
    }
    let answers = pending
        .iter()
        .map(|q| {
            if q.arguments.as_deref().unwrap().contains(INPUT) {
                Answer::approve(&q.id)
            } else {
                Answer::reject(&q.id)
            }
        })
        .collect::<Vec<_>>();
    rt.answer(&thread, answers, &owner).await?;
    assert_eq!(task.wait().await?.status, TaskStatus::Completed);
    let entries = task.tool_outcomes(&owner).await?;
    assert_redacted(&serde_json::to_string(&entries)?);
    let yes = entries
        .iter()
        .find(|c| c.status == ToolCallStatus::Succeeded)
        .unwrap();
    let no = entries
        .iter()
        .find(|c| c.status == ToolCallStatus::Rejected)
        .unwrap();
    assert_eq!(no.reason, Some(ToolOutcomeReason::UserRejected));
    assert!(task.tool_result(&owner, no).await?.is_none());
    assert!(task.tool_dispatch(&owner, no).await?.is_none());
    assert!(task.tool_dispatch(&owner, &pending_calls[0]).await.is_err());
    assert!(task.tool_result(&owner, &pending_calls[0]).await?.is_none());
    assert!(task.tool_result(&Author::user("other"), yes).await.is_err());
    let mut wrong_origin = yes.clone();
    wrong_origin.origin.path.clear();
    let mut wrong_tool = yes.clone();
    "another".clone_into(&mut wrong_tool.tool);
    let mut wrong_effect = yes.clone();
    wrong_effect.effect = ToolEffect::ReadOnly;
    for forged in [wrong_origin, wrong_tool, wrong_effect] {
        assert!(task.tool_result(&owner, &forged).await?.is_none());
        assert!(task.tool_dispatch(&owner, &forged).await.is_err());
    }
    let result = task.tool_result(&owner, yes).await?.unwrap();
    let batch = task.tool_results(&owner).await?;
    assert_eq!(batch.len(), 2);
    assert_eq!(batch.iter().filter(|(_, p)| p.is_some()).count(), 1);
    assert!(batch.iter().any(
        |(meta, proof)| meta.reason == Some(ToolOutcomeReason::UserRejected) && proof.is_none()
    ));
    assert!(task.tool_results(&Author::user("other")).await.is_err());
    assert_eq!(result.content, OUTPUT);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&result.arguments)?["reader"],
        INPUT
    );
    assert_eq!(result.approved_by.as_ref(), Some(&owner));
    assert_eq!(result.call.effect, ToolEffect::ExternalChange);
    assert_eq!(result.call.runs_on, RunsOn::Server);
    let reference = &result.reference;
    assert_eq!(reference.run.run_id, yes.run_id);
    assert_ne!(reference.result_run_id.as_ref(), Some(&yes.run_id));
    assert!(reference.result_seq > reference.message_seq);
    let encoded = serde_json::to_string(reference)?;
    assert_redacted(&encoded);
    assert_redacted(&format!("{result:?}"));
    let id = task.id().to_owned();
    rt.shutdown().await;
    drop(rt);
    drop(task);

    let restored = host(reopened, &model, &calls).build().await?;
    check_recovered(&restored, &thread, &id, &owner, yes, &encoded).await?;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    restored.shutdown().await;
    model.assert_done();
    Ok(())
}

async fn check_recovered(
    restored: &Runtime,
    thread: &ThreadId,
    id: &str,
    owner: &Author,
    yes: &TaskToolOutcome,
    encoded: &str,
) -> anyhow::Result<()> {
    let old: ToolResultRef = serde_json::from_str(encoded)?;
    let original = restored.run_handle(&old.run);
    let carrier = restored.run_handle(&RunRef::new(
        &old.run.scope,
        old.result_run_id.clone().unwrap(),
    ));
    assert!(carrier.tool_call(&yes.tool_call_id).await?.is_none());
    assert!(old.resolve(&carrier, Some(owner)).await?.is_none());
    let exact = old.resolve(&original, Some(owner)).await?.unwrap();
    assert_eq!(exact.content, OUTPUT);
    assert!(old.resolve(&original, None).await.is_err());
    let relation = original.relations().await?;
    assert_eq!(
        relation.ancestors(&carrier.run_id)?,
        [carrier.run_id.clone(), yes.run_id.clone()]
    );
    assert_eq!(
        relation
            .downstream(std::slice::from_ref(&yes.run_id))?
            .len(),
        2
    );
    let again = restored.task_handle(thread, id).await?;
    assert_eq!(again.tool_result(owner, yes).await?.unwrap().reference, old);
    let rows = again.tool_results(owner).await?;
    assert!(rows.iter().any(
        |(meta, proof)| proof.as_ref().is_some_and(|p| p.reference == old
            && meta == &p.call
            && p.requested_by.as_ref() == Some(owner))
    ));
    let sent = again.tool_dispatch(owner, yes).await?.unwrap();
    assert_eq!(sent.arguments, exact.arguments);
    assert_eq!(sent.approved_by.as_ref(), Some(owner));
    assert_eq!(sent.admission.allowed_by, stonetread::AllowedBy::Approval);
    assert_eq!(sent.admission.retries, 0);
    assert!(sent.connection.is_none() && sent.target.is_none());
    assert_redacted(&format!("{sent:?}"));
    restored.archive_thread(thread).await?;
    assert_eq!(
        old.resolve(&original, Some(owner))
            .await?
            .unwrap()
            .reference,
        old
    );
    let stranger = Author::user("another-reader");
    assert!(old.resolve(&original, Some(&stranger)).await.is_err());
    assert!(again.tool_result(&stranger, yes).await.is_err());
    assert!(again.tool_dispatch(&stranger, yes).await.is_err());
    assert!(again.tool_outcomes(&stranger).await.is_err());
    assert!(again.tool_results(&stranger).await.is_err());
    let meta = original.tool_call(&yes.tool_call_id).await?.unwrap();
    assert_eq!(meta, exact.call);
    assert_redacted(&serde_json::to_string(&meta)?);
    for key in [
        "revision",
        "tool_call_id",
        "result_run_id",
        "message_seq",
        "result_seq",
    ] {
        let mut value = serde_json::to_value(&old)?;
        value[key] = if key.ends_with("seq") {
            json!(0)
        } else {
            json!("other")
        };
        let changed: ToolResultRef = serde_json::from_value(value)?;
        assert!(changed.resolve(&original, Some(owner)).await?.is_none());
    }
    restored.delete_thread(thread).await?;
    assert!(!matches!(
        old.resolve(&original, Some(owner)).await,
        Ok(Some(_))
    ));
    assert!(original.relations().await.is_err());
    assert!(again.tool_dispatch(owner, yes).await.is_err());
    Ok(())
}

#[tokio::test]
async fn unknown_is_not_a_successful_response() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then_call("notify", json!({}))
        .then_text("Check");
    let rt = host(&MemoryStore::new(), &model, &Arc::default())
        .build()
        .await?;
    let owner = Author::user("desk-user");
    let task = rt
        .start_task(TaskRequest::new(
            ThreadId::generate(),
            "desk",
            &owner,
            "lost",
            "Notify",
        ))
        .await?;
    task.wait().await?;
    let entry = task.tool_outcomes(&owner).await?.remove(0);
    assert_eq!(entry.reason, Some(ToolOutcomeReason::ResultUnknown));
    assert!(task.tool_result(&owner, &entry).await?.is_none());
    let rows = task.tool_results(&owner).await?;
    assert!(
        matches!(rows.as_slice(), [(meta, None)] if meta.reason == Some(ToolOutcomeReason::ResultUnknown))
    );
    let lost = task.tool_dispatch(&owner, &entry).await?.unwrap();
    assert_eq!(lost.admission.allowed_by, stonetread::AllowedBy::Gate);
    assert!(lost.approved_by.is_none());
    assert_eq!(
        lost.target,
        Some(stonetread::ToolTarget::new("library", "north")?)
    );
    let address = RunRef::standalone_child(task.snapshot().await?.instance_id, entry.run_id);
    let run = rt.run_handle(&address);
    let metadata = run.tool_call(&entry.tool_call_id).await?.unwrap();
    assert_eq!(metadata.reason, entry.reason);
    assert!(
        run.tool_result(&entry.tool_call_id, Some(&owner))
            .await?
            .is_none()
    );
    assert_redacted(&format!("{metadata:?}"));
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn client_answers_are_external_but_their_carriers_are_related() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then_call("scan", json!({}))
        .then_text("Read")
        .then_text("Unrelated");
    let rt = host(&MemoryStore::new(), &model, &Arc::default())
        .build()
        .await?;
    let thread = ThreadId::generate();
    let scanner = stonetread::agui::Tool::builder("scan")
        .description("Scan the barcode")
        .parameters(json!({"type":"object","properties":{}}))
        .build();
    let first = rt
        .run(
            RunRequest::new(&thread, "desk")
                .message(Message::user("Scan"))
                .client_tools([scanner]),
        )
        .await?;
    let call = first.wait().await?.client_tool_calls[0].id.clone();
    assert!(first.tool_result(&call, None).await?.is_none());
    let next = rt
        .submit_tool_results(&thread, [ClientToolResult::new(&call, OUTPUT)])
        .await?
        .remove(0);
    next.wait().await?;
    let result = first.tool_result(&call, None).await?.unwrap();
    assert_eq!(result.call.runs_on, RunsOn::Client);
    assert_eq!(result.content, OUTPUT);
    assert!(result.reference.result_run_id.is_none());
    assert!(result.result_run_status.is_none());
    assert!(next.tool_call(&call).await?.is_none());
    let later = rt
        .run(RunRequest::new(&thread, "desk").message(Message::user("Other")))
        .await?;
    later.wait().await?;
    let links = first.relations().await?;
    assert_eq!(
        links.ancestors(&next.run_id)?,
        [next.run_id.clone(), first.run_id.clone()]
    );
    let downstream = links.downstream(std::slice::from_ref(&first.run_id))?;
    assert!(downstream.contains(&next.run_id) && !downstream.contains(&later.run_id));
    assert_eq!(links.ancestors(&later.run_id)?, [later.run_id]);
    assert!(links.ancestors(&RunId::generate()).is_err());
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn dispatch_peers_are_not_continuation_ancestors() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then_text("Located")
        .then_text("Ready")
        .then_text("Other");
    let store = MemoryStore::new();
    let rt = host(&store, &model, &Arc::default())
        .agent(Agent::builder("shelf").model("scripted").build()?)
        .build()
        .await?;
    let thread = ThreadId::generate();
    let dispatch = rt
        .dispatch(
            &thread,
            Message::user("Check").id("hold").author("user:one"),
            DispatchPlan::start("desk").then_on_success("shelf"),
        )
        .await?
        .wait()
        .await?;
    let a = dispatch.steps[0].run_id.clone().unwrap();
    let b = dispatch.steps[1].run_id.clone().unwrap();
    let c = rt
        .run(RunRequest::new(&thread, "shelf").message(Message::user("Other")))
        .await?;
    c.wait().await?;
    let links = RunRelations::load(&store, &thread.into()).await?;
    assert_eq!(links.ancestors(&b)?, std::slice::from_ref(&b));
    assert_eq!(links.dispatch_id(&a)?.unwrap().as_str(), "hold");
    assert_eq!(
        links.downstream(std::slice::from_ref(&b))?,
        [a, b].into_iter().collect()
    );
    assert!(links.dispatch_id(&c.run_id)?.is_none());
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn toolset_membership_is_pinned_and_a_second_task_cannot_claim_the_call() -> anyhow::Result<()>
{
    let model = ScriptedProvider::new()
        .then_call("catalog__find", json!({}))
        .then_text("Ready")
        .then_text("Other");
    let listing = ScriptedToolset::new("catalog")
        .account("private-account")
        .target(stonetread::ToolTarget::new("library", "west")?)
        .tool("find", "Lookup")
        .returns("find", json!(OUTPUT))
        .effect("find", ToolEffect::ReadOnly)
        .gate(|_, _, _| PermissionDecision::Open);
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("desk")
                .model("scripted")
                .collaboration(Collaboration::new())
                .toolset(listing.clone())
                .build()?,
        )
        .build()
        .await?;
    let owner = Author::user("staff");
    let thread = ThreadId::generate();
    let first = rt
        .start_task(TaskRequest::new(&thread, "desk", &owner, "one", "Find"))
        .await?;
    first.wait().await?;
    let entry = first.tool_outcomes(&owner).await?.remove(0);
    let verified = first.tool_result(&owner, &entry).await?.unwrap();
    assert_eq!(verified.call.toolset.as_deref(), Some("catalog"));
    assert_eq!(verified.call.effect, ToolEffect::ReadOnly);
    assert_eq!(verified.call.runs_on, RunsOn::Toolset);
    assert!(verified.content.contains(OUTPUT));
    assert!(!format!("{verified:?}").contains("private-account"));
    let sent = first.tool_dispatch(&owner, &entry).await?.unwrap();
    assert!(!format!("{sent:?}").contains("private-account"));
    let rows = first.tool_results(&owner).await?;
    assert!(
        matches!(rows.as_slice(), [(meta, Some(proof))] if meta == &verified.call && proof.connection == sent.connection && proof.target == sent.target)
    );
    assert_eq!(
        verified.target,
        Some(stonetread::ToolTarget::new("library", "west")?)
    );
    assert_eq!(
        verified.connection.as_ref().unwrap().id(),
        "private-account"
    );
    assert_eq!(sent.connection.unwrap().id(), "private-account");
    let second = rt
        .start_task(TaskRequest::new(&thread, "desk", &owner, "two", "Other"))
        .await?;
    second.wait().await?;
    assert!(second.tool_dispatch(&owner, &entry).await.is_err());
    assert!(second.tool_results(&owner).await?.is_empty());
    assert!(second.tool_result(&owner, &entry).await?.is_none());
    let mut wrong = entry.clone();
    wrong.toolset = None;
    assert!(first.tool_dispatch(&owner, &wrong).await.is_err());
    assert!(first.tool_result(&owner, &wrong).await?.is_none());
    rt.delete_thread(&thread).await?;
    assert!(first.tool_results(&owner).await.is_err());
    assert!(!matches!(
        first.tool_result(&owner, &entry).await,
        Ok(Some(_))
    ));
    assert_eq!(listing.calls().len(), 1);
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

async fn lookup_desk(model: &ScriptedProvider) -> anyhow::Result<Runtime> {
    let tool = Tool::builder("locate")
        .description("Locate")
        .function(|_, _| async { Ok::<_, ToolError>(OUTPUT) })
        .effect(ToolEffect::ReadOnly)
        .open();
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("lead")
                .model("scripted:lead")
                .collaboration(Collaboration::new())
                .subagent(Subagent::new("worker").description("Find books"))
                .build()?,
        )
        .agent(
            Agent::builder("worker")
                .model("scripted:worker")
                .tool(tool)
                .build()?,
        )
        .build()
        .await?;
    Ok(rt)
}

#[tokio::test]
async fn a_reused_journal_does_not_give_the_followup_access_to_the_earlier_call()
-> anyhow::Result<()> {
    let hold = Pause::new();
    let wait = || {
        Reply::call(
            "wait_agent",
            json!({"tasks":[],"mode":"all","timeout_ms":30000}),
        )
    };
    let model = ScriptedProvider::new()
        .script(
            "lead",
            [
                Reply::call("spawn_agent", json!({"agent":"worker","task":"Find copy"})),
                wait(),
            ],
        )
        .script(
            "worker",
            [
                Reply::call("locate", json!({})),
                Reply::text("Found").pause_after(0, hold.clone()),
                Reply::call("locate", json!({})),
                Reply::text("Checked"),
            ],
        );
    let rt = lookup_desk(&model).await?;
    let thread = ThreadId::generate();
    let owner = Author::user("staff");
    let request = TaskRequest::new(&thread, "lead", &owner, "batch", "Find the copy twice");
    let root = rt.start_task(request).await?;
    tokio::time::timeout(Duration::from_secs(15), hold.entered()).await?;
    let first = rt
        .tasks(&thread)
        .await?
        .into_iter()
        .find(|j| j.agent == "worker")
        .unwrap();
    model.queue_for(
        "lead",
        Reply::call(
            "followup_task",
            json!({"instance_id":first.instance_id,"task":"Check again"}),
        ),
    );
    model.queue_for("lead", wait());
    model.queue_for("lead", Reply::text("Done"));
    hold.release();
    tokio::time::timeout(Duration::from_secs(15), root.wait()).await??;
    let second = rt
        .tasks(&thread)
        .await?
        .into_iter()
        .find(|j| j.agent == "worker" && j.id != first.id)
        .unwrap();
    assert_eq!(first.instance_id, second.instance_id);
    let before = rt.task_handle(&thread, &first.id).await?;
    let after = rt.task_handle(&thread, &second.id).await?;
    let entry = before.tool_outcomes(&owner).await?.remove(0);
    let original = before.tool_result(&owner, &entry).await?.unwrap();
    assert_eq!(
        root.tool_result(&owner, &entry).await?.unwrap().reference,
        original.reference
    );
    assert!(after.tool_result(&owner, &entry).await?.is_none());
    let later = after.tool_outcomes(&owner).await?.remove(0);
    let current = after.tool_results(&owner).await?;
    assert!(matches!(current.as_slice(), [(call,Some(_))] if call.run.run_id == later.run_id));
    let tree = root.tool_results(&owner).await?;
    for id in [&entry.run_id, &later.run_id] {
        assert_eq!(
            tree.iter()
                .filter(|(c, p)| c.run.run_id == *id && p.is_some())
                .count(),
            1
        );
    }
    let mut forged = entry;
    forged.origin = later.origin.clone();
    assert!(after.tool_result(&owner, &forged).await?.is_none());
    assert_ne!(
        original.reference,
        after.tool_result(&owner, &later).await?.unwrap().reference
    );
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

// Intercept just the read side of an otherwise real memory store. None of
// these changes rewrite persisted history or induce a second execution.
#[derive(Default)]
struct Reads {
    store: MemoryStore,
    change: AtomicUsize,
    payload_queries: AtomicUsize,
    batch_queries: AtomicUsize,
}

impl std::ops::Deref for Reads {
    type Target = MemoryStore;
    fn deref(&self) -> &Self::Target {
        &self.store
    }
}

impl Reads {
    fn run<'a>(
        &'a self,
        reference: &'a RunRef,
    ) -> stonetread::store::StoreFuture<'a, Option<stonetread::store::RunRecord>> {
        Box::pin(async move {
            let mut row = stonetread::Store::run(&self.store, reference).await?;
            if let Some(snapshot) = row
                .as_mut()
                .and_then(|record| record.agent_snapshot.as_mut())
            {
                match self.change.load(Ordering::SeqCst) {
                    10 => snapshot.key = "other-agent".into(),
                    11 => snapshot.definition_revision = Some("changed-definition".into()),
                    12 => snapshot.toolsets[0].account = Some("different-connection".into()),
                    13 => snapshot.toolsets[0].owner_id = Some("user:other".into()),
                    14 => {
                        snapshot.toolsets[0].target =
                            Some(stonetread::ToolTarget::new("library", "south")?);
                    }
                    _ => (),
                }
            }
            Ok(row)
        })
    }

    fn questions<'a>(
        &'a self,
        query: &'a stonetread::store::QuestionQuery,
    ) -> stonetread::store::StoreFuture<'a, Vec<stonetread::store::QuestionRecord>> {
        Box::pin(async move {
            let mut rows = stonetread::Store::questions(&self.store, query).await?;
            for q in &mut rows {
                match self.change.load(Ordering::SeqCst) {
                    18 => q.answer = Some(Answer::reject(&q.question_id).to_stored()),
                    19 => q.answered_by = None,
                    20 => q.body.agent_instance = Some("other-instance".into()),
                    _ => (),
                }
            }
            Ok(rows)
        })
    }

    fn messages<'a>(
        &'a self,
        query: &'a stonetread::store::MessageQuery,
    ) -> stonetread::store::StoreFuture<'a, Vec<StoredMessage>> {
        Box::pin(async move {
            let mut rows = stonetread::Store::messages(&self.store, query).await?;
            let change = self.change.load(Ordering::SeqCst);
            if query.roles == [Role::Assistant, Role::Tool] && query.run.is_some() {
                self.batch_queries.fetch_add(1, Ordering::SeqCst);
                match change {
                    15 => rows.retain(|m| m.role != Role::Assistant),
                    16 => rows.retain(|m| m.role != Role::Tool),
                    17 | 19 => {
                        for row in rows.iter_mut().filter(|m| m.role == Role::Tool) {
                            row.message.approved_by =
                                (change == 17).then(|| Author::user("stranger"));
                        }
                    }
                    _ => (),
                }
                return Ok(rows);
            }
            if change > 0 {
                self.payload_queries.fetch_add(1, Ordering::SeqCst);
                assert_eq!(query.after_seq + 1, query.through_seq.unwrap());
                for row in &mut rows {
                    match (row.role, change) {
                        (Role::Tool, 1) => row.message.content.push_str(" altered"),
                        (Role::Tool, 2) => row.run_id = Some("sibling".into()),
                        (Role::Tool, 3) => row.message.incomplete = true,
                        (Role::Tool, 4) => row.message.tool_call_id = Some("different".into()),
                        (Role::Tool, 5) => row.message.allowed_by = None,
                        (Role::Assistant, 6) => row.message.tool_calls[0].arguments.push(' '),
                        (Role::Assistant, 7) => row.message.tool_calls.clear(),
                        (Role::Tool, 8) => row.seq += 1,
                        (Role::Tool, 9) => row.message.author = Some(Author::user("other")),
                        _ => (),
                    }
                }
            }
            Ok(rows)
        })
    }
}
struct Wrapped {
    reads: Arc<Reads>,
}
impl stonetread::Store for Wrapped {
    stonetread::forward_store_methods!((reads);event_writes,run_state,sweeps,observers,grants,thread_admin,reads);
}

#[tokio::test]
async fn changed_source_or_unrelated_turn_never_resolves_a_saved_pointer() -> anyhow::Result<()> {
    let reads = Arc::new(Reads::default());
    let model = ScriptedProvider::new()
        .then_call("catalog", json!({}))
        .then_text("Done")
        .then_text("Unrelated");
    let tool = Tool::builder("catalog")
        .description("Check the catalogue")
        .function(|_, _| async { Ok::<_, ToolError>(OUTPUT) })
        .effect(ToolEffect::ReadOnly)
        .open();
    let rt = Runtime::builder()
        .store(Wrapped {
            reads: reads.clone(),
        })
        .model_provider(model.clone())
        .agent(
            Agent::builder("desk")
                .model("scripted")
                .tool(tool)
                .build()?,
        )
        .build()
        .await?;
    let owner = Author::user("staff");
    let thread = ThreadId::generate();
    let request = |text| {
        RunRequest::new(&thread, "desk")
            .requested_by(owner.clone())
            .message(Message::user(text))
    };
    let first = rt.run(request("Read")).await?;
    first.wait().await?;
    rt.run(request("Other").run_id("sibling"))
        .await?
        .wait()
        .await?;
    let public = agui::run_snapshot(&rt, &thread, &first.run_id).await?;
    assert_redacted(&serde_json::to_string(&public)?);
    let call = public.tool_calls[0].tool_call_id.clone();
    let result = first.tool_result(&call, Some(&owner)).await?.unwrap();
    let saved = result.reference;
    reads.change.store(1, Ordering::SeqCst);
    let _ = first.tool_call(&call).await?;
    assert!(
        first
            .tool_result(&call, Some(&Author::user("other")))
            .await
            .is_err()
    );
    let mut wrong = saved.clone();
    wrong.result_seq += 1;
    assert!(wrong.resolve(&first, Some(&owner)).await?.is_none());
    assert_eq!(reads.payload_queries.load(Ordering::SeqCst), 0);
    for change in 1..=11 {
        reads.change.store(change, Ordering::SeqCst);
        assert!(
            saved.resolve(&first, Some(&owner)).await?.is_none(),
            "change {change}"
        );
    }
    reads.change.store(0, Ordering::SeqCst);
    assert_eq!(
        saved.resolve(&first, Some(&owner)).await?.unwrap().content,
        OUTPUT
    );
    assert_eq!(
        agui::run_snapshot(&rt, &thread, &first.run_id).await?,
        public
    );
    rt.delete_thread(&thread).await?;
    assert!(!matches!(
        saved.resolve(&first, Some(&owner)).await,
        Ok(Some(_))
    ));
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn batch_keeps_the_requester_connection_owner_and_target_across_carriers()
-> anyhow::Result<()> {
    let by = Author::user("visitor");
    let librarian = Author::user("librarian");
    let target = stonetread::ToolTarget::new("library", "north")?;
    let provider = ScriptedProvider::new()
        .then(Reply::call("library__lookup", json!({})).and_call("library__lookup", json!({})))
        .then_text("done");
    let listing = ScriptedToolset::new("library")
        .account("north-01")
        .account_owner(librarian.clone())
        .target(target.clone())
        .tool("lookup", "lookup")
        .returns("lookup", json!(OUTPUT))
        .effect("lookup", ToolEffect::ReadOnly);
    let reads = Arc::new(Reads::default());
    let rt = Runtime::builder()
        .store(Wrapped {
            reads: reads.clone(),
        })
        .model_provider(provider.clone())
        .agent(
            Agent::builder("desk")
                .model("scripted")
                .toolset(listing)
                .build()?,
        )
        .build()
        .await?;
    let first = rt
        .run(
            RunRequest::threadless("desk")
                .agent_instance("branch-desk")
                .requested_by(&by)
                .message("Find both books"),
        )
        .await?;
    let questions = first.wait().await?.pending_questions;
    assert_eq!(questions.len(), 2);
    let carrier = first
        .answer(
            [
                Answer::approve(&questions[0].id),
                Answer::reject(&questions[1].id),
            ],
            &librarian,
        )
        .await?;
    carrier.wait().await?;
    for handle in [&first, &carrier] {
        reads.batch_queries.store(0, Ordering::SeqCst);
        assert!(handle.tool_results(&librarian).await.is_err());
        assert_eq!(reads.batch_queries.load(Ordering::SeqCst), 0);
        let batch = handle.tool_results(&by).await?;
        assert_eq!(reads.batch_queries.load(Ordering::SeqCst), 2);
        assert_eq!(batch.len(), 2);
        assert!(
            batch
                .iter()
                .any(|(c, p)| c.status == ToolCallStatus::Rejected && p.is_none())
        );
        let proof = batch.into_iter().find_map(|(_, p)| p).unwrap();
        assert_eq!(proof.requested_by.as_ref(), Some(&by));
        assert_eq!(
            proof.agent_instance.as_ref().unwrap().as_str(),
            "branch-desk"
        );
        assert_eq!(proof.approved_by.as_ref(), Some(&librarian));
        let connection = proof.connection.unwrap();
        assert_eq!(connection.id(), "north-01");
        assert_eq!(connection.owner(), Some(&librarian));
        assert_eq!(proof.target.as_ref(), Some(&target));
    }
    for change in [12, 13, 14, 16, 17, 18, 19, 20] {
        reads.change.store(change, Ordering::SeqCst);
        let rows = first.tool_results(&by).await?;
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter().all(|(_, proof)| proof.is_none()),
            "change {change}"
        );
    }
    reads.change.store(15, Ordering::SeqCst);
    assert!(first.tool_results(&by).await.is_err());
    reads.change.store(0, Ordering::SeqCst);
    provider.assert_done();
    rt.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn stopped_pending_calls_do_not_disappear_from_a_batch() -> anyhow::Result<()> {
    let model = ScriptedProvider::new().then_call("hold", json!({"reader":INPUT}));
    let calls = Arc::new(AtomicUsize::new(0));
    let rt = host(&MemoryStore::new(), &model, &calls).build().await?;
    let by = Author::user("staff");
    let run = rt
        .run(
            RunRequest::threadless("desk")
                .requested_by(&by)
                .message("Hold"),
        )
        .await?;
    assert_eq!(run.wait().await?.pending_questions.len(), 1);
    run.cancel().await?;
    let batch = run.tool_results(&by).await?;
    assert!(matches!(batch.as_slice(),[(meta,None)] if meta.status != ToolCallStatus::Succeeded));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    rt.shutdown().await;
    Ok(())
}
