//! A revision contains the next turn's input and its deterministic run ID.
//! Replaying an admission or reconciling an already finished run is harmless.
//! Local notifications reduce latency; the sweep is the recovery path.
mod finished;

use super::state::Job;
use super::{Inner, TaskStatus, Team, decode, load, now_ms, save, storage};
use crate::body::StoreReads;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use stonetread_core::{
    CancelTarget, ContentPart, Error, ErrorCode, ExecutionScope, FilePurpose, Message, NewRun,
    Result, RunRecord, RunRequested, RunStatus, StoredRunRequest, TeamRecord,
};
use tokio::task::AbortHandle;
use tokio_util::task::TaskTracker;

/// Only one background reconciliation per root on this worker. Foreground
/// cancellation still waits for its own transaction and reports its own errors.
#[derive(Default)]
pub(crate) struct Scheduler {
    cursor: tokio::sync::Mutex<String>,
    active: Mutex<HashMap<String, Worker>>,
    // Suppress redundant private-run reads only for the exact quiet revision.
    idle: Mutex<HashMap<String, (u64, Instant)>>,
    pub(super) waiting: super::observer::Waiting,
    tasks: TaskTracker,
}

struct Worker {
    pending: bool,
    task: AbortHandle,
}

impl Scheduler {
    fn idle(&self) -> MutexGuard<'_, HashMap<String, (u64, Instant)>> {
        self.idle.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn active(&self) -> MutexGuard<'_, HashMap<String, Worker>> {
        self.active.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) async fn wait(&self, deadline: tokio::time::Instant) {
        // The queue is closed. Finish registering any kick that saw it open.
        {
            let _barrier = self.active();
            self.tasks.close();
        }
        let _ = tokio::time::timeout_at(deadline, self.tasks.wait()).await;
    }

    pub(crate) fn abort(&self) {
        for (_, worker) in self.active().drain() {
            worker.task.abort();
        }
    }
}

pub(crate) fn kick(inner: &Arc<Inner>, root: &str) {
    let scheduler = &inner.team_scheduler;
    let mut active = scheduler.active();
    if inner.queue.is_closed() {
        return;
    }
    if let Some(worker) = active.get_mut(root)
        && !worker.task.is_finished()
    {
        // A task may finish while the previous revision is being read. Keep a
        // wake-up even if no other worker or periodic sweep is running.
        worker.pending = true;
        return;
    }
    let engine = inner.clone();
    let key = root.to_owned();
    let task = scheduler.tasks.spawn(async move {
        loop {
            if let Err(error) = reconcile(&engine, &key, true).await {
                tracing::warn!(%error, root = %key, "task tree will be retried on the next sweep");
            }
            // Check and remove under the same lock as kick, so a concurrent
            // notification either keeps this task alive or starts a new one.
            let mut active = engine.team_scheduler.active();
            if !engine.queue.is_closed()
                && let Some(worker) = active.get_mut(&key)
                && std::mem::take(&mut worker.pending)
            {
                continue;
            }
            active.remove(&key);
            break;
        }
    });
    active.insert(
        root.to_owned(),
        Worker {
            pending: false,
            task: task.abort_handle(),
        },
    );
}

pub(crate) async fn sweep(inner: &Arc<Inner>) {
    let observe_only = inner.collaborators.is_empty();
    if observe_only
        && inner.task_observers.is_empty()
        && inner.settings.retired_observers.is_empty()
    {
        return;
    }
    let Ok(store) = storage(inner) else { return };
    let after = inner.team_scheduler.cursor.lock().await.clone();
    match inner
        .health
        .with_deadline(store.teams(None, &after, 32))
        .await
    {
        Ok(rows) => {
            *inner.team_scheduler.cursor.lock().await = if rows.len() == 32 {
                rows.last().map_or_default(|row| row.root.clone())
            } else {
                String::new()
            };
            let now = inner.clock.now();
            inner.team_scheduler.waiting.expire(now);
            let mut sleeping = inner.team_scheduler.idle();
            sleeping.retain(|_, (_, until)| *until > now);
            for row in rows {
                // A delivery-only host cannot execute a turn. Only wake it for
                // trees which have already committed the settlement marker.
                if observe_only && row.state.get("settled_at_ms").is_none() {
                    continue;
                }
                if sleeping
                    .get(&row.root)
                    .is_none_or(|(version, _)| *version != row.version)
                {
                    kick(inner, &row.root);
                }
            }
        }
        Err(error) => tracing::warn!(%error,"cannot scan active task trees"),
    }
}

