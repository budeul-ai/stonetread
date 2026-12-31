//! A claim is a short transaction. No database lock survives into application code.
use std::{
    fmt,
    sync::{Arc, OnceLock},
    time::Duration,
};

use sqlx::{Acquire, AssertSqlSafe, MySql, Row, Transaction};
use stonetread_core::{Error, Result};

use super::{Failure, MysqlStore, Res, store_failed, tx};
use crate::jobs::{Batch, Claim, Commit, JobPoll, JobState, JobStatus, Pending, conflict};
use crate::rules::later;

type DatabaseKey = (String, String);
const DATABASE_KEY: &str = "SELECT CAST(@@server_uuid AS CHAR), DATABASE()";

/// Background jobs in the same database as a migrated `MysqlStore`.
#[derive(Clone)]
pub struct MysqlJobs(MysqlStore, Arc<OnceLock<DatabaseKey>>);

impl fmt::Debug for MysqlJobs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MysqlJobs")
            .field("store", &self.0)
            .finish_non_exhaustive()
    }
}

impl MysqlStore {
    #[must_use]
    pub fn jobs(&self) -> MysqlJobs {
        MysqlJobs(self.clone(), Arc::default())
    }
}

fn state_name(state: JobState) -> &'static str {
    match state {
        JobState::Queued => "queued",
        JobState::Running => "running",
        JobState::Completed => "completed",
        JobState::Failed => "failed",
        JobState::Cancelled => "cancelled",
    }
}

// Claim the primary keys in a stable order, then stamp only this transaction's
// inserts. A no-op upsert's affected-row count depends on CLIENT_FOUND_ROWS.
async fn insert(
    tx: &mut Transaction<'_, MySql>,
    requests: Batch<'_>,
    clock: &stonetread_core::ClockOffset,
) -> Res<time::UtcDateTime> {
    let mut batch: Vec<_> = requests.entries().collect();
    batch.sort_unstable_by_key(|(r, _, _)| &r.id);
    let mut new = Vec::new();
    for (r, delay, hash) in batch {
        let result = sqlx::query(
            "INSERT INTO st_jobs(id,route,fingerprint,payload,depth,max_attempts,timeout_ms,state)
             VALUES(?,?,?,?,?,?,?,'queued')",
        )
        .bind(&r.id)
        .bind(&r.route)
        .bind(hash.as_slice())
        .bind(&r.payload)
        .bind(r.depth)
        .bind(r.max_attempts)
        .bind(r.timeout_ms)
        .execute(&mut **tx)
        .await;
        match result {
            Ok(_) => new.push((&r.id, delay)),
            Err(e) if super::number(&e) == Some(1062) => {
                // A locking read sees a concurrent insert even if our snapshot predates it.
                let stored: Vec<u8> =
                    sqlx::query_scalar("SELECT fingerprint FROM st_jobs WHERE id=? FOR SHARE")
                        .bind(&r.id)
                        .fetch_one(&mut **tx)
                        .await?;
                if stored != hash {
                    return Err(conflict().into());
                }
            }
            Err(e) => return Err(e.into()),
        }
    }

    // A later duplicate may have blocked longer than an earlier child's entire delay.
    // The parent receipt and every new sibling share this post-lock storage instant.
    let now = tx::clock(tx, clock.micros()).await?;
    for (id, delay) in new {
        // DATETIME(6) cannot represent fractions of a microsecond. Never round down.
        let micros = u64::try_from(delay.as_nanos().div_ceil(1_000))
            .map_err(|_| Error::invalid_argument("job delay exceeds storage clock range"))?;
        let due = later(now, Duration::from_micros(micros));
        sqlx::query("UPDATE st_jobs SET due_at=? WHERE id=?")
            .bind(time::OffsetDateTime::from(due))
            .bind(id)
            .execute(&mut **tx)
            .await?;
    }
    Ok(now)
}

impl MysqlJobs {
    pub(crate) async fn check(&self) -> Result<()> {
        sqlx::query("SELECT id,route,fingerprint,payload,depth,max_attempts,timeout_ms,attempt,state,failure,lease,due_at,finished_at FROM st_jobs LIMIT 0")
            .execute(&self.0.pool).await.map_err(store_failed)?;
        // Bind the queue before the host borrows a transaction. Submitting
        // must never acquire a second connection from a possibly full pool.
        let key: DatabaseKey = sqlx::query_as(DATABASE_KEY)
            .fetch_one(&self.0.pool)
            .await
            .map_err(store_failed)?;
        if self.1.get_or_init(|| key.clone()) != &key {
            return Err(Error::invalid_argument("job database changed"));
        }
        Ok(())
    }

