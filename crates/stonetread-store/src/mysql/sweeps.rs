//! What every process looks for every few seconds (storage.md "주기적으로 찾는 것"), the
//! observer outbox, pruning, and making the runs that are owed (C4). The finds are candidates
//! only; the method that acts on one checks again in its own transaction. Each find has the
//! shape the schema's index for it expects.

use std::time::Duration;

use chrono::{DateTime, Utc};
use stonetread_core::{
    Answer, AnswerKind, Error, ObserverRow, PruneOutcome, QuestionId, QuestionKind, QuestionRecord,
    QuestionStatus, Result, RunRecord, RunRef, RunStatus, ThreadActivity, ThreadId, ToolCallStatus,
};

use sqlx::AssertSqlSafe;

use super::tx::{Tx, earlier, micros};
use super::{MysqlStore, Res};

/// The conditions of a queued run that could start now (O2, O3, O4, K5), on `r` and `t`.
const STARTABLE: &str = "t.archived_at IS NULL AND t.deleted_at IS NULL \
   AND t.running_run_id IS NULL \
   AND NOT EXISTS (SELECT 1 FROM st_questions q WHERE q.thread_id = r.thread_id \
       AND q.status = 'pending' AND q.blocking = 1 AND q.agent_key = r.agent_key) \
   AND NOT EXISTS (SELECT 1 FROM st_runs o WHERE o.id = r.starts_after_run_id \
       AND (o.status IN ('queued', 'running') OR EXISTS (SELECT 1 FROM st_questions p \
            WHERE p.run_id = o.id AND p.status = 'pending' AND p.blocking = 1)))";

/// O9: a run that carries a stopped step on first, then the oldest first. Two limited reads,
/// each in the order of `ix_runs_status` (`status`, `lease_until`, `id`: a queued run's
/// `lease_until` is NULL), so a sweep reads queued runs only, oldest first, and stops at the
/// limit instead of sorting them all (M-11).
pub(super) async fn startable_runs(store: &MysqlStore, limit: u32) -> Res<Vec<RunRef>> {
    let sql = format!(
        "(SELECT t.thread_key, r.run_key, 0 AS carries_last, r.id \
           FROM st_runs r FORCE INDEX (ix_runs_status) JOIN st_threads t ON t.id = r.thread_id \
           WHERE r.status = 'queued' AND r.lease_until IS NULL \
             AND r.continues_run_id IS NOT NULL AND {STARTABLE} \
           ORDER BY r.id LIMIT ?) \
         UNION ALL \
         (SELECT t.thread_key, r.run_key, 1 AS carries_last, r.id \
           FROM st_runs r FORCE INDEX (ix_runs_status) JOIN st_threads t ON t.id = r.thread_id \
           WHERE r.status = 'queued' AND r.lease_until IS NULL AND r.continues_run_id IS NULL \
             AND {STARTABLE} \
           ORDER BY r.id LIMIT ?) \
         ORDER BY carries_last, id LIMIT ?"
    );
    let found: Vec<(String, String, i64, u64)> = sqlx::query_as(AssertSqlSafe(sql))
        .bind(limit)
        .bind(limit)
        .bind(limit)
        .fetch_all(&store.pool)
        .await?;
    Ok(found
        .into_iter()
        .map(|(thread_id, run_id, _, _)| RunRef {
            thread_id: thread_id.into(),
            run_id: run_id.into(),
        })
        .collect())
}

/// Running runs whose lease passed more than `grace` ago (`ix_runs_status`).
pub(super) async fn expired_leases(
    store: &MysqlStore,
    grace: Duration,
    limit: u32,
) -> Res<Vec<RunRef>> {
    let found: Vec<(String, String)> = sqlx::query_as(
        "SELECT t.thread_key, r.run_key FROM st_runs r JOIN st_threads t ON t.id = r.thread_id \
         WHERE r.status = 'running' \
           AND r.lease_until <= UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND \
         ORDER BY r.lease_until, r.id LIMIT ?",
    )
    .bind(store.clock.micros().saturating_sub(micros(grace)))
    .bind(limit)
    .fetch_all(&store.pool)
    .await?;
    Ok(found
        .into_iter()
        .map(|(thread_id, run_id)| RunRef {
            thread_id: thread_id.into(),
            run_id: run_id.into(),
        })
        .collect())
}

