//! A document catalogue with an application-supplied job backend.
//! Run with `cargo run --locked --manifest-path examples/handbook/Cargo.toml --bin app-index-jobs`.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use stonetread::jobs::{
    Claim, JobBackend, JobContext, JobError, JobPoll, JobResult, JobState, JobStatus, JobStore,
    Jobs, MemoryJobs, Pending, Settlement, StoreFuture, job,
};
use tokio::sync::{Mutex, Notify};

// Use the public storage interface to count committed jobs without recording document bodies.
// A production adapter can use its own database transaction for each method.
struct CatalogueBackend {
    inner: JobStore,
    completed: AtomicUsize,
}

impl JobBackend for CatalogueBackend {
    fn check(&self) -> StoreFuture<'_, ()> {
        JobBackend::check(&self.inner)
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

#[derive(Default)]
struct Catalogue {
    index: Mutex<BTreeMap<String, u64>>,
    reviewed: Notify,
}

#[derive(Serialize, Deserialize)]
struct Changed {
    document: String,
    revision: u64,
}

#[derive(Serialize, Deserialize)]
struct Review(Changed);

#[job]
async fn index_document(cx: JobContext, page: Changed) -> JobResult {
    let catalogue = cx.data::<Arc<Catalogue>>()?;
    let mut index = catalogue.index.lock().await;
    let current = index.entry(page.document.clone()).or_default();
    *current = (*current).max(page.revision);
    cx.emit("review", Review(page))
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
    let ids = jobs.emit("astronomy-7", event()).await?;
    assert_eq!(jobs.emit("astronomy-7", event()).await?, ids);
    assert_eq!(jobs.wait(&ids[0]).await?.state, JobState::Completed);
    tokio::time::timeout(Duration::from_secs(5), catalogue.reviewed.notified()).await?;
    jobs.shutdown().await;
    assert_eq!(backend.completed.load(Ordering::Relaxed), 2);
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
    #[tokio::test]
    async fn repeated_event_commits_one_index_and_one_review() -> anyhow::Result<()> {
        super::run().await
    }
}
