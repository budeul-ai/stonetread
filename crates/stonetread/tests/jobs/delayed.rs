use super::*;
use stonetread::ClockOffset;

const DELAY: Duration = Duration::from_secs(60);

#[job(attempts = 2)]
async fn review_later(cx: JobContext, event: Changed) -> JobResult {
    let calls = cx.data::<Arc<Calls>>()?;
    calls.writes.fetch_add(1, Ordering::SeqCst);
    if cx.attempt() == 1 {
        cx.emit_after("check", Indexed(0), DELAY)?;
        return Err(JobError::retry("busy"));
    }
    cx.emit_after("check", Indexed(event.0), DELAY)?;
    cx.emit_after("check", Indexed(event.0), DELAY)?;
    assert_eq!(
        cx.emit("check", Indexed(event.0)),
        Err(JobError::stop("conflicting_child_event"))
    );
    assert_eq!(
        cx.emit_after("bad-delay", Indexed(0), Duration::MAX),
        Err(JobError::stop("invalid_job_delay"))
    );
    Ok(())
}

#[tokio::test]
async fn memory_admission_and_child_survive_restarts() -> stonetread::Result<()> {
    let clock = ClockOffset::new();
    let store = MemoryJobs::with_clock(clock.clone());
    restart(store.clone().into(), store.into(), &clock).await
}

#[cfg(feature = "mysql")]
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn mysql_admission_and_child_survive_restarts() -> stonetread::Result<()> {
    let Some(db) = stonetread_store::testing::TestDatabase::create("st_scheduled_job").await else {
        return Ok(());
    };
    restart(
        db.store().jobs().into(),
        db.second_store().await.jobs().into(),
        db.clock(),
    )
    .await
}

async fn restart(first: JobStore, second: JobStore, clock: &ClockOffset) -> stonetread::Result<()> {
    let calls = Arc::new(Calls::default());
    let setup = || {
        Jobs::new()
            .on(review_later)
            .on(notify)
            .data(calls.clone())
            .poll_interval(Duration::from_millis(20))
    };
    let queue = setup().start(first.clone()).await?;
    let ids = queue.emit_after("change", Changed(42), DELAY).await?;
    assert_eq!(ids, queue.ids::<Changed>("change")?);
    assert!(queue.emit("change", Changed(42)).await.is_err());
    assert!(
        queue
            .emit_after("change", Changed(41), DELAY)
            .await
            .is_err()
    );
    assert!(
        queue
            .emit_after("change", Changed(42), DELAY / 2)
            .await
            .is_err()
    );
    assert!(
        queue
            .emit_after("too-late", Changed(42), Duration::MAX)
            .await
            .is_err()
    );
    assert!(
        queue
            .status(&queue.ids::<Changed>("too-late")?[0])
            .await?
            .is_none()
    );
    let cancel = queue.emit_after("cancel", Changed(0), DELAY).await?;
    assert!(queue.cancel(&cancel[0]).await?);
    queue.shutdown().await;

    clock.advance(Duration::from_secs(30));
    let peer = setup().start_with_backend(Arc::new(second)).await?;
    assert_eq!(peer.emit_after("change", Changed(42), DELAY).await?, ids);
    assert_eq!(peer.status(&ids[0]).await?.unwrap().attempt, 0);
    clock.advance(Duration::from_secs(31));
    support::wait_until("retry recorded", || async {
        peer.status(&ids[0])
            .await
            .unwrap()
            .is_some_and(|s| s.state == JobState::Queued && s.attempt == 1)
    })
    .await;
    clock.advance(Duration::from_secs(2));
    let result = support::within("retry without original delay", peer.wait(&ids[0])).await?;
    assert_eq!((result.state, result.attempt), (JobState::Completed, 2));
    assert_eq!(calls.notifications.load(Ordering::SeqCst), 0);
    peer.shutdown().await;
    clock.advance(Duration::from_secs(30));
    let resumed = setup().start(first).await?;
    assert_eq!(resumed.emit_after("change", Changed(42), DELAY).await?, ids);
    assert_eq!(resumed.wait(&cancel[0]).await?.state, JobState::Cancelled);
    assert_eq!(calls.notifications.load(Ordering::SeqCst), 0);
    clock.advance(Duration::from_secs(31));
    support::within(
        "delayed child after worker replacement",
        calls.done.notified(),
    )
    .await;
    resumed.shutdown().await;
    assert_eq!(calls.writes.load(Ordering::SeqCst), 2);
    assert_eq!(calls.notifications.load(Ordering::SeqCst), 1);
    assert_eq!(resumed.prune(Duration::ZERO, 10).await?, 3);
    Ok(())
}

