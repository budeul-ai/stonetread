//! Check a museum loan after the return desk lost its reply.
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use stonetread::model::{ChatMessage, ModelError, ModelProvider, ModelRequest, ModelStream};
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::time::UtcDateTime;
use stonetread::{
    CallOrigin, QuestionKind, RunStart, TaskStatus, ToolCallId, ToolConnection, ToolEffect,
    ToolOutcomeReason, callbacks::BoxFuture,
};
use stonetread::{
    ToolCallStatus, Toolset, ToolsetCall, ToolsetCallError, ToolsetListing, ToolsetOutput,
    ToolsetTool, store::RetryTarget, store::ToolObservation,
};

const LOAN: &str = "L-17";
const FOLIO: &str = "F-18";
const TOOL: &str = "desk__return_folio";

struct Entry {
    origin: CallOrigin,
    call: ToolCallId,
    owner: Author,
    arguments: Value,
    received_at: UtcDateTime,
    receipt: String,
}

// A local stand-in for the museum's authoritative circulation register.
#[derive(Clone)]
struct Desk {
    librarian: Author,
    register: Arc<Mutex<Vec<Entry>>>,
}

impl Toolset for Desk {
    fn name(&self) -> &'static str {
        "desk"
    }

    fn account_owner(&self) -> Option<&Author> {
        Some(&self.librarian)
    }

    fn account(&self) -> Option<&'static str> {
        Some("circulation")
    }

    fn allows_unknown_retry(&self) -> bool {
        false
    }

    fn list_tools<'a>(
        &'a self,
        _: &'a RunStart,
    ) -> BoxFuture<'a, Result<ToolsetListing, ToolsetCallError>> {
        Box::pin(async {
            let tool = ToolsetTool::builder("return_folio")
                .description("Record the return of one loaned folio")
                .input_schema(json!({
                    "type":"object",
                    "properties":{"loan":{"type":"string"},"folio":{"type":"string"}},
                    "required":["loan","folio"],"additionalProperties":false
                }))
                .effect(ToolEffect::ExternalChange)
                .observe_only_on_unknown()
                .build();
            Ok(ToolsetListing::new([tool]))
        })
    }

    fn call<'a>(
        &'a self,
        call: ToolsetCall,
        cx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<ToolsetOutput, ToolsetCallError>> {
        Box::pin(async move {
            let args = call.arguments;
            if call.tool != "return_folio"
                || cx.requested_by() != Some(&self.librarian)
                || cx.approved_by() != Some(&self.librarian)
                || args != json!({"loan":LOAN,"folio":FOLIO})
            {
                return Err(ToolsetCallError::NotSent(
                    "Check the librarian and loan".into(),
                ));
            }
            // A model can propose the action again under a fresh call ID.
            // Here the same loan and folio identify the same business event.
            let attempt = cx
                .inspect_attempt(TOOL, &args)
                .await
                .map_err(|_| ToolsetCallError::NotSent("Cannot verify this attempt".into()))?;
            if attempt.prior_unknown {
                return Err(ToolsetCallError::NotSent("Check the register first".into()));
            }
            if attempt.admission.retries != 0 || cx.is_cancelled() {
                return Err(ToolsetCallError::NotSent("Return stopped".into()));
            }
            let mut register = self.register.lock().expect("register");
            let receipt = format!("R-{}", register.len() + 1);
            register.push(Entry {
                origin: cx.origin().clone(),
                call: cx.tool_call_id().clone(),
                owner: self.librarian.clone(),
                arguments: args,
                received_at: UtcDateTime::now(),
                receipt,
            });
            Err(ToolsetCallError::Unknown("Return desk disconnected".into()))
        })
    }
}

