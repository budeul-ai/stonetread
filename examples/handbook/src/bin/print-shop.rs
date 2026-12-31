//! A print shop has one flatbed scanner and an independent label printer.
//! Scripted workers simulate both devices. No credentials or hardware are needed.
use std::time::Duration;
use stonetread::prelude::*;
use stonetread::testing::{Pause, Reply, ScriptedProvider};
use stonetread::{
    FinishedTask, ObserverError, TaskObserver, TaskStatus,
    callbacks::BoxFuture,
    task::{TaskAction, TaskGraph, TaskNode, TaskObservation, TaskPlan},
};

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use stonetread::testing::observers_delivered;

#[derive(Clone, Default)]
struct Receipts(Arc<Mutex<HashMap<(ThreadId, String), TaskStatus>>>);

impl TaskObserver for Receipts {
    fn task_finished<'a>(
        &'a self,
        _runtime: &'a Runtime,
        done: &'a FinishedTask,
    ) -> BoxFuture<'a, Result<(), ObserverError>> {
        Box::pin(async move {
            // A persistent app uses a unique key in the transaction that stores the receipt.
            let key = (done.thread.clone(), done.task.id.clone());
            self.0
                .lock()
                .unwrap()
                .entry(key)
                .or_insert(done.task.status);
            Ok(())
        })
    }
}

fn actions(plan: &TaskPlan) -> Vec<TaskAction> {
    plan.steps.iter().map(|step| step.action).collect()
}

async fn process_order() -> anyhow::Result<()> {
    use TaskAction::{Cancel, Settled, Skip, Start, Wait};
    let graph = TaskGraph::new([
        TaskNode::new("map").exclusive("flatbed"),
        TaskNode::new("photo").exclusive("flatbed"),
        TaskNode::new("labels").exclusive("label-printer"),
        TaskNode::new("index").after(["map"]),
    ])?;
    let mut state = ["map", "photo", "labels", "index"].map(|id| (id, TaskObservation::pending()));
    let first = graph.plan(state.clone(), 2)?;
    assert_eq!(actions(&first), [Start, Wait, Start, Wait]);
    assert!(!graph.requires("photo", "map"));

    let pause = Pause::new();
    let model = ScriptedProvider::new()
        .then(Reply::text("Map scanned.").pause_after(0, pause.clone()))
        .then_text("Labels printed.")
        .then_text("Photo scanned.");
    let receipts = Receipts::default();
    let runtime = Runtime::builder()
        .task_observer("receipts", receipts.clone())
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .worker(stonetread::WorkerSettings {
            max_concurrent_runs: 2,
            ..stonetread::WorkerSettings::default()
        })
        .agent(
            Agent::builder("shop")
                .model("scripted")
                .collaboration(Collaboration::new())
                .build()?,
        )
        .build()
        .await?;
    let thread = ThreadId::parse("order-7")?;
    let owner = Author::user("operator");
    // One in-memory coordinator. With multiple writers, persist reservations
    // and stable request IDs atomically against the observed order revision.
    state[0].1 = TaskObservation::reserved();
    state[2].1 = TaskObservation::reserved();
    let map = runtime
        .start_task(TaskRequest::new(
            &thread,
            "shop",
            &owner,
            "order-7-map",
            "Scan the map.",
        ))
        .await?;
    pause.entered().await;
    let labels = runtime
        .start_task(TaskRequest::new(
            &thread,
            "shop",
            &owner,
            "order-7-labels",
            "Print the labels.",
        ))
        .await?;
    let printed = labels.wait().await?;
    assert_eq!(printed.status, TaskStatus::Completed);
    state[2].1 = TaskObservation::from_snapshot(&printed)?;
    // The original reservation still excludes another scan before reconciliation.
    let waiting = graph.plan(state.clone(), 2)?;
    assert_eq!(actions(&waiting), [Wait, Wait, Settled, Wait]);
    println!("Labels printed while the map held the scanner.");

    // The operator withdraws the map. Only its index depends on the scan.
    state[0].1 = TaskObservation::from_snapshot(&map.snapshot().await?)?.stop(true);
    let stopping = graph.plan(state.clone(), 2)?;
    assert_eq!(actions(&stopping), [Cancel, Wait, Settled, Skip]);
    state[3].1 = TaskObservation::skipped();
    map.cancel().await?;
    pause.release();
    let cancelled = map.wait().await?;
    assert_eq!(cancelled.status, TaskStatus::Cancelled);
    state[0].1 = TaskObservation::from_snapshot(&cancelled)?;

    let next = graph.plan(state.clone(), 2)?;
    assert_eq!(actions(&next), [Settled, Start, Settled, Settled]);
    state[1].1 = TaskObservation::reserved();
    let photo = runtime
        .start_task(TaskRequest::new(
            &thread,
            "shop",
            &owner,
            "order-7-photo",
            "Scan the photo.",
        ))
        .await?;
    let scanned = photo.wait().await?;
    assert_eq!(scanned.status, TaskStatus::Completed);
    state[1].1 = TaskObservation::from_snapshot(&scanned)?;
    assert!(graph.plan(state, 2)?.is_settled());
    println!("Map cancellation confirmed. Photo scanned and map index skipped.");
    observers_delivered(&runtime).await?;
    {
        let ledger = receipts.0.lock().unwrap();
        assert_eq!(ledger.len(), 3);
        for root in [printed, cancelled, scanned] {
            assert_eq!(ledger[&(thread.clone(), root.id)], root.status);
        }
    }
    runtime.shutdown().await;
    model.assert_done();
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(20), process_order()).await?
}