/// Pending questions whose time has passed (`ix_questions_expiry`).
pub(super) async fn expired_questions(
    store: &MysqlStore,
    limit: u32,
) -> Res<Vec<(ThreadId, QuestionId)>> {
    let found: Vec<(String, String)> = sqlx::query_as(
        "SELECT t.thread_key, q.question_key FROM st_questions q \
         JOIN st_threads t ON t.id = q.thread_id \
         WHERE q.status = 'pending' AND q.expires_at <= UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND \
         ORDER BY q.expires_at, q.id LIMIT ?",
    )
    .bind(store.clock.micros())
    .bind(limit)
    .fetch_all(&store.pool)
    .await?;
    Ok(found
        .into_iter()
        .map(|(thread_id, question_id)| (thread_id.into(), question_id.into()))
        .collect())
}

/// E2: by `oldest_event_at` (`ix_threads_oldest_event`, `schema_checks.sql` group 28).
pub(super) async fn threads_to_prune(
    store: &MysqlStore,
    older_than: Duration,
    limit: u32,
) -> Res<Vec<ThreadId>> {
    // S-6: `IS NOT NULL` makes it a range on the index, past the threads with no event left.
    // Question 4: the oldest event left must not be the run in progress's (`prune_events`
    // stops there), or twenty threads with long runs would fill every sweep.
    let found: Vec<String> = sqlx::query_scalar(
        "SELECT t.thread_key FROM st_threads t \
         WHERE t.oldest_event_at IS NOT NULL \
           AND t.oldest_event_at < UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND \
           AND (t.running_run_id IS NULL OR t.last_pruned_event_seq + 1 < \
             (SELECT r.first_event_seq FROM st_runs r WHERE r.id = t.running_run_id)) \
         ORDER BY t.oldest_event_at LIMIT ?",
    )
    .bind(store.clock.micros().saturating_sub(micros(older_than)))
    .bind(limit)
    .fetch_all(&store.pool)
    .await?;
    Ok(found.into_iter().map(Into::into).collect())
}

/// E1: from the oldest event kept upward, the events older than `older_than`, never one of the
/// run in progress or after it, at most `max_rows`.
pub(super) async fn prune_events(
    store: &MysqlStore,
    thread_id: &ThreadId,
    older_than: Duration,
    max_rows: u32,
) -> Res<PruneOutcome> {
    let Some(mut tx) = Tx::thread(store, thread_id).await? else {
        // E1: an unknown thread removes nothing.
        return Ok(PruneOutcome {
            pruned_through: 0,
            removed: 0,
            more: false,
        });
    };
    let result = prune_in(&mut tx, older_than, max_rows).await;
    tx.finish(result).await
}

