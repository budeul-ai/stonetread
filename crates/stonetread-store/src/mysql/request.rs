//! `request_run`: storage.md's row 요청.

use sqlx::types::Json;
use stonetread_core::{
    Error, EventPlan, NewRun, RequestOutcome, RunId, RunRecord, RunRequested, RunStatus,
    StoredRunRequest, ThreadNews,
};

use super::rows::{self, RunRow};
use super::tx::{RunLinks, Tx};
use super::{MysqlStore, Res};

pub(super) async fn request_run(
    store: &MysqlStore,
    request: NewRun,
    plan: EventPlan<'_>,
) -> Res<RunRequested> {
    let mut tx = Tx::thread_or_new(store, &request.thread_id).await?;
    let result = request_in(&mut tx, request, plan).await;
    tx.finish(result).await
}

async fn request_in(tx: &mut Tx, request: NewRun, plan: EventPlan<'_>) -> Res<RunRequested> {
    tx.refuse_closed()?;
    // R2: asking again with a run id the thread has attaches to that run.
    if let Some(existing) = tx.run(&request.run_id).await? {
        return Ok(RunRequested {
            how: RequestOutcome::Existing,
            run: existing.run,
            stored: Vec::new(),
            last_message_seq: tx.thread.last_message_seq,
        });
    }
    // R5.
    let starts_after = match &request.starts_after {
        Some(after) => Some(waited_for(tx, after).await?),
        None => None,
    };
    let stored = tx.store_messages(request.messages, None).await?;
    let requester = rows::author_column(request.requested_by.as_ref());
    let queued = tx.queued_run_of(&request.agent, &requester).await?;
    let (how, run_id) = if let Some(queued) = queued {
        absorb(tx, &queued, &request.request, starts_after.as_ref()).await?;
        if request.run_id_given {
            // R4: the application's run id stays, pointing at the run that took it.
            let merged = RunRecord {
                run_id: request.run_id,
                status: RunStatus::Merged,
                requested_by: request.requested_by,
                request: request.request,
                finished_at: Some(tx.now),
                ..queued.run.clone()
            };
            let links = RunLinks {
                merged_into: Some(queued.id),
                ..RunLinks::default()
            };
            tx.insert_run(&merged, links).await?;
        }
        (RequestOutcome::Absorbed, queued.run.run_id)
    } else {
        let run = RunRecord {
            run_id: request.run_id,
            agent: request.agent,
            status: RunStatus::Queued,
            requested_by: request.requested_by,
            request: request.request,
            finished_at: None,
            ..placeholder(tx)
        };
        let links = RunLinks {
            starts_after: starts_after.as_ref().map(|row| row.id),
            ..RunLinks::default()
        };
        tx.insert_run(&run, links).await?;
        (RequestOutcome::Queued, run.run_id)
    };
    // R6.
    let shown: Vec<_> = stored.iter().filter(|m| m.visible).cloned().collect();
    if !shown.is_empty() {
        tx.tell(plan, vec![ThreadNews::Messages { messages: shown }])
            .await?;
    }
    let Some(run) = tx.run(&run_id).await? else {
        return Err(Error::store("the requested run went missing").into());
    };
    let last_message_seq = tx.thread.last_message_seq;
    Ok(RunRequested {
        how,
        run: run.run,
        stored,
        last_message_seq,
    })
}

/// R3: the queued run of the same agent and requester takes the request: its picked skills
/// are added, its client tools replace the queued run's when given, and its `starts_after` replaces the queued run's unless the queued run carries a
/// stopped step on (O5) or it names the queued run itself.
async fn absorb(
    tx: &mut Tx,
    queued: &RunRow,
    request: &StoredRunRequest,
    starts_after: Option<&RunRow>,
) -> Res<()> {
    let mut kept = queued.run.request.clone();
    for skill in &request.skills {
        if !kept.skills.contains(skill) {
            kept.skills.push(skill.clone());
        }
    }
    // The latest screen's offer wins, an empty one included; not given leaves them.
    if let Some(tools) = &request.client_tools {
        kept.client_tools = Some(tools.clone());
    }
    let after = starts_after
        .filter(|after| queued.run.continues.is_none() && after.id != queued.id)
        .map(|after| after.id);
    sqlx::query(
        "UPDATE st_runs SET request = ?, starts_after_run_id = COALESCE(?, starts_after_run_id) \
         WHERE id = ?",
    )
    .bind(Json(&kept))
    .bind(after)
    .bind(queued.id)
    .execute(&mut *tx.conn)
    .await?;
    Ok(())
}

/// R5: the run a request may wait for: the run it names, or, for a `merged` run, the run that
/// absorbed it, followed to its end.
async fn waited_for(tx: &mut Tx, named: &RunId) -> Res<RunRow> {
    let Some(mut run) = tx.run(named).await? else {
        return Err(Error::run_not_found(&tx.thread.key, named).into());
    };
    // A merged run points at a run made before it, so the chain ends; the bound only guards
    // against a cycle that no write makes.
    for _ in 0..64 {
        let next = match (&run.run.status, &run.run.merged_into) {
            (RunStatus::Merged, Some(into)) => tx.run(into).await?,
            _ => None,
        };
        match next {
            Some(next) => run = next,
            None => break,
        }
    }
    Ok(run)
}

/// The fields of a new queued run that no request sets.
pub(super) fn placeholder(tx: &Tx) -> RunRecord {
    RunRecord {
        thread_id: tx.thread.key.clone(),
        run_id: RunId::generate(),
        agent: "".into(),
        status: RunStatus::Queued,
        requested_by: None,
        continues: None,
        starts_after: None,
        merged_into: None,
        model: None,
        request: StoredRunRequest::default(),
        agent_snapshot: None,
        input_through_seq: 0,
        summary: None,
        first_event_seq: None,
        last_event_seq: None,
        totals: None,
        error: None,
        lease_owner: None,
        attempt: 0,
        failed_attempts: 0,
        lease_handed_over: false,
        lease_until: None,
        write_seq: 0,
        cancel_requested_at: None,
        created_at: tx.now,
        started_at: None,
        finished_at: None,
    }
}
