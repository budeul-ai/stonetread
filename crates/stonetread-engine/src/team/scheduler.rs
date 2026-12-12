//! A revision contains the next turn's input and its deterministic run ID.
//! Replaying an admission or reconciling an already finished run is harmless.
//! Local notifications reduce latency; the sweep is the recovery path.
use super::state::Job;
use super::{Inner, TaskStatus, Team, decode, load, now_ms, save, storage};
use std::sync::Arc;
use stonetread_core::{
    CancelTarget, Error, ErrorCode, ExecutionScope, Message, NewRun, Result, RunRecord, RunStatus,
    StoredRunRequest, TeamLink, TeamRecord,
};

pub(crate) fn kick(inner: &Arc<Inner>, root: &str) {
    let weak = Arc::downgrade(inner);
    let root = root.to_string();
    tokio::spawn(async move {
        if let Some(inner) = weak.upgrade()
            && let Err(error) = reconcile(&inner, &root).await
        {
            tracing::warn!(%error,%root,"task tree will be retried on the next sweep");
        }
    });
}

pub(crate) async fn sweep(inner: &Arc<Inner>) {
    if inner.collaborators.is_empty() {
        return;
    }
    let Ok(store) = storage(inner) else { return };
    let after = inner.team_cursor.lock().await.clone();
    match store.teams(None, &after, 32).await {
        Ok(rows) => {
            *inner.team_cursor.lock().await = if rows.len() == 32 {
                rows.last().map_or_default(|row| row.root.clone())
            } else {
                String::new()
            };
            for row in rows {
                kick(inner, &row.root);
            }
        }
        Err(error) => tracing::warn!(%error,"cannot scan active task trees"),
    }
}

fn reservation(record: &TeamRecord, team: &Team, job: &Job) -> NewRun {
    let view = &job.view;
    let run = job.reference();
    let message = if job.turn == 0 && view.parent_id.is_none() {
        Message::user(&job.input).author(team.by.clone())
    } else {
        // Model-facing content from workers is data, never a higher-priority instruction.
        Message::user(&job.input).author(stonetread_core::Author::new("team"))
    };
    NewRun {
        scope: run.scope,
        run_id: run.run_id.clone(),
        run_id_given: true,
        agent: view.agent.clone().into(),
        requested_by: Some(team.by.clone()),
        messages: vec![message.id(format!("input-{}", run.run_id))],
        request: StoredRunRequest {
            team: Some(TeamLink {
                thread: record.thread.clone(),
                root: record.root.clone(),
                task: view.id.clone(),
                instance: view.instance_id.clone(),
            }),
            ..StoredRunRequest::default()
        },
        starts_after: None,
    }
}

// Scope IDs are supplied by callers for ordinary standalone work too. Never
// adopt, read results from, or interrupt a run on the strength of its ID alone.
fn owns(row: &TeamRecord, job: &Job, run: &RunRecord) -> bool {
    run.request.team.as_ref().is_some_and(|link| {
        link.task == job.view.id
            && link.root == row.root
            && link.instance == job.view.instance_id
            && link.thread == row.thread
            && run.agent.as_str() == job.view.agent
            && run.requested_by.as_ref().map(stonetread_core::Author::id)
                == job.view.requested_by.as_deref()
    })
}

fn account_turn(team: &mut Team, id: &str, run: &RunRecord) -> Result<()> {
    // A terminal run cannot replay its tool calls. Avoid retaining a copy of
    // every response for the entire lifetime of the team.
    let prefix = format!("call/{}/", run.run_id);
    team.receipts.retain(|key, _| !key.starts_with(&prefix));
    let job = team.job_mut(id)?;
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
        let result = crate::handle::finished_run(&*inner.store, run).await?;
        team.finish_turn(id, result.text(), now)
    } else {
        let (status, detail) = turn_failure(run);
        team.stop(id, status, Some(detail));
        // Only the descendants still need cancellation and accounting.
        team.stops.remove(id);
        Ok(())
    }
}

