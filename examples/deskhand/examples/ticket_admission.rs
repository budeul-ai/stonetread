//! Observe a ticket submission, a retry and a rejected reassignment before a second model call.
//! cargo run --locked --manifest-path examples/deskhand/Cargo.toml --example ticket_admission

use stonetread::{
    Store,
    prelude::*,
    store::{RunAdmission, RunRef},
    testing::ScriptedProvider,
};
use tracing_subscriber::{filter::filter_fn, fmt::format::FmtSpan, prelude::*};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let admissions = tracing_subscriber::fmt::layer()
        .without_time()
        .with_ansi(false)
        .with_span_events(FmtSpan::CLOSE)
        .with_filter(filter_fn(|m| {
            m.is_span() && matches!(m.name(), "stonetread.admission" | "stonetread.db.writer")
        }));
    tracing_subscriber::registry().with(admissions).try_init()?;

    let model = ScriptedProvider::new().then_text("Your ticket is open.");
    let store = MemoryStore::new();
    let runtime = Runtime::builder()
        .store(store.clone())
        .agent(Agent::builder("desk").model("scripted").build()?)
        .model_provider(model.clone())
        .build()
        .await?;
    let ticket = RunRequest::new("inbox", "desk")
        .run_id("ticket-42")
        .agent_instance("day")
        .message(
            Message::user("Has my order shipped?")
                .id("order")
                .author("customer"),
        );
    let first = runtime.run(ticket.clone()).await?;
    let input = first
        .admitted_input()
        .expect("a single new customer message");
    assert_eq!(input.message_id.as_str(), "order");
    assert_eq!(input.seq, 1);
    first.wait().await?;
    let retry = runtime.run(ticket.clone()).await?;
    assert_eq!(retry.run_ref(), first.run_ref());
    assert!(retry.admitted_input().is_none());
    assert!(
        runtime
            .run_handle(&first.run_ref())
            .admitted_input()
            .is_none()
    );

    // A separate UI can check before displaying a new input. Admission
    // itself still checks the binding in the store's transaction.
    let next = RunRef::new("inbox", "ticket-43");
    assert!(matches!(store.run_admission(&next, &"desk".into()).await?,
        RunAdmission::First { agent_instance: Some(id), .. } if id.as_str() == "day"));
    let changed = ticket.run_id("ticket-43").agent_instance("night");
    let refused = runtime.run(changed).await.unwrap_err();
    assert!(refused.is_instance_binding_conflict());
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}
