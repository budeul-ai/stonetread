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
    observers: &[String],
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
    let result = cancel_in(&mut tx, &target, client_tool_timeout, plan, observers).await;
    tx.finish(result).await
}

async fn cancel_in(
    tx: &mut Tx,
    target: &CancelTarget,
    client_tool_timeout: Duration,
    plan: EventPlan<'_>,
    observers: &[String],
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
            // The first run names the team instance's journal. A delayed stop
            // for it must never reach a later assignment in that journal.
            // Check the full request under the scope lock: stoppable_runs omits it.
            if let CancelTarget::Run(root) = target
                && let Some(found) = tx.run(&root.run_id).await?
                && found.run.request.team.is_some()
            {
                for stopped in stopped_with(tx, found).await? {
                    tx.cancel_run(&stopped, &mut outcome, &mut news).await?;
                }
            } else {
                for run in tx.stoppable_runs().await? {
                    tx.cancel_run(&run, &mut outcome, &mut news).await?;
                }
            }
        }
    }
    if !observers.is_empty() {
        for id in crate::rules::stopped_runs(&outcome, &news) {
            if let Some(row) = tx.run(id).await?
                && matches!(
                    row.run.status,
                    RunStatus::Interrupted | RunStatus::Cancelled | RunStatus::Succeeded
                )
            {
                super::writes::outbox_rows(tx, row.id, observers, Duration::ZERO).await?;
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
    // A parent handle follows only the first carrier of each delegated step (X1).
    // Read the links without loading all the runs' snapshots in a long conversation.
    if runs
        .iter()
        .any(|row| row.run.continues.as_ref() == Some(&runs[0].run.run_id))
    {
        let links = sqlx::query_as::<_, (u64, u64)>(
            "SELECT r.continues_run_id, MIN(r.id) FROM st_runs r \
             WHERE r.scope_id = ? AND r.continues_run_id IS NOT NULL \
             AND EXISTS (SELECT 1 FROM st_questions q WHERE q.run_id = r.continues_run_id \
                         AND q.kind = 'subagent') GROUP BY r.continues_run_id",
        )
        .bind(tx.scope.id)
        .fetch_all(&mut *tx.conn)
        .await?;
        for id in stonetread_core::store::delegation_chain(&runs[0].id, links) {
            if !runs.iter().any(|row| row.id == id)
                && let Some(continuation) = tx.run_by_id(id).await?
            {
                runs.push(continuation);
            }
        }
    }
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

pub(super) async fn withdraw_approval(
    store: &MysqlStore,
    target: &stonetread_core::RunRef,
    expected: &stonetread_core::PendingQuestion,
    client_tool_timeout: Duration,
    plan: EventPlan<'_>,
) -> Res<(bool, Option<stonetread_core::RunRecord>)> {
    let Some(mut tx) = Tx::linked_scope(store, &target.scope).await? else {
        return Ok((false, None));
    };
    let result = Box::pin(withdraw_in(
        &mut tx,
        target,
        expected,
        client_tool_timeout,
        plan,
    ))
    .await;
    tx.finish(result).await
}

async fn withdraw_in(
    tx: &mut Tx,
    target: &stonetread_core::RunRef,
    expected: &stonetread_core::PendingQuestion,
    client_tool_timeout: Duration,
    plan: EventPlan<'_>,
) -> Res<(bool, Option<stonetread_core::RunRecord>)> {
    if tx.scope.archived || tx.scope.deleted {
        return Ok((false, None));
    }
    let Some((row, q)) = tx.question(expected.id.as_str()).await? else {
        return Ok((false, None));
    };
    let Some(id) = &q.tool_call_id else {
        return Ok((false, None));
    };
    let Some(run) = tx.run(&target.run_id).await? else {
        return Ok((false, None));
    };
    let Some(call) = tx.tool_call(id).await? else {
        return Ok((false, None));
    };
    if let crate::rules::Withdrawal::Unchanged(won) =
        crate::rules::withdrawal(target, expected, &run.run, &q, &call, tx.now)
    {
        return Ok((won, None));
    }
    if !super::input::still_waiting(tx, &run.run, crate::checks::WaitCheck::Commit).await? {
        return Ok((false, None));
    }
    let interrupts_before = tx.interrupt_count().await?;
    let closed =
        sqlx::query("UPDATE st_questions SET status='cancelled' WHERE id=? AND status='pending'")
            .bind(row)
            .execute(&mut *tx.conn)
            .await?;
    let denied = sqlx::query(
        "UPDATE st_tool_calls SET status='denied', finished_at=? \
        WHERE scope_id=? AND tool_call_key=? AND status='awaiting_approval' AND started_at IS NULL",
    )
    .bind(time::OffsetDateTime::from(tx.now))
    .bind(tx.scope.id)
    .bind(id.as_str())
    .execute(&mut *tx.conn)
    .await?;
    let missing = || Error::store("withdrawal lost its original wait");
    if closed.rows_affected() != 1 || denied.rows_affected() != 1 {
        return Err(missing().into());
    }
    let next = tx.pick_carrier(run.id).await?.ok_or_else(missing)?;
    tx.restart_client_tool_clock(interrupts_before, client_tool_timeout)
        .await?;
    tx.tell(
        plan,
        vec![ThreadNews::Closed {
            question: q.to_pending(),
            status: QuestionStatus::Cancelled,
        }],
    )
    .await?;
    Ok((true, Some(tx.run(&next).await?.ok_or_else(missing)?.run)))
}

pub(super) async fn expire_question(
    store: &MysqlStore,
    scope: &ExecutionScope,
    question_id: &QuestionId,
    client_tool_timeout: Duration,
    plan: EventPlan<'_>,
) -> Res<Option<ExpiredQuestion>> {
    let Some(mut tx) = Tx::linked_scope(store, scope).await? else {
        return Err(Error::thread_not_found(scope).into());
    };
    let result = Box::pin(expire_in(&mut tx, question_id, client_tool_timeout, plan)).await;
    tx.finish(result).await
}

async fn expire_in(
    tx: &mut Tx,
    question_id: &QuestionId,
    client_tool_timeout: Duration,
    plan: EventPlan<'_>,
) -> Res<Option<ExpiredQuestion>> {
    if tx.scope.parent_id.is_some()
        && let Some((_, question)) = tx.question(question_id.as_str()).await?
        && question.status == QuestionStatus::Pending
        && question.expires_at.is_some_and(|at| at <= tx.now)
        && let Some(run) = tx.run(&question.run_id).await?
        && (tx.scope.archived
            || tx.scope.deleted
            || !super::input::still_waiting(tx, &run.run, crate::checks::WaitCheck::Expire).await?)
    {
        let target = CancelTarget::Run(run.run.run_ref());
        Box::pin(cancel_in(tx, &target, client_tool_timeout, plan, &[])).await?;
        return Ok(None);
    }
    let interrupts_before = tx.interrupt_count().await?;
    let Some(expired) = expire_due(tx, question_id).await? else {
        return Ok(None);
    };
    tx.restart_client_tool_clock(interrupts_before, client_tool_timeout)
        .await?;
    tx.tell(
        plan,
        vec![ThreadNews::Closed {
            question: expired.question.clone(),
            status: QuestionStatus::Expired,
        }],
    )
    .await?;
    Ok(Some(expired))
}

/// X2: a result arriving after the deadline and the expiry sweep use the same transition.
/// The caller combines its news with the other changes in this transaction.
pub(super) async fn expire_due(
    tx: &mut Tx,
    question_id: &QuestionId,
) -> Res<Option<ExpiredQuestion>> {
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
        let waits_on = match question.kind {
            QuestionKind::ClientTool => "awaiting_client",
            QuestionKind::Subagent => "awaiting_subagent",
            _ => "awaiting_approval",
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
    // storage.md 만료: a run is queued only when answering would have let a call run, or
    // when the asking run's last sub-agent stops being waited for (A11).
    let mut continued = None;
    if let Some(asking) = tx.run(&question.run_id).await? {
        let last_subagent = question.kind == QuestionKind::Subagent
            && crate::rules::can_reserve_for_result(&asking.run)
            && !tx.subagents_wait(asking.id).await?;
        if (question.gates_call || last_subagent)
            && let Some(picked) = tx.pick_carrier(asking.id).await?
        {
            continued = tx.run(&picked).await?.map(|run| run.run);
        }
    }
    if question.blocking
        && continued.is_none()
        && let Some(row) = tx.run(&question.run_id).await?
        && let Some(id) = &row.run.request.dispatch_id
    {
        let change = match tx.step_waits(&row.run.agent).await? {
            crate::dispatch::Waits::Nothing => tx
                .runs_where("r.queued_dispatch = ?", &[id.as_str()])
                .await?
                .pop()
                .map_or(crate::dispatch::Change::Expire, |r| {
                    crate::dispatch::Change::Continue {
                        next: r.run.run_id,
                        waits: crate::dispatch::Waits::Nothing,
                    }
                }),
            // Others are still waited for: the plan reports what is left (only sub-agents:
            // it works; a person or the client: it waits for input).
            waits => crate::dispatch::Change::Waiting(waits),
        };
        super::dispatch::change(tx, id, &question.run_id, change).await?;
    }
    Ok(Some(ExpiredQuestion {
        question: asked,
        continued,
    }))
}

/// Cancel approval waits and their reservations in the same transaction
/// as the conversation. Private question events stay in each child journal.
async fn close_approvals(tx: &mut Tx, plan: EventPlan<'_>) -> Res<()> {
    for child in tx.lock_approval_children().await? {
        let owner = std::mem::replace(&mut tx.scope, child);
        let mut stopped = CancelOutcome::default();
        let mut events = Vec::new();
        for run in tx.stoppable_runs().await? {
            tx.cancel_run(&run, &mut stopped, &mut events).await?;
        }
        tx.tell(plan, events).await?;
        tx.scope = owner;
    }
    Ok(())
}

pub(super) async fn archive_thread(
    store: &MysqlStore,
    scope: &ExecutionScope,
    plan: EventPlan<'_>,
) -> Res<CancelOutcome> {
    if scope.standalone_root().is_some() {
        return Err(Error::thread_not_found(scope).into());
    }
    let mut tx = known(store, scope).await?;
    let result = archive_in(&mut tx, plan).await;
    tx.finish(result).await
}

async fn archive_in(tx: &mut Tx, plan: EventPlan<'_>) -> Res<CancelOutcome> {
    sqlx::query(
        "UPDATE st_execution_scopes SET archived_at = COALESCE(archived_at, ?) WHERE id = ?",
    )
    .bind(time::OffsetDateTime::from(tx.now))
    .bind(tx.scope.id)
    .execute(&mut *tx.conn)
    .await?;
    // K6: the parked `delegate_task` calls close with the thread.
    let mut outcome = CancelOutcome::default();
    let mut news = Vec::new();
    let parked = tx
        .questions_where("q.status = 'pending' AND q.kind = 'subagent'", &[])
        .await?;
    let mut asking: Vec<stonetread_core::RunId> = Vec::new();
    for (id, question) in parked {
        if !asking.contains(&question.run_id) {
            asking.push(question.run_id.clone());
        }
        sqlx::query("UPDATE st_questions SET status = 'cancelled' WHERE id = ?")
            .bind(id)
            .execute(&mut *tx.conn)
            .await?;
        if let Some(call) = &question.tool_call_id {
            let done = sqlx::query(
                "UPDATE st_tool_calls SET status = 'cancelled', finished_at = ? \
                 WHERE scope_id = ? AND tool_call_key = ? AND status = 'awaiting_subagent'",
            )
            .bind(time::OffsetDateTime::from(tx.now))
            .bind(tx.scope.id)
            .bind(call.as_str())
            .execute(&mut *tx.conn)
            .await?;
            if done.rows_affected() > 0 {
                outcome.cancelled_calls.push(call.clone());
            }
        }
        outcome.closed_questions.push(question.question_id.clone());
        news.push(ThreadNews::Closed {
            question: question.to_pending(),
            status: QuestionStatus::Cancelled,
        });
    }
    // K6: nothing will carry such a step on, so its plan ends, with the run queued for it.
    for run_id in asking {
        if let Some(row) = tx.run(&run_id).await?
            && let Some(id) = &row.run.request.dispatch_id
        {
            for cancelled in super::dispatch::cancel(tx, id, &run_id).await? {
                outcome.cancelled.push(stonetread_core::RunRef::new(
                    tx.scope.key.clone(),
                    cancelled,
                ));
            }
        }
    }
    // A non-dispatch carrier can already be queued by a partial answer (or the
    // last result). Archiving makes it permanently unstartable, so release its waiters.
    let carriers = tx
        .runs_where(
            "r.status = 'queued' AND r.dispatch_key IS NULL AND EXISTS (SELECT 1 \
         FROM st_questions q WHERE q.run_id = r.continues_run_id AND q.kind = 'subagent')",
            &[],
        )
        .await?;
    for carrier in carriers {
        tx.cancel_run(&carrier, &mut outcome, &mut news).await?;
    }
    tx.tell(plan, news).await?;
    close_approvals(tx, plan).await?;
    Ok(outcome)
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
    close_approvals(tx, plan).await?;
    Ok(outcome)
}

/// D1, G6: removes up to `max_rows` rows of a deleted thread's contents, in the order the
/// statement gives; true while some are left. The thread row stays.
/// D1's deletes keyed by the thread, each by an index that starts with `scope` (or the
/// primary key), in the order D1 removes them; the first two come before the rows of runs.
pub(super) const PURGE_BY_THREAD: [&str; 10] = [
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
    // The scope tombstone survives purge, so its team rows do not cascade.
    "DELETE FROM st_agent_teams WHERE scope_id = ? ORDER BY root_key LIMIT ?",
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
    let result = purge_tree(&mut tx, max_rows).await;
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
    let result = async {
        if !tx.scope.deleted {
            // D2: an operation is settled with its sub-agents.
            let own = tx.scope.id;
            let mut busy = super::retention::held(&mut tx, own, cutoff).await?;
            for child in tx.lock_children().await? {
                if busy {
                    break;
                }
                busy = super::retention::held(&mut tx, child.id, cutoff).await?;
            }
            if busy {
                return Ok(false);
            }
            sqlx::query("UPDATE st_execution_scopes SET deleted_at=?, state=NULL WHERE id=?")
                .bind(time::OffsetDateTime::from(tx.now))
                .bind(tx.scope.id)
                .execute(&mut *tx.conn)
                .await?;
            tx.scope.deleted = true;
        }
        purge_tree(&mut tx, max_rows).await
    }
    .await;
    tx.finish(result).await
}

/// D2: the sub-agents' scopes first, each closed as a purged standalone operation (its runs
/// stopped as X1 stops them) and emptied, its link dropped once it is empty; then, when none is
/// left, the scope's own rows. One budget for all of it; true while some are left.
async fn purge_tree(tx: &mut Tx, max_rows: u32) -> Res<bool> {
    if !tx.scope.deleted {
        return Err(Error::invalid_argument(format!(
            "thread `{}` is not deleted: its contents are not purged",
            tx.scope.key
        ))
        .into());
    }
    let mut budget = u64::from(max_rows);
    let mut children_left = false;
    for child in tx.lock_children().await? {
        let parent = std::mem::replace(&mut tx.scope, child);
        let purged = purge_child(tx, &mut budget).await;
        let child = std::mem::replace(&mut tx.scope, parent);
        if purged? {
            children_left = true;
        } else {
            sqlx::query("UPDATE st_execution_scopes SET parent_scope_id = NULL WHERE id = ?")
                .bind(child.id)
                .execute(&mut *tx.conn)
                .await?;
        }
    }
    if children_left {
        return Ok(true);
    }
    purge_in(tx, &mut budget).await
}

/// One sub-agent's scope, which the transaction holds as its scope: closed once, then purged
/// within the budget.
async fn purge_child(tx: &mut Tx, budget: &mut u64) -> Res<bool> {
    if !tx.scope.deleted {
        sqlx::query("UPDATE st_execution_scopes SET deleted_at = ?, state = NULL WHERE id = ?")
            .bind(time::OffsetDateTime::from(tx.now))
            .bind(tx.scope.id)
            .execute(&mut *tx.conn)
            .await?;
        tx.scope.deleted = true;
        let mut outcome = CancelOutcome::default();
        let mut news = Vec::new();
        for run in tx.stoppable_runs().await? {
            tx.cancel_run(&run, &mut outcome, &mut news).await?;
        }
    }
    purge_in(tx, budget).await
}

async fn purge_in(tx: &mut Tx, budget: &mut u64) -> Res<bool> {
    let id = tx.scope.id;
    // Children first, so no row goes by a cascade without being counted. A grant for every
    // thread that named a question of this thread loses it by `fk_grants_question`.
    for statement in &PURGE_BY_THREAD[..2] {
        purge_some(tx, statement, id, budget).await?;
    }
    // The rows a run owns, run by run, by the index that starts with its id: a statement on
    // `run_id IN (SELECT ..)` would scan, and lock, every thread's rows (B-2).
    let runs: Vec<u64> = sqlx::query_scalar(RUNS_OF_THREAD)
        .bind(id)
        .bind(*budget)
        .fetch_all(&mut *tx.conn)
        .await?;
    for run in runs {
        for statement in PURGE_BY_RUN {
            purge_some(tx, statement, run, budget).await?;
        }
    }
    for statement in &PURGE_BY_THREAD[2..] {
        purge_some(tx, statement, id, budget).await?;
    }
    // The scope outlives the rows. Rebuild both event markers from the
    // first retained event and clear the running pointer with its run.
    sqlx::query(
        "UPDATE st_execution_scopes s SET
           running_run_id = (SELECT r.id FROM st_runs r WHERE r.id = s.running_run_id),
           last_pruned_event_seq = COALESCE(
             (SELECT e.seq - 1 FROM st_events e WHERE e.scope_id = s.id ORDER BY e.seq LIMIT 1),
             s.last_event_seq),
           oldest_event_at = (SELECT e.created_at FROM st_events e
                              WHERE e.scope_id = s.id ORDER BY e.seq LIMIT 1)
         WHERE s.id = ?",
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
         OR EXISTS (SELECT 1 FROM st_grants WHERE scope_id = ?) \
         OR EXISTS (SELECT 1 FROM st_agent_teams WHERE scope_id = ?)",
    )
    .bind(id)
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