impl Desk {
    // Only the trusted host reads the register. A partial or ambiguous match
    // leaves the decision open for a person to investigate.
    fn check(&self, by: &Author, target: &RetryTarget) -> Option<ToolObservation> {
        let approved = &target.approval;
        if by != &self.librarian
            || target.approved_by != *by
            || !target.retry.is_observation_only()
            || approved.tool.as_deref() != Some(TOOL)
            || approved.account.as_deref() != self.account()
            || approved.account_owner.as_ref() != Some(by)
        {
            return None;
        }
        let args: Value = serde_json::from_str(approved.arguments.as_deref()?).ok()?;
        let rows = self.register.lock().ok()?;
        let call = approved.tool_call_id.as_ref()?;
        let mut matches = rows
            .iter()
            .filter(|entry| entry.origin == approved.origin && &entry.call == call);
        let row = matches.next()?;
        if matches.next().is_some()
            || row.owner != *by
            || row.arguments != args
            || !(target.started_at..=target.reported_at).contains(&row.received_at)
        {
            return None;
        }
        let current = json!({"folio":row.arguments["folio"],"loan":row.arguments["loan"],
                             "receipt":row.receipt,"status":"returned"});
        ToolObservation::new(format!("register:{}", row.receipt), current.to_string()).ok()
    }
}

// A local model reads the private observation before it can name the receipt.
struct LocalModel;
impl ModelProvider for LocalModel {
    fn name(&self) -> &'static str {
        "local"
    }

    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        Box::pin(async move {
            let model = ScriptedProvider::new();
            let response = match request.messages().last() {
                Some(ChatMessage::User {
                    framework: None, ..
                }) => model.then_call(TOOL, json!({"loan":LOAN,"folio":FOLIO})),
                Some(ChatMessage::Tool { content, .. }) => {
                    let current: Value = content
                        .lines()
                        .last()
                        .and_then(|line| serde_json::from_str(line).ok())
                        .ok_or_else(|| ModelError::Other("No matching register entry".into()))?;
                    let receipt = current["receipt"]
                        .as_str()
                        .filter(|_| {
                            current["status"] == "returned"
                                && current["folio"] == FOLIO
                                && current["loan"] == LOAN
                        })
                        .ok_or_else(|| ModelError::Other("Check the return manually".into()))?;
                    model.then_text(format!(
                        "The register now shows folio {FOLIO} returned on loan {LOAN} ({receipt}). The original reply was lost."
                    ))
                }
                _ => return Err(ModelError::Other("Unexpected request".into())),
            };
            response.stream(request).await
        })
    }
}

