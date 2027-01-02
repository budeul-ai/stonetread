//! `request_run`: storage.md's row 요청.

use stonetread_core::{
    Error, EventPlan, NewRun, RequestOutcome, RunId, RunRecord, RunRequested, RunStatus,
    StoredRunRequest, ThreadNews,
};

use super::rows::{self, RunRow};
use super::tx::{RunLinks, Tx};
use super::{MysqlStore, Res};

pub(super) fn request_json(request: &StoredRunRequest) -> Res<String> {
    serde_json::to_string(request)
        .map_err(|e| Error::invalid_argument(format!("invalid run request: {e}")).into())
}

/// Return the exact request represented by the SQL parameter. Durations
/// use whole milliseconds and client tools omit private host declarations.
pub(super) fn stored_request(json: &str) -> Res<StoredRunRequest> {
    serde_json::from_str(json)
        .map_err(|e| Error::store(format!("invalid stored run request: {e}")).into())
}

pub(super) async fn request_run(
    store: &MysqlStore,
    request: NewRun,
    plan: EventPlan<'_>,
) -> Res<RunRequested> {
    let mut tx = match &request.request.subagent_parent {
        Some(parent) => Tx::child_scope(store, &request.scope, parent.scope()).await?,
        None => Tx::scope_or_new(store, &request.scope).await?,
    };
    let result = request_in(&mut tx, request, plan).await;
    tx.finish(result).await
}

pub(super) async fn invoke(
    store: &MysqlStore,
    input: &stonetread_core::ToolInvocation,
    plan: EventPlan<'_>,
) -> Res<RunRequested> {
    use crate::invocation;
    let run = invocation::new_run(input);
    let mut tx = Tx::scope_or_new(store, &run.scope).await?;
    let result = async {
        let reserved = request_in(&mut tx, run, plan).await?;
        let prior = super::input::read_entry(&mut tx, invocation::KEY).await?;
        if let Some(entry) = invocation::receipt(input, &reserved, prior.as_ref(), tx.now)? {
            super::input::save_receipt(&mut tx, invocation::KEY, &entry).await?;
        }
        Ok(reserved)
    }
    .await;
    tx.finish(result).await
}

pub(super) async fn invocation(
    store: &MysqlStore,
    root: &RunId,
) -> Res<Option<stonetread_core::ToolInvocation>> {
    use crate::invocation;
    let scope = stonetread_core::ExecutionScope::standalone(root);
    let Some(mut tx) = Tx::scope(store, &scope).await? else {
        return Ok(None);
    };
    let result = async {
        tx.refuse_closed()?;
        let entry = super::input::read_entry(&mut tx, invocation::KEY).await?;
        Ok(invocation::read(root, entry.as_ref())?)
    }
    .await;
    tx.finish(result).await
}

pub(super) async fn accept_external_message(
    store: &MysqlStore,
    admission: &crate::receipt::ExternalInput,
    plan: EventPlan<'_>,
) -> Res<stonetread_core::ExternalMessageAccepted> {
    use crate::receipt::{Entry, ExternalReceipt};
    let scope = &admission.run.scope;
    let mut tx = Tx::scope_or_new(store, scope).await?;
    let result = async {
        tx.refuse_closed()?;
        if let Some(entry) = super::input::read_entry(&mut tx, &admission.key).await? {
            let receipt = ExternalReceipt::verify(&entry, &admission.proof)?;
            let run = tx
                .run(&receipt.run_id)
                .await?
                .ok_or_else(|| Error::run_not_found(scope, &receipt.run_id))?;
            return Ok(receipt.accepted(run.run, true));
        }
        let reserved = request_in(&mut tx, admission.run.clone(), plan).await?;
        let receipt = ExternalReceipt::new(admission.proof.clone(), &reserved)?;
        let accepted = receipt.accepted(reserved.run, false);
        super::input::save_receipt(&mut tx, &admission.key, &Entry::External(receipt)).await?;
        Ok(accepted)
    }
    .await;
    tx.finish(result).await
}

/// Check the same wait under the shared parent lock at admission and at start.
/// R2 replays can still attach to a child whose result has already been delivered.
pub(super) async fn waits_for_child(
    tx: &mut Tx,
    parent: &stonetread_core::SubagentParent,
) -> Res<bool> {
    let waiting: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM st_execution_scopes s \
         JOIN st_questions q ON q.scope_id = s.id JOIN st_runs r ON r.id = q.run_id \
         WHERE s.scope_key = ? AND q.question_key = ? AND q.tool_call_key = ? \
         AND r.run_key = ? AND q.kind = 'subagent' AND q.status = 'pending' \
         AND q.expires_at > ?)",
    )
    .bind(parent.scope().storage_key())
    .bind(parent.question_id().as_str())
    .bind(parent.tool_call_id().as_str())
    .bind(parent.run_id().as_str())
    .bind(time::OffsetDateTime::from(tx.now))
    .fetch_one(&mut *tx.conn)
    .await?;
    Ok(waiting)
}

