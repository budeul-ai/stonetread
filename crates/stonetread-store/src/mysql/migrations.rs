//! Applied SQL is immutable. A pre-release also used version 1 for the scope schema.
//! Keep that database's real checksum. Its first upgrade checks the physical schema
//! and its conversation mappings before recording the scope migration.

use sqlx::Executor;
use std::borrow::Cow;

use sha2::{Digest, Sha256};
use sqlx::migrate::{Migrate, MigrateError, Migration, MigrationType, Migrator};
use sqlx::mysql::{MySqlConnection, MySqlPool};
use sqlx::{AssertSqlSafe, Row, SqlSafeStr};
use stonetread_core::{Error, Result};

use super::MIGRATIONS_TABLE;

const ORIGINAL: &str = include_str!("../../migrations/0001_init.sql");
const SCOPES: &str = include_str!("../../migrations/0002_execution_scopes.sql");
const DRAFT_CHECKSUM: &str = "56edfa52c28d1771c79f78c6a7b87fbadc7d8dc748d5dcd93c46ac2c790b0accb62794171dac22775b86c4ebfd88558e";

fn migration(version: i64, name: &'static str, sql: &'static str) -> Migration {
    Migration::new(
        version,
        Cow::Borrowed(name),
        MigrationType::Simple,
        AssertSqlSafe(sql).into_sql_str(),
        false,
    )
}

pub(super) async fn apply(pool: &MySqlPool) -> Result<()> {
    let mut conn = pool.acquire().await.map_err(super::store_failed)?;
    // MySQL's migration lock is session scoped. Cancellation or an error must release it.
    conn.close_on_drop();
    conn.lock().await.map_err(migration_error)?;
    apply_locked(&mut conn).await.map_err(migration_error)
}

fn migration_error(error: MigrateError) -> Error {
    Error::store(format!("migration: {error}")).with_source(error)
}

async fn apply_locked(conn: &mut MySqlConnection) -> std::result::Result<(), MigrateError> {
    conn.ensure_migrations_table(MIGRATIONS_TABLE).await?;
    let mut migrations = vec![
        migration(1, "init", ORIGINAL),
        migration(2, "execution scopes", SCOPES),
        migration(
            3,
            "response receipts",
            include_str!("../../migrations/0003_response_receipts.sql"),
        ),
        migration(
            4,
            "context eligibility",
            include_str!("../../migrations/0004_context_eligibility.sql"),
        ),
        migration(
            5,
            "history retention indexes",
            include_str!("../../migrations/0005_history_retention_indexes.sql"),
        ),
        migration(
            6,
            "unread question index",
            include_str!("../../migrations/0006_unread_question_index.sql"),
        ),
        migration(
            7,
            "dispatch",
            include_str!("../../migrations/0007_dispatch.sql"),
        ),
        migration(
            8,
            "subagents",
            include_str!("../../migrations/0008_subagents.sql"),
        ),
        migration(
            9,
            "agent teams",
            include_str!("../../migrations/0009_agent_teams.sql"),
        ),
        migration(
            10,
            "agents",
            include_str!("../../migrations/0010_agents.sql"),
        ),
        migration(
            11,
            "background jobs",
            include_str!("../../migrations/0011_jobs.sql"),
        ),
        migration(
            12,
            "tool destinations",
            include_str!("../../migrations/0012_tool_destinations.sql"),
        ),
        migration(
            13,
            "question responder",
            include_str!("../../migrations/0013_question_responder.sql"),
        ),
        migration(
            14,
            "grant agent instances",
            include_str!("../../migrations/0014_grant_instances.sql"),
        ),
    ];
    let history: Vec<(i64, Vec<u8>, bool)> =
        sqlx::query_as("SELECT version, checksum, success FROM st_migrations ORDER BY version")
            .fetch_all(&mut *conn)
            .await?;
    for (index, (version, checksum, success)) in history.iter().enumerate() {
        let applied = migrations
            .get_mut(index)
            .filter(|entry| entry.version == *version)
            .ok_or(MigrateError::VersionMissing(*version))?;
        if *version == 1 && *success && hex::encode(checksum) == DRAFT_CHECKSUM {
            if !history.iter().any(|(n, _, ok)| *n == 2 && *ok) {
                verify_draft(conn).await?;
            }
            applied.checksum = Cow::Owned(checksum.clone());
        } else if checksum.as_slice() != applied.checksum.as_ref() {
            return Err(MigrateError::VersionMismatch(*version));
        }
    }
    // MySQL schema changes commit individually. Only an intact preceding history and the
    // exact resumable migration at its head can complete an interrupted DDL batch.
    if let Some((version, _, false)) = history.last()
        && matches!(version, 2 | 4..=14)
        && history[..history.len() - 1].iter().all(|(_, _, ok)| *ok)
    {
        let migration = &migrations[history.len() - 1];
        conn.execute(migration.sql.clone()).await?;
        sqlx::query("UPDATE st_migrations SET success=TRUE WHERE version=? AND checksum=? AND success=FALSE")
            .bind(version).bind(migration.checksum.as_ref()).execute(&mut *conn).await?;
    }
    let mut migrator = Migrator::with_migrations(migrations);
    migrator.dangerous_set_table_name(MIGRATIONS_TABLE);
    migrator.set_locking(false);
    migrator.run_direct(None, conn, false).await
}

