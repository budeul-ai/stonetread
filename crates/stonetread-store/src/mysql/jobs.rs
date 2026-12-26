//! A claim is a short transaction. No database lock survives into application code.
use std::time::Duration;

use sqlx::{AssertSqlSafe, MySql, Row, Transaction};
use stonetread_core::{Error, Result, RunId};

use super::{Failure, MysqlStore, Res, store_failed, tx};
use crate::jobs::{Claim, JobPoll, JobState, JobStatus, Pending, Settlement, conflict};

/// Background jobs in the same database as a migrated `MysqlStore`.
#[derive(Clone, Debug)]
pub struct MysqlJobs(MysqlStore);

impl MysqlStore {
    #[must_use]
    pub fn jobs(&self) -> MysqlJobs {
        MysqlJobs(self.clone())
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

async fn insert(tx: &mut Transaction<'_, MySql>, requests: &[Pending], offset: i64) -> Res<()> {
    let mut batch: Vec<_> = requests.iter().collect();
    batch.sort_unstable_by_key(|r| &r.id);
    for r in batch {
        let hash = r.fingerprint();
        // A duplicate must have identical input even after we scrubbed the payload.
        sqlx::query("INSERT INTO st_jobs(id,route,fingerprint,payload,depth,max_attempts,timeout_ms,state,due_at)
            VALUES(?,?,?,?,?,?,?,'queued',UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND)
            ON DUPLICATE KEY UPDATE id=id")
            .bind(&r.id).bind(&r.route).bind(hash.as_slice()).bind(&r.payload)
            .bind(r.depth).bind(r.max_attempts).bind(r.timeout_ms).bind(offset)
            .execute(&mut **tx).await?;
        let stored: Vec<u8> =
            sqlx::query_scalar("SELECT fingerprint FROM st_jobs WHERE id=? FOR UPDATE")
                .bind(&r.id)
                .fetch_one(&mut **tx)
                .await?;
        if stored != hash {
            return Err(conflict().into());
        }
    }
    Ok(())
}

impl MysqlJobs {
    pub(crate) async fn check(&self) -> Result<()> {
        sqlx::query("SELECT id,route,fingerprint,payload,depth,max_attempts,timeout_ms,attempt,state,failure,lease,due_at,finished_at FROM st_jobs LIMIT 0")
            .execute(&self.0.pool).await.map_err(store_failed)?;
        Ok(())
    }
    pub(crate) async fn enqueue(&self, batch: &[Pending]) -> Result<()> {
        self.0
            .retry(|| {
                Box::pin(async {
                    let mut tx = self.0.pool.begin().await?;
                    insert(&mut tx, batch, self.0.clock.micros()).await?;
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
        if attempt >= request.max_attempts {
            sqlx::query("UPDATE st_jobs SET state='failed', failure='lease_expired',
                lease=NULL, due_at=NULL, payload=NULL, finished_at=UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND WHERE id=?")
                .bind(offset).bind(&request.id).execute(&mut *tx).await?;
            tx.commit().await?;
            return Ok(JobPoll::Expired);
        }
        let token = RunId::generate().to_string();
        sqlx::query(
            "UPDATE st_jobs SET state='running', attempt=attempt+1, lease=?,
            due_at=UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND WHERE id=?",
        )
        .bind(&token)
        .bind(offset + tx::micros(request.lease_time()))
        .bind(&request.id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(JobPoll::Claimed(Claim {
            request,
            token,
            attempt: attempt + 1,
        }))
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

    pub(crate) async fn settle(&self, claim: &Claim, outcome: &Settlement<'_>) -> Result<bool> {
        self.0
            .retry(|| Box::pin(self.complete(claim, outcome)))
            .await
    }

    async fn complete(&self, claim: &Claim, outcome: &Settlement<'_>) -> Res<bool> {
        let mut tx = self.0.pool.begin().await?;
        let offset = self.0.clock.micros();
        let (state, reason, delay) = outcome.decision(claim);
        // Reject a stale attempt before evaluating its child keys. The final
        // UPDATE checks the deadline again after any lock waits and inserts.
        let locked: Option<String> = sqlx::query_scalar(
            "SELECT id FROM st_jobs WHERE id=? AND lease=?
                AND due_at>UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND FOR UPDATE",
        )
        .bind(&claim.request.id)
        .bind(&claim.token)
        .bind(offset)
        .fetch_optional(&mut *tx)
        .await?;
        if locked.is_none() {
            return Ok(false);
        }
        if let Settlement::Success(children) = outcome
            && let Err(error) = insert(&mut tx, children, offset).await
        {
            // A conflicting insert may itself have waited past expiry.
            // Report the conflict only to a worker that still owns the job.
            if matches!(error, Failure::Contract(_)) && !self.lease_active(&mut tx, claim).await? {
                return Ok(false);
            }
            return Err(error);
        }
        let offset = self.0.clock.micros();
        let changed = sqlx::query("UPDATE st_jobs SET state=?, failure=?, lease=NULL,
            payload=IF(?,NULL,payload), finished_at=IF(?,UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND,NULL),
            due_at=UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND
            WHERE id=? AND lease=? AND due_at>UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND")
            .bind(state_name(state)).bind(reason)
            .bind(state.is_terminal()).bind(state.is_terminal()).bind(offset)
            .bind(delay.map(|d| offset + tx::micros(d)))
            .bind(&claim.request.id).bind(&claim.token).bind(offset)
            .execute(&mut *tx).await?;
        if changed.rows_affected() != 1 {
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
        let changed = sqlx::query("UPDATE st_jobs SET state='cancelled', payload=NULL,
            lease=NULL, failure=NULL, due_at=NULL, finished_at=UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND
            WHERE route=? AND id=? AND finished_at IS NULL")
            .bind(self.0.clock.micros()).bind(route).bind(id)
            .execute(&self.0.pool).await.map_err(store_failed)?;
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