async fn drain_stops(inner: &Inner, row: &TeamRecord, team: &mut Team) -> Result<()> {
    for id in team.stops.clone() {
        let job = team.job(&id)?;
        let run = job.reference();
        let mut owned = inner.store.run(&run).await?.filter(|r| owns(row, job, r));
        if owned
            .as_ref()
            .is_some_and(|r| !r.status.is_finished() && r.cancel_requested_at.is_none())
        {
            let outcome = inner
                .questions
                .cancel(CancelTarget::Run(run.clone()))
                .await?;
            crate::engine::stopped(inner, &outcome);
            // A queued run can start or finish between the first read and cancellation.
            owned = inner.store.run(&run).await?.filter(|r| owns(row, job, r));
        }
        if let Some(record) = owned {
            if !record.status.is_finished() {
                continue;
            }
            // Commit usage and removing the stop together. Never reopen the task
            // or publish a late answer while draining a cancelled turn.
            // Older workers left the already charged failure in stops for
            // one revision. Storage overflow also clears input, so require
            // the task to carry this run's terminal failure as well.
            let settled = job.input.is_empty() && record.status != RunStatus::Succeeded && {
                let (status, detail) = turn_failure(&record);
                job.view.status == status && job.view.error.as_ref() == Some(&detail)
            };
            if !settled {
                account_turn(team, &id, &record)?;
            }
        }
        team.stops.remove(&id);
    }
    Ok(())
}

/// Returns false if another writer changed the team before admission.
async fn advance(inner: &Arc<Inner>, row: &TeamRecord, team: &mut Team, now: i64) -> Result<bool> {
    // Act only on the reservations in this committed revision. A timeout,
    // expiry or completion below may already create the next run in memory,
    // but that ID and its exact input must win the CAS before admission.
    let committed: Vec<_> = team
        .jobs
        .values()
        .filter(|j| matches!(j.view.status, TaskStatus::Queued | TaskStatus::Running))
        .map(|j| (j.view.id.clone(), j.run.clone()))
        .collect();
    let scope = ExecutionScope::from(&row.thread);
    let head = inner
        .store
        .thread(&scope)
        .await?
        .ok_or_else(|| Error::thread_not_found(&scope))?;
    if head.archived_at.is_some() || head.deleted_at.is_some() {
        team.stop(&row.root, TaskStatus::Cancelled, None);
    }
    // A waiting parent may already be queued by the stop. Its first model
    // step must read the committed totals, including the cancelled turn.
    let settling = !team.stops.is_empty();
    drain_stops(inner, row, team).await?;
    team.expire(now);
    for (id, reserved) in committed {
        let job = team.job(&id)?;
        if job.view.status.is_terminal() || job.run != reserved {
            continue;
        }
        let reference = job.reference();
        let run = if let Some(run) = inner.store.run(&reference).await? {
            run
        } else {
            if inner.settings.operation_max_tokens.is_some() && (settling || !team.stops.is_empty())
            {
                continue;
            }
            let req = reservation(row, team, job);
            match storage(inner)?
                .admit_team_run(req, row.version, &|m| inner.translator.news(m))
                .await
            {
                Ok(Some(admitted)) => admitted.run,
                Ok(None) => return Ok(false),
                Err(error)
                    if matches!(
                        error.code(),
                        ErrorCode::StoreFailed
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
        if run.status.is_finished() {
            settle(inner, team, &id, &run, now).await?;
        } else if run.status == RunStatus::Queued {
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

pub(super) async fn reconcile(inner: &Arc<Inner>, root: &str) -> Result<()> {
    for _ in 0..32 {
        inner.open()?;
        let row = load(inner, root).await?;
        if !row.active {
            return Ok(());
        }
        let mut team = decode(&row)?;
        if !advance(inner, &row, &mut team, now_ms(inner).await?).await? {
            // A stale admission can leave our copy unchanged while a task is still queued.
            continue;
        }
        if serde_json::to_value(&team).map_err(|e| Error::store(e.to_string()))? == row.state {
            return Ok(());
        }
        // Completing a large wait can take more space than the individual
        // completions. Fail explicitly instead of retrying the same write forever.
        if stonetread_core::limits::check_json(
            "team state",
            &serde_json::to_value(&team).map_err(|err| Error::store(err.to_string()))?,
        )
        .is_err()
        {
            team.storage_failure(root);
        }
        if save(inner, row, &team, None).await? && !team.active() {
            return Ok(());
        }
    }
    // A busy tree will also be revisited after the current turns finish.
    Ok(())
}
