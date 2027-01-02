//! Lock the owning conversation before the team row. Task runs have private
//! journals linked to the same conversation, so normal thread deletion finds them.
use super::{MysqlStore, Res, request, store_failed, tx::Tx};
use sqlx::types::Json;
use stonetread_core::{
    EventPlan, ExecutionScope, NewRun, RunRequested, StoreFuture, TeamMessage, TeamRecord,
    TeamStore, ThreadId, ThreadNews,
};

type Row = (String, String, u64, bool, Json<serde_json::Value>);

fn team_row((root, thread, version, active, Json(state)): Row) -> TeamRecord {
    TeamRecord {
        thread: thread.into(),
        root,
        version,
        active,
        state,
    }
}

pub(super) async fn active_roots(
    store: &MysqlStore,
    known: &std::collections::BTreeMap<String, (ThreadId, u64)>,
    batch: &mut stonetread_core::store::QuestionBatch,
) -> Res<Vec<String>> {
    let roots = crate::checks::question_roots(&batch.items);
    let mut unchanged = Vec::new();
    if roots.is_empty() {
        return Ok(unchanged);
    }
    // Probe exactly the roots on this page. Compare the thread and revision
    // while reading the active row, so a change returns the new state in
    // this same statement. Missing rows must never confirm a cached team.
    let keys: Vec<_> = roots
        .into_iter()
        .map(|root| (root, known.get(root)))
        .collect();
    let found: Vec<(String, String, u64, Option<Json<serde_json::Value>>)> = sqlx::query_as(
        "SELECT CONVERT(t.root_key USING utf8mb4), CONVERT(t.thread_key USING utf8mb4),
             t.revision, IF(t.revision=k.rev AND t.thread_key=k.room, NULL, t.state)
             FROM JSON_TABLE(?, '$[*]' COLUMNS (
                root_id VARBINARY(128) PATH '$[0]', room VARBINARY(128) PATH '$[1][0]',
                rev BIGINT UNSIGNED PATH '$[1][1]')) AS k
             STRAIGHT_JOIN st_agent_teams t ON t.root_key=k.root_id WHERE t.active=1",
    )
    .bind(Json(keys))
    .fetch_all(&store.pool)
    .await?;
    for (root, thread, version, state) in found {
        if let Some(state) = state {
            batch
                .teams
                .push(team_row((root, thread, version, true, state)));
        } else {
            unchanged.push(root);
        }
    }
    Ok(unchanged)
}

impl TeamStore for MysqlStore {
    fn team<'a>(&'a self, root: &'a str) -> StoreFuture<'a, Option<TeamRecord>> {
        Box::pin(async move {
            Ok(sqlx::query_as::<_, Row>(
                "SELECT CONVERT(root_key USING utf8mb4), CONVERT(thread_key USING utf8mb4), \
                 revision, active, state FROM st_agent_teams WHERE root_key = ?",
            )
            .bind(root)
            .fetch_optional(&self.pool)
            .await
            .map_err(store_failed)?
            .map(team_row))
        })
    }