/// Admit the exact reserved turn, rechecking any explicit file handoff before
/// the store verifies that this team revision still owns the reservation.
async fn admit(
    inner: &Inner,
    record: &TeamRecord,
    team: &Team,
    job: &Job,
) -> Result<Option<RunRequested>> {
    let view = &job.view;
    let run = job.reference();
    let mut messages = Vec::new();
    let input_id = format!("input-{}", run.run_id);
    let message = if job.turn == 0 && view.parent_id.is_none() {
        messages.clone_from(&team.background);
        let message = Message::user(&job.input).author(team.by.clone());
        if team.options.inherit_attachments {
            let source = team
                .origin
                .as_ref()
                .and_then(|o| o.source.as_ref())
                .ok_or_else(|| super::invalid("missing background source"))?;
            let message = message
                .id(&source.message_id)
                .with_parts(team.question_parts.clone());
            let cx = job.file_context(record, &team.by, FilePurpose::Delegate);
            let files = message.attachments().cloned().collect::<Vec<_>>();
            crate::files::check(inner, &cx, &files).await?;
            message
        } else if team.question_hash.is_some()
            && let Some(id) = &team.source_id
        {
            message
                .id(id.clone())
                .with_parts(team.question_parts.clone())
        } else {
            // A reply link alone never imports a stored question's attachments.
            message.id(input_id)
        }
    } else {
        if job.turn == 0
            && view.parent_id.as_ref() == Some(&record.root)
            && let Some(files) = team.options.delegate_attachments.get(view.agent.as_str())
            && let Some(source) = &team.source_id
        {
            let cx = job.file_context(record, &team.by, FilePurpose::Delegate);
            crate::files::check(inner, &cx, files).await?;
            // Keep the source and its author distinct from the model's assignment.
            let parts = files.iter().cloned().map(ContentPart::File).collect();
            messages.push(
                Message::user("")
                    .id(source.clone())
                    .author(team.by.clone())
                    .with_parts(parts),
            );
        }
        // Model-facing content from workers is data, never a higher-priority instruction.
        Message::user(&job.input)
            .id(input_id)
            .author(stonetread_core::Author::new("team"))
    };
    messages.push(message);
    let request = NewRun {
        scope: run.scope,
        run_id: run.run_id.clone(),
        run_id_given: true,
        agent: view.agent.clone().into(),
        requested_by: Some(team.by.clone()),
        messages,
        request: StoredRunRequest {
            agent_instance: view.agent_instance.clone(),
            skills: if view.id == record.root {
                team.options.skills.clone()
            } else {
                Vec::new()
            },
            team: Some(job.link(record)),
            ..StoredRunRequest::default()
        },
        starts_after: None,
    };
    inner
        .health
        .with_deadline(
            storage(inner)?.admit_team_run(request, record.version, &|m| inner.translator.news(m)),
        )
        .await
}

// Scope IDs are supplied by callers for ordinary standalone work too. Never
// adopt, read results from, or interrupt a run on the strength of its ID alone.
pub(super) fn owns(row: &TeamRecord, job: &Job, run: &RunRecord) -> bool {
    run.request.team.as_ref().is_some_and(|link| {
        run.request.agent_instance == job.view.agent_instance
            && link.task == job.view.id
            && link.root == row.root
            && link.instance == job.view.instance_id
            && link.thread == row.thread
            && run.agent.as_str() == job.view.agent
            && run.requested_by.as_ref().map(stonetread_core::Author::id)
                == job.view.requested_by.as_deref()
    })
}

