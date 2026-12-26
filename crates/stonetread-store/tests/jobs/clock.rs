//! The clock for a write is taken after acquiring its locks.
use super::*;
use stonetread_store::jobs::{DelayedJobs, Scheduled};
use testing::TestDatabase;

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn returning_a_rejected_settlement_releases_the_parent_for_immediate_takeover() {
    let Some(db) = TestDatabase::create("st_jobs_release").await else {
        return;
    };
    let store: JobStore = db.store().jobs().into();
    let routes = [request('a').route];
    for id in 'a'..='p' {
        let parent = request(id);
        store.enqueue(std::slice::from_ref(&parent)).await.unwrap();
        let first = store.claim(&routes).await.unwrap().unwrap();
        db.clock().advance(parent.lease_time());
        assert!(
            !store
                .settle(&first, &Settlement::Success(&[]))
                .await
                .unwrap()
        );
        let takeover = store
            .claim(&routes)
            .await
            .unwrap()
            .expect("stale writer still holds the row");
        assert_eq!(takeover.request.id, parent.id);
        assert_eq!(takeover.attempt, 2);
        assert!(
            store
                .settle(&takeover, &Settlement::Success(&[]))
                .await
                .unwrap()
        );
    }
}

pub(super) async fn blocked<T>(
    db: &TestDatabase,
    id: &str,
    write: impl Future<Output = stonetread_core::Result<T>>,
    advance: Option<Duration>,
) -> T {
    let mysql = db.store();
    let mut holder = mysql.pool().begin().await.unwrap();
    sqlx::query("SELECT id FROM st_jobs WHERE id=? FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    let release = async {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let waiting: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM performance_schema.data_lock_waits w
                     JOIN performance_schema.data_locks l ON l.engine_lock_id=w.requesting_engine_lock_id
                     WHERE l.object_schema=DATABASE() AND l.object_name='st_jobs')",
                ).fetch_one(mysql.pool()).await.unwrap();
                if waiting { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("writer waiting on the row");
        if let Some(step) = advance {
            db.clock().advance(step);
        } else {
            // Hold a real database lock longer than the first child's two-second delay.
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        holder.commit().await.unwrap();
    };
    let (result, ()) = tokio::join!(write, release);
    result.unwrap()
}

async fn due(db: &TestDatabase, row: &Pending) -> time::OffsetDateTime {
    sqlx::query_scalar("SELECT due_at FROM st_jobs WHERE id=?")
        .bind(&row.id)
        .fetch_one(db.store().pool())
        .await
        .unwrap()
}

fn after(id: char, seconds: u64) -> Scheduled {
    Scheduled::new(request(id), Duration::from_secs(seconds)).unwrap()
}

async fn parent_and_children(block_parent: bool) {
    let Some(db) = TestDatabase::create("st_jobs_write_clock").await else {
        return;
    };
    let store: JobStore = db.store().jobs().into();
    let parent = Pending {
        timeout_ms: 30_000,
        ..request('p')
    };
    let routes = [parent.route.clone()];
    store.enqueue(std::slice::from_ref(&parent)).await.unwrap();
    let claim = store.claim(&routes).await.unwrap().unwrap();
    let existing = after('z', 120);
    store
        .enqueue_after(std::slice::from_ref(&existing))
        .await
        .unwrap();
    let original = due(&db, existing.request()).await;
    let children = [after('a', 2), after('b', 4), existing];
    let (lock, advance) = if block_parent {
        (&parent.id, Some(Duration::from_secs(3)))
    } else {
        (&children[2].request().id, None)
    };
    assert!(blocked(&db, lock, store.settle_after(&claim, &children), advance).await);
    assert_eq!(due(&db, children[2].request()).await, original);
    assert!(
        store.claim(&routes).await.unwrap().is_none(),
        "delay elapsed while blocked"
    );
    let finished: time::OffsetDateTime =
        sqlx::query_scalar("SELECT finished_at FROM st_jobs WHERE id=?")
            .bind(&parent.id)
            .fetch_one(db.store().pool())
            .await
            .unwrap();
    for child in &children[..2] {
        assert_eq!(due(&db, child.request()).await - finished, child.delay());
    }
    db.clock().advance(Duration::from_secs(3));
    assert_eq!(
        store.claim(&routes).await.unwrap().unwrap().request.id,
        request('a').id
    );
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn child_delays_start_after_the_last_duplicate_lock() {
    parent_and_children(false).await;
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn parent_lock_wait_uses_the_new_clock_offset() {
    parent_and_children(true).await;
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn new_submissions_use_one_clock_after_duplicates() {
    let Some(db) = TestDatabase::create("st_jobs_submit_clock").await else {
        return;
    };
    let store: JobStore = db.store().jobs().into();
    let existing = after('z', 120);
    store
        .enqueue_after(std::slice::from_ref(&existing))
        .await
        .unwrap();
    let original = due(&db, existing.request()).await;
    let rows = [after('a', 30), after('b', 50), existing];
    blocked(
        &db,
        &rows[2].request().id,
        store.enqueue_after(&rows),
        Some(Duration::from_secs(60)),
    )
    .await;
    assert_eq!(due(&db, rows[2].request()).await, original);
    let routes = [rows[0].request().route.clone()];
    assert!(store.claim(&routes).await.unwrap().is_none());
    assert_eq!(
        due(&db, rows[1].request()).await - due(&db, rows[0].request()).await,
        Duration::from_secs(20)
    );
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn cancellation_retention_starts_after_the_lock_wait() {
    let Some(db) = TestDatabase::create("st_jobs_cancel_clock").await else {
        return;
    };
    let store: JobStore = db.store().jobs().into();
    let job = request('j');
    store.enqueue(std::slice::from_ref(&job)).await.unwrap();
    let retention = Duration::from_secs(60);
    let step = Duration::from_secs(61);
    assert!(blocked(&db, &job.id, store.cancel(&job.route, &job.id), Some(step)).await);
    assert_eq!(store.prune(&job.route, retention, 1).await.unwrap(), 0);
    db.clock().advance(step);
    assert_eq!(store.prune(&job.route, retention, 1).await.unwrap(), 1);
}
