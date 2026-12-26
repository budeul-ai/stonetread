//! Check a museum loan after the return desk lost its reply.
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use stonetread::model::{ChatMessage, ModelError, ModelProvider, ModelRequest, ModelStream};
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::time::UtcDateTime;
use stonetread::{RetryTarget, ToolCallStatus, ToolObservation};

const LOAN: &str = "L-17";
const FOLIO: &str = "F-18";
const TOOL: &str = "return_folio";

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

impl Desk {
    fn tool(&self) -> Tool {
        let desk = self.clone();
        Tool::builder(TOOL)
            .description("Record the return of one loaned folio")
            .input_schema(json!({
                "type":"object",
                "properties":{"loan":{"type":"string"},"folio":{"type":"string"}},
                "required":["loan","folio"],"additionalProperties":false
            }))
            .effect(ToolEffect::ExternalChange)
            .function(move |cx, args| {
                let desk = desk.clone();
                async move {
                    if cx.is_cancelled()
                        || cx.requested_by() != Some(&desk.librarian)
                        || cx.approved_by() != Some(&desk.librarian)
                        || args != json!({"loan":LOAN,"folio":FOLIO})
                    {
                        return Err(ToolError::new("Check the librarian and the loan"));
                    }
                    let mut register = desk.register.lock().expect("register");
                    let receipt = format!("R-{}", register.len() + 1);
                    register.push(Entry {
                        origin: cx.origin().clone(),
                        call: cx.tool_call_id().clone(),
                        owner: desk.librarian,
                        arguments: args,
                        received_at: UtcDateTime::now(),
                        receipt,
                    });
                    Err::<String, _>(ToolError::unknown("Return desk disconnected"))
                }
            })
            .approval()
    }

    // Only the trusted host reads the register. A partial or ambiguous match
    // leaves the decision open for a person to investigate.
    fn check(&self, by: &Author, target: &RetryTarget) -> Option<ToolObservation> {
        let approved = &target.approval;
        if by != &self.librarian
            || target.approved_by != *by
            || approved.tool.as_deref() != Some(TOOL)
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

async fn open(store: MemoryStore, desk: &Desk) -> stonetread::Result<Runtime> {
    Runtime::builder()
        .store(store)
        .model_provider(LocalModel)
        .delegated_approvals(true)
        .agent(
            Agent::builder("desk")
                .model("local")
                .collaboration(Collaboration::new())
                .tool(desk.tool())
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
    let first = open(store.clone(), &desk).await?;
    let task = first
        .start_task(
            &thread,
            "desk",
            &owner,
            "return-17",
            "Return folio F-18 on loan L-17",
        )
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
        .expect("retry")
        .remove(0);
    assert_eq!(retry.kind, QuestionKind::Retry);
    assert_eq!(task.snapshot().await?.status, TaskStatus::WaitingInput);
    let id = task.id().to_owned();
    first.shutdown().await;
    drop((first, task));

    let next = open(store, &desk).await?;
    let task = next.task_handle(&thread, &id).await?;
    assert_eq!(
        next.questions_for(&thread, &owner).await?,
        std::slice::from_ref(&retry)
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
