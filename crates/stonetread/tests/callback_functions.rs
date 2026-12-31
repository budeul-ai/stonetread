//! Async function hooks borrow the request for as long as their future needs it.
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use stonetread::ContextSource;

use stonetread::prelude::*;
use stonetread::testing::{ScriptedProvider, observers_delivered, run_start};
use stonetread::{
    ContextAddition, ContextError, ErrorCode, FinishedRun, Instruction, ObserverError, Outcome,
    ResolveError, RunStart,
    callbacks::{agent_resolver_fn, context_source_fn, run_observer_fn},
};

async fn source(start: &RunStart) -> Result<ContextAddition, ContextError> {
    tokio::task::yield_now().await;
    Ok(ContextAddition::new().instructions([Instruction::new(
        "project",
        format!("Notes for {}", start.agent()),
    )]))
}

async fn resolve(start: &RunStart) -> Result<Agent, ResolveError> {
    tokio::task::yield_now().await;
    if start.agent().as_str() != "writer" {
        return Err(ResolveError::not_found(start.agent()));
    }
    Ok(Agent::builder(start.agent().clone())
        .model("scripted")
        .context_source(context_source_fn(source))
        .build()?)
}

async fn observe(rt: &Runtime, run: &FinishedRun) -> Result<(), ObserverError> {
    tokio::task::yield_now().await;
    let record = rt.run_handle(&RunRef::new(&run.scope, &run.run_id)).await?;
    assert_eq!(record.wait().await?.text(), run.text());
    Ok(())
}

#[tokio::test]
async fn free_async_functions_work_with_runtime_and_existing_hooks() -> stonetread::Result<()> {
    let deliveries = Arc::new(AtomicUsize::new(0));
    let counter = deliveries.clone();
    let model = ScriptedProvider::new().then_text("minutes");
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent_resolver(agent_resolver_fn(resolve))
        .observer("verify", run_observer_fn(observe))
        .observer(
            "count",
            run_observer_fn(move |_rt: &Runtime, _run: &FinishedRun| {
                let count = counter.clone();
                async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            }),
        )
        .build()
        .await?;
    let request = RunRequest::new("first", "writer").message(Message::user("meeting"));
    assert_eq!(rt.run(request).await?.wait().await?.text(), "minutes");
    assert!(
        model.requests()[0]
            .instructions()
            .contains("Notes for writer")
    );
    observers_delivered(&rt).await?;
    assert_eq!(deliveries.load(Ordering::SeqCst), 1);

    let failed = rt
        .run(RunRequest::new("second", "missing"))
        .await?
        .wait()
        .await?;
    assert!(matches!(failed.outcome, Outcome::Failed(e) if e.code() == ErrorCode::AgentNotFound));
    rt.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::test]
async fn a_context_error_retains_its_message() {
    let start = run_start("writer", &ThreadId::from("minutes"));
    let failing = context_source_fn(async |start: &RunStart| {
        tokio::task::yield_now().await;
        Err(ContextError::new(format!("{} unavailable", start.agent())))
    });
    let error = failing.before_run(&start).await.expect_err("source failed");
    assert_eq!(error.message(), "writer unavailable");
}