    fn teams_by_root<'a>(&'a self, roots: &'a [String]) -> StoreFuture<'a, Vec<TeamRecord>> {
        Box::pin(async move {
            if roots.is_empty() {
                return Ok(Vec::new());
            }
            let sql = format!(
                "SELECT CONVERT(root_key USING utf8mb4), CONVERT(thread_key USING utf8mb4), \
                 revision, active, state FROM st_agent_teams WHERE root_key IN ({})",
                super::tx::text_members(roots.len())
            );
            let mut query = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(sql));
            for key in super::tx::text_parameters(roots.to_vec()) {
                query = query.bind(key);
            }
            Ok(query
                .fetch_all(&self.pool)
                .await
                .map_err(store_failed)?
                .into_iter()
                .map(team_row)
                .collect())
        })
    }

    fn teams_by_thread<'a>(
        &'a self,
        threads: &'a [ThreadId],
        after: Option<(&'a ThreadId, &'a str)>,
        limit: u32,
    ) -> StoreFuture<'a, Vec<TeamRecord>> {
        Box::pin(async move {
            if threads.is_empty() || limit == 0 {
                return Ok(Vec::new());
            }
            // Seek through ix_teams_thread in byte order. Bound the combined
            // page, including the JSON state, even when one thread has many roots.
            let sql = format!(
                "SELECT CONVERT(root_key USING utf8mb4), CONVERT(thread_key USING utf8mb4), \
                 revision, active, state FROM st_agent_teams FORCE INDEX (ix_teams_thread) \
                 WHERE thread_key IN ({}) \
                   AND (thread_key > ? OR (thread_key = ? AND root_key > ?)) \
                 ORDER BY thread_key, root_key LIMIT ?",
                super::tx::text_members(threads.len())
            );
            let mut query = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(sql));
            let keys = threads.iter().map(ToString::to_string).collect();
            for key in super::tx::text_parameters(keys) {
                query = query.bind(key);
            }
            let (at, root) = after.map_or(("", ""), |(at, key)| (at.as_str(), key));
            Ok(query
                .bind(at)
                .bind(at)
                .bind(root)
                .bind(limit)
                .fetch_all(&self.pool)
                .await
                .map_err(store_failed)?
                .into_iter()
                .map(team_row)
                .collect())
        })
    }

    fn teams<'a>(
        &'a self,
        thread: Option<&'a ThreadId>,
        after: &'a str,
        limit: u32,
    ) -> StoreFuture<'a, Vec<TeamRecord>> {
        Box::pin(async move {
            let rows = if let Some(thread) = thread {
                sqlx::query_as::<_, Row>(
                    "SELECT CONVERT(root_key USING utf8mb4), CONVERT(thread_key USING utf8mb4), \
                     revision, active, state FROM st_agent_teams \
                     WHERE thread_key = ? AND root_key > ? ORDER BY root_key LIMIT ?",
                )
                .bind(thread.as_str())
                .bind(after)
                .bind(limit)
                .fetch_all(&self.pool)
                .await
            } else {
                sqlx::query_as::<_, Row>(
                    "SELECT CONVERT(root_key USING utf8mb4), CONVERT(thread_key USING utf8mb4), \
                     revision, active, state FROM st_agent_teams \
                     WHERE active = 1 AND root_key > ? ORDER BY root_key LIMIT ?",
                )
                .bind(after)
                .bind(limit)
                .fetch_all(&self.pool)
                .await
            }
            .map_err(store_failed)?;
            Ok(rows.into_iter().map(team_row).collect())
        })
    }

    fn save_team_checked<'a>(
        &'a self,
        record: TeamRecord,
        news: Vec<ThreadNews>,
        plan: EventPlan<'a>,
        origin: Option<(&'a stonetread_core::RunId, u32)>,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            let origin =
                origin.map(|(id, n)| (stonetread_core::RunRef::new(&record.thread, id), n));
            self.save_team_for_run(record, news, plan, origin.as_ref().map(|(r, n)| (r, *n)))
                .await
        })
    }

    fn save_team_for_run<'a>(
        &'a self,
        record: TeamRecord,
        news: Vec<ThreadNews>,
        plan: EventPlan<'a>,
        origin: Option<(&'a stonetread_core::RunRef, u32)>,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            crate::checks::team_record(&record)?;
            self.retry(|| Box::pin(save(self, &record, news.clone(), plan, origin, None, None)))
                .await
        })
    }

    fn save_team_with_steer<'a>(
        &'a self,
        record: TeamRecord,
        news: Vec<ThreadNews>,
        plan: EventPlan<'a>,
        steer: stonetread_core::TeamSteer<'a>,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            crate::checks::team_record(&record)?;
            let key = crate::receipt::Control::steer(steer)?;
            self.retry(|| {
                Box::pin(save(
                    self,
                    &record,
                    news.clone(),
                    plan,
                    None,
                    None,
                    Some(&key),
                ))
            })
            .await
        })
    }

    fn save_team_with_message<'a>(
        &'a self,
        record: TeamRecord,
        news: Vec<ThreadNews>,
        plan: EventPlan<'a>,
        result: Option<TeamMessage<'a>>,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            crate::checks::team_record(&record)?;
            if let Some(change) = result {
                crate::checks::team_message(&record, change)?;
            }
            self.retry(|| Box::pin(save(self, &record, news.clone(), plan, None, result, None)))
                .await
        })
    }

    fn admit_team_run<'a>(
        &'a self,
        request: NewRun,
        version: u64,
        plan: EventPlan<'a>,
    ) -> StoreFuture<'a, Option<RunRequested>> {
        Box::pin(async move {
            crate::checks::new_run(&request)?;
            self.retry(|| Box::pin(admit(self, request.clone(), version, plan)))
                .await
        })
    }
}

