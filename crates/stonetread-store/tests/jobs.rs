//! The same admission and fencing rules for the in-process queue and MySQL.
#![allow(clippy::unwrap_used)]

#[cfg(feature = "mysql")]
#[allow(dead_code)]
#[path = "../src/testing.rs"]
mod testing;

use std::time::Duration;
use stonetread_store::jobs::{JobState, JobStore, MemoryJobs, Pending, Settlement};

fn request(id: char) -> Pending {
    Pending {
        id: id.to_string().repeat(64),
        route: "r".repeat(64),
        payload: vec![1],
        depth: 0,
        max_attempts: 2,
        timeout_ms: 1000,
    }
}

async fn assert_unpublished(store: &JobStore, req: &Pending) {
    assert!(store.status(&req.route, &req.id).await.unwrap().is_none());
}

async fn shared(first: JobStore, second: JobStore) {
    first.check().await.unwrap();
    let one = request('a');
    let child = request('b');
    let batch = [one.clone()];
    let route = [one.route.clone()];
    let (a, b) = tokio::join!(first.enqueue(&batch), second.enqueue(&batch));
    a.unwrap();
    b.unwrap();
    let changed = Pending {
        payload: vec![2],
        ..one.clone()
    };
    assert!(
        first
            .enqueue(&[child.clone(), changed.clone()])
            .await
            .is_err()
    );
    assert_unpublished(&second, &child).await;
    assert!(second.claim(&["unused".into()]).await.unwrap().is_none());
    let (a, b) = tokio::join!(first.claim(&route), second.claim(&route));
    let mut winners = [a.unwrap(), b.unwrap()].into_iter().flatten();
    let claim = winners.next().unwrap();
    assert!(winners.next().is_none());
    assert_eq!(claim.attempt, 1);
    assert!(second.cancel(&one.route, &one.id).await.unwrap());
    assert!(!first.cancel(&one.route, &one.id).await.unwrap());
    assert_eq!(
        first
            .status(&one.route, &one.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        JobState::Cancelled
    );
    assert_eq!(first.prune(&one.route, Duration::ZERO, 1).await.unwrap(), 1);
    second.enqueue(&batch).await.unwrap();
    let fresh = first.claim(&route).await.unwrap().unwrap();
    // Same ID and attempt after pruning, different lease. No stale child.
    assert!(
        !first
            .settle(&claim, &Settlement::Success(std::slice::from_ref(&child)))
            .await
            .unwrap()
    );
    assert_unpublished(&second, &child).await;
    assert_eq!(first.prune(&one.route, Duration::ZERO, 1).await.unwrap(), 0);
    assert!(
        second
            .settle(&fresh, &Settlement::Success(std::slice::from_ref(&child)))
            .await
            .unwrap()
    );
    assert!(first.enqueue(&[changed]).await.is_err());
    assert!(
        !first
            .settle(&fresh, &Settlement::Fail("late"))
            .await
            .unwrap()
    );
    assert_eq!(
        first
            .status(&one.route, &one.id)
            .await
            .unwrap()
            .unwrap()
            .state,
        JobState::Completed
    );
    let follow = second.claim(&route).await.unwrap().unwrap();
    assert_eq!(follow.request.id, child.id);
    assert!(
        first
            .settle(&follow, &Settlement::Fail("done"))
            .await
            .unwrap()
    );
    let failed = first.status(&one.route, &child.id).await.unwrap().unwrap();
    assert_eq!(failed.state, JobState::Failed);
    assert_eq!(failed.failure.as_deref(), Some("done"));
    assert_eq!(
        first
            .prune(&one.route, Duration::from_secs(60), 2)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        second.prune(&one.route, Duration::ZERO, 3).await.unwrap(),
        2
    );
}

#[tokio::test]
async fn memory() {
    let store = MemoryJobs::new();
    shared(store.clone().into(), store.into()).await;
}

#[cfg(feature = "mysql")]
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn mysql() {
    let Some(database) = testing::TestDatabase::create("st_jobs").await else {
        return;
    };
    shared(
        database.store().jobs().into(),
        database.second_store().await.jobs().into(),
    )
    .await;
}

#[cfg(feature = "mysql")]
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn mysql_takeover_rejects_late_writes_and_exhausts_abandoned_attempts() {
    let Some(db) = testing::TestDatabase::create("st_jobs_expire").await else {
        return;
    };
    let first: JobStore = db.store().jobs().into();
    let next: JobStore = db.second_store().await.jobs().into();
    let input = request('a');
    let routes = [input.route.clone()];
    first.enqueue(std::slice::from_ref(&input)).await.unwrap();
    let old = first.claim(&routes).await.unwrap().unwrap();
    db.clock().advance(Duration::from_secs(10));
    assert!(!first.settle(&old, &Settlement::Success(&[])).await.unwrap());
    let claim = next.claim(&routes).await.unwrap().unwrap();
    assert_eq!(claim.attempt, 2);
    assert!(
        !first
            .settle(&old, &Settlement::Success(&[request('z')]))
            .await
            .unwrap()
    );
    db.clock().advance(Duration::from_secs(10));
    assert!(first.claim(&routes).await.unwrap().is_none());
    let failed = first
        .status(&input.route, &input.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(failed.failure.as_deref(), Some("lease_expired"));
    assert_eq!(failed.state, JobState::Failed);
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM st_jobs WHERE payload IS NOT NULL OR lease IS NOT NULL",
    )
    .fetch_one(db.store().pool())
    .await
    .unwrap();
    assert_eq!(count, 0);
}
