//! The three reads share one non-locking snapshot. Select only metadata, including
//! from the team journal. No run request, model input or full journal leaves MySQL.
use super::{MysqlStore, Res, reads::consistent_read, rows};
use crate::usage::{Report, Run, Task};
use sqlx::{MySqlConnection, Row, types::Json};
use stonetread_core::{Author, Error, ExecutionScope, RunTotals, TeamLink, ThreadId, ThreadUsage};

pub(super) async fn thread_usage(
    store: &MysqlStore,
    thread: &ThreadId,
    by: &Author,
    task_id: Option<&str>,
) -> Res<ThreadUsage> {
    let task_id = task_id.map(str::to_owned);
    let thread = thread.clone();
    let by = by.id().to_owned();
    consistent_read(store, move |conn| {
        Box::pin(async move {
            let owner: Option<(u64, bool)> = sqlx::query_as(
                "SELECT s.id, EXISTS (SELECT 1 FROM st_questions q JOIN st_runs r ON r.id = q.run_id \
                   WHERE q.scope_id = s.id AND q.kind = 'subagent' AND q.status = 'pending' \
                   AND r.requested_by = ?) FROM st_execution_scopes s \
                 WHERE s.scope_key = ? AND s.deleted_at IS NULL",
            )
            .bind(&by)
            .bind(thread.as_str())
            .fetch_optional(&mut *conn)
            .await?;
            let Some((scope, pending)) = owner else {
                return Ok(Report::new(&thread, false).finish());
            };
            let mut report = Report::new(&thread, pending);
            tasks(conn, scope, &by, &mut report, task_id.as_deref()).await?;
            let journal = if let Some(id) = task_id {
                let Some(journal) = report.task_scope(&id) else {
                    return Ok(report.finish());
                };
                Some(journal.storage_key().into_owned())
            } else {
                None
            };
            runs(conn, scope, &by, &mut report, journal.as_deref()).await?;
            Ok(report.finish())
        })
    })
    .await
}

async fn tasks(
    conn: &mut MySqlConnection,
    scope: u64,
    by: &str,
    report: &mut Report,
    task_id: Option<&str>,
) -> Res<()> {
    let root = task_id.map(TeamLink::root_of);
    let tasks = sqlx::query(
        "SELECT (t.active AND t.state->'$.settled_at_ms' IS NULL) AS active, j.task_id, j.root_id, j.parent_id, j.instance_id, j.agent, j.task_status \
         FROM st_agent_teams t JOIN JSON_TABLE(t.state, '$.jobs.*.view' COLUMNS ( \
             task_id VARCHAR(128) PATH '$.id', root_id VARCHAR(128) PATH '$.root_id', \
             parent_id VARCHAR(128) PATH '$.parent_id', instance_id VARCHAR(128) PATH '$.instance_id', \
             agent VARCHAR(128) PATH '$.agent', task_status VARCHAR(24) PATH '$.status', \
             requested_by VARCHAR(128) PATH '$.requested_by' \
         )) j ON CAST(j.root_id AS BINARY) = t.root_key WHERE t.scope_id = ? \
         AND (? IS NULL OR t.root_key = ?) AND (? IS NULL OR CAST(j.task_id AS BINARY) = CAST(? AS BINARY)) \
         AND CAST(t.state->>'$.by.id' AS BINARY) = CAST(? AS BINARY) \
         AND CAST(j.requested_by AS BINARY) = CAST(? AS BINARY)",
    )
    .bind(scope)
    .bind(root)
    .bind(root)
    .bind(task_id)
    .bind(task_id)
    .bind(by)
    .bind(by)
    .fetch_all(&mut *conn)
    .await?;
    for row in tasks {
        let status: String = row.try_get("task_status")?;
        let task = Task {
            id: row.try_get("task_id")?,
            root_id: row.try_get("root_id")?,
            parent_id: row.try_get("parent_id")?,
            instance_id: row.try_get("instance_id")?,
            agent: row.try_get::<String, _>("agent")?.into(),
            status: serde_json::from_value(serde_json::Value::String(status))
                .map_err(|_| Error::store("invalid stored task status"))?,
        };
        report.task(task, row.try_get("active")?);
    }
    Ok(())
}

async fn runs(
    conn: &mut MySqlConnection,
    scope: u64,
    by: &str,
    report: &mut Report,
    journal: Option<&str>,
) -> Res<()> {
    let runs = sqlx::query(
        "SELECT s.scope_key, r.run_key, r.agent_key, r.status, r.token_usage, \
            r.request->>'$.subagent_parent.run_id' AS parent_key, r.request->'$.team' AS team_link \
         FROM st_execution_scopes s JOIN st_runs r ON r.scope_id = s.id \
         WHERE (s.id = ? OR s.parent_scope_id = ?) AND s.deleted_at IS NULL \
            AND r.requested_by = ? AND (? IS NULL OR s.scope_key = ?) ORDER BY r.id",
    )
    .bind(scope)
    .bind(scope)
    .bind(by)
    .bind(journal)
    .bind(journal)
    .fetch_all(&mut *conn)
    .await?;
    for row in runs {
        report.run(Run {
            scope: ExecutionScope::from_storage_key(row.try_get("scope_key")?),
            id: row.try_get::<String, _>("run_key")?.into(),
            agent: row.try_get::<String, _>("agent_key")?.into(),
            status: rows::run_status(row.try_get("status")?)?,
            totals: row
                .try_get::<Option<Json<RunTotals>>, _>("token_usage")?
                .map(|v| v.0),
            parent: row
                .try_get::<Option<String>, _>("parent_key")?
                .map(Into::into),
            team: row
                .try_get::<Option<Json<TeamLink>>, _>("team_link")?
                .map(|v| v.0),
        });
    }
    Ok(())
}