async fn prune_in(tx: &mut Tx, older_than: Duration, max_rows: u32) -> Res<PruneOutcome> {
    let cutoff = earlier(tx.now, older_than);
    let stop: Option<u64> = match tx.thread.running_run_id {
        Some(id) => sqlx::query_scalar("SELECT first_event_seq FROM st_runs WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx.conn)
            .await?
            .flatten(),
        None => None,
    };
    let pruned: u64 =
        sqlx::query_scalar("SELECT last_pruned_event_seq FROM st_threads WHERE id = ?")
            .bind(tx.thread.id)
            .fetch_one(&mut *tx.conn)
            .await?;
    let candidates: Vec<(u64, DateTime<Utc>)> = sqlx::query_as(
        "SELECT seq, created_at FROM st_events WHERE thread_id = ? AND seq > ? AND seq < ? \
         ORDER BY seq LIMIT ?",
    )
    .bind(tx.thread.id)
    .bind(pruned)
    .bind(stop.unwrap_or(u64::MAX))
    .bind(u64::from(max_rows) + 1)
    .fetch_all(&mut *tx.conn)
    .await?;
    let old: Vec<u64> = candidates
        .iter()
        .take_while(|(_, at)| *at < cutoff)
        .map(|(seq, _)| *seq)
        .collect();
    let removed = old
        .len()
        .min(usize::try_from(max_rows).unwrap_or(usize::MAX));
    let more = old.len() > removed;
    let mut pruned_through = pruned;
    if removed > 0 {
        pruned_through = old[removed - 1];
        sqlx::query("DELETE FROM st_events WHERE thread_id = ? AND seq > ? AND seq <= ?")
            .bind(tx.thread.id)
            .bind(pruned)
            .bind(pruned_through)
            .execute(&mut *tx.conn)
            .await?;
    }
    // The oldest event left, or NULL; the next event written sets it again.
    sqlx::query(
        "UPDATE st_threads SET last_pruned_event_seq = ?, oldest_event_at = (SELECT e.created_at \
         FROM st_events e WHERE e.thread_id = ? ORDER BY e.seq LIMIT 1) WHERE id = ?",
    )
    .bind(pruned_through)
    .bind(tx.thread.id)
    .bind(tx.thread.id)
    .execute(&mut *tx.conn)
    .await?;
    Ok(PruneOutcome {
        pruned_through,
        removed: u32::try_from(removed).unwrap_or(u32::MAX),
        more,
    })
}

/// V1 (`ix_observer_outbox_due`).
pub(super) async fn due_observers(store: &MysqlStore, limit: u32) -> Res<Vec<ObserverRow>> {
    let found: Vec<(String, String, String, u32)> = sqlx::query_as(
        "SELECT t.thread_key, r.run_key, o.observer, o.attempt FROM st_observer_outbox o \
         JOIN st_runs r ON r.id = o.run_id JOIN st_threads t ON t.id = r.thread_id \
         WHERE o.abandoned_at IS NULL AND o.next_attempt_at <= UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND \
         ORDER BY o.next_attempt_at LIMIT ?",
    )
    .bind(store.clock.micros())
    .bind(limit)
    .fetch_all(&store.pool)
    .await?;
    Ok(found
        .into_iter()
        .map(|(thread_id, run_id, observer, attempt)| ObserverRow {
            run: RunRef {
                thread_id: thread_id.into(),
                run_id: run_id.into(),
            },
            observer,
            attempt,
        })
        .collect())
}

/// The run's row id.
async fn run_row_id(store: &MysqlStore, run: &RunRef) -> Res<Option<u64>> {
    let Some(thread) = store.thread_row_id(&run.thread_id).await? else {
        return Ok(None);
    };
    let id: Option<u64> =
        sqlx::query_scalar("SELECT id FROM st_runs WHERE thread_id = ? AND run_key = ?")
            .bind(thread)
            .bind(run.run_id.as_str())
            .fetch_optional(&store.pool)
            .await?;
    Ok(id)
}

/// V3: one conditional statement, so of two processes one claims the row.
pub(super) async fn claim_observer(
    store: &MysqlStore,
    run: &RunRef,
    observer: &str,
    hold_for: Duration,
) -> Res<bool> {
    let Some(run_id) = run_row_id(store, run).await? else {
        return Ok(false);
    };
    let offset = store.clock.micros();
    let done = sqlx::query(
        "UPDATE st_observer_outbox SET next_attempt_at = UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND \
         WHERE run_id = ? AND observer = ? AND abandoned_at IS NULL \
           AND next_attempt_at <= UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND",
    )
    .bind(offset.saturating_add(micros(hold_for)))
    .bind(run_id)
    .bind(observer)
    .bind(offset)
    .execute(&store.pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

pub(super) async fn observer_delivered(
    store: &MysqlStore,
    run: &RunRef,
    observer: &str,
) -> Res<()> {
    if let Some(run_id) = run_row_id(store, run).await? {
        sqlx::query("DELETE FROM st_observer_outbox WHERE run_id = ? AND observer = ?")
            .bind(run_id)
            .bind(observer)
            .execute(&store.pool)
            .await?;
    }
    Ok(())
}

pub(super) async fn observer_failed(
    store: &MysqlStore,
    run: &RunRef,
    observer: &str,
    error: &str,
    retry_in: Option<Duration>,
) -> Res<()> {
    let Some(run_id) = run_row_id(store, run).await? else {
        return Ok(());
    };
    let offset = store.clock.micros();
    sqlx::query(
        "UPDATE st_observer_outbox SET attempt = attempt + 1, last_error = ?, \
         next_attempt_at = IF(?, UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND, next_attempt_at), \
         abandoned_at = IF(?, abandoned_at, UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND) \
         WHERE run_id = ? AND observer = ?",
    )
    .bind(error)
    .bind(retry_in.is_some())
    .bind(offset.saturating_add(retry_in.map_or(0, micros)))
    .bind(retry_in.is_some())
    .bind(offset)
    .bind(run_id)
    .bind(observer)
    .execute(&store.pool)
    .await?;
    Ok(())
}

pub(super) async fn undelivered_observers(store: &MysqlStore) -> Res<u64> {
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM st_observer_outbox WHERE abandoned_at IS NULL")
            .fetch_one(&store.pool)
            .await?;
    Ok(u64::try_from(count).unwrap_or_default())
}

/// The three conditions of an idle thread, in one read (V2 for the third).
pub(super) async fn thread_activity(
    store: &MysqlStore,
    thread_id: &ThreadId,
) -> Res<ThreadActivity> {
    let found: Option<(bool, bool, bool)> = sqlx::query_as(
        "SELECT t.running_run_id IS NOT NULL, \
           t.archived_at IS NULL AND t.deleted_at IS NULL AND t.running_run_id IS NULL \
           AND EXISTS (SELECT 1 FROM st_runs r WHERE r.thread_id = t.id AND r.status = 'queued' \
             AND NOT EXISTS (SELECT 1 FROM st_questions q WHERE q.thread_id = t.id \
                 AND q.status = 'pending' AND q.blocking = 1 AND q.agent_key = r.agent_key) \
             AND NOT EXISTS (SELECT 1 FROM st_runs o WHERE o.id = r.starts_after_run_id \
                 AND (o.status IN ('queued', 'running') OR EXISTS (SELECT 1 FROM st_questions p \
                      WHERE p.run_id = o.id AND p.status = 'pending' AND p.blocking = 1)))), \
           EXISTS (SELECT 1 FROM st_observer_outbox o JOIN st_runs r ON r.id = o.run_id \
             WHERE r.thread_id = t.id AND o.attempt = 0 AND o.abandoned_at IS NULL) \
         FROM st_threads t WHERE t.thread_key = ?",
    )
    .bind(thread_id.as_str())
    .fetch_optional(&store.pool)
    .await?;
    let (running, startable, observers_untried) = found.unwrap_or_default();
    Ok(ThreadActivity {
        running,
        startable,
        observers_untried,
    })
}

// ---- C4 ----

/// A run owed and not there.
enum Owed {
    /// C1 for this asking run.
    Carrier(u64),
    /// C3 for this asking run.
    Reader(u64),
}

/// C4: makes or picks the runs that carry on, one transaction each, at most `limit`.
pub(super) async fn queue_continuations(store: &MysqlStore, limit: u32) -> Result<Vec<RunRecord>> {
    let candidates = store
        .retry(|| Box::pin(candidate_threads(store, limit)))
        .await?;
    let mut made = Vec::new();
    for thread_id in candidates {
        while made.len() < usize::try_from(limit).unwrap_or(usize::MAX) {
            let run = store
                .retry(|| Box::pin(continue_one(store, &thread_id)))
                .await?;
            let Some(run) = run else {
                break;
            };
            made.push(run);
        }
    }
    Ok(made)
}

/// The threads where C4 owes a run now, at most `limit` (S-5): the sweep visits only those,
/// so one that makes nothing costs this one statement, however long the history.
///
/// - A stopped step: a call without a result whose latest blocking question left it owed
///   (approved or rejected after an answer; expired when the question gates the call; unknown
///   after a declined retry), whose asking run no run continues, whose agent waits for no
///   answer, and whose agent's queued run for the requester carries nothing on.
/// - An answer nobody read, of a question that did not wait, whose asking run is over, and
///   whose agent has had no run for the requester since the answer.
///
/// Each half starts from its index (`ix_tool_calls_status`, `ix_questions_unread`), and each
/// thread is joined to its row by id.
const OWED_THREADS: &str = "SELECT t.thread_key FROM ( \
   SELECT c.thread_id FROM st_tool_calls c \
   JOIN st_questions q ON q.thread_id = c.thread_id AND q.tool_call_key = c.tool_call_key \
     AND q.blocking = 1 \
   JOIN st_runs a ON a.id = q.run_id \
   WHERE c.status IN ('approved', 'rejected', 'expired', 'unknown') AND c.result_seq IS NULL \
     AND q.id = (SELECT MAX(l.id) FROM st_questions l WHERE l.thread_id = c.thread_id \
       AND l.tool_call_key = c.tool_call_key AND l.blocking = 1) \
     AND ((c.status IN ('approved', 'rejected') AND q.status = 'answered') \
       OR (c.status = 'expired' AND q.status = 'expired' AND q.gates_call = 1) \
       OR (c.status = 'unknown' AND q.kind = 'retry' AND q.status = 'answered' \
         AND JSON_CONTAINS_PATH(q.answer, 'one', '$.kind.reject'))) \
     AND NOT EXISTS (SELECT 1 FROM st_runs k WHERE k.continues_run_id = a.id) \
     AND NOT EXISTS (SELECT 1 FROM st_questions w WHERE w.thread_id = c.thread_id \
       AND w.status = 'pending' AND w.blocking = 1 AND w.agent_key = q.agent_key) \
     AND NOT EXISTS (SELECT 1 FROM st_runs u WHERE u.queued_thread_id = c.thread_id \
       AND u.agent_key = a.agent_key AND u.requested_by = a.requested_by \
       AND u.continues_run_id IS NOT NULL) \
   UNION \
   SELECT q.thread_id FROM st_questions q JOIN st_runs a ON a.id = q.run_id \
   WHERE q.blocking = 0 AND q.status = 'answered' AND q.read_by_run_id IS NULL \
     AND a.status <> 'running' \
     AND NOT EXISTS (SELECT 1 FROM st_runs o WHERE o.agent_key = a.agent_key \
       AND o.thread_id = q.thread_id AND o.requested_by = a.requested_by \
       AND (o.status IN ('queued', 'running') OR o.finished_at >= q.answered_at))) owed \
 JOIN st_threads t ON t.id = owed.thread_id \
 WHERE t.archived_at IS NULL AND t.deleted_at IS NULL ORDER BY t.id LIMIT ?";

async fn candidate_threads(store: &MysqlStore, limit: u32) -> Res<Vec<ThreadId>> {
    let found: Vec<String> = sqlx::query_scalar(OWED_THREADS)
        .bind(limit)
        .fetch_all(&store.pool)
        .await?;
    Ok(found.into_iter().map(Into::into).collect())
}

/// One owed run of the thread, made or picked in its own transaction; `None` when none is
/// owed.
async fn continue_one(store: &MysqlStore, thread_id: &ThreadId) -> Res<Option<RunRecord>> {
    let Some(mut tx) = Tx::thread(store, thread_id).await? else {
        return Ok(None);
    };
    let result = continue_in(&mut tx).await;
    tx.finish(result).await
}

async fn continue_in(tx: &mut Tx) -> Res<Option<RunRecord>> {
    if tx.thread.archived || tx.thread.deleted {
        return Ok(None);
    }
    let picked = match owed(tx).await? {
        Some(Owed::Carrier(asking)) => tx.pick_carrier(asking).await?,
        Some(Owed::Reader(asking)) => tx.pick_reader(asking, None).await?,
        None => None,
    };
    let Some(picked) = picked else {
        return Ok(None);
    };
    let Some(run) = tx.run(&picked).await? else {
        return Err(Error::store("the run that carries on went missing").into());
    };
    Ok(Some(run.run))
}

/// The first run the thread is owed (C4).
async fn owed(tx: &mut Tx) -> Res<Option<Owed>> {
    if let Some(asking) = owed_carrier(tx).await? {
        return Ok(Some(Owed::Carrier(asking)));
    }
    Ok(owed_reader(tx).await?.map(Owed::Reader))
}

/// The calls without a result whose step may be owed, each with its latest blocking question
/// (the one the stopped step waited on), in call order.
async fn stopped_calls(tx: &mut Tx) -> Res<Vec<(ToolCallStatus, QuestionRecord)>> {
    let calls: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.tool_call_key, c.status FROM st_tool_calls c WHERE c.thread_id = ? \
         AND c.status IN ('approved', 'rejected', 'expired', 'unknown') AND c.result_seq IS NULL \
         ORDER BY c.message_seq, c.ordinal",
    )
    .bind(tx.thread.id)
    .fetch_all(&mut *tx.conn)
    .await?;
    let mut found = Vec::new();
    for (call, status) in calls {
        let Some(status) = ToolCallStatus::parse(&status) else {
            continue;
        };
        if let Some((_, question)) = tx
            .questions_where("q.tool_call_key = ? AND q.blocking = 1", &[&call])
            .await?
            .pop()
        {
            found.push((status, question));
        }
    }
    Ok(found)
}

/// C4: whether a call without a result, with this latest blocking question, leaves its step
/// owed a run: approved or rejected after an answer, expired when the question gates the call
/// (storage.md 만료), or unknown after a declined retry.
fn step_owed(status: ToolCallStatus, question: &QuestionRecord) -> bool {
    match status {
        ToolCallStatus::Approved | ToolCallStatus::Rejected => {
            question.status == QuestionStatus::Answered
        }
        ToolCallStatus::Expired => {
            question.status == QuestionStatus::Expired && question.gates_call
        }
        // A retry that was declined: its stored answer is a `Reject`.
        ToolCallStatus::Unknown => {
            question.kind == QuestionKind::Retry
                && question.status == QuestionStatus::Answered
                && declined(question)
        }
        _ => false,
    }
}

/// Whether the run `asking` has a stopped step of its own that is owed (C1: a queued run that
/// only continues a run without one takes the asking run as its `continues`).
pub(super) async fn has_owed_step(tx: &mut Tx, asking: &stonetread_core::RunId) -> Res<bool> {
    Ok(stopped_calls(tx)
        .await?
        .iter()
        .any(|(status, question)| question.run_id == *asking && step_owed(*status, question)))
}

/// A stopped step whose question was answered (or expired, for one that gates its call),
/// whose agent has no pending blocking question, and that no run carries on: no run in any
/// status continues the asking run, and the agent's queued run for that requester carries
/// nothing on yet. Every way to owe a step makes or picks its carrier at once, and C1 points
/// the picked run at the step, so through the trait this finds nothing: it is the safety net
/// of storage.md "주기적으로 찾는 것".
async fn owed_carrier(tx: &mut Tx) -> Res<Option<u64>> {
    for (status, question) in stopped_calls(tx).await? {
        if !step_owed(status, &question) || tx.agent_waits(&question.agent).await? {
            continue;
        }
        let Some(asking) = tx.run(&question.run_id).await? else {
            continue;
        };
        // At most one carrier from the sweep: a carrier that was cancelled, failed or
        // finished without the results is not replaced.
        let carried: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM st_runs WHERE thread_id = ? AND continues_run_id = ?)",
        )
        .bind(tx.thread.id)
        .bind(asking.id)
        .fetch_one(&mut *tx.conn)
        .await?;
        let requester = super::rows::author_column(asking.run.requested_by.as_ref());
        let queued_carries = tx
            .queued_run_of(&asking.run.agent, &requester)
            .await?
            .is_some_and(|queued| queued.run.continues.is_some());
        if !carried && !queued_carries {
            return Ok(Some(asking.id));
        }
    }
    Ok(None)
}

