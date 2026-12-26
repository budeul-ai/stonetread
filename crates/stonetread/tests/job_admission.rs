//! A backend can grant a lease long before the response reaches the worker.
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use stonetread::{
    ClockOffset, Error,
    jobs::{
        Claim, JobBackend, JobContext, JobPoll, JobResult, JobState, JobStatus, JobStore, Jobs,
        MemoryJobs, Pending, Settlement, StoreFuture, job,
    },
};
use tokio::sync::Notify;

struct SlowPoll {
    store: JobStore,
    unavailable: bool,
    paused: AtomicBool,
    taken: Notify,
    resume: Notify,
    repolled: Notify,
}

impl JobBackend for SlowPoll {
    fn check(&self) -> StoreFuture<'_, ()> {
        Box::pin(self.store.check())
    }

    fn enqueue<'a>(&'a self, batch: &'a [Pending]) -> StoreFuture<'a, ()> {
        Box::pin(self.store.enqueue(batch))
    }

    fn poll<'a>(&'a self, routes: &'a [String]) -> StoreFuture<'a, JobPoll> {
        Box::pin(async move {
            if self.paused.load(Ordering::SeqCst) {
                self.repolled.notify_one();
            }
            let picked = self.store.poll(routes).await?;
            if matches!(picked, JobPoll::Claimed(_)) && !self.paused.swap(true, Ordering::SeqCst) {
                self.taken.notify_one();
                self.resume.notified().await;
            }
            Ok(picked)
        })
    }

    fn owns<'a>(&'a self, claim: &'a Claim) -> StoreFuture<'a, bool> {
        if self.unavailable {
            Box::pin(async { Err(Error::store("ownership unavailable")) })
        } else {
            Box::pin(self.store.owns(claim))
        }
    }

    fn settle<'a>(
        &'a self,
        claim: &'a Claim,
        outcome: &'a Settlement<'_>,
    ) -> StoreFuture<'a, bool> {
        Box::pin(self.store.settle(claim, outcome))
    }

    fn status<'a>(&'a self, route: &'a str, id: &'a str) -> StoreFuture<'a, Option<JobStatus>> {
        Box::pin(self.store.status(route, id))
    }

    fn cancel<'a>(&'a self, route: &'a str, id: &'a str) -> StoreFuture<'a, bool> {
        Box::pin(self.store.cancel(route, id))
    }

    fn prune<'a>(&'a self, route: &'a str, age: Duration, limit: u32) -> StoreFuture<'a, u64> {
        Box::pin(self.store.prune(route, age, limit))
    }
}

#[job]
async fn publish(cx: JobContext, _: u32) -> JobResult {
    cx.data::<Arc<AtomicUsize>>()?
        .fetch_add(1, Ordering::SeqCst);
    Ok(())
}

#[derive(Clone, Copy)]
enum Race {
    Cancel,
    TakeOver,
    Unavailable,
}

async fn check(race: Race) -> stonetread::Result<()> {
    let clock = ClockOffset::new();
    let store = MemoryJobs::with_clock(clock.clone());
    let backend = Arc::new(SlowPoll {
        store: store.clone().into(),
        unavailable: matches!(race, Race::Unavailable),
        paused: AtomicBool::new(false),
        taken: Notify::new(),
        resume: Notify::new(),
        repolled: Notify::new(),
    });
    let original = Arc::new(AtomicUsize::new(0));
    let replacement = Arc::new(AtomicUsize::new(0));
    let worker = Jobs::new()
        .data(original.clone())
        .on(publish)
        .start_with_backend(backend.clone())
        .await?;
    let id = worker.emit("issue", 42_u32).await?.remove(0);
    let bound = Duration::from_secs(5);
    tokio::time::timeout(bound, backend.taken.notified())
        .await
        .expect("first worker took the job");
    let peer = Jobs::new()
        .data(replacement.clone())
        .on(publish)
        .poll_interval(Duration::from_millis(10))
        .start(store)
        .await?;
    match race {
        Race::Cancel => assert!(peer.cancel(&id).await?),
        Race::TakeOver => {
            clock.advance(Duration::from_secs(60));
            let receipt = tokio::time::timeout(bound, peer.wait(&id))
                .await
                .expect("takeover")?;
            assert_eq!((receipt.state, receipt.attempt), (JobState::Completed, 2));
        }
        Race::Unavailable => {}
    }
    backend.resume.notify_one();
    tokio::time::timeout(bound, backend.repolled.notified())
        .await
        .expect("worker polled again");
    assert_eq!(original.load(Ordering::SeqCst), 0, "stale handler ran");
    assert_eq!(
        replacement.load(Ordering::SeqCst),
        usize::from(matches!(race, Race::TakeOver))
    );
    if matches!(race, Race::Unavailable) {
        assert!(peer.cancel(&id).await?);
    }
    worker.shutdown().await;
    peer.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn cancellation_before_poll_returns_prevents_the_handler() -> stonetread::Result<()> {
    check(Race::Cancel).await
}

#[tokio::test]
async fn takeover_before_poll_returns_prevents_the_old_handler() -> stonetread::Result<()> {
    check(Race::TakeOver).await
}

#[tokio::test]
async fn ownership_failure_does_not_start_or_settle_a_handler() -> stonetread::Result<()> {
    check(Race::Unavailable).await
}
