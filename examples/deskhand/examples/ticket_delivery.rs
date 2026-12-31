//! Store a new support ticket and notify a worker in the same transaction.
//! Run with STONETREAD_TEST_MYSQL_URL on a disposable local test server.
use std::time::Duration;
use stonetread::jobs::{JobContext, JobError, JobResult, JobState, Jobs, job};
use stonetread_store::testing::TestDatabase;

#[job]
async fn notify_desk(cx: JobContext, ticket: String) -> JobResult {
    let pool = cx.data::<sqlx::MySqlPool>()?;
    let title: String = sqlx::query_scalar("SELECT title FROM tickets WHERE id = ?")
        .bind(&ticket)
        .fetch_one(pool)
        .await
        .map_err(|_| JobError::retry("ticket_unavailable"))?;
    println!("Ticket {ticket} is ready: {title}");
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let db = TestDatabase::create("st_ticket_delivery")
        .await
        .ok_or_else(|| anyhow::anyhow!("set STONETREAD_TEST_MYSQL_URL for a local test server"))?;
    let store = db.store();
    let pool = store.pool();
    sqlx::query("CREATE TABLE tickets (id VARCHAR(32) PRIMARY KEY, title TEXT) ENGINE=InnoDB")
        .execute(pool)
        .await?;
    let queue = Jobs::new()
        .data(pool.clone())
        .on(notify_desk)
        .poll_interval(Duration::from_secs(60))
        .start(store.jobs())
        .await?;
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO tickets VALUES (?, ?)")
        .bind("T-42")
        .bind("Replacement cord")
        .execute(&mut *tx)
        .await?;
    let ids = queue
        .emit_in(&mut tx, "ticket-created-42", String::from("T-42"))
        .await?;
    tx.commit().await?;
    let status = tokio::time::timeout(Duration::from_secs(15), queue.wait(&ids[0])).await??;
    assert_eq!(status.state, JobState::Completed);
    queue.shutdown().await;
    Ok(())
}