    /// Only used by a queue whose startup check succeeded.
    #[doc(hidden)]
    pub async fn enqueue_in(
        &self,
        tx: &mut Transaction<'_, MySql>,
        requests: &[Pending],
    ) -> Result<()> {
        let key: DatabaseKey = sqlx::query_as(DATABASE_KEY)
            .fetch_one(&mut **tx)
            .await
            .map_err(store_failed)?;
        if self.1.get() != Some(&key) {
            return Err(Error::invalid_argument(
                "transaction and queue use different databases",
            ));
        }
        // One event can match several handlers. A later key conflict must
        // undo earlier inserts even if the caller catches the error.
        let mut batch = tx.begin().await.map_err(store_failed)?;
        if let Err(error) = insert(&mut batch, Batch::Immediate(requests), &self.0.clock).await {
            batch.rollback().await.map_err(store_failed)?;
            return Err(match error {
                Failure::Contract(e) => e,
                Failure::Db(e) => store_failed(e),
            });
        }
        batch.commit().await.map_err(store_failed)
    }

    pub(crate) async fn enqueue(&self, batch: Batch<'_>) -> Result<()> {
        self.0
            .retry(|| {
                Box::pin(async {
                    let mut tx = self.0.pool.begin().await?;
                    insert(&mut tx, batch, &self.0.clock).await?;
                    tx.commit().await?;
                    Ok(())
                })
            })
            .await
    }

    pub(crate) async fn poll(&self, routes: &[String]) -> Result<JobPoll> {
        if routes.is_empty() {
            return Ok(JobPoll::Idle(None));
        }
        self.0.retry(|| Box::pin(self.take(routes))).await
    }