// SHOW CREATE TABLE on the pre-release schema, including columns, keys, collations,
// generated expressions and constraints. Only the next AUTO_INCREMENT counter is data.
const DRAFT_TABLES: &[(&str, &str)] = &[
    (
        "st_compactions",
        "b89c9c14f5963f7711bcb663fdb7161309baf6fbc077b8687713fe087b6065f3",
    ),
    (
        "st_events",
        "18dd6eb9f9ba22f2cc0dc73a7fa34ae4c0ebce72e54cb6a43fc1d1fb84f2da01",
    ),
    (
        "st_execution_scopes",
        "ef5d19d8164c079fed0b3055635656703814ac84d1a31a53bb9362b65136744d",
    ),
    (
        "st_grants",
        "63f42c99d1327f53a495e8fac0639e170c9c8de3ef4208658b692c8870cbc3bc",
    ),
    (
        "st_messages",
        "2db0610b63f74fd73473ccff1bb4039da190d4d806b9299e6ff5ec8c020473fa",
    ),
    (
        "st_model_calls",
        "18cdaebbcb2253bf4c3381470cfbe92607ffa27ae6bc422e9e0495458aa5b1a6",
    ),
    (
        "st_observer_outbox",
        "1bb736449cf8ce2062c350bd4da2450a7fa7eac66683b5b38bbe0f2f06d99f1c",
    ),
    (
        "st_questions",
        "4889e98e4b34cfb1edead52a85682dbf08a41278229adfc83df14f80d68a15c8",
    ),
    (
        "st_runs",
        "ca4547491f2915db5611a012098da2277772ac1527f10813b6acf0d42149a51d",
    ),
    (
        "st_threads",
        "592737b06f5ac971ce25d64d3132e587d3abd9a3d262cf6ddb75861388945f6c",
    ),
    (
        "st_tool_calls",
        "6e150026b6da4f18c637a5c4a01d5bd652aa532068b40b2a5d8a2e1954368150",
    ),
];

async fn verify_draft(conn: &mut MySqlConnection) -> std::result::Result<(), MigrateError> {
    for &(table, expected) in DRAFT_TABLES {
        let mut ddl: String = sqlx::query(AssertSqlSafe(format!("SHOW CREATE TABLE {table}")))
            .fetch_one(&mut *conn)
            .await?
            .try_get(1)?;
        if let Some(start) = ddl.rfind(" AUTO_INCREMENT=") {
            let end = start + " AUTO_INCREMENT=".len();
            let digits = ddl[end..].bytes().take_while(u8::is_ascii_digit).count();
            ddl.replace_range(start..end + digits, "");
        }
        if table == "st_grants" {
            ddl = ddl.replace("_ascii''", "_utf8mb4''");
        }
        if hex::encode(Sha256::digest(ddl.as_bytes())) != expected {
            return Err(MigrateError::Source(
                format!("unrecognized pre-release schema for table {table}").into(),
            ));
        }
    }
    let invalid: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM st_execution_scopes s LEFT JOIN st_threads t ON t.id=s.id AND t.thread_key=s.scope_key
         WHERE (LEFT(s.scope_key, 1) <> ' ' AND t.id IS NULL)
            OR (LEFT(s.scope_key, 1) = ' ' AND (t.id IS NOT NULL OR s.standalone_admission IS NULL)))"
    ).fetch_one(conn).await?;
    if invalid {
        return Err(MigrateError::Source(
            "inconsistent pre-release conversation or standalone scope".into(),
        ));
    }
    Ok(())
}
