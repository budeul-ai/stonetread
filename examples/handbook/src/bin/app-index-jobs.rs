//! A document catalogue with an application-supplied job backend.
//! Run with `cargo run --locked --manifest-path examples/handbook/Cargo.toml --bin app-index-jobs`.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use stonetread::jobs::{
    Claim, DelayedJobs, JobBackend, JobContext, JobError, JobPoll, JobResult, JobState, JobStatus,
    JobStore, Jobs, MemoryJobs, Pending, Scheduled, Settlement, StoreFuture, job,
};
use tokio::sync::{Mutex, Notify};

// Use the public storage interface to count committed jobs without recording document bodies.
// A production adapter can use its own database transaction for each method.
struct CatalogueBackend {
    inner: JobStore,
    completed: AtomicUsize,
    allow_delays: bool,
    ready: AtomicBool,
    scheduling_checks: AtomicUsize,
}

impl JobBackend for CatalogueBackend {
    fn delayed(self: Arc<Self>) -> Option<Arc<dyn DelayedJobs>> {
        // This adapter discovers scheduling only during the readiness check.
        self.scheduling_checks.fetch_add(1, Ordering::Relaxed);
        (self.allow_delays && self.ready.load(Ordering::Acquire)).then_some(self)
    }

    fn check(&self) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            JobBackend::check(&self.inner).await?;
            self.ready.store(true, Ordering::Release);
            Ok(())
        })
    }

    fn enqueue<'a>(&'a self, batch: &'a [Pending]) -> StoreFuture<'a, ()> {
        JobBackend::enqueue(&self.inner, batch)
    }

    fn poll<'a>(&'a self, routes: &'a [String]) -> StoreFuture<'a, JobPoll> {
        JobBackend::poll(&self.inner, routes)
    }

    fn owns<'a>(&'a self, claim: &'a Claim) -> StoreFuture<'a, bool> {
        JobBackend::owns(&self.inner, claim)
    }

    fn settle<'a>(
        &'a self,
        claim: &'a Claim,
        outcome: &'a Settlement<'_>,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            let applied = self.inner.settle(claim, outcome).await?;
            if applied && matches!(outcome, Settlement::Success(_)) {
                self.completed.fetch_add(1, Ordering::Relaxed);
            }
            Ok(applied)
        })
    }

    fn status<'a>(&'a self, route: &'a str, id: &'a str) -> StoreFuture<'a, Option<JobStatus>> {
        JobBackend::status(&self.inner, route, id)
    }

    fn cancel<'a>(&'a self, route: &'a str, id: &'a str) -> StoreFuture<'a, bool> {
        JobBackend::cancel(&self.inner, route, id)
    }

    fn prune<'a>(&'a self, route: &'a str, age: Duration, limit: u32) -> StoreFuture<'a, u64> {
        JobBackend::prune(&self.inner, route, age, limit)
    }
}

impl DelayedJobs for CatalogueBackend {
    fn enqueue_after<'a>(&'a self, batch: &'a [Scheduled]) -> StoreFuture<'a, ()> {
        self.inner.enqueue_after(batch)
    }

    fn settle_after<'a>(
        &'a self,
        claim: &'a Claim,
        children: &'a [Scheduled],
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            let applied = self.inner.settle_after(claim, children).await?;
            if applied {
                self.completed.fetch_add(1, Ordering::Relaxed);
            }
            Ok(applied)
        })
    }
}

#[derive(Default)]
struct Catalogue {
    index: Mutex<BTreeMap<String, u64>>,
    reviewed: Notify,
}

#[derive(Clone, Serialize, Deserialize)]
struct Changed {
    document: String,
    revision: u64,
}

#[derive(Serialize, Deserialize)]
struct Review(Changed);

#[job]
async fn index_document(cx: JobContext, page: Changed) -> JobResult {
    let catalogue = cx.data::<Arc<Catalogue>>()?;
    // Stage the review before changing the index. It becomes eligible 50 ms after success.
    cx.emit_after("review", Review(page.clone()), Duration::from_millis(50))?;
    let mut index = catalogue.index.lock().await;
    let current = index.entry(page.document.clone()).or_default();
    *current = (*current).max(page.revision);
    Ok(())
}

#[job]
async fn review_index(cx: JobContext, review: Review) -> JobResult {
    let catalogue = cx.data::<Arc<Catalogue>>()?;
    let page = review.0;
    if catalogue.index.lock().await.get(&page.document) != Some(&page.revision) {
        return Err(JobError::stop("revision_changed"));
    }
    catalogue.reviewed.notify_one();
    Ok(())
}

async fn run() -> anyhow::Result<()> {
    let backend = Arc::new(CatalogueBackend {
        inner: MemoryJobs::new().into(),
        allow_delays: true,
        ready: AtomicBool::new(false),
        scheduling_checks: AtomicUsize::new(0),
        completed: AtomicUsize::new(0),
    });
    let catalogue = Arc::new(Catalogue::default());
    let jobs = Jobs::new()
        .queue("library")
        .data(catalogue.clone())
        .on(index_document)
        .on(review_index)
        .start_with_backend(backend.clone())
        .await?;
    let event = || Changed {
        document: "astronomy".into(),
        revision: 7,
    };
    let delay = Duration::from_millis(20);
    let ids = jobs.emit_after("astronomy-7", event(), delay).await?;
    assert_eq!(jobs.emit_after("astronomy-7", event(), delay).await?, ids);
    assert_eq!(jobs.wait(&ids[0]).await?.state, JobState::Completed);
    tokio::time::timeout(Duration::from_secs(5), catalogue.reviewed.notified()).await?;
    jobs.shutdown().await;
    assert_eq!(backend.completed.load(Ordering::Relaxed), 2);
    assert_eq!(backend.scheduling_checks.load(Ordering::Relaxed), 1);
    assert_eq!(catalogue.index.lock().await.get("astronomy"), Some(&7));
    println!("Indexed astronomy revision 7 and reviewed it once.");
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    run().await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn repeated_event_commits_one_index_and_one_review() -> anyhow::Result<()> {
        super::run().await
    }

    #[tokio::test]
    async fn unsupported_delays_never_run_immediately() -> anyhow::Result<()> {
        let backend = Arc::new(CatalogueBackend {
            inner: MemoryJobs::new().into(),
            allow_delays: false,
            ready: AtomicBool::new(false),
            scheduling_checks: AtomicUsize::new(0),
            completed: AtomicUsize::new(0),
        });
        let catalogue = Arc::new(Catalogue::default());
        let queue = Jobs::new()
            .data(catalogue.clone())
            .on(index_document)
            .on(review_index)
            .start_with_backend(backend.clone())
            .await?;
        let event = || Changed {
            document: "astronomy".into(),
            revision: 7,
        };
        assert!(
            queue
                .emit_after("a", event(), Duration::from_secs(1))
                .await
                .is_err()
        );
        assert!(
            queue
                .status(&queue.ids::<Changed>("a")?[0])
                .await?
                .is_none()
        );
        let jobs = queue.emit_after("a", event(), Duration::ZERO).await?;
        let receipt = queue.wait(&jobs[0]).await?;
        assert_eq!(receipt.state, JobState::Failed);
        assert_eq!(receipt.failure.as_deref(), Some("delayed_jobs_unsupported"));
        queue.shutdown().await;
        assert!(catalogue.index.lock().await.is_empty());
        assert_eq!(backend.completed.load(Ordering::Relaxed), 0);
        assert_eq!(backend.scheduling_checks.load(Ordering::Relaxed), 1);
        assert_eq!(queue.prune(Duration::ZERO, 10).await?, 1);
        Ok(())
    }
}