/// R2: the original digest remains stable across later turns in the same journal.
async fn stored_admission(tx: &mut Tx) -> Res<Option<[u8; 32]>> {
    let stored: Option<Vec<u8>> =
        sqlx::query_scalar("SELECT standalone_admission FROM st_execution_scopes WHERE id = ?")
            .bind(tx.scope.id)
            .fetch_one(&mut *tx.conn)
            .await?;
    let stored = stored
        .map(|bytes| {
            bytes
                .try_into()
                .map_err(|_| Error::store("invalid standalone admission digest"))
        })
        .transpose()?;
    Ok(stored)
}

// R2 before R3: exact replay wins even if another ordinary turn is queued.
// Under the scope lock neither the binding nor that queue can change. The
// two unique keys and ix_runs_agent find all three without a history scan.
async fn prior_run(tx: &mut Tx, request: &NewRun) -> Res<Option<RunRow>> {
    use sqlx::{AssertSqlSafe, Row};
    if request.scope.conversation_id().is_none() {
        if let Some(existing) = tx.run(&request.run_id).await? {
            return Ok(Some(existing));
        }
        let requester = rows::author_column(request.requested_by.as_ref());
        return tx.queued_run_of(&request.agent, &requester).await;
    }
    let sql = format!(
        "SELECT {}, (SELECT COALESCE(h.request->>'$.agent_instance', '') \
         FROM st_runs h FORCE INDEX (ix_runs_agent) \
         WHERE h.agent_key = ? AND h.scope_id = t.id ORDER BY h.id LIMIT 1) AS assignee \
         FROM st_execution_scopes t \
         LEFT JOIN st_runs e ON e.scope_id = t.id AND e.run_key = ? \
         LEFT JOIN st_runs q ON e.id IS NULL AND q.ordinary_queue = t.id \
           AND q.agent_key = ? AND q.requested_by = ? \
         LEFT JOIN st_runs r ON r.id = COALESCE(e.id, q.id) WHERE t.id = ?",
        rows::RUN_COLUMNS
    );
    let row = sqlx::query(AssertSqlSafe(sql))
        .bind(request.agent.as_str())
        .bind(request.run_id.as_str())
        .bind(request.agent.as_str())
        .bind(rows::author_column(request.requested_by.as_ref()))
        .bind(tx.scope.id)
        .fetch_one(&mut *tx.conn)
        .await?;
    if let Some(previous) = row.try_get::<Option<String>, _>("assignee")? {
        crate::rules::check_assignee(&request.request, &previous)?;
    }
    row.try_get::<Option<u64>, _>("id")?
        .map(|_| rows::run_row(&row))
        .transpose()
}

