//! Stopping, expiry, archiving and deleting: storage.md's rows 중지 and 만료, and "보관과 삭제".

use std::time::Duration;
use stonetread_core::RunId;
use time::UtcDateTime;

use stonetread_core::{
    CancelOutcome, CancelTarget, Error, EventPlan, ExecutionScope, ExpiredQuestion, QuestionId,
    QuestionKind, QuestionStatus, RunStatus, ThreadNews,
};

use super::rows::RunRow;
use super::tx::Tx;
use super::{MysqlStore, Res};

async fn known(store: &MysqlStore, scope: &ExecutionScope) -> Res<Tx> {
    match Tx::scope(store, scope).await? {
        Some(tx) => Ok(tx),
        None => Err(Error::thread_not_found(scope).into()),
    }
}

pub(super) async fn cancel(
    store: &MysqlStore,
    target: CancelTarget,
    client_tool_timeout: Duration,
    plan: EventPlan<'_>,
) -> Res<CancelOutcome> {
    let scope = match &target {
        CancelTarget::Run(run) => run.scope.clone(),
        CancelTarget::Dispatch(scope, _) | CancelTarget::Thread(scope) => scope.clone(),
    };
    let Some(mut tx) = Tx::scope(store, &scope).await? else {
        if let CancelTarget::Run(run) = &target
            && scope.standalone_root().is_some()
        {
            return Err(Error::run_not_found(&scope, &run.run_id).into());
        }
        return Err(Error::thread_not_found(&scope).into());
    };
    let result = cancel_in(&mut tx, &target, client_tool_timeout, plan).await;
    tx.finish(result).await
}

async fn cancel_in(
    tx: &mut Tx,
    target: &CancelTarget,
    client_tool_timeout: Duration,
    plan: EventPlan<'_>,
) -> Res<CancelOutcome> {
    let interrupts_before = tx.interrupt_count().await?;
    let mut outcome = CancelOutcome::default();
    let mut news = Vec::new();
    match target {
        CancelTarget::Dispatch(_, id) => {
            let record = super::dispatch::read(tx, id)
                .await?
                .ok_or_else(crate::dispatch::missing)?;
            if let Some(active) = record.active() {
                let found = tx.run(active).await?.ok_or_else(crate::dispatch::missing)?;
                for stopped in stopped_with(tx, found).await? {
                    tx.cancel_run(&stopped, &mut outcome, &mut news).await?;
                }
            }
        }
        CancelTarget::Run(run) if !run.is_standalone_root() => {
            let Some(found) = tx.run(&run.run_id).await? else {
                return Err(Error::run_not_found(&run.scope, &run.run_id).into());
            };
            for stopped in stopped_with(tx, found).await? {
                tx.cancel_run(&stopped, &mut outcome, &mut news).await?;
            }
        }
        CancelTarget::Run(_) | CancelTarget::Thread(_) => {
            for run in tx.stoppable_runs().await? {
                tx.cancel_run(&run, &mut outcome, &mut news).await?;
            }
        }
    }
    // X3, F5.
    tx.restart_client_tool_clock(interrupts_before, client_tool_timeout)
        .await?;
    tx.tell(plan, news).await?;
    Ok(outcome)
}

/// X1: the runs `cancel(Run(..))` of `found` applies to. A merged run stands for the run it
/// was merged into, followed to its end; then that run, the run it continues, and every run
/// that continues it (one level each way), so a stop reaches the step a carrier carries on.
async fn stopped_with(tx: &mut Tx, found: RunRow) -> Res<Vec<RunRow>> {
    let mut target = found;
    let mut followed = Vec::new();
    while target.run.status == RunStatus::Merged
        && let Some(into) = target.run.merged_into.clone()
        && !followed.contains(&target.id)
    {
        followed.push(target.id);
        let Some(next) = tx.run(&into).await? else {
            break;
        };
        target = next;
    }
    let mut runs = Vec::new();
    if let Some(continues) = target.run.continues.clone()
        && let Some(asking) = tx.run(&continues).await?
    {
        runs.push(asking);
    }
    let id = target.id.to_string();
    for carrier in tx.runs_where("r.continues_run_id = ?", &[&id]).await? {
        if carrier.id != target.id {
            runs.push(carrier);
        }
    }
    runs.insert(0, target);
    // A partial reply may already have queued the carrier of a reached
    // dispatch step. The ordinary one-hop rule would leave that carrier behind.
    if let Some(id) = &runs[0].run.request.dispatch_id
        && let Some(plan) = super::dispatch::read(tx, id).await?
        && let Some(active) = plan.active()
        && runs[0].run.run_id != *active
        && runs.iter().any(|row| row.run.run_id == *active)
        && let Some(carrier) = tx
            .runs_where("r.queued_dispatch = ?", &[id.as_str()])
            .await?
            .pop()
        && carrier.run.continues.as_ref() == Some(active)
        && !runs.iter().any(|row| row.id == carrier.id)
    {
        runs.push(carrier);
    }
    Ok(runs)
}