    async fn take(&self, routes: &[String]) -> Res<JobPoll> {
        let mut tx = self.0.pool.begin().await?;
        let offset = self.0.clock.micros();
        // Only SQL placeholders are interpolated. A mixed deployment ignores jobs
        // for handlers/versions that this process cannot execute.
        let sql = format!(
            "SELECT id, route, payload, depth, attempt, max_attempts, timeout_ms
            FROM st_jobs WHERE route IN ({}) AND due_at<=UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND
            ORDER BY due_at, id LIMIT 1 FOR UPDATE SKIP LOCKED",
            tx::marks(routes.len())
        );
        let routes = tx::padded(routes.to_vec());
        let mut query = sqlx::query(AssertSqlSafe(sql));
        for route in &routes {
            query = query.bind(route);
        }
        let Some(row) = query.bind(offset).fetch_optional(&mut *tx).await? else {
            let wait = self.next_deadline(&mut tx, &routes).await?;
            tx.commit().await?;
            return Ok(JobPoll::Idle(wait));
        };
        let request = Pending {
            id: row.try_get("id")?,
            route: row.try_get("route")?,
            payload: row.try_get("payload")?,
            depth: row.try_get("depth")?,
            max_attempts: row.try_get("max_attempts")?,
            timeout_ms: row.try_get("timeout_ms")?,
        };
        let attempt: u16 = row.try_get("attempt")?;
        let Some(claim) = Claim::next(request, attempt) else {
            sqlx::query("UPDATE st_jobs SET state='failed', failure='lease_expired',
                lease=NULL, due_at=NULL, payload=NULL, finished_at=UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND WHERE id=?")
                .bind(offset).bind(row.try_get::<String,_>("id")?).execute(&mut *tx).await?;
            tx.commit().await?;
            return Ok(JobPoll::Expired);
        };
        sqlx::query(
            "UPDATE st_jobs SET state='running', attempt=attempt+1, lease=?,
            due_at=UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND WHERE id=?",
        )
        .bind(&claim.token)
        .bind(offset + tx::micros(claim.request.lease_time()))
        .bind(&claim.request.id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(JobPoll::Claimed(claim))
    }

    // The sleep hint is a non-locking index read. Locking a future job
    // would interfere with cancellation and completion by its owner.
    async fn next_deadline(
        &self,
        tx: &mut Transaction<'_, MySql>,
        padded_routes: &[String],
    ) -> Res<Option<Duration>> {
        let sql = format!(
            "SELECT TIMESTAMPDIFF(MICROSECOND, UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND, due_at)
             FROM st_jobs WHERE route IN ({}) AND due_at IS NOT NULL ORDER BY due_at LIMIT 1",
            tx::marks(padded_routes.len())
        );
        let mut query = sqlx::query_scalar(AssertSqlSafe(sql)).bind(self.0.clock.micros());
        for route in padded_routes {
            query = query.bind(route);
        }
        let wait: Option<i64> = query.fetch_optional(&mut **tx).await?;
        // A due row may be locked by a peer. Avoid spinning on it.
        Ok(wait.map(|us| Duration::from_micros(us.max(10_000).unsigned_abs())))
    }

    pub(crate) async fn owns(&self, claim: &Claim) -> Result<bool> {
        let mut conn = self.0.pool.acquire().await.map_err(store_failed)?;
        self.lease_active(&mut conn, claim)
            .await
            .map_err(store_failed)
    }

    async fn lease_active(
        &self,
        conn: &mut sqlx::MySqlConnection,
        claim: &Claim,
    ) -> sqlx::Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM st_jobs
            WHERE id=? AND lease=? AND due_at>UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND)",
        )
        .bind(&claim.request.id)
        .bind(&claim.token)
        .bind(self.0.clock.micros())
        .fetch_one(conn)
        .await
    }

    pub(crate) async fn settle(&self, claim: &Claim, outcome: Commit<'_>) -> Result<bool> {
        self.0
            .retry(|| Box::pin(self.complete(claim, outcome)))
            .await
    }

    async fn complete(&self, claim: &Claim, outcome: Commit<'_>) -> Res<bool> {
        let mut tx = self.0.pool.begin().await?;
        let Commit {
            state,
            reason,
            delay,
            children,
        } = outcome;
        // Reject a stale attempt before evaluating its child keys. The final
        // UPDATE checks the deadline again after any lock waits and inserts.
        let locked: Option<String> =
            sqlx::query_scalar("SELECT id FROM st_jobs WHERE id=? AND lease=? FOR UPDATE")
                .bind(&claim.request.id)
                .bind(&claim.token)
                .fetch_optional(&mut *tx)
                .await?;
        if locked.is_none() || !self.lease_active(&mut tx, claim).await? {
            // A dropped transaction only queues its rollback. A peer using
            // SKIP LOCKED must be able to claim this expired job on return.
            tx.rollback().await?;
            return Ok(false);
        }
        let now = match insert(&mut tx, children, &self.0.clock).await {
            Ok(now) => now,
            Err(error) => {
                // A conflicting insert may itself have waited past expiry.
                if matches!(error, Failure::Contract(_)) {
                    let active = self.lease_active(&mut tx, claim).await?;
                    tx.rollback().await?;
                    if !active {
                        return Ok(false);
                    }
                }
                return Err(error);
            }
        };
        let offset = self.0.clock.micros();
        let changed = sqlx::query(
            "UPDATE st_jobs SET state=?, failure=?, lease=NULL,
            payload=IF(?,NULL,payload), finished_at=?, due_at=?
            WHERE id=? AND lease=? AND due_at>UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND",
        )
        .bind(state_name(state))
        .bind(reason)
        .bind(state.is_terminal())
        .bind(
            state
                .is_terminal()
                .then_some(time::OffsetDateTime::from(now)),
        )
        .bind(delay.map(|d| time::OffsetDateTime::from(later(now, d))))
        .bind(&claim.request.id)
        .bind(&claim.token)
        .bind(offset)
        .execute(&mut *tx)
        .await?;
        if changed.rows_affected() != 1 {
            tx.rollback().await?;
            return Ok(false);
        }
        tx.commit().await?;
        Ok(true)
    }

    pub(crate) async fn status(&self, route: &str, id: &str) -> Result<Option<JobStatus>> {
        let row: Option<(String, u16, Option<String>)> =
            sqlx::query_as("SELECT state,attempt,failure FROM st_jobs WHERE route=? AND id=?")
                .bind(route)
                .bind(id)
                .fetch_optional(&self.0.pool)
                .await
                .map_err(store_failed)?;
        row.map(|(state, attempt, failure)| {
            let state = match state.as_str() {
                "queued" => JobState::Queued,
                "running" => JobState::Running,
                "completed" => JobState::Completed,
                "failed" => JobState::Failed,
                "cancelled" => JobState::Cancelled,
                _ => return Err(Error::store("unknown job state")),
            };
            Ok(JobStatus {
                state,
                attempt,
                failure,
            })
        })
        .transpose()
    }

    pub(crate) async fn cancel(&self, route: &str, id: &str) -> Result<bool> {
        self.0.retry(|| Box::pin(self.cancel_once(route, id))).await
    }

    async fn cancel_once(&self, route: &str, id: &str) -> Res<bool> {
        let mut tx = self.0.pool.begin().await?;
        // A timestamp in a waiting UPDATE would shorten the receipt retention window.
        let locked: Option<String> = sqlx::query_scalar(
            "SELECT id FROM st_jobs WHERE id=? AND route=? AND finished_at IS NULL FOR UPDATE",
        )
        .bind(id)
        .bind(route)
        .fetch_optional(&mut *tx)
        .await?;
        if locked.is_none() {
            tx.rollback().await?;
            return Ok(false);
        }
        let changed = sqlx::query("UPDATE st_jobs SET state='cancelled', payload=NULL,
            lease=NULL, failure=NULL, due_at=NULL, finished_at=UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND
            WHERE route=? AND id=? AND finished_at IS NULL")
            .bind(self.0.clock.micros()).bind(route).bind(id)
            .execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(changed.rows_affected() == 1)
    }

    pub(crate) async fn prune(&self, route: &str, age: Duration, limit: u32) -> Result<u64> {
        let changed = sqlx::query("DELETE FROM st_jobs WHERE route=?
            AND finished_at<=UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND ORDER BY finished_at LIMIT ?")
            .bind(route).bind(self.0.clock.micros().saturating_sub(tx::micros(age))).bind(limit)
            .execute(&self.0.pool).await.map_err(store_failed)?;
        Ok(changed.rows_affected())
    }
}