/// An answer to a question that did not wait, that nobody read, whose asking run is over, and
/// whose agent has had no run for that requester since the answer was given: none queued or
/// running, and none that finished at or after `answered_at` (C3, C4).
async fn owed_reader(tx: &mut Tx) -> Res<Option<u64>> {
    let unread = tx
        .questions_where(
            "q.blocking = 0 AND q.status = 'answered' AND q.read_by_run_id IS NULL",
            &[],
        )
        .await?;
    for (_, question) in unread {
        let Some(asking) = tx.run(&question.run_id).await? else {
            continue;
        };
        if asking.run.status == RunStatus::Running {
            continue;
        }
        let requester = super::rows::author_column(asking.run.requested_by.as_ref());
        let has_reader: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM st_runs WHERE thread_id = ? AND agent_key = ? \
             AND requested_by = ? AND (status IN ('queued', 'running') OR finished_at >= ?))",
        )
        .bind(tx.thread.id)
        .bind(asking.run.agent.as_str())
        .bind(&requester)
        .bind(question.answered_at)
        .fetch_one(&mut *tx.conn)
        .await?;
        if !has_reader {
            return Ok(Some(asking.id));
        }
    }
    Ok(None)
}

/// Whether a question's stored answer is a `Reject` (C4's declined retry).
fn declined(question: &QuestionRecord) -> bool {
    question.answer.clone().is_some_and(|stored| {
        Answer::from_stored(question.question_id.clone(), stored)
            .is_ok_and(|answer| matches!(answer.kind, AnswerKind::Reject { .. }))
    })
}