pub(super) async fn expire_question(
    store: &MysqlStore,
    scope: &ExecutionScope,
    question_id: &QuestionId,
    client_tool_timeout: Duration,
    plan: EventPlan<'_>,
) -> Res<Option<ExpiredQuestion>> {
    let mut tx = known(store, scope).await?;
    let result = expire_in(&mut tx, question_id, client_tool_timeout, plan).await;
    tx.finish(result).await
}

async fn expire_in(
    tx: &mut Tx,
    question_id: &QuestionId,
    client_tool_timeout: Duration,
    plan: EventPlan<'_>,
) -> Res<Option<ExpiredQuestion>> {
    let interrupts_before = tx.interrupt_count().await?;
    // X2: only a pending question whose time has passed (T1: `expires_at <= now`).
    let now = tx.now;
    let Some((row, question)) = tx
        .question(question_id.as_str())
        .await?
        .filter(|(_, question)| {
            question.status == QuestionStatus::Pending
                && question.expires_at.is_some_and(|at| at <= now)
        })
    else {
        return Ok(None);
    };
    let asked = question.to_pending();
    sqlx::query("UPDATE st_questions SET status = 'expired' WHERE id = ?")
        .bind(row)
        .execute(&mut *tx.conn)
        .await?;
    if question.blocking
        && let Some(call) = &question.tool_call_id
    {
        // X2: only a call that waits on this question: a blocking question, and the status
        // that waits on its kind.
        let waits_on = if question.kind == QuestionKind::ClientTool {
            "awaiting_client"
        } else {
            "awaiting_approval"
        };
        sqlx::query(
            "UPDATE st_tool_calls SET status = 'expired', finished_at = ? WHERE scope_id = ? \
             AND tool_call_key = ? AND status = ?",
        )
        .bind(time::OffsetDateTime::from(now))
        .bind(tx.scope.id)
        .bind(call.as_str())
        .bind(waits_on)
        .execute(&mut *tx.conn)
        .await?;
    }
    // storage.md 만료: a run is queued only when answering would have let a call run.
    let mut continued = None;
    if question.gates_call
        && let Some(asking) = tx.run(&question.run_id).await?
        && let Some(picked) = tx.pick_carrier(asking.id).await?
    {
        continued = tx.run(&picked).await?.map(|run| run.run);
    }
    if question.blocking
        && continued.is_none()
        && let Some(row) = tx.run(&question.run_id).await?
        && let Some(id) = &row.run.request.dispatch_id
        && !tx.agent_waits(&row.run.agent).await?
    {
        let change = tx
            .runs_where("r.queued_dispatch = ?", &[id.as_str()])
            .await?
            .pop()
            .map_or(crate::dispatch::Change::Expire, |r| {
                crate::dispatch::Change::Continue {
                    next: r.run.run_id,
                    waiting: false,
                }
            });
        super::dispatch::change(tx, id, &question.run_id, change).await?;
    }
    tx.restart_client_tool_clock(interrupts_before, client_tool_timeout)
        .await?;
    tx.tell(
        plan,
        vec![ThreadNews::Closed {
            question: asked.clone(),
            status: QuestionStatus::Expired,
        }],
    )
    .await?;
    Ok(Some(ExpiredQuestion {
        question: asked,
        continued,
    }))
}

