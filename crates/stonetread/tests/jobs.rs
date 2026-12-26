//! Exercise public usage, including actual background execution on two processes' pools.
#![allow(clippy::unwrap_used)]
mod support;

use serde::{Deserialize, Serialize};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use stonetread::{
    jobs::JobStore,
    prelude::*,
    testing::{ScriptedProvider, observers_delivered},
};
use tokio::sync::Notify;

#[derive(Serialize, Deserialize)]
struct Changed(u64);

#[derive(Serialize, Deserialize)]
struct Indexed(u64);

#[derive(Default)]
struct Calls {
    writes: AtomicUsize,
    notifications: AtomicUsize,
    started: Notify,
    done: Notify,
}

#[job(name = "search.index", version = 2, attempts = 2)]
async fn index(cx: JobContext, event: Changed) -> JobResult {
    let seen = cx.data::<Arc<Calls>>()?;
    seen.writes.fetch_add(1, Ordering::SeqCst);
    if cx.attempt() == 1 {
        cx.emit("notify", Indexed(0))?;
        return Err(JobError::retry("busy"));
    }
    cx.emit("notify", Indexed(event.0))
}

#[job]
async fn notify(cx: JobContext, event: Indexed) -> JobResult {
    let seen = cx.data::<Arc<Calls>>()?;
    seen.notifications.fetch_add(1, Ordering::SeqCst);
    assert_eq!(event.0, 42, "a failed attempt leaked its child");
    seen.done.notify_one();
    Ok(())
}

#[job]
async fn audit(_: Changed) -> JobResult {
    Err(JobError::stop("denied"))
}

fn setup(calls: &Arc<Calls>) -> Jobs {
    Jobs::new()
        .queue("web")
        .data(calls.clone())
        .on(index)
        .on(audit)
        .on(notify)
        .poll_interval(Duration::from_millis(20))
        .concurrency(2)
}

async fn exercise(store: JobStore, other: JobStore) -> stonetread::Result<()> {
    let calls = Arc::new(Calls::default());
    let jobs = setup(&calls).start(store.clone()).await?;
    let peer = setup(&calls).start(other).await?;
    let (left, right) = tokio::join!(
        jobs.emit("update", Changed(42)),
        peer.emit("update", Changed(42))
    );
    let ids = left?;
    assert_eq!(ids, right?);
    assert_eq!(ids.len(), 2);
    assert_eq!((ids[0].name(), ids[0].version()), ("search.index", 2));
    assert_eq!(ids, peer.ids::<Changed>("update")?);
    assert!(jobs.emit("update", Changed(11)).await.is_err());
    assert!(jobs.emit("missing", 42_i32).await.is_err());
    let failed = peer.wait(&ids[1]).await?;
    assert_eq!(
        (failed.state, failed.attempt, failed.failure.as_deref()),
        (JobState::Failed, 1, Some("denied"))
    );
    let updated = jobs.wait(&ids[0]).await?;
    assert_eq!((updated.state, updated.attempt), (JobState::Completed, 2));
    calls.done.notified().await;
    assert_eq!(jobs.emit("update", Changed(42)).await?, ids);
    assert_eq!(calls.writes.load(Ordering::SeqCst), 2);
    assert_eq!(calls.notifications.load(Ordering::SeqCst), 1);
    assert!(!peer.cancel(&ids[0]).await?);
    let isolated = Jobs::new().queue("other").on(audit).start(store).await?;
    assert!(isolated.status(&ids[1]).await.is_err());
    assert!(isolated.cancel(&ids[1]).await.is_err());
    assert_eq!(isolated.prune(Duration::ZERO, 100).await?, 0);
    isolated.shutdown().await;
    jobs.shutdown().await;
    peer.shutdown().await;
    assert!(jobs.emit("late", Changed(42)).await.is_err());
    assert_eq!(jobs.prune(Duration::ZERO, 2).await?, 2);
    assert_eq!(jobs.prune(Duration::ZERO, 10).await?, 1);
    Ok(())
}

