//! A conservator recalls a crate after the desk lost its submission response.
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use stonetread::prelude::*;
use stonetread::testing::{Reply, ScriptedProvider};
use stonetread::{TaskStatus, ToolEffect};

async fn desk(
    store: MemoryStore,
    model: &ScriptedProvider,
    pickups: &Arc<AtomicUsize>,
) -> stonetread::Result<Runtime> {
    let count = Arc::clone(pickups);
    let pickup = Tool::builder("book_pickup")
        .description("Book a courier for the packed crate")
        .input_schema(json!({"type":"object","properties":{}}))
        .effect(ToolEffect::ExternalChange)
        .function(move |_, _| {
            count.fetch_add(1, Ordering::SeqCst);
            async { Ok::<_, ToolError>("booked") }
        })
        .approval();
    Runtime::builder()
        .store(store)
        .model_provider(model.clone())
        .delegated_approvals(true)
        .agent(
            Agent::builder("shipping")
                .model("scripted")
                .collaboration(Collaboration::new())
                .tool(pickup)
                .build()?,
        )
        .build()
        .await
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> stonetread::Result<()> {
    scenario().await
}

async fn scenario() -> stonetread::Result<()> {
    let ledger = MemoryStore::new();
    let pickups = Arc::new(AtomicUsize::new(0));
    let model = ScriptedProvider::new()
        .then(Reply::call("book_pickup", json!({})))
        .then_text("Frame condition logged");
    let by = Author::user("conservator");
    let exhibition = ThreadId::generate();
    let first = desk(ledger.clone(), &model, &pickups).await?;
    let crate_id = "loan-18-crate";
    let packing = first
        .start_task(stonetread::TaskRequest::new(
            &exhibition,
            "shipping",
            &by,
            crate_id,
            "Arrange pickup",
        ))
        .await?;
    assert!(packing.wait_for_questions(&by).await?.is_some());
    // The shipping desk kept the loan reference but lost the task ID.
    drop(packing);
    let survey = first
        .start_task(stonetread::TaskRequest::new(
            &exhibition,
            "shipping",
            &by,
            "survey",
            "Record condition",
        ))
        .await?;
    assert_eq!(survey.wait().await?.status, TaskStatus::Completed);
    first.shutdown().await;

    let second = desk(ledger, &model, &pickups).await?;
    let visitor = Author::user("visitor");
    assert!(
        second
            .task_for_request(&exhibition, crate_id, &visitor)
            .await?
            .is_none()
    );
    assert!(
        second
            .task_for_request(&exhibition, "unpacked", &by)
            .await?
            .is_none()
    );
    let recall = second
        .task_for_request(&exhibition, crate_id, &by)
        .await?
        .expect("accepted before restart");
    recall.cancel().await?;
    assert_eq!(recall.wait().await?.status, TaskStatus::Cancelled);
    let report = second
        .task_for_request(&exhibition, "survey", &by)
        .await?
        .expect("condition report");
    assert_eq!(report.id(), survey.id());
    assert_eq!(report.snapshot().await?.status, TaskStatus::Completed);
    assert_eq!(second.tasks(&exhibition).await?.len(), 2);
    second.shutdown().await;
    model.assert_done();
    assert_eq!(pickups.load(Ordering::SeqCst), 0);
    println!("Crate recalled. Survey kept. Courier bookings 0.");
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn recalling_a_crate_does_not_book_a_courier() -> stonetread::Result<()> {
    scenario().await
}