pub(super) async fn archive_thread(store: &MysqlStore, scope: &ExecutionScope) -> Res<()> {
    if scope.standalone_root().is_some() {
        return Err(Error::thread_not_found(scope).into());
    }
    let mut tx = known(store, scope).await?;
    let result = sqlx::query(
        "UPDATE st_execution_scopes SET archived_at = COALESCE(archived_at, ?) WHERE id = ?",
    )
    .bind(time::OffsetDateTime::from(tx.now))
    .bind(tx.scope.id)
    .execute(&mut *tx.conn)
    .await
    .map(|_| ())
    .map_err(Into::into);
    tx.finish(result).await
}

pub(super) async fn delete_thread(
    store: &MysqlStore,
    scope: &ExecutionScope,
    plan: EventPlan<'_>,
) -> Res<CancelOutcome> {
    if scope.standalone_root().is_some() {
        return Err(Error::thread_not_found(scope).into());
    }
    let mut tx = known(store, scope).await?;
    let result = delete_in(&mut tx, plan).await;
    tx.finish(result).await
}

async fn delete_in(tx: &mut Tx, plan: EventPlan<'_>) -> Res<CancelOutcome> {
    let mut outcome = CancelOutcome::default();
    // D1: deleting a deleted thread changes nothing, so the caller can go on purging.
    if tx.scope.deleted {
        return Ok(outcome);
    }
    sqlx::query("UPDATE st_execution_scopes SET deleted_at = ?, state = NULL WHERE id = ?")
        .bind(time::OffsetDateTime::from(tx.now))
        .bind(tx.scope.id)
        .execute(&mut *tx.conn)
        .await?;
    let mut news = Vec::new();
    for run in tx.stoppable_runs().await? {
        tx.cancel_run(&run, &mut outcome, &mut news).await?;
    }
    tx.tell(plan, news).await?;
    Ok(outcome)
}

/// D1, G6: removes up to `max_rows` rows of a deleted thread's contents, in the order the
/// statement gives; true while some are left. The thread row stays.
/// D1's deletes keyed by the thread, each by an index that starts with `scope` (or the
/// primary key), in the order D1 removes them; the first two come before the rows of runs.
pub(super) const PURGE_BY_THREAD: [&str; 9] = [
    "DELETE FROM st_events WHERE scope_id = ? ORDER BY seq LIMIT ?",
    "DELETE FROM st_tool_calls WHERE scope_id = ? ORDER BY message_seq, ordinal LIMIT ?",
    "DELETE FROM st_response_receipts WHERE scope_id = ? ORDER BY receipt_key LIMIT ?",
    "DELETE FROM st_compactions WHERE scope_id = ? ORDER BY agent_key, through_seq LIMIT ?",
    "DELETE FROM st_questions WHERE scope_id = ? ORDER BY question_key LIMIT ?",
    "DELETE FROM st_messages WHERE scope_id = ? ORDER BY seq LIMIT ?",
    "DELETE FROM st_runs WHERE scope_id = ? ORDER BY run_key LIMIT ?",
    // A still-fenced writer can finish between chunks and needs the plan.
    "DELETE FROM st_dispatches WHERE scope_id = ? ORDER BY message_key LIMIT ?",
    "DELETE FROM st_grants WHERE scope_id = ? ORDER BY id LIMIT ?",
];

/// D1's deletes of what one run owns, by the index that starts with `run_id`.
pub(super) const PURGE_BY_RUN: [&str; 2] = [
    "DELETE FROM st_observer_outbox WHERE run_id = ? ORDER BY observer LIMIT ?",
    "DELETE FROM st_model_calls WHERE run_id = ? ORDER BY id LIMIT ?",
];

/// The thread's run ids, by `uq_runs_key`.
pub(super) const RUNS_OF_THREAD: &str =
    "SELECT id FROM st_runs FORCE INDEX (uq_runs_key) WHERE scope_id = ? ORDER BY run_key LIMIT ?";

/// One delete of up to the budget left; the budget goes down by what it removed.
async fn purge_some(tx: &mut Tx, statement: &'static str, key: u64, budget: &mut u64) -> Res<()> {
    if *budget == 0 {
        return Ok(());
    }
    let done = sqlx::query(statement)
        .bind(key)
        .bind(*budget)
        .execute(&mut *tx.conn)
        .await?;
    *budget -= done.rows_affected().min(*budget);
    Ok(())
}