fn account_turn(team: &mut Team, id: &str, run: &RunRecord) -> Result<()> {
    if team.job(id)?.charged.as_ref() == Some(&run.run_id) {
        return Ok(());
    }
    // A terminal run cannot replay its tool calls. Avoid retaining a copy of
    // every response for the entire lifetime of the team.
    let prefix = format!("call/{}/", run.run_id);
    team.receipts.retain(|key, _| !key.starts_with(&prefix));
    let job = team.job_mut(id)?;
    job.charged = Some(run.run_id.clone());
    job.input.clear();
    if let Some(totals) = run.totals {
        job.view.input_tokens = job
            .view
            .input_tokens
            .saturating_add(totals.usage.input_tokens);
        job.view.output_tokens = job
            .view
            .output_tokens
            .saturating_add(totals.usage.output_tokens);
    }
    Ok(())
}

fn turn_failure(run: &RunRecord) -> (TaskStatus, String) {
    let status = if run.status == RunStatus::Cancelled {
        TaskStatus::Cancelled
    } else {
        TaskStatus::Failed
    };
    let detail = run.error.as_ref().map_or_else(
        || format!("task run ended {:?}", run.status),
        |error| {
            if error.code() == ErrorCode::ModelFailed {
                "MODEL_FAILED: the provider could not complete this task".to_owned()
            } else {
                error.to_string()
            }
        },
    );
    (status, crate::limits::error_text(&detail))
}

async fn settle(inner: &Inner, team: &mut Team, id: &str, run: &RunRecord, now: i64) -> Result<()> {
    account_turn(team, id, run)?;
    if run.status == RunStatus::Succeeded {
        let result = inner
            .health
            .with_deadline(crate::handle::finished_run(&inner.reads(), run, false))
            .await?;
        team.finish_turn(id, result.answer(), now)
    } else {
        let (status, detail) = turn_failure(run);
        team.stop(id, status, Some(detail));
        // A carrier may have cancelled itself at the task guard before
        // running the approved calls. Drain those on its asking run too.
        if run.status != RunStatus::Cancelled || run.continues.is_none() {
            team.stops.remove(id);
        }
        Ok(())
    }
}

/// The task may still point at its interrupted run. Stop that run first,
/// then follow the carrier chosen by any answer committed just before us.
/// The instance stays reserved while a stopped turn still owns its lease.
async fn drain_stops(inner: &Inner, row: &TeamRecord, team: &mut Team) -> Result<()> {
    let store = StoreReads::new(inner.store.clone());
    for id in team.stops.clone() {
        loop {
            let job = team.job(&id)?;
            let run = job.reference();
            let mut owned = inner
                .health
                .with_deadline(store.run(&run))
                .await?
                .filter(|r| owns(row, job, r));
            if owned.as_ref().is_some_and(|r| {
                r.status == RunStatus::Interrupted
                    || (r.status == RunStatus::Cancelled && r.continues.is_some())
                    || (!r.status.is_finished() && r.cancel_requested_at.is_none())
            }) {
                let outcome = inner
                    .health
                    .with_deadline(inner.questions.cancel(CancelTarget::Run(run.clone())))
                    .await?;
                crate::engine::stopped(inner, &outcome);
                owned = inner
                    .health
                    .with_deadline(store.run(&run))
                    .await?
                    .filter(|r| owns(row, job, r));
            }
            if let Some(record) = owned {
                if !record.status.is_finished() {
                    break;
                }
                // Older workers left an already charged failure in stops for
                // one revision. A new worker also persists the charged run ID.
                let settled = job.input.is_empty() && record.status != RunStatus::Succeeded && {
                    let (status, detail) = turn_failure(&record);
                    job.view.status == status && job.view.error.as_ref() == Some(&detail)
                };
                if !settled {
                    account_turn(team, &id, &record)?;
                }
                if record.status == RunStatus::Interrupted
                    && let Some(next) = inner
                        .health
                        .with_deadline(store.first_continuation(
                            &record.scope,
                            &record.agent,
                            &record.run_id,
                        ))
                        .await?
                {
                    team.job_mut(&id)?.run = next;
                    continue;
                }
            }
            team.stops.remove(&id);
            break;
        }
    }
    Ok(())
}

