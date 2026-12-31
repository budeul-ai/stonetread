//! Remembered approvals (storage.md "기억한 승인"; G1 to G5).

use sqlx::{AssertSqlSafe, MySql, Transaction};
use stonetread_core::{
    AgentKey, Author, Error, ErrorCode, ExecutionScope, Grant, GrantId, GrantLookup, GrantQuery,
    NewGrant,
};
use time::UtcDateTime;

use super::rows::{self, GRANT_COLUMNS};
use super::tx::clock;
use super::{MysqlStore, Res};
use crate::rules::later;

/// A remembered approval to write, in the schema's terms.
pub(super) struct GrantPut<'a> {
    pub agent: &'a str,
    pub agent_instance: Option<&'a stonetread_core::AgentInstanceId>,
    pub key: &'a str,
    /// '' for a call without an account.
    pub account: &'a str,
    pub account_owner: Option<&'a Author>,
    pub target: Option<&'a stonetread_core::ToolTarget>,
    /// '' for anyone who asks (`any_requester`).
    pub requested_by: &'a str,
    /// The thread's row id; `None` for every thread.
    pub thread: Option<u64>,
    pub granted_by: &'a str,
    /// The question's row id.
    pub question: Option<u64>,
    pub expires_at: Option<UtcDateTime>,
}

/// G3: writes the row, or renews the live row for the same five things
/// (`uq_grants_live`, `INSERT .. ON DUPLICATE KEY UPDATE`). Gives the row's id.
pub(super) async fn upsert(
    conn: &mut Transaction<'static, MySql>,
    now: UtcDateTime,
    put: GrantPut<'_>,
) -> Res<u64> {
    let done = sqlx::query(
        "INSERT INTO st_grants (agent_key, agent_instance, grant_key, account, account_owner, tool_target, requested_by, any_requester, \
         scope_id, granted_by, question_id, created_at, expires_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) AS new \
         ON DUPLICATE KEY UPDATE id = LAST_INSERT_ID(st_grants.id), \
         granted_by = new.granted_by, expires_at = new.expires_at, question_id = new.question_id",
    )
    .bind(put.agent)
    .bind(put.agent_instance.map_or("", stonetread_core::AgentInstanceId::as_str))
    .bind(put.key)
    .bind(put.account)
    .bind(rows::author_column(put.account_owner))
    .bind(put.target.map_or("", stonetread_core::ToolTarget::as_str))
    .bind(put.requested_by)
    .bind(put.requested_by.is_empty())
    .bind(put.thread)
    .bind(put.granted_by)
    .bind(put.question)
    .bind(time::OffsetDateTime::from(now))
    .bind(put.expires_at.map(time::OffsetDateTime::from))
    .execute(&mut **conn)
    .await?;
    Ok(done.last_insert_id())
}

/// G1, G2: the design's one lookup (storage.md "묻기 전에 하는 조회는 하나다").
pub(super) async fn find_grant(store: &MysqlStore, lookup: &GrantLookup) -> Res<Option<Grant>> {
    let sql = format!(
        "SELECT {GRANT_COLUMNS} FROM st_grants g \
         WHERE g.agent_key = ? AND g.agent_instance = ? AND g.grant_key = ? AND g.account = ? AND g.account_owner = ? AND g.tool_target = ? \
           AND g.requested_by IN (?, '') AND g.grant_scope IN ((SELECT id FROM st_execution_scopes WHERE scope_key = ?), 0) AND g.live = 1 \
           AND (g.expires_at IS NULL OR g.expires_at > UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND) \
         ORDER BY g.grant_scope DESC, g.requested_by DESC LIMIT 1"
    );
    let found = sqlx::query(AssertSqlSafe(sql))
        .bind(lookup.agent.as_str())
        .bind(
            lookup
                .agent_instance
                .as_ref()
                .map_or("", stonetread_core::AgentInstanceId::as_str),
        )
        .bind(lookup.key.as_str())
        .bind(lookup.account.as_deref().unwrap_or_default())
        .bind(rows::author_column(lookup.account_owner.as_ref()))
        .bind(
            lookup
                .target
                .as_ref()
                .map_or("", stonetread_core::ToolTarget::as_str),
        )
        .bind(rows::author_column(lookup.requested_by.as_ref()))
        .bind(lookup.scope.storage_key())
        .bind(store.clock.micros())
        .fetch_optional(&store.pool)
        .await?;
    found.as_ref().map(rows::grant).transpose()
}

pub(super) async fn grant_approver(
    store: &MysqlStore,
    scope: &ExecutionScope,
    agent: &AgentKey,
    grant_id: GrantId,
) -> Res<Option<Author>> {
    let author: Option<String> = sqlx::query_scalar(
        "SELECT granted_by FROM st_grants WHERE id = ? AND agent_key = ? \
         AND grant_scope IN ((SELECT id FROM st_execution_scopes WHERE scope_key = ?), 0)",
    )
    .bind(grant_id.0)
    .bind(agent.as_str())
    .bind(scope.storage_key())
    .fetch_optional(&store.pool)
    .await?;
    Ok(author.map(Author::new))
}