#[tokio::test]
async fn workflow_in_memory() {
    let store = MemoryJobs::new();
    support::within(
        "background job",
        exercise(store.clone().into(), store.into()),
    )
    .await
    .unwrap();
}

#[cfg(feature = "mysql")]
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn workflow_mysql() {
    let Some(db) = stonetread_store::testing::TestDatabase::create("st_workflow").await else {
        return;
    };
    let a = db.store().jobs();
    let b = db.second_store().await.jobs();
    support::within("background job", exercise(a.into(), b.into()))
        .await
        .unwrap();
}

#[job(timeout_ms = 30, attempts = 1)]
async fn stuck(_: String) -> JobResult {
    std::future::pending().await
}

#[job]
async fn panics(_: String) -> JobResult {
    panic!("deliberate test panic")
}

#[job]
async fn hold(cx: JobContext, _: u32) -> JobResult {
    cx.emit("uncommitted", Indexed(42))?;
    let calls = cx.data::<Arc<Calls>>()?;
    calls.started.notify_one();
    std::future::pending().await
}

#[tokio::test]
async fn cancellation_and_panics_do_not_block_other_events() -> stonetread::Result<()> {
    let store = MemoryJobs::new();
    assert!(
        Jobs::new()
            .on(stuck)
            .on(stuck)
            .start(store.clone())
            .await
            .is_err()
    );
    assert!(
        Jobs::new()
            .on(stuck)
            .concurrency(0)
            .start(store.clone())
            .await
            .is_err()
    );
    let calls = Arc::new(Calls::default());
    let jobs = Jobs::new()
        .data(calls.clone())
        .on(hold)
        .on(stuck)
        .on(panics)
        .on(notify)
        .start(store)
        .await?;
    let blocked = jobs.emit("hold", 1_u32).await?;
    support::within("background job", calls.started.notified()).await;
    let queued = jobs.emit("pending", 2_u32).await?;
    assert!(jobs.cancel(&queued[0]).await?);
    assert!(jobs.cancel(&blocked[0]).await?);
    assert_eq!(jobs.wait(&blocked[0]).await?.state, JobState::Cancelled);
    let ids = jobs.emit("next", String::new()).await?;
    for (id, expected) in ids.iter().zip(["timeout", "panic"]) {
        let state = support::within("background job", jobs.wait(id)).await?;
        assert_eq!(state.failure.as_deref(), Some(expected));
        assert_eq!(state.state, JobState::Failed);
    }
    assert_eq!(calls.notifications.load(Ordering::SeqCst), 0);
    assert!(jobs.emit("huge", "x".repeat(65536)).await.is_err());
    jobs.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn runtime_observer_waits_only_for_admission() -> stonetread::Result<()> {
    let calls = Arc::new(Calls::default());
    let jobs = Jobs::new()
        .data(calls.clone())
        .on(hold)
        .on(notify)
        .start(MemoryJobs::new())
        .await?;
    let provider = ScriptedProvider::new().then_text("visible");
    let runtime = support::builder(&MemoryStore::new(), &provider)
        .agent(support::scripted_agent("writer", vec![]))
        .observer(
            "index",
            jobs.observer(|run| {
                run.scope
                    .conversation_id()
                    .map(|thread| (format!("{thread}/{}", run.run_id), 42_u32))
            }),
        )
        .build()
        .await?;
    let thread = ThreadId::generate();
    let run = runtime
        .run(RunRequest::new(&thread, "writer").message(Message::user("report").author("user:1")))
        .await?;
    run.wait().await?;
    support::within("background job", observers_delivered(&runtime)).await?;
    support::within("background job", calls.started.notified()).await;
    let ids = jobs.ids::<u32>(&format!("{thread}/{}", run.run_ref().run_id))?;
    assert_eq!(
        jobs.status(&ids[0]).await?.unwrap().state,
        JobState::Running
    );
    jobs.cancel(&ids[0]).await?;
    runtime.shutdown().await;
    jobs.shutdown().await;
    Ok(())
}