async fn open(
    store: MemoryStore,
    desk: &Desk,
    model: impl ModelProvider + 'static,
) -> stonetread::Result<Runtime> {
    let model_name = model.name().to_owned();
    Runtime::builder()
        .store(store)
        .model_provider(model)
        .delegated_approvals(true)
        .agent(
            Agent::builder("curator")
                .model(format!("{model_name}:curator"))
                .collaboration(Collaboration::new())
                .subagent(Subagent::new("desk").description("Record folio returns"))
                .build()?,
        )
        .agent(
            Agent::builder("desk")
                .model(model_name)
                .collaboration(Collaboration::new())
                .toolset(desk.clone())
                .build()?,
        )
        .build()
        .await
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> stonetread::Result<()> {
    let owner = Author::user("librarian");
    let desk = Desk {
        librarian: owner.clone(),
        register: Arc::default(),
    };
    let store = MemoryStore::new();
    let thread = ThreadId::generate();
    let first = open(store.clone(), &desk, LocalModel).await?;
    let task = first
        .start_task(stonetread::TaskRequest::new(
            &thread,
            "desk",
            &owner,
            "return-17",
            "Return folio F-18 on loan L-17",
        ))
        .await?;
    let approval = task
        .wait_for_questions(&owner)
        .await?
        .expect("approval")
        .remove(0);
    assert_eq!(approval.kind, QuestionKind::Approval);
    first
        .answer(&thread, [Answer::approve(&approval.id)], &owner)
        .await?;
    let retry = task
        .wait_for_questions(&owner)
        .await?
        .expect("waiting for the register")
        .remove(0);
    assert!(retry.is_observation_only());
    assert_eq!(task.snapshot().await?.status, TaskStatus::WaitingInput);
    let id = task.id().to_owned();
    first.shutdown().await;
    drop((first, task));

    let next = open(store, &desk, LocalModel).await?;
    let task = next.task_handle(&thread, &id).await?;
    assert_eq!(
        next.questions_for(&thread, &owner).await?,
        std::slice::from_ref(&retry)
    );
    assert!(
        next.answer(&thread, [Answer::approve(&retry.id)], &owner)
            .await
            .is_err()
    );
    let target = task
        .retry_target(&owner, &retry)
        .await?
        .expect("original approved call");
    assert_eq!(target.approval, approval);
    let Some(current) = desk.check(&owner, &target) else {
        next.shutdown().await;
        return Err(stonetread::Error::store(
            "Check the register manually. No second return was sent.",
        ));
    };
    assert!(task.reconcile_retry(&owner, &target, &current).await?);
    // An uncertain submission can be repeated with exactly the same observation.
    assert!(task.reconcile_retry(&owner, &target, &current).await?);
    let done = task.wait().await?;
    assert_eq!(done.status, TaskStatus::Completed);
    assert_eq!(next.questions_for(&thread, &owner).await?, []);

    let calls = task.tool_outcomes(&owner).await?;
    let [call] = calls.as_slice() else {
        panic!("expected one call")
    };
    assert_eq!(call.status, ToolCallStatus::Unknown);
    assert_eq!(call.reason, Some(ToolOutcomeReason::ResultUnknown));
    assert!(task.tool_result(&owner, call).await?.is_none());
    // We can tell which return was sent, not whether it succeeded. The
    // independently verified observation below is still required.
    let sent = task.tool_dispatch(&owner, call).await?.expect("dispatch");
    assert_eq!(sent.approved_by.as_ref(), Some(&owner));
    assert_eq!(
        sent.connection.as_ref().map(ToolConnection::id),
        Some("circulation")
    );
    assert_eq!(sent.admission.retries, 0);
    assert_eq!(Some(sent.arguments), approval.arguments);
    let checked = task
        .tool_observation(&owner, call)
        .await?
        .expect("current state");
    assert_eq!(checked.target, target);
    assert_eq!(checked.observation, current);
    assert_eq!(desk.register.lock().expect("register").len(), 1);
    let report = task.publish_result(&owner).await?;
    let rows = next.stored_messages(&thread).await?;
    let [row] = rows.as_slice() else {
        panic!("expected one published report")
    };
    assert_eq!(row.id, report);
    assert_eq!(done.result.as_deref(), Some(row.content.as_str()));
    assert!(row.content.contains("R-1"));
    println!("{}", row.content);
    next.shutdown().await;
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn a_new_call_id_cannot_return_the_same_loan_twice() -> stonetread::Result<()> {
    let owner = Author::user("librarian");
    let desk = Desk {
        librarian: owner.clone(),
        register: Arc::default(),
    };
    let thread = ThreadId::generate();
    let args = json!({"loan":LOAN,"folio":FOLIO});
    let model = ScriptedProvider::new()
        .then_call(TOOL, args.clone())
        .then_call(TOOL, args)
        .then_text("Checked the register. No second return was sent.");
    let rt = open(MemoryStore::new(), &desk, model.clone()).await?;
    let task = rt
        .start_task(stonetread::TaskRequest::new(
            &thread,
            "desk",
            &owner,
            "repeat",
            "Return the folio",
        ))
        .await?;
    let approval = task
        .wait_for_questions(&owner)
        .await?
        .expect("approval")
        .remove(0);
    rt.answer(&thread, [Answer::approve(&approval.id)], &owner)
        .await?;
    let wait = task
        .wait_for_questions(&owner)
        .await?
        .expect("observation")
        .remove(0);
    let target = task.retry_target(&owner, &wait).await?.expect("target");
    let check = desk.check(&owner, &target).expect("register");
    assert!(task.reconcile_retry(&owner, &target, &check).await?);

    // A fresh proposal could pass the normal approval gate. The host checks
    // for a previous unknown attempt before making any external change.
    let other = task
        .wait_for_questions(&owner)
        .await?
        .expect("new proposal")
        .remove(0);
    assert_eq!(other.kind, QuestionKind::Approval);
    assert_ne!(other.tool_call_id, approval.tool_call_id);
    rt.answer(&thread, [Answer::approve(&other.id)], &owner)
        .await?;
    assert_eq!(task.wait().await?.status, TaskStatus::Completed);
    let calls = task.tool_outcomes(&owner).await?;
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].status, ToolCallStatus::Unknown);
    assert_eq!(calls[1].status, ToolCallStatus::Failed);
    assert!(model.requests().last().is_some_and(|r| matches!(
        r.messages().last(),
        Some(ChatMessage::Tool { content, .. }) if content.contains("Check the register first")
    )));
    assert_eq!(desk.register.lock().expect("register").len(), 1);
    rt.shutdown().await;
    Ok(())
}