pub(super) async fn grants(store: &MysqlStore, query: &GrantQuery) -> Res<Vec<Grant>> {
    let mut condition = String::from("1 = 1");
    let mut binds: Vec<String> = Vec::new();
    if !query.include_revoked {
        condition.push_str(
            " AND g.revoked_at IS NULL \
             AND (g.expires_at IS NULL OR g.expires_at > UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND)",
        );
    }
    if let Some(by) = &query.granted_by {
        condition.push_str(" AND g.granted_by = ?");
        binds.push(by.id().to_owned());
    }
    if let Some(agent) = &query.agent {
        condition.push_str(" AND g.agent_key = ?");
        binds.push(agent.to_string());
    }
    if let Some(id) = &query.agent_instance {
        condition.push_str(" AND g.agent_instance = ?");
        binds.push(id.to_string());
    }
    if let Some(thread) = &query.thread {
        condition.push_str(
            " AND g.scope_id = (SELECT qt.id FROM st_threads qt WHERE qt.thread_key = ?)",
        );
        binds.push(thread.to_string());
    } else {
        condition.push_str(" AND (g.scope_id IS NULL OR EXISTS (SELECT 1 FROM st_threads t WHERE t.id = g.scope_id))");
    }
    let sql = format!("SELECT {GRANT_COLUMNS} FROM st_grants g WHERE {condition} ORDER BY g.id");
    let mut select = sqlx::query(AssertSqlSafe(sql));
    if !query.include_revoked {
        select = select.bind(store.clock.micros());
    }
    for bind in &binds {
        select = select.bind(bind.as_str());
    }
    let found = select.fetch_all(&store.pool).await?;
    found.iter().map(rows::grant).collect()
}

/// G3, G4, and T2: `expires_at = now + expires_in`.
pub(super) async fn put_grant(store: &MysqlStore, grant: NewGrant) -> Res<Grant> {
    grant.validate()?;
    let Some(granted_by) = &grant.granted_by else {
        return Err(Error::invalid_argument("a remembered approval must say who gives it").into());
    };
    let mut conn = store.pool.begin().await?;
    let result: Res<Grant> = async {
        let thread = match &grant.thread {
            Some(thread) => {
                // G4: an unknown thread, or a deleted one; an archived thread may take a
                // grant. The shared lock keeps a delete (which holds the row) out until this
                // commits.
                let found: Option<(u64, bool)> = sqlx::query_as(
                    "SELECT s.id, s.deleted_at IS NOT NULL FROM st_threads t \
                     JOIN st_execution_scopes s ON s.id = t.id WHERE t.thread_key = ? FOR SHARE OF s",
                )
                .bind(thread.as_str())
                .fetch_optional(&mut *conn)
                .await?;
                let Some((id, deleted)) = found else {
                    return Err(Error::thread_not_found(&ExecutionScope::from(thread)).into());
                };
                if deleted {
                    return Err(Error::new(
                        ErrorCode::ThreadDeleted,
                        format!("thread `{thread}` is deleted"),
                    )
                    .into());
                }
                Some(id)
            }
            None => None,
        };
        let now = clock(&mut conn, store.clock.micros()).await?;
        let requester = rows::author_column(grant.requested_by.as_ref());
        let id = upsert(
            &mut conn,
            now,
            GrantPut {
                agent: grant.agent.as_str(),
                agent_instance: grant.agent_instance.as_ref(),
                key: &grant.key,
                account: grant.account.as_deref().unwrap_or_default(),
                account_owner: grant.account_owner.as_ref(),
                target: grant.target.as_ref(),
                requested_by: &requester,
                thread,
                granted_by: granted_by.id(),
                question: None,
                expires_at: grant.expires_in.map(|expires_in| later(now, expires_in)),
            },
        )
        .await?;
        let found = grant_by_id(&mut conn, id).await?;
        Ok(found)
    }
    .await;
    match result {
        Ok(found) => {
            conn.commit().await?;
            Ok(found)
        }
        Err(failure) => {
            let _ = conn.rollback().await;
            Err(failure)
        }
    }
}

async fn grant_by_id(conn: &mut Transaction<'static, MySql>, id: u64) -> Res<Grant> {
    let sql = format!("SELECT {GRANT_COLUMNS} FROM st_grants g WHERE g.id = ?");
    let found = sqlx::query(AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&mut **conn)
        .await?;
    match found {
        Some(row) => rows::grant(&row),
        None => Err(Error::store("the remembered approval went missing").into()),
    }
}

/// G5, RD5.
pub(super) async fn revoke_grant(store: &MysqlStore, grant_id: GrantId, by: &Author) -> Res<bool> {
    let done = sqlx::query(
        "UPDATE st_grants SET revoked_at = UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND, \
         revoked_by = ? WHERE id = ? AND revoked_at IS NULL",
    )
    .bind(store.clock.micros())
    .bind(by.id())
    .bind(grant_id.0)
    .execute(&store.pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Whether a remembered approval is live by the store's clock (S3), read in the statement
/// that starts the call.
pub(super) const LIVE_GRANT: &str = "EXISTS (SELECT 1 FROM st_grants g JOIN st_runs r ON r.id = ? \
     WHERE g.id = ? AND g.agent_instance = CONVERT(COALESCE(r.request->>'$.agent_instance', '') USING ascii) COLLATE ascii_bin \
     AND g.account = ? AND g.account_owner = ? AND g.tool_target = ? \
     AND ((st_tool_calls.account IS NULL AND st_tool_calls.account_owner IS NULL AND st_tool_calls.tool_target IS NULL) \
          OR (st_tool_calls.account <=> ? AND st_tool_calls.account_owner <=> ? AND st_tool_calls.tool_target <=> ?)) \
     AND g.revoked_at IS NULL AND (g.expires_at IS NULL OR g.expires_at > ?))";
