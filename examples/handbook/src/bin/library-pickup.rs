//! A library stages one reserved copy, declines another, restarts the desk,
//! and compares the barcode scanner's report with the original shelf receipt.
//! Both the catalogue and scanner are local fixtures. No network service.
use anyhow::{Context, ensure};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use stonetread::testing::{Reply, ScriptedProvider};
use stonetread::{ClientToolResult, RunsOn, ToolResultRef, prelude::*};

type Shelf = Arc<Mutex<BTreeSet<String>>>;

async fn open(
    store: MemoryStore,
    shelf: Shelf,
    model: ScriptedProvider,
) -> anyhow::Result<Runtime> {
    let reserve = Tool::builder("stage_copy")
        .description("Move an approved copy to the collection desk")
        .input_schema(
            json!({"type":"object","properties":{"copy":{"type":"string"}},"required":["copy"]}),
        )
        .function(move |_, args| {
            let shelf = shelf.clone();
            async move {
                let copy = args["copy"]
                    .as_str()
                    .ok_or_else(|| ToolError::new("missing copy"))?;
                if !shelf.lock().expect("shelf").insert(copy.to_owned()) {
                    return Err(ToolError::new("already staged"));
                }
                Ok(json!({"copy":copy,"bin":"C7"}).to_string())
            }
        })
        .approval()
        .effect(ToolEffect::ExternalChange);
    Ok(Runtime::builder()
        .store(store)
        .model_provider(model)
        .agent(
            Agent::builder("shelf")
                .collaboration(Collaboration::new())
                .model("scripted")
                .tool(reserve)
                .build()?,
        )
        .agent(Agent::builder("desk").model("scripted").build()?)
        .delegated_approvals(true)
        .build()
        .await?)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let store = MemoryStore::new();
    let shelf = Shelf::default();
    let staff = Author::user("librarian");
    let thread = ThreadId::generate();
    let model = ScriptedProvider::new()
        .then(
            Reply::call("stage_copy", json!({"copy":"B-104"}))
                .and_call("stage_copy", json!({"copy":"B-205"})),
        )
        .then_text("Shelf request processed");
    let first = open(store.clone(), shelf.clone(), model.clone()).await?;
    let request = TaskRequest::new(
        &thread,
        "shelf",
        &staff,
        "hold-32",
        "Prepare the reserved copies",
    );
    let batch = first.start_task(request).await?;
    let questions = batch
        .wait_for_questions(&staff)
        .await?
        .context("approval missing")?;
    ensure!(questions.len() == 2);
    let mut decisions = vec![];
    for q in questions {
        ensure!(q.kind == QuestionKind::Approval && q.tool.as_deref() == Some("stage_copy"));
        let requested: Value =
            serde_json::from_str(q.arguments.as_deref().context("copy missing")?)?;
        // The library's policy allows only the reader's current reservation.
        decisions.push(if requested["copy"] == "B-104" {
            Answer::approve(&q.id)
        } else {
            Answer::reject(&q.id)
        });
    }
    first.answer(&thread, decisions, &staff).await?;
    ensure!(batch.wait().await?.status == TaskStatus::Completed);
    // Rejections stay in the same list and cannot supply a receipt.
    let calls = batch.tool_results(&staff).await?;
    ensure!(calls.len() == 2);
    ensure!(
        calls
            .iter()
            .any(|(c, proof)| c.status == ToolCallStatus::Rejected && proof.is_none())
    );
    let (approved, result) = calls
        .into_iter()
        .find(|(c, _)| c.status == ToolCallStatus::Succeeded)
        .context("expected receipt")?;
    ensure!(approved.effect == ToolEffect::ExternalChange && approved.tool == "stage_copy");
    let receipt = result.context("receipt missing")?;
    ensure!(receipt.requested_by.as_ref() == Some(&staff));
    ensure!(receipt.approved_by.as_ref() == Some(&staff));
    ensure!(
        receipt
            .reference
            .result_run_id
            .as_ref()
            .is_some_and(|id| *id != approved.run.run_id)
    );
    // Keep only the pointer. Renewal of access remains the library's decision.
    let saved = serde_json::to_string(&receipt.reference)?;
    drop(receipt);
    first.shutdown().await;
    drop(batch);
    drop(first);
    model.assert_done();

    let model = ScriptedProvider::new()
        .then_call("scan_barcode", json!({}))
        .then_text("Barcode received");
    let desk = open(store, shelf.clone(), model.clone()).await?;
    let pointer: ToolResultRef = serde_json::from_str(&saved)?;
    let source = desk.run_handle(&pointer.run);
    let mut stale = pointer.clone();
    stale.revision = "old".into();
    ensure!(stale.resolve(&source, Some(&staff)).await?.is_none());
    let original = pointer
        .resolve(&source, Some(&staff))
        .await?
        .context("source changed")?;
    let staged: Value = serde_json::from_str(&original.content)?;
    ensure!(staged["copy"] == "B-104" && shelf.lock().expect("shelf").len() == 1);

    let scanner = stonetread::agui::Tool::builder("scan_barcode")
        .description("Scan the book")
        .parameters(json!({"type":"object","properties":{}}))
        .build();
    let scan = desk
        .run(
            RunRequest::new(&thread, "desk")
                .requested_by(staff.clone())
                .message("Read the barcode")
                .client_tools([scanner]),
        )
        .await?;
    let id = scan.wait().await?.client_tool_calls[0].id.clone();
    let pending = scan.tool_call(&id).await?.context("scan request missing")?;
    ensure!(pending.status == ToolCallStatus::AwaitingClient);
    ensure!(scan.tool_result(&id, Some(&staff)).await?.is_none());
    let next = desk
        .submit_tool_results(&thread, [ClientToolResult::new(&id, "B-104")])
        .await?
        .remove(0);
    next.wait().await?;
    let barcode = scan
        .tool_results(&staff)
        .await?
        .into_iter()
        .find_map(|(call, proof)| (call.tool_call_id == id).then_some(proof).flatten())
        .context("scan missing")?;
    ensure!(barcode.call.runs_on == RunsOn::Client && barcode.reference.result_run_id.is_none());
    let links = scan.relations().await?;
    ensure!(links.ancestors(&next.run_id)?.contains(&scan.run_id));
    ensure!(
        links
            .downstream(std::slice::from_ref(&scan.run_id))?
            .contains(&next.run_id)
    );
    // A recorded scan is just a device report. The application compares the
    // reported copy with the staged copy before offering it to the reader.
    ensure!(staged["copy"] == barcode.content);
    ensure!(shelf.lock().expect("shelf").remove(&barcode.content));
    println!("예약 도서 한 권을 인계했습니다. 거절한 한 권은 서가에 남았습니다.");
    model.assert_done();
    desk.shutdown().await;
    Ok(())
}