// The curator can see the pending question. Only the desk's own task can
// match a register entry to that attempt, even after a restart.
#[tokio::test(flavor = "current_thread")]
async fn a_curator_delegates_the_return_without_inheriting_the_desk_account()
-> stonetread::Result<()> {
    use stonetread::testing::Reply;

    let owner = Author::user("librarian");
    let desk = Desk {
        librarian: owner.clone(),
        register: Arc::default(),
    };
    let model = ScriptedProvider::new();
    model.queue_for(
        "curator",
        Reply::call(
            "spawn_agent",
            json!({"agent":"desk","task":"Return F-18 on loan L-17"}),
        ),
    );
    model.queue_for(
        "curator",
        Reply::call(
            "wait_agent",
            json!({"tasks":[],"mode":"all","timeout_ms":30000}),
        ),
    );
    model.queue_for("curator", Reply::text("The return is recorded."));
    model.queue(Reply::call(TOOL, json!({"loan":LOAN,"folio":FOLIO})));
    model.queue(Reply::text("The register confirms this return."));

    let store = MemoryStore::new();
    let thread = ThreadId::generate();
    let first = open(store.clone(), &desk, model.clone()).await?;
    let lead = first
        .start_task(stonetread::TaskRequest::new(
            &thread,
            "curator",
            &owner,
            "return-18",
            "Check the loan",
        ))
        .await?;
    let approval = lead
        .wait_for_questions(&owner)
        .await?
        .expect("approval")
        .remove(0);
    first
        .answer(&thread, [Answer::approve(&approval.id)], &owner)
        .await?;
    let wait = lead
        .wait_for_questions(&owner)
        .await?
        .expect("register")
        .remove(0);
    assert!(wait.is_observation_only());
    let worker = wait.origin.task.as_deref().expect("child");
    assert_ne!(worker, lead.id());
    first.shutdown().await;

    let next = open(store, &desk, model.clone()).await?;
    let task = next.task_handle(&thread, worker).await?;
    let parent = next.task_handle(&thread, lead.id()).await?;
    let target = task
        .retry_target(&owner, &wait)
        .await?
        .expect("approved call");
    let read = desk.check(&owner, &target).expect("register entry");
    assert!(!parent.reconcile_retry(&owner, &target, &read).await?);
    assert!(task.reconcile_retry(&owner, &target, &read).await?);
    assert_eq!(parent.wait().await?.status, TaskStatus::Completed);
    assert_eq!(desk.register.lock().expect("register").len(), 1);
    next.shutdown().await;
    model.assert_done();
    Ok(())
}