pub(super) async fn purge_thread(
    store: &MysqlStore,
    scope: &ExecutionScope,
    max_rows: u32,
) -> Res<bool> {
    if scope.standalone_root().is_some() {
        return Ok(false);
    }
    let Some(mut tx) = Tx::scope(store, scope).await? else {
        return Ok(false);
    };
    let result = purge_in(&mut tx, max_rows).await;
    tx.finish(result).await
}

pub(super) async fn purge_standalone(
    store: &MysqlStore,
    root: &RunId,
    cutoff: UtcDateTime,
    max_rows: u32,
) -> Res<bool> {
    let scope = ExecutionScope::standalone(root);
    let Some(mut tx) = Tx::scope(store, &scope).await? else {
        return Ok(false);
    };
    if !tx.scope.deleted {
        let held: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM st_runs WHERE scope_id=? AND (finished_at IS NULL OR finished_at >= ?))
             OR EXISTS(SELECT 1 FROM st_questions WHERE scope_id=? AND status='pending')
             OR EXISTS(SELECT 1 FROM st_tool_calls WHERE scope_id=? AND result_seq IS NULL
                    AND status NOT IN ('succeeded','failed','rejected','denied','cancelled','expired'))
             OR EXISTS(SELECT 1 FROM st_runs r JOIN st_observer_outbox o ON o.run_id=r.id WHERE r.scope_id=? AND o.abandoned_at IS NULL)"
        ).bind(tx.scope.id).bind(time::OffsetDateTime::from(cutoff)).bind(tx.scope.id).bind(tx.scope.id).bind(tx.scope.id).fetch_one(&mut *tx.conn).await?;
        if held {
            return tx.finish(Ok(false)).await;
        }
        sqlx::query("UPDATE st_execution_scopes SET deleted_at=?, state=NULL WHERE id=?")
            .bind(time::OffsetDateTime::from(tx.now))
            .bind(tx.scope.id)
            .execute(&mut *tx.conn)
            .await?;
        tx.scope.deleted = true;
    }
    let result = purge_in(&mut tx, max_rows).await;
    tx.finish(result).await
}

async fn purge_in(tx: &mut Tx, max_rows: u32) -> Res<bool> {
    if !tx.scope.deleted {
        return Err(Error::invalid_argument(format!(
            "thread `{}` is not deleted: its contents are not purged",
            tx.scope.key
        ))
        .into());
    }
    let id = tx.scope.id;
    let mut budget = u64::from(max_rows);
    // Children first, so no row goes by a cascade without being counted. A grant for every
    // thread that named a question of this thread loses it by `fk_grants_question`.
    for statement in &PURGE_BY_THREAD[..2] {
        purge_some(tx, statement, id, &mut budget).await?;
    }
    // The rows a run owns, run by run, by the index that starts with its id: a statement on
    // `run_id IN (SELECT ..)` would scan, and lock, every thread's rows (B-2).
    let runs: Vec<u64> = sqlx::query_scalar(RUNS_OF_THREAD)
        .bind(id)
        .bind(budget)
        .fetch_all(&mut *tx.conn)
        .await?;
    for run in runs {
        for statement in PURGE_BY_RUN {
            purge_some(tx, statement, run, &mut budget).await?;
        }
    }
    for statement in &PURGE_BY_THREAD[2..] {
        purge_some(tx, statement, id, &mut budget).await?;
    }
    // The column has no foreign key: it is cleared with the run.
    sqlx::query(
        "UPDATE st_execution_scopes SET running_run_id = NULL WHERE id = ? AND running_run_id IS NOT NULL \
         AND NOT EXISTS (SELECT 1 FROM st_runs r WHERE r.id = running_run_id)",
    )
    .bind(id)
    .execute(&mut *tx.conn)
    .await?;
    let left: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM st_events WHERE scope_id = ?) \
         OR EXISTS (SELECT 1 FROM st_messages WHERE scope_id = ?) \
         OR EXISTS (SELECT 1 FROM st_runs WHERE scope_id = ?) \
         OR EXISTS (SELECT 1 FROM st_questions WHERE scope_id = ?) \
         OR EXISTS (SELECT 1 FROM st_compactions WHERE scope_id = ?) \
         OR EXISTS (SELECT 1 FROM st_dispatches WHERE scope_id = ?) OR EXISTS (SELECT 1 FROM st_response_receipts WHERE scope_id = ?) \
         OR EXISTS (SELECT 1 FROM st_grants WHERE scope_id = ?)",
    )
    .bind(id)
    .bind(id)
    .bind(id)
    .bind(id)
    .bind(id)
    .bind(id)
    .bind(id)
    .bind(id)
    .fetch_one(&mut *tx.conn)
    .await?;
    Ok(left)
}

