//! Exercise public usage, including actual background execution on two processes' pools.
#![allow(clippy::unwrap_used)]
#[path = "jobs/delayed.rs"]
mod delayed;
mod support;

use serde::{Deserialize, Serialize};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use stonetread::jobs::{JobContext, JobError, JobResult, JobState, Jobs, MemoryJobs, job};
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
    let peer = setup(&calls).start_with_backend(Arc::new(other)).await?;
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
            jobs.observer(|run| run.scope.conversation_id().map(|_| 42_u32)),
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
    let ids = jobs.ids_for_run::<u32>(&run.run_ref())?;
    let other = RunRef::new(ThreadId::generate(), run.run_ref().run_id);
    assert_ne!(ids, jobs.ids_for_run::<u32>(&other)?);
    assert_eq!(
        jobs.status(&ids[0]).await?.unwrap().state,
        JobState::Running
    );
    jobs.cancel(&ids[0]).await?;
    runtime.shutdown().await;
    jobs.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn reused_id_and_attempt_do_not_keep_a_cancelled_handler_alive() -> stonetread::Result<()> {
    let store = MemoryJobs::new();
    let calls = Arc::new(Calls::default());
    let queue = Jobs::new()
        .data(calls.clone())
        .on(hold)
        .on(notify)
        .on(audit)
        .start(store.clone())
        .await?;
    let id = queue.emit("reused", 1_u32).await?.remove(0);
    support::within("first handler", calls.started.notified()).await;

    // A different worker group cancels and reuses the ID before the old
    // handler's next check. Both handlers have attempt number one.
    let peer = Jobs::new()
        .data(calls.clone())
        .on(hold)
        .on(notify)
        .start(store)
        .await?;
    assert!(peer.cancel(&id).await?);
    assert_eq!(peer.prune(Duration::ZERO, 1).await?, 1);
    assert_eq!(peer.emit("reused", 2_u32).await?, std::slice::from_ref(&id));
    support::within("replacement handler", calls.started.notified()).await;
    let next = queue.emit("only-on-first-worker", Changed(10)).await?;
    let status = support::within("old worker to become available", queue.wait(&next[0])).await?;
    assert_eq!(status.failure.as_deref(), Some("denied"));
    assert_eq!(peer.status(&id).await?.unwrap().state, JobState::Running);
    assert!(peer.cancel(&id).await?);
    queue.shutdown().await;
    peer.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn local_retry_does_not_wait_for_external_poll() -> stonetread::Result<()> {
    let calls = Arc::new(Calls::default());
    let jobs = Jobs::new()
        .data(calls.clone())
        .on(index)
        .on(notify)
        .poll_interval(Duration::from_secs(60))
        .start(MemoryJobs::new())
        .await?;
    let ids = jobs.emit("local-retry", Changed(42)).await?;
    let receipt = support::within("one-second retry", jobs.wait(&ids[0])).await?;
    assert_eq!((receipt.state, receipt.attempt), (JobState::Completed, 2));
    support::within("child", calls.done.notified()).await;
    jobs.shutdown().await;
    Ok(())
}

#[job]
async fn fanout(cx: JobContext, _: bool) -> JobResult {
    for i in 0..64 {
        cx.emit(&i.to_string(), Indexed(42))?;
    }
    // Replaying a key doesn't create a 65th job. A conflict still fails.
    cx.emit("0", Indexed(42))?;
    assert_eq!(
        cx.emit("0", Indexed(43)),
        Err(JobError::stop("conflicting_child_event"))
    );
    assert_eq!(
        cx.emit("extra", Indexed(42)),
        Err(JobError::stop("too_many_children"))
    );
    Ok(())
}

#[tokio::test]
async fn only_distinct_children_count_towards_fanout() -> stonetread::Result<()> {
    let calls = Arc::new(Calls::default());
    let jobs = Jobs::new()
        .data(calls.clone())
        .on(fanout)
        .on(notify)
        .start(MemoryJobs::new())
        .await?;
    let ids = jobs.emit("batch", true).await?;
    let receipt = support::within("fanout", jobs.wait(&ids[0])).await?;
    assert_eq!(receipt.state, JobState::Completed, "{receipt:?}");
    support::wait_until("all unique children", || async {
        calls.notifications.load(Ordering::SeqCst) == 64
    })
    .await;
    jobs.shutdown().await;
    assert_eq!(jobs.prune(Duration::ZERO, 100).await?, 65);
    Ok(())
}

#[cfg(feature = "mysql")]
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn host_transaction_controls_all_handlers() -> anyhow::Result<()> {
    use stonetread_store::testing::TestDatabase;
    let Some(db) = TestDatabase::create("st_atomic_jobs").await else {
        return Ok(());
    };
    let other = TestDatabase::create("st_other_jobs").await.unwrap();
    let store = db.store();
    let pool = store.pool();
    let calls = Arc::new(Calls::default());
    let jobs = setup(&calls).start(store.jobs()).await?;

    let mut wrong = other.store().pool().begin().await?;
    assert!(
        jobs.emit_in(&mut wrong, "wrong", Changed(42))
            .await
            .is_err()
    );
    wrong.rollback().await?;
    let memory = setup(&calls).start(MemoryJobs::new()).await?;
    let mut tx = pool.begin().await?;
    assert!(
        memory
            .emit_in(&mut tx, "memory", Changed(42))
            .await
            .is_err()
    );
    memory.shutdown().await;
    let ids = jobs.emit_in(&mut tx, "update", Changed(42)).await?;
    assert_eq!(ids, jobs.ids::<Changed>("update")?);
    for id in &ids {
        assert!(jobs.status(id).await?.is_none());
    }
    tx.rollback().await?;
    for id in &ids {
        assert!(jobs.status(id).await?.is_none());
    }

    // Submit a conflicting row only for the last handler in storage order.
    // Even a host catching the error cannot commit the earlier insert.
    let key = (0..100)
        .map(|n| n.to_string())
        .find(|k| {
            let pair = jobs.ids::<Changed>(k).unwrap();
            pair[0].as_str() < pair[1].as_str()
        })
        .unwrap();
    let audit_only = Jobs::new()
        .queue("web")
        .on(audit)
        .start(store.jobs())
        .await?;
    audit_only.emit(&key, Changed(7)).await?;
    let mut tx = pool.begin().await?;
    assert!(jobs.emit_in(&mut tx, &key, Changed(42)).await.is_err());
    tx.commit().await?;
    let pair = jobs.ids::<Changed>(&key)?;
    assert!(jobs.status(&pair[0]).await?.is_none());
    assert!(jobs.status(&pair[1]).await?.is_some());
    audit_only.shutdown().await;

    // Stop before committing. A new worker must discover the event by polling.
    let mut tx = pool.begin().await?;
    assert_eq!(ids, jobs.emit_in(&mut tx, "update", Changed(42)).await?);
    jobs.shutdown().await;
    assert!(jobs.emit_in(&mut tx, "late", Changed(42)).await.is_err());
    tx.commit().await?;
    let peer = setup(&calls).start(db.second_store().await.jobs()).await?;
    for id in &ids {
        tokio::time::timeout(Duration::from_secs(10), peer.wait(id)).await??;
    }
    assert_eq!(ids, peer.emit("update", Changed(42)).await?);
    let mut tx = pool.begin().await?;
    assert_eq!(ids, peer.emit_in(&mut tx, "update", Changed(42)).await?);
    tx.commit().await?;
    assert_eq!(calls.writes.load(Ordering::SeqCst), 2);
    peer.shutdown().await;
    Ok(())
}