#[tokio::test]
async fn local_delay_wakes_a_sleeping_worker_and_zero_matches_emit() -> stonetread::Result<()> {
    let queue = Jobs::new()
        .on(audit)
        .poll_interval(DELAY)
        .start(MemoryJobs::new())
        .await?;
    let ids = queue.emit("now", Changed(1)).await?;
    assert_eq!(
        queue.emit_after("now", Changed(1), Duration::ZERO).await?,
        ids
    );
    support::within("immediate job", queue.wait(&ids[0])).await?;
    let started = std::time::Instant::now();
    let delay = Duration::from_millis(60);
    let later = queue.emit_after("later", Changed(2), delay).await?;
    support::within("new deadline before external poll", queue.wait(&later[0])).await?;
    assert!(started.elapsed() >= delay);
    queue.shutdown().await;
    Ok(())
}

#[job]
async fn schedule_child(cx: JobContext, event: Changed) -> JobResult {
    cx.emit_after("review", Indexed(event.0), DELAY)
}

#[tokio::test]
async fn pruning_only_the_parent_does_not_reset_child_keys_or_old_ids() -> stonetread::Result<()> {
    let clock = ClockOffset::new();
    let calls = Arc::new(Calls::default());
    let queue = Jobs::new()
        .data(calls.clone())
        .on(schedule_child)
        .on(notify)
        .poll_interval(Duration::from_millis(10))
        .start(MemoryJobs::with_clock(clock.clone()))
        .await?;

    let parent = queue.emit("article-7", Changed(42)).await?.remove(0);
    assert_eq!(queue.wait(&parent).await?.state, JobState::Completed);
    assert_eq!(queue.prune(Duration::ZERO, 1).await?, 1);
    clock.advance(Duration::from_secs(30));
    // Reusing the original key produces the same IDs and cannot postpone the existing child.
    let repeated = queue.emit("article-7", Changed(42)).await?.remove(0);
    assert_eq!(parent, repeated);
    assert_eq!(queue.wait(&repeated).await?.state, JobState::Completed);
    assert_eq!(queue.prune(Duration::ZERO, 1).await?, 1);

    let changed = queue.emit("article-7", Changed(43)).await?.remove(0);
    let failed = queue.wait(&changed).await?;
    assert_eq!(failed.state, JobState::Failed);
    assert_eq!(failed.failure.as_deref(), Some("conflicting_child_event"));
    assert_eq!(queue.prune(Duration::ZERO, 1).await?, 1);

    let reused = queue
        .emit_after("article-7", Changed(42), DELAY)
        .await?
        .remove(0);
    assert!(queue.cancel(&parent).await?);
    assert_eq!(queue.wait(&reused).await?.state, JobState::Cancelled);
    let distinct = queue
        .emit_after("article-8", Changed(43), DELAY)
        .await?
        .remove(0);
    assert_ne!(distinct, parent);
    assert!(!queue.cancel(&parent).await?);
    assert_eq!(
        queue.status(&distinct).await?.unwrap().state,
        JobState::Queued
    );
    assert!(queue.cancel(&distinct).await?);
    clock.advance(Duration::from_secs(31));
    support::within("original child still due", calls.done.notified()).await;
    queue.shutdown().await;
    assert_eq!(calls.notifications.load(Ordering::SeqCst), 1);
    Ok(())
}
