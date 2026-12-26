//! The same admission and fencing rules for the in-process queue and MySQL.
#![allow(clippy::unwrap_used)]

#[cfg(feature = "mysql")]
#[allow(dead_code)]
#[path = "../src/testing.rs"]
mod testing;

use std::time::Duration;
use stonetread_store::ClockOffset;
use stonetread_store::jobs::{
    Claim, JobBackend, JobPoll, JobState, JobStore, MemoryJobs, Pending, Settlement,
};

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

async fn assert_unpublished(store: &dyn JobBackend, req: &Pending) {
    assert!(store.status(&req.route, &req.id).await.unwrap().is_none());
}

#[test]
fn public_attempt_rules_match_the_built_in_stores() {
    let req = request('p');
    assert_eq!(req.lease_time(), Duration::from_secs(6));
    let first = Claim::next(req.clone(), 0).unwrap();
    let last = Claim::next(req.clone(), first.attempt).unwrap();
    assert_ne!(first.token, last.token);
    assert!(Claim::next(req, last.attempt).is_none());
    assert_eq!(
        Settlement::Retry("busy").decision(&first),
        (JobState::Queued, Some("busy"), Some(Duration::from_secs(1)))
    );
    assert_eq!(
        Settlement::Retry("busy").decision(&last),
        (JobState::Failed, Some("busy"), None)
    );
}