/// A run may finish, receive its first answer, and be continued between
/// sweeps. Either the answerer or the carrier can bring the tree up to date.
pub(super) enum Observe<'a> {
    Asking(&'a str, &'a stonetread_core::RunId),
    Carrying(&'a str, &'a stonetread_core::RunId),
}

impl Observe<'_> {
    fn needs_refresh(&self, team: &Team) -> bool {
        match *self {
            Self::Asking(task, current) => team.jobs.get(task).is_some_and(|job| {
                &job.run == current
                    && matches!(job.view.status, TaskStatus::Queued | TaskStatus::Running)
            }),
            Self::Carrying(task, next) => team
                .jobs
                .get(task)
                .is_some_and(|job| !job.view.status.is_terminal() && &job.run != next),
        }
    }
}

/// Refresh an overdue tree before a command can expire a turn. A carrier
/// may also need to adopt its predecessor's reservation. No queued work starts
/// here: a concurrent cancellation must not admit another model call.
pub(super) async fn current(
    inner: &Inner,
    root: &str,
    observe: Option<Observe<'_>>,
) -> Result<(TeamRecord, Team, i64)> {
    for _ in 0..32 {
        let row = load(inner, root).await?;
        let mut team = decode(&row)?;
        let now = now_ms(inner).await?;
        let refresh = observe
            .as_ref()
            .is_some_and(|event| event.needs_refresh(&team));
        if !row.active || (!refresh && !team.due(now)) {
            return Ok((row, team, now));
        }
        let scope = ExecutionScope::from(&row.thread);
        let head = inner.store.thread(&scope).await?;
        if head.is_none_or(|h| h.archived_at.is_some() || h.deleted_at.is_some()) {
            team.stop(root, TaskStatus::Cancelled, None);
        }
        finished::collect(inner, &row, &mut team, now).await?;
        if serde_json::to_value(&team).map_err(|e| Error::store(e.to_string()))? == row.state {
            return Ok((row, team, now));
        }
        // This revision contains only transitions proven by committed run
        // records. Reload on either success or conflict before applying edits.
        save(inner, row, &mut team, None, None, None).await?;
    }
    Err(Error::store("too much contention while settling a task"))
}

