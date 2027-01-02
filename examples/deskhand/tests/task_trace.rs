//! A replacement worker can link a ticket attempt back to the original submission.
use opentelemetry_sdk::trace::InMemorySpanExporter;
use std::time::Duration;
use stonetread::{
    ClockOffset,
    prelude::*,
    telemetry,
    testing::{Pause, Reply, ScriptedProvider},
};
use tracing_subscriber::prelude::*;

#[tokio::test]
async fn a_ticket_keeps_its_trace_link_across_worker_handover() -> anyhow::Result<()> {
    let sink = InMemorySpanExporter::default();
    let traces = telemetry::SdkTracerProvider::builder()
        .with_simple_exporter(sink.clone())
        .build();
    let subscriber = tracing_subscriber::registry().with(telemetry::layer(&traces));
    let _guard = tracing::subscriber::set_default(subscriber);
    let clock = ClockOffset::new();
    let store = MemoryStore::with_clock(clock.clone());
    let paused = Pause::new();
    let model = ScriptedProvider::new()
        .then(Reply::text("interrupted").pause_after(0, paused.clone()))
        .then_text("Ticket closed.");
    let desk = Agent::builder("desk")
        .model("scripted")
        .collaboration(Collaboration::new())
        .build()?;
    let worker = || {
        Runtime::builder()
            .store(store.clone())
            .model_provider(model.clone())
            .agent(desk.clone())
            .clock(clock.clone())
            .build()
    };
    let first = worker().await?;
    let thread = ThreadId::generate();
    let task = first
        .start_task(TaskRequest::new(
            &thread,
            "desk",
            &Author::user("visitor"),
            "ticket-9",
            "Check my ticket.",
        ))
        .await?;
    tokio::time::timeout(Duration::from_secs(10), paused.entered()).await?;
    let id = task.id().to_owned();
    first.test_control().kill().await;
    paused.release();
    drop(task);
    drop(first);
    // Advance beyond the original lease. No new submission is needed.
    clock.advance(Duration::from_secs(17));
    let second = worker().await?;
    let recovered = second.task_handle(&thread, &id).await?;
    second.test_control().tick_sweep().await;
    let result = tokio::time::timeout(Duration::from_secs(10), recovered.wait()).await??;
    assert_eq!(result.result.as_deref(), Some("Ticket closed."));
    second.shutdown().await;
    let spans = sink.get_finished_spans()?;
    traces.shutdown()?;
    let submitted = spans
        .iter()
        .find(|s| s.name == "stonetread.admission")
        .expect("admission");
    let runs = spans
        .iter()
        .filter(|s| s.name == "stonetread.run")
        .collect::<Vec<_>>();
    assert_eq!(runs.len(), 2);
    assert_ne!(
        runs[0].span_context.trace_id(),
        runs[1].span_context.trace_id()
    );
    for run in runs {
        assert!(
            run.links
                .iter()
                .any(|link| link.span_context == submitted.span_context)
        );
    }
    Ok(())
}