async fn shared(first: JobStore, second: JobStore) {
    let first: &dyn JobBackend = &first;
    let second: &dyn JobBackend = &second;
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
    assert_unpublished(second, &child).await;
    assert!(second.claim(&["unused".into()]).await.unwrap().is_none());
    let (a, b) = tokio::join!(first.claim(&route), second.claim(&route));
    let mut winners = [a.unwrap(), b.unwrap()].into_iter().flatten();
    let claim = winners.next().unwrap();
    assert!(winners.next().is_none());
    assert_eq!(claim.attempt, 1);
    assert!(second.owns(&claim).await.unwrap());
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
    assert!(!second.owns(&claim).await.unwrap());
    assert!(second.owns(&fresh).await.unwrap());
    assert!(
        !first
            .settle(&claim, &Settlement::Success(std::slice::from_ref(&child)))
            .await
            .unwrap()
    );
    assert_unpublished(second, &child).await;
    assert_eq!(first.prune(&one.route, Duration::ZERO, 1).await.unwrap(), 0);
    assert!(
        second
            .settle(&fresh, &Settlement::Success(std::slice::from_ref(&child)))
            .await
            .unwrap()
    );
    assert!(!first.owns(&fresh).await.unwrap());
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

#[tokio::test]
async fn memory_deadlines() {
    let clock = ClockOffset::new();
    let store = MemoryJobs::with_clock(clock.clone());
    deadlines(store.into(), &clock).await;
}

#[cfg(feature = "mysql")]
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn mysql_deadlines() {
    let Some(db) = testing::TestDatabase::create("st_jobs_deadlines").await else {
        return;
    };
    deadlines(db.store().jobs().into(), db.clock()).await;
}

async fn deadlines(store: JobStore, clock: &ClockOffset) {
    prune_oldest_first(&store, clock).await;
    expired_and_retried(&store, clock).await;
}

async fn prune_oldest_first(store: &JobStore, clock: &ClockOffset) {
    let first = request('z');
    let second = request('y');
    store
        .enqueue(&[first.clone(), second.clone()])
        .await
        .unwrap();
    assert!(store.cancel(&first.route, &first.id).await.unwrap());
    clock.advance(Duration::from_secs(2));
    assert!(store.cancel(&second.route, &second.id).await.unwrap());
    assert_eq!(
        store.prune(&first.route, Duration::ZERO, 1).await.unwrap(),
        1
    );
    assert_unpublished(store, &first).await;
    assert!(
        store
            .status(&second.route, &second.id)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        store.prune(&second.route, Duration::ZERO, 1).await.unwrap(),
        1
    );
}

async fn expired_and_retried(store: &JobStore, clock: &ClockOffset) {
    let routes = [request('a').route];
    // A backlog of exhausted leases must not hide an immediately runnable job.
    for key in ['a', 'b', 'c'] {
        let job = Pending {
            max_attempts: 1,
            ..request(key)
        };
        store.enqueue(&[job]).await.unwrap();
        store.claim(&routes).await.unwrap().unwrap();
    }
    clock.advance(Duration::from_secs(10));
    let ready = request('d');
    store.enqueue(std::slice::from_ref(&ready)).await.unwrap();
    let claim = store
        .claim(&routes)
        .await
        .unwrap()
        .expect("ready job behind expired leases");
    assert_eq!(claim.request.id, ready.id);
    for key in ['a', 'b', 'c'] {
        let status = store
            .status(&routes[0], &request(key).id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status.state, JobState::Failed);
        assert_eq!(status.failure.as_deref(), Some("lease_expired"));
    }

    // A retry for a different registered route comes due before this lease.
    let retry = Pending {
        route: "s".repeat(64),
        ..request('e')
    };
    let both = [routes[0].clone(), retry.route.clone()];
    store.enqueue(std::slice::from_ref(&retry)).await.unwrap();
    let attempt = store.claim(&both).await.unwrap().unwrap();
    assert!(
        store
            .settle(&attempt, &Settlement::Retry("busy"))
            .await
            .unwrap()
    );
    assert!(!store.owns(&attempt).await.unwrap());
    assert!(
        matches!(store.poll(&both).await.unwrap(), JobPoll::Idle(Some(d)) if d <= Duration::from_secs(1))
    );
    assert!(
        matches!(store.poll(&routes).await.unwrap(), JobPoll::Idle(Some(d)) if d > Duration::from_secs(1))
    );
    clock.advance(Duration::from_secs(2));
    let next = store.claim(&both).await.unwrap().unwrap();
    assert_eq!((&next.request.id, next.attempt), (&retry.id, 2));
    assert!(store.cancel(&retry.route, &retry.id).await.unwrap());

    // Only a live attempt can report an input conflict.
    let children = [Pending {
        payload: vec![2],
        ..request('b')
    }];
    let conflict = Settlement::Success(&children);
    assert_eq!(
        store.settle(&claim, &conflict).await.unwrap_err().code(),
        stonetread_core::ErrorCode::InvalidArgument
    );
    assert!(store.owns(&claim).await.unwrap());
    clock.advance(Duration::from_secs(10));
    assert!(!store.owns(&claim).await.unwrap());
    assert!(!store.settle(&claim, &conflict).await.unwrap());

    let takeover = store.claim(&both).await.unwrap().unwrap();
    assert_eq!(takeover.attempt, 2);
    clock.advance(Duration::from_secs(10));
    assert!(matches!(store.poll(&both).await.unwrap(), JobPoll::Expired));
    assert!(matches!(
        store.poll(&both).await.unwrap(),
        JobPoll::Idle(None)
    ));
    assert_eq!(
        store
            .prune(&routes[0], Duration::from_secs(5), 10)
            .await
            .unwrap(),
        3
    );
}

#[cfg(feature = "mysql")]
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn mysql_expiry_while_adding_children_rolls_back_the_whole_batch() {
    for payload in [vec![1], vec![2]] {
        expiry_during_insert(payload).await;
    }
}

#[cfg(feature = "mysql")]
async fn expiry_during_insert(payload: Vec<u8>) {
    let Some(db) = testing::TestDatabase::create("st_jobs_locked").await else {
        return;
    };
    let mysql = db.store();
    let store: JobStore = mysql.jobs().into();
    let parent = request('a');
    let locked = request('z');
    store.enqueue(std::slice::from_ref(&parent)).await.unwrap();
    let claim = store
        .claim(std::slice::from_ref(&parent.route))
        .await
        .unwrap()
        .unwrap();
    store.enqueue(std::slice::from_ref(&locked)).await.unwrap();

    // The insert of b succeeds, then z waits for a concurrent writer.
    let mut holder = mysql.pool().begin().await.unwrap();
    sqlx::query("SELECT id FROM st_jobs WHERE id=? FOR UPDATE")
        .bind(&locked.id)
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    // Whether z matches or conflicts, the expired parent must lose.
    let children = [request('b'), Pending { payload, ..locked }];
    let success = Settlement::Success(&children);
    let expire = async {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let blocked: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM performance_schema.data_lock_waits w
                     JOIN performance_schema.data_locks l ON l.engine_lock_id=w.requesting_engine_lock_id
                     WHERE l.object_schema=DATABASE() AND l.object_name='st_jobs')"
                ).fetch_one(mysql.pool()).await.unwrap();
                if blocked { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("child insert blocked by holder");
        db.clock().advance(Duration::from_secs(10));
        holder.commit().await.unwrap();
    };
    let (settled, ()) = tokio::join!(store.settle(&claim, &success), expire);
    assert!(!settled.unwrap());
    assert_unpublished(&store, &children[0]).await;
    let status = store
        .status(&parent.route, &parent.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.state, JobState::Running);
}