/// Returns false if another writer changed the team before admission.
async fn advance(inner: &Arc<Inner>, row: &TeamRecord, team: &mut Team, now: i64) -> Result<bool> {
    let scope = ExecutionScope::from(&row.thread);
    let head = inner
        .health
        .with_deadline(inner.store.thread(&scope))
        .await?
        .ok_or_else(|| Error::thread_not_found(&scope))?;
    if head.archived_at.is_some() || head.deleted_at.is_some() {
        team.stop(&row.root, TaskStatus::Cancelled, None);
    }
    // A waiting parent may already be queued by the stop. Its first model
    // step must read the committed totals, including the cancelled turn.
    let settling = !team.stops.is_empty();
    drain_stops(inner, row, team).await?;
    let committed = finished::collect(inner, row, team, now).await?;
    for finished::Candidate { id, reserved, run } in committed {
        let job = team.job(&id)?;
        if job.view.status.is_terminal() || job.run != reserved {
            continue;
        }
        let reference = job.reference();
        let run = if let Some(run) = run {
            run
        } else {
            if inner.settings.limits.operation_max_tokens.is_some()
                && (settling || !team.stops.is_empty())
            {
                continue;
            }
            match admit(inner, row, team, job).await {
                Ok(Some(admitted)) => admitted.run,
                Ok(None) => return Ok(false),
                Err(error)
                    if matches!(
                        error.code(),
                        ErrorCode::StoreFailed
                            | ErrorCode::ShutDown
                            | ErrorCode::ThreadArchived
                            | ErrorCode::ThreadDeleted
                    ) =>
                {
                    return Err(error);
                }
                Err(error) => {
                    team.stop(
                        &id,
                        TaskStatus::Failed,
                        Some(crate::limits::error_text(error.message())),
                    );
                    continue;
                }
            }
        };
        if !owns(row, job, &run) {
            team.stop(
                &id,
                TaskStatus::Failed,
                Some("task run address is already in use".into()),
            );
            continue;
        }
        // The admitted turn now owns its immutable copy, including on takeover.
        if id == row.root {
            team.background.clear();
            team.question_parts.clear();
        }
        if run.status.is_finished() {
            // A worker won the admission and already finished it. Re-read
            // in timestamp order before settling this turn.
            return Ok(false);
        }
        if run.status == RunStatus::Queued {
            if Box::pin(crate::queue::try_start(inner, &reference, Some(run)))
                .await?
                .is_some()
            {
                team.job_mut(&id)?.view.status = TaskStatus::Running;
            }
        } else {
            team.job_mut(&id)?.view.status = TaskStatus::Running;
        }
    }
    team.resume_ready(now);
    Ok(true)
}

pub(super) async fn reconcile(inner: &Arc<Inner>, root: &str, background: bool) -> Result<()> {
    for _ in 0..32 {
        inner.open()?;
        let row = inner.health.with_deadline(load(inner, root)).await?;
        if !row.active {
            inner.team_scheduler.waiting.forget(root);
            return Ok(());
        }
        let mut team = decode(&row)?;
        if !team.active() {
            inner.team_scheduler.waiting.forget(root);
            // Foreground cancellation must not wait for or re-enter a host callback.
            if background {
                super::observer::finished(inner, &row, &team).await?;
            }
            return Ok(());
        }
        let now = inner.health.with_deadline(now_ms(inner)).await?;
        if !advance(inner, &row, &mut team, now).await? {
            // A stale admission can leave our copy unchanged while a task is still queued.
            continue;
        }
        let state = serde_json::to_value(&team).map_err(|e| Error::store(e.to_string()))?;
        if state == row.state {
            drop(state);
            if background
                && !inner.task_observers.is_empty()
                && !super::observer::waiting(inner, &row, &team).await
            {
                // A transient app error should retry on the next sweep.
                inner.team_scheduler.idle().remove(root);
            } else if team.idle_on_questions(now) {
                inner.team_scheduler.idle().insert(
                    row.root,
                    (row.version, inner.clock.now() + Duration::from_secs(60)),
                );
            }
            return Ok(());
        }
        // Completing a large wait can take more space than the individual
        // completions. Discard optional links first, then fail a genuine overrun.
        let oversized = stonetread_core::limits::check_json("team state", &state).is_err();
        drop(state);
        if oversized {
            let mut removed = false;
            for job in team.jobs.values_mut() {
                removed |= job.trace.take().is_some();
            }
            if !removed
                || stonetread_core::limits::check_json(
                    "team state",
                    &serde_json::to_value(&team).map_err(|err| Error::store(err.to_string()))?,
                )
                .is_err()
            {
                team.storage_failure(root);
            }
        }
        if inner
            .health
            .with_deadline(save(inner, row, &mut team, None, None, None))
            .await?
            && !team.active()
            && team.observers.is_empty()
        {
            inner.team_scheduler.waiting.forget(root);
            return Ok(());
        }
    }
    // A busy tree will also be revisited after the current turns finish.
    Ok(())
}