// Return false for an existing reservation, so the caller performs the ordinary
// replay check on the task body, effective lead and options.
async fn authorize_writer(
    tx: &mut Tx,
    record: &TeamRecord,
    origin: &stonetread_core::RunRef,
    attempt: u32,
) -> Res<bool> {
    // Lock the conversation first, then the turn. A takeover changes the
    // run's attempt on this same row, even when it keeps the same ID.
    let run = if origin.scope == tx.scope.key {
        tx.run(&origin.run_id).await?
    } else {
        use super::rows::{RUN_COLUMNS, run_row};
        // A private team turn must belong to this room. A foreground
        // writer locks its own open scope. Only initial launches can
        // originate in an independent journal (see foreground_writer).
        let sql = format!(
            "SELECT {RUN_COLUMNS} FROM st_runs r JOIN st_execution_scopes t ON t.id=r.scope_id \
                     WHERE t.scope_key=? AND r.run_key=? AND (t.parent_scope_id=? OR \
                     (? AND t.parent_scope_id IS NULL AND t.deleted_at IS NULL AND t.archived_at IS NULL)) FOR UPDATE"
        );
        let row = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(origin.scope.storage_key())
            .bind(origin.run_id.as_str())
            .bind(tx.scope.id)
            .bind(origin.conversation_id().is_some() || record.version == 0)
            .fetch_optional(&mut *tx.conn)
            .await?;
        row.as_ref().map(run_row).transpose()?
    };

    match crate::checks::team_writer(record, run.as_ref().map(|row| &row.run), attempt, tx.now)? {
        crate::checks::TeamWrite::Change => {}
        crate::checks::TeamWrite::Replay => return Ok(false),
        crate::checks::TeamWrite::Bind(call) => {
            let mut row =
                run.ok_or_else(|| stonetread_core::Error::store("missing launch writer"))?;
            row.run.request.task_roots.insert(call, record.root.clone());
            sqlx::query("UPDATE st_runs SET request=? WHERE id=?")
                .bind(Json(&row.run.request))
                .bind(row.id)
                .execute(&mut *tx.conn)
                .await?;
        }
    }
    Ok(true)
}