pub(super) async fn request_in(
    tx: &mut Tx,
    mut request: NewRun,
    plan: EventPlan<'_>,
) -> Res<RunRequested> {
    tx.refuse_closed()?;
    // This transaction holds the scope lock even on the first admission. Workers can
    // therefore compare and persist the original input without racing an initial insert.
    let admission = crate::rules::standalone_admission(&request)?;
    let proof = crate::receipt::RunProof::new(&request)?;
    // R2: asking again with a run id the thread has attaches to that run.
    let queued = match prior_run(tx, &request).await? {
        Some(existing) if existing.run.run_id == request.run_id => {
            if let Some(admission) = admission {
                let stored = stored_admission(tx).await?;
                crate::rules::check_standalone_replay(&request, admission, stored)?;
            } else {
                let prior = super::input::read_entry(tx, &proof.key).await?;
                proof.verify(prior.as_ref())?;
            }
            return Ok(RunRequested {
                how: RequestOutcome::Existing,
                run: existing.run,
                stored: Vec::new(),
                last_message_seq: tx.scope.last_message_seq,
            });
        }
        queued => queued.map(Box::new),
    };
    if let Some(parent) = &request.request.subagent_parent
        && !waits_for_child(tx, parent).await?
    {
        return Err(Error::question_not_pending(parent.question_id()).into());
    }
    if let Some(admission) = admission {
        sqlx::query("UPDATE st_execution_scopes SET standalone_admission = ? WHERE id = ?")
            .bind(admission.as_slice())
            .bind(tx.scope.id)
            .execute(&mut *tx.conn)
            .await?;
    }
    // R5.
    let starts_after = match &request.starts_after {
        Some(after) => Some(waited_for(tx, after).await?),
        None => None,
    };
    let single = request.scope.conversation_id().is_some() && request.messages.len() == 1;
    let stored = tx.store_messages(request.messages, None).await?;
    crate::rules::bind_files(&mut request.request, &stored);
    if single {
        request.request.source = crate::rules::input_source(request.requested_by.as_ref(), &stored);
    }
    let (how, run) = if let Some(mut queued) = queued {
        absorb(tx, &mut queued, &request.request, starts_after.as_ref()).await?;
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
        (RequestOutcome::Absorbed, queued.run)
    } else {
        let mut run = crate::rules::queued_run(
            tx.scope.key.clone(),
            request.run_id,
            request.agent,
            request
                .requested_by
                .map(|by| stonetread_core::Author::new(by.id())),
            request.request,
            tx.now,
        );
        run.starts_after = starts_after.as_ref().map(|row| row.run.run_id.clone());
        let links = RunLinks {
            starts_after: starts_after.as_ref().map(|row| row.id),
            ..RunLinks::default()
        };
        let (_, json) = tx.insert_run(&run, links).await?;
        run.request = stored_request(&json)?;
        (RequestOutcome::Queued, run)
    };
    if (request.run_id_given || how == RequestOutcome::Queued)
        && let Some((key, entry)) = proof.into_entry()
    {
        super::input::save_receipt(tx, &key, &entry).await?;
    }
    // R6.
    let shown: Vec<_> = stored.iter().filter(|m| m.visible).cloned().collect();
    if !shown.is_empty() {
        tx.tell(plan, vec![ThreadNews::Messages { messages: shown }])
            .await?;
    }
    Ok(RunRequested {
        how,
        run,
        stored,
        last_message_seq: tx.scope.last_message_seq,
    })
}

/// R3: the queued run of the same agent and requester takes the request: its picked skills
/// are added, its client tools replace the queued run's when given, and its `starts_after` replaces the queued run's unless the queued run carries a
/// stopped step on (O5) or it names the queued run itself.
async fn absorb(
    tx: &mut Tx,
    queued: &mut RunRow,
    request: &StoredRunRequest,
    starts_after: Option<&RunRow>,
) -> Res<()> {
    crate::rules::absorb_request(&mut queued.run.request, request)?;
    let dependency =
        starts_after.filter(|after| queued.run.continues.is_none() && after.id != queued.id);
    if let Some(after) = dependency {
        let mut seen = std::collections::HashSet::from([queued.run.run_id.clone()]);
        crate::rules::check_dependency(&mut seen, &after.run.run_id)?;
        let mut next = after
            .run
            .starts_after
            .clone()
            .filter(|_| after.run.status == RunStatus::Queued);
        while let Some(id) = next {
            crate::rules::check_dependency(&mut seen, &id)?;
            next = tx
                .run_lean(&id)
                .await?
                .filter(|row| row.run.status == RunStatus::Queued)
                .and_then(|row| row.run.starts_after);
        }
    }
    let after = dependency.map(|after| after.id);
    let json = request_json(&queued.run.request)?;
    sqlx::query(
        "UPDATE st_runs SET request = ?, starts_after_run_id = COALESCE(?, starts_after_run_id) \
         WHERE id = ?",
    )
    .bind(&json)
    .bind(after)
    .bind(queued.id)
    .execute(&mut *tx.conn)
    .await?;
    queued.run.request = stored_request(&json)?;
    if let Some(after) = dependency {
        queued.run.starts_after = Some(after.run.run_id.clone());
    }
    Ok(())
}

/// R5: the run a request may wait for: the run it names, or, for a `merged` run, the run that
/// absorbed it, followed to its end.
async fn waited_for(tx: &mut Tx, named: &RunId) -> Res<RunRow> {
    let Some(mut run) = tx.run(named).await? else {
        return Err(Error::run_not_found(&tx.scope.key, named).into());
    };
    let mut seen = std::collections::HashSet::new();
    while let (RunStatus::Merged, Some(into)) = (&run.run.status, &run.run.merged_into) {
        crate::rules::check_dependency(&mut seen, &run.run.run_id)?;
        run = tx
            .run(into)
            .await?
            .ok_or_else(|| Error::run_not_found(&tx.scope.key, into))?;
    }
    Ok(run)
}