pub(super) async fn prune_history(
    store: &MysqlStore,
    grants: Option<UtcDateTime>,
    models: Option<UtcDateTime>,
    max_rows: u32,
) -> Res<u32> {
    let mut tx = store.pool.begin().await?;
    let mut remaining = u64::from(max_rows);
    if let Some(cutoff) = grants {
        let now = super::tx::clock(&mut tx, store.clock.micros()).await?;
        let removed = sqlx::query(
            "DELETE FROM st_grants g WHERE
            ((g.expires_at < ? AND g.expires_at <= ?) OR (g.revoked_at < ? AND g.revoked_at <= ?))
            AND g.question_id IS NULL
            AND NOT EXISTS (SELECT 1 FROM st_tool_calls c WHERE c.grant_id=g.id)
            ORDER BY g.id LIMIT ?",
        )
        .bind(time::OffsetDateTime::from(cutoff))
        .bind(time::OffsetDateTime::from(now))
        .bind(time::OffsetDateTime::from(cutoff))
        .bind(time::OffsetDateTime::from(now))
        .bind(remaining)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        remaining -= removed;
    }
    if let Some(cutoff) = models
        && remaining > 0
    {
        let cutoff = time::OffsetDateTime::from(cutoff);
        let removed=sqlx::query("DELETE FROM st_model_calls m WHERE m.finished_at < ? AND EXISTS (
            SELECT 1 FROM st_runs r WHERE r.id=m.run_id AND r.finished_at < ?
            AND NOT EXISTS (SELECT 1 FROM st_runs a WHERE a.scope_id=r.scope_id AND a.finished_at IS NULL)
            AND NOT EXISTS (SELECT 1 FROM st_questions q WHERE q.scope_id=r.scope_id AND q.status='pending')
            AND NOT EXISTS (SELECT 1 FROM st_tool_calls c WHERE c.scope_id=r.scope_id AND c.result_seq IS NULL
                  AND c.status NOT IN ('succeeded','failed','rejected','denied','cancelled','expired'))
            AND NOT EXISTS (SELECT 1 FROM st_runs a JOIN st_observer_outbox o ON o.run_id=a.id
                 WHERE a.scope_id=r.scope_id AND o.abandoned_at IS NULL))
            ORDER BY m.finished_at, m.id LIMIT ?").bind(cutoff).bind(cutoff).bind(remaining)
            .execute(&mut *tx).await?.rows_affected();
        remaining -= removed;
    }
    tx.commit().await?;
    Ok(max_rows - u32::try_from(remaining).unwrap_or(max_rows))
}

#[cfg(test)]
mod tests {
    use super::{PURGE_BY_RUN, PURGE_BY_THREAD, RUNS_OF_THREAD};
    use crate::testing::TestDatabase;
    use sqlx::{Executor, Row};