async fn save(
    store: &MysqlStore,
    record: &TeamRecord,
    mut news: Vec<ThreadNews>,
    plan: EventPlan<'_>,
    origin: Option<(&stonetread_core::RunRef, u32)>,
    publication: Option<TeamMessage<'_>>,
    control: Option<&crate::receipt::Control>,
) -> Res<bool> {
    let scope = ExecutionScope::from(&record.thread);
    let mut tx = Tx::scope_or_new(store, &scope).await?;
    let result = async {
        // Stop and cleanup revisions are still needed after archival.
        if record.version == 0 || tx.scope.deleted || publication.is_some() || control.is_some() {
            tx.refuse_closed()?;
        }
        if let Some(key) = control
            && key.replayed(super::input::read_entry(&mut tx, &key.key).await?.as_ref())?
        {
            return Ok(true);
        }
        if let Some(TeamMessage::Question { seq, .. }) = publication
            && tx.scope.last_message_seq.checked_add(1) != Some(seq)
        {
            return Ok(false);
        }
        if let Some((origin, attempt)) = origin
            && !authorize_writer(&mut tx, record, origin, attempt).await? {
            return Ok(false);
        }
        let updated = if record.version == 0 {
            let current: Option<u64> = sqlx::query_scalar(
                "SELECT revision FROM st_agent_teams WHERE root_key = ? FOR UPDATE",
            )
            .bind(&record.root)
            .fetch_optional(&mut *tx.conn)
            .await?;
            if current.is_some() {
                return Ok(false);
            }
            sqlx::query(
                "INSERT INTO st_agent_teams (root_key, scope_id, thread_key, revision, active, state) \
                 VALUES (?, ?, ?, 1, ?, ?)",
            )
            .bind(&record.root)
            .bind(tx.scope.id)
            .bind(record.thread.as_str())
            .bind(record.active)
            .bind(Json(&record.state))
            .execute(&mut *tx.conn)
            .await?
        } else {
            sqlx::query(
                "UPDATE st_agent_teams SET revision = revision + 1, active = ?, state = ? \
                 WHERE root_key = ? AND scope_id = ? AND revision = ?",
            )
            .bind(record.active)
            .bind(Json(&record.state))
            .bind(&record.root)
            .bind(tx.scope.id)
            .bind(record.version)
            .execute(&mut *tx.conn)
            .await?
        };
        if updated.rows_affected() != 1 {
            return Ok(false);
        }
        if let Some(key) = control {
            super::input::save_receipt(&mut tx, &key.key, &key.entry()).await?;
        }
        if let Some(change) = publication {
            let stored = match change {
                TeamMessage::Question { message, .. } => tx.store_message(message.clone(), None).await?,
                TeamMessage::Answer(message) => tx.store_server_message(message.clone()).await?,
            }.ok_or_else(crate::checks::duplicate_task_message)?;
            news.push(ThreadNews::Messages { messages: vec![stored] });
        }
        if !news.is_empty() {
            tx.tell(plan, news).await?;
        }
        Ok(true)
    }
    .await;
    if matches!(result, Ok(false)) {
        tx.abandon().await?;
        return Ok(false);
    }
    tx.finish(result).await
}

async fn admit(
    store: &MysqlStore,
    request: NewRun,
    version: u64,
    plan: EventPlan<'_>,
) -> Res<Option<RunRequested>> {
    let link = crate::checks::team_link(&request)?.clone();
    let parent = ExecutionScope::from(&link.thread);
    let mut tx = Tx::child_scope(store, &request.scope, &parent).await?;
    let result = async {
        let current: Option<u64> = sqlx::query_scalar(
            "SELECT revision FROM st_agent_teams WHERE root_key = ? AND thread_key = ? \
             AND active = 1 FOR SHARE",
        )
        .bind(&link.root)
        .bind(link.thread.as_str())
        .fetch_optional(&mut *tx.conn)
        .await?;
        if current != Some(version) {
            return Ok(None);
        }
        let owner: Option<Json<stonetread_core::StoredRunRequest>> =
            sqlx::query_scalar("SELECT request FROM st_runs WHERE scope_id = ? AND run_key = ?")
                .bind(tx.scope.id)
                .bind(&link.instance)
                .fetch_optional(&mut *tx.conn)
                .await?;
        crate::checks::team_owner(&link, &request, owner.as_deref())?;
        request::request_in(&mut tx, request, plan).await.map(Some)
    }
    .await;
    // child_scope may have inserted a scope. A stale reservation must not leave it behind.
    if matches!(result, Ok(None)) {
        tx.abandon().await?;
        return Ok(None);
    }
    tx.finish(result).await
}
