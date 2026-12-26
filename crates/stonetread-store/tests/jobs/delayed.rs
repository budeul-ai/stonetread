use super::*;
use stonetread_store::jobs::{DelayedJobs, Scheduled};

fn later(id: char, seconds: u64) -> Scheduled {
    Scheduled::new(request(id), Duration::from_secs(seconds)).unwrap()
}

#[test]
fn zero_preserves_old_fingerprints_and_distinct_durations_do_not_alias() {
    let original = request('a').fingerprint();
    assert_eq!(later('a', 0).fingerprint(), original);
    let nanos = |n| {
        Scheduled::new(request('a'), Duration::from_nanos(n))
            .unwrap()
            .fingerprint()
    };
    assert_ne!(nanos(1), original);
    assert_ne!(nanos(1), nanos(2));
    assert!(Scheduled::new(request('a'), Duration::MAX).is_err());
}

#[tokio::test]
async fn memory_delays_share_the_queue_clock() {
    let clock = ClockOffset::new();
    let memory = MemoryJobs::with_clock(clock.clone());
    shared_delays(memory.clone().into(), memory.into(), &clock).await;
}

#[cfg(feature = "mysql")]
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn mysql_delays_across_pools() {
    let Some(db) = testing::TestDatabase::create("st_jobs_delayed").await else {
        return;
    };
    shared_delays(
        db.store().jobs().into(),
        db.second_store().await.jobs().into(),
        db.clock(),
    )
    .await;
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM st_jobs WHERE payload IS NOT NULL OR lease IS NOT NULL OR due_at IS NOT NULL",
    ).fetch_one(db.store().pool()).await.unwrap();
    assert_eq!(count, 0);
}

async fn idle(store: &JobStore, routes: &[String], seconds: u64) {
    let JobPoll::Idle(Some(wait)) = store.poll(routes).await.unwrap() else {
        panic!("no delayed deadline");
    };
    assert!(
        wait <= Duration::from_secs(seconds) && wait > Duration::from_secs(seconds - 5),
        "expected about {seconds}s, got {wait:?}"
    );
}

async fn shared_delays(first: JobStore, second: JobStore, clock: &ClockOffset) {
    let routes = [request('a').route];
    let one = Scheduled::new(
        Pending {
            max_attempts: 3,
            ..request('a')
        },
        Duration::from_secs(60),
    )
    .unwrap();
    let batch = std::slice::from_ref(&one);
    let (a, b) = tokio::join!(first.enqueue_after(batch), second.enqueue_after(batch));
    a.unwrap();
    b.unwrap();
    idle(&first, &routes, 60).await;
    assert!(second.claim(&routes).await.unwrap().is_none());
    clock.advance(Duration::from_secs(25));
    second.enqueue_after(batch).await.unwrap();
    idle(&first, &routes, 35).await;
    assert!(first.enqueue(&[request('a')]).await.is_err());
    assert!(first.enqueue_after(&[later('a', 59)]).await.is_err());
    let changed = Scheduled::new(
        Pending {
            payload: vec![2],
            ..request('a')
        },
        one.delay(),
    )
    .unwrap();
    assert!(
        first
            .enqueue_after(&[later('0', 0), changed])
            .await
            .is_err()
    );
    assert_unpublished(&second, &request('0')).await;

    // The initial delay is not applied again when the handler asks for a retry.
    clock.advance(Duration::from_secs(36));
    let (a, b) = tokio::join!(first.claim(&routes), second.claim(&routes));
    let mut both = [a.unwrap(), b.unwrap()].into_iter().flatten();
    let claim = both.next().unwrap();
    assert!(both.next().is_none());
    assert!(
        first
            .settle(&claim, &Settlement::Retry("busy"))
            .await
            .unwrap()
    );
    second.enqueue_after(batch).await.unwrap();
    clock.advance(Duration::from_secs(2));
    let expired = second.claim(&routes).await.unwrap().unwrap();
    assert_eq!(expired.attempt, 2);
    clock.advance(Duration::from_secs(7));
    let winner = first.claim(&routes).await.unwrap().unwrap();
    assert_eq!(winner.attempt, 3);
    let children = [later('b', 0), later('c', 40)];
    assert!(!second.settle_after(&expired, &children).await.unwrap());
    for child in &children {
        assert_unpublished(&first, child.request()).await;
    }
    assert!(first.settle_after(&winner, &children).await.unwrap());
    second.enqueue_after(batch).await.unwrap();
    assert!(second.enqueue_after(&[later('a', 1)]).await.is_err());
    let ready = second.claim(&routes).await.unwrap().unwrap();
    assert_eq!(ready.request.id, request('b').id);
    assert!(first.cancel(&routes[0], &ready.request.id).await.unwrap());
    assert!(
        !second
            .settle_after(&ready, &[later('d', 10)])
            .await
            .unwrap()
    );
    assert_unpublished(&first, &request('d')).await;
    idle(&second, &routes, 40).await;
    assert!(first.cancel(&routes[0], &request('c').id).await.unwrap());
    clock.advance(Duration::from_secs(60));
    assert!(second.claim(&routes).await.unwrap().is_none());
    second.enqueue_after(&[later('c', 40)]).await.unwrap();
    assert_eq!(
        first
            .status(&routes[0], &request('c').id)
            .await
            .unwrap()
            .unwrap()
            .state,
        JobState::Cancelled
    );
    assert_eq!(first.prune(&routes[0], Duration::ZERO, 3).await.unwrap(), 3);
    // Reusing the key after pruning is a new admission with a new deadline.
    first.enqueue_after(&[later('c', 10)]).await.unwrap();
    idle(&second, &routes, 10).await;
    assert!(second.cancel(&routes[0], &request('c').id).await.unwrap());
    race_delays(&first, &second, &routes).await;
}

async fn race_delays(first: &JobStore, second: &JobStore, routes: &[String]) {
    let early = [later('z', 90)];
    let late = [later('z', 180)];
    let (a, b) = tokio::join!(first.enqueue_after(&early), second.enqueue_after(&late));
    assert_ne!(a.is_ok(), b.is_ok());
    idle(first, routes, if a.is_ok() { 90 } else { 180 }).await;
    assert!(second.cancel(&routes[0], &request('z').id).await.unwrap());
}