    /// B-2: every statement of a purge reads its rows by an index that starts with the thread
    /// or the run, so it never scans (nor locks) another thread's rows.
    #[cfg_attr(
        not(stonetread_test_mysql),
        ignore = "requires STONETREAD_TEST_MYSQL_URL"
    )]
    #[tokio::test]
    #[allow(clippy::too_many_lines)] // Checks each DELETE and its lock scope in the same populated database.
    async fn every_purge_statement_reads_by_an_index() {
        let Some(database) = TestDatabase::create("st_unit").await else {
            return;
        };
        let pool = sqlx::MySqlPool::connect(&database.url()).await.unwrap();
        pool.execute(
            "SET SESSION cte_max_recursion_depth = 1000; \
             INSERT INTO st_execution_scopes (scope_key, created_at) \
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 100) \
             SELECT CONCAT('t-', LPAD(i, 3, '0')), UTC_TIMESTAMP(6) FROM n; \
             INSERT INTO st_runs (scope_id, run_key, agent_key, requested_by, status, request, \
             created_at) SELECT t.id, CONCAT('r-', k.k), 'a', 'user:kim', 'succeeded', '{}', \
             UTC_TIMESTAMP(6) FROM st_execution_scopes t JOIN (SELECT 1 k UNION SELECT 2 UNION SELECT 3) k; \
             INSERT INTO st_model_calls (run_id, attempt, step, provider, model, created_at) \
             SELECT r.id, 1, s.s, 'qwen', 'm', UTC_TIMESTAMP(6) FROM st_runs r \
             JOIN (SELECT 1 s UNION SELECT 2 UNION SELECT 3 UNION SELECT 4 UNION SELECT 5) s; \
             INSERT INTO st_observer_outbox (run_id, observer, next_attempt_at, created_at) \
             SELECT id, 'feed', UTC_TIMESTAMP(6), UTC_TIMESTAMP(6) FROM st_runs; \
             ANALYZE TABLE st_execution_scopes, st_runs, st_model_calls, st_observer_outbox",
        )
        .await
        .unwrap();
        let mut statements: Vec<&str> = PURGE_BY_THREAD.to_vec();
        statements.extend(PURGE_BY_RUN);
        for statement in statements {
            let plan = sqlx::query(sqlx::AssertSqlSafe(format!(
                "EXPLAIN FORMAT=TRADITIONAL {statement}"
            )))
            .bind(5_u64)
            .bind(100_u64)
            .fetch_one(&pool)
            .await
            .unwrap();
            let access: String = plan.try_get("type").unwrap();
            let key: Option<String> = plan.try_get("key").unwrap();
            assert!(
                matches!(access.as_str(), "range" | "ref" | "eq_ref" | "const") && key.is_some(),
                "{statement}: {access} on {key:?}"
            );
        }
        let plan = sqlx::query(sqlx::AssertSqlSafe(format!(
            "EXPLAIN FORMAT=TRADITIONAL {RUNS_OF_THREAD}"
        )))
        .bind(5_u64)
        .bind(100_u64)
        .fetch_one(&pool)
        .await
        .unwrap();
        let key: Option<String> = plan.try_get("key").unwrap();
        assert_eq!(key.as_deref(), Some("uq_runs_key"));

        // B-2: a purge batch of thread 5, left open, holds nothing another thread's writes
        // need: a step's model call, a write check and a model call's finish in thread 6 go
        // through within a 1 s lock wait.
        let mut purge = pool.begin().await.unwrap();
        for statement in PURGE_BY_THREAD {
            sqlx::query(statement)
                .bind(5_u64)
                .bind(100_u64)
                .execute(&mut *purge)
                .await
                .unwrap();
        }
        let runs: Vec<u64> = sqlx::query_scalar(RUNS_OF_THREAD)
            .bind(5_u64)
            .bind(100_u64)
            .fetch_all(&mut *purge)
            .await
            .unwrap();
        for run in runs {
            for statement in PURGE_BY_RUN {
                sqlx::query(statement)
                    .bind(run)
                    .bind(100_u64)
                    .execute(&mut *purge)
                    .await
                    .unwrap();
            }
        }
        let other = sqlx::MySqlPool::connect(&database.url()).await.unwrap();
        let mut writer = other.acquire().await.unwrap();
        writer
            .execute("SET SESSION innodb_lock_wait_timeout = 1")
            .await
            .unwrap();
        let run: u64 =
            sqlx::query_scalar("SELECT id FROM st_runs WHERE scope_id = 6 AND run_key = 'r-1'")
                .fetch_one(&mut *writer)
                .await
                .unwrap();
        for statement in [
            "INSERT INTO st_model_calls (run_id, attempt, step, provider, model, created_at) \
             VALUES (?, 1, 6, 'qwen', 'm', UTC_TIMESTAMP(6))",
            "UPDATE st_runs SET write_seq = write_seq + 1 WHERE id = ?",
            "UPDATE st_model_calls SET finished_at = UTC_TIMESTAMP(6) WHERE run_id = ? AND step = 1",
        ] {
            sqlx::query(statement)
                .bind(run)
                .execute(&mut *writer)
                .await
                .unwrap_or_else(|error| panic!("{statement}: {error}"));
        }
        purge.rollback().await.unwrap();
        drop(writer);
        other.close().await;
        pool.close().await;
    }
}
