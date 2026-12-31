//! Upgrade persisted data, including recovery after a committed DDL and before sqlx records success.
#![cfg(feature = "mysql")]
#![allow(clippy::missing_panics_doc, clippy::unwrap_used)]

#[allow(dead_code)]
#[path = "../src/testing.rs"]
mod testing;

use sqlx::migrate::{Migration, MigrationType, Migrator};
use sqlx::{AssertSqlSafe, Executor, Row, SqlSafeStr};
use testing::TestDatabase;

const INITIAL: &str = include_str!("../migrations/0001_init.sql");
const SCOPES: &str = include_str!("../migrations/0002_execution_scopes.sql");
const DRAFT: &str = "56edfa52c28d1771c79f78c6a7b87fbadc7d8dc748d5dcd93c46ac2c790b0accb62794171dac22775b86c4ebfd88558e";

async fn previous_database(prefix: &str) -> Option<TestDatabase> {
    let database = TestDatabase::empty(prefix).await?;
    let store = database.store();
    let mut initial = Migrator::with_migrations(vec![Migration::new(
        1,
        "init".into(),
        MigrationType::Simple,
        AssertSqlSafe(INITIAL).into_sql_str(),
        false,
    )]);
    initial.dangerous_set_table_name("st_migrations");
    initial.run(store.pool()).await.unwrap();
    store.pool().execute("INSERT INTO st_threads (id, thread_key, state, last_event_seq, last_message_seq)
      VALUES (71,'kept', '{\"number\":2}', 9, 4);
      INSERT INTO st_runs (id,thread_id,run_key,agent_key,status,request,attempt,write_seq,lease_owner,lease_until)
      VALUES (91,71,'worker','agent','running','{}',2,7,'live-worker',UTC_TIMESTAMP(6)+INTERVAL 1 MINUTE);
      INSERT INTO st_runs (id,thread_id,run_key,agent_key,status,request,starts_after_run_id)
      VALUES (92,71,'queued','agent','queued','{}',91);
      INSERT INTO st_messages(thread_id,seq,message_key,run_id,role,body)
      VALUES(71,4,'m',91,'assistant','{\"id\":\"m\",\"role\":\"assistant\",\"content\":\"hello\"}');
      INSERT INTO st_events(thread_id,seq,run_id,event_type,payload)
      VALUES(71,9,91,'TEXT_MESSAGE_END','{\"type\":\"TEXT_MESSAGE_END\",\"messageId\":\"m\"}');
      INSERT INTO st_questions (id,question_key,thread_id,run_id,agent_key,kind,body)
      VALUES(81,'ask',71,91,'agent','approval','{}');
      INSERT INTO st_grants (agent_key,grant_key,requested_by,thread_id,granted_by,question_id)
      VALUES('agent','keep','user:k',71,'user:k',81)").await.unwrap();
    Some(database)
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn upgrading_the_original_schema_preserves_keys_state_leases_and_the_saved_cursor() {
    use stonetread_core::{Message, MessageQuery, RunRef, Store};
    let Some(database) = previous_database("st_upgrade").await else {
        return;
    };
    let store = database.store();
    // Simulate losing the connection after renaming the legacy table and before the next DDL.
    let (prefix, _) = SCOPES.split_once("CREATE TABLE IF NOT EXISTS").unwrap();
    sqlx::query(
        "INSERT INTO st_migrations(version,description,success,checksum,execution_time)
       VALUES (2,'execution scopes',0,UNHEX(SHA2(?,384)),-1)",
    )
    .bind(SCOPES)
    .execute(store.pool())
    .await
    .unwrap();
    sqlx::raw_sql(AssertSqlSafe(prefix.to_owned()))
        .execute(store.pool())
        .await
        .unwrap();
    store.migrate().await.unwrap();
    store.migrate().await.unwrap();
    let row = sqlx::query("SELECT s.id, s.last_event_seq, s.last_message_seq, s.state->>'$.number' AS n,
        r.attempt, r.write_seq, r.lease_owner, w.starts_after_run_id, m.body->>'$.content' AS msg, e.seq,
        q.question_key, g.grant_key FROM st_threads t JOIN st_execution_scopes s ON t.id=s.id
        JOIN st_runs r ON r.scope_id=s.id AND r.run_key='worker' JOIN st_runs w ON w.scope_id=s.id AND w.run_key='queued'
        JOIN st_messages m ON m.scope_id=s.id JOIN st_events e ON e.scope_id=s.id AND e.seq>8 JOIN st_questions q ON q.scope_id=s.id
        JOIN st_grants g ON g.question_id=q.id WHERE t.thread_key='kept'").fetch_one(store.pool()).await.unwrap();
    assert_eq!(row.get::<u64, _>("id"), 71);
    assert_eq!(row.get::<u64, _>("last_event_seq"), 9);
    assert_eq!(row.get::<u64, _>("last_message_seq"), 4);
    assert_eq!(row.get::<String, _>("n"), "2");
    assert_eq!(row.get::<u32, _>("attempt"), 2);
    assert_eq!(row.get::<u32, _>("write_seq"), 7);
    assert_eq!(row.get::<String, _>("lease_owner"), "live-worker");
    assert_eq!(row.get::<u64, _>("starts_after_run_id"), 91);
    assert_eq!(row.get::<String, _>("msg"), "hello");
    assert_eq!(row.get::<u64, _>("seq"), 9);
    assert_eq!(row.get::<String, _>("question_key"), "ask");
    assert_eq!(row.get::<String, _>("grant_key"), "keep");
    // Fetch the original JSON through today's typed reader. Missing file
    // fields must not change old text or select any historical message.
    let prior = store.messages(&MessageQuery::new("kept")).await.unwrap();
    assert_eq!(prior.len(), 1);
    assert_eq!(prior[0].message, Message::assistant("hello").id("m"));
    let run = store
        .run(&RunRef::new("kept", "worker"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.request.file_inputs, Vec::<u64>::new());
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn only_the_identified_draft_schema_can_keep_its_own_checksum() {
    let Some(database) = previous_database("st_adopt").await else {
        return;
    };
    let store = database.store();
    // A known checksum on the wrong physical schema must not slip through.
    sqlx::query("UPDATE st_migrations SET checksum=UNHEX(?) WHERE version=1")
        .bind(DRAFT)
        .execute(store.pool())
        .await
        .unwrap();
    assert!(store.migrate().await.is_err());
    sqlx::raw_sql(AssertSqlSafe(SCOPES))
        .execute(store.pool())
        .await
        .unwrap();
    store.migrate().await.unwrap();
    let checksum: String =
        sqlx::query_scalar("SELECT LOWER(HEX(checksum)) FROM st_migrations WHERE version=1")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(checksum, DRAFT);
    store.migrate().await.unwrap();
    store
        .pool()
        .execute("UPDATE st_migrations SET checksum=UNHEX(SHA2('unexpected',384)) WHERE version=1")
        .await
        .unwrap();
    assert!(store.migrate().await.is_err());
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn large_assistant_histories_use_bounded_sql_parameters_and_keep_the_entire_page() {
    use stonetread_core::{MessageQuery, Store};
    let Some(database) = TestDatabase::create("st_large_history").await else {
        return;
    };
    let store = database.store();
    let mut conn = store.pool().acquire().await.unwrap();
    conn.execute("SET SESSION cte_max_recursion_depth=32770;
        INSERT INTO st_execution_scopes (id,scope_key,last_message_seq) VALUES(71,'large',32769);
        INSERT INTO st_threads (id,thread_key) VALUES(71,'large');
        INSERT INTO st_messages(scope_id,seq,message_key,role,body)
        WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<32769)
        SELECT 71,i,CONCAT('m-',i),'assistant',JSON_OBJECT('role','assistant','id',CONCAT('m-',i),'content','ok') FROM n").await.unwrap();
    drop(conn);
    for count in [32768_u32, 32769] {
        let history = store
            .messages(&MessageQuery::new("large").limit(count))
            .await
            .unwrap();
        assert_eq!(history.len(), count as usize);
        assert!(
            history
                .iter()
                .enumerate()
                .all(|(i, m)| m.seq == i as u64 + 1)
        );
    }
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn upgrade_keeps_derived_data_but_blocks_unverified_context() {
    let Some(database) = previous_database("st_context_upgrade").await else {
        return;
    };
    let store = database.store();
    store.pool().execute("INSERT INTO st_messages(thread_id,seq,message_key,role,visible,in_context,for_agent_key,body)
       VALUES(71,3,'ui','user',1,0,'','{\"id\":\"ui\",\"role\":\"user\",\"content\":\"screen only\"}');
       UPDATE st_runs SET summary=JSON_OBJECT('request','unsafe','response','old'),input_through_seq=4 WHERE id=91;
       UPDATE st_runs SET summary=JSON_OBJECT('request','safe','response','ok'),input_through_seq=2 WHERE id=92;
       INSERT INTO st_messages(thread_id,seq,message_key,role,visible,in_context,for_agent_key,body)
       SELECT 71,5,CONCAT('rs-',LEFT(SHA2(CONCAT('kept',CHAR(0),'worker'),256),40)), 'user',0,1,'agent',
       JSON_OBJECT('id','hidden','role','user','content','cached prior summary');
       INSERT INTO st_compactions(thread_id,agent_key,through_seq,summary,run_id)
       VALUES(71,'agent',4,'old summary',91)").await.unwrap();
    store.migrate().await.unwrap();
    let policy: Vec<(u64, bool)> =
        sqlx::query_as("SELECT id,summary_usable FROM st_runs ORDER BY id")
            .fetch_all(store.pool())
            .await
            .unwrap();
    assert_eq!(policy, [(91, false), (92, true)]);
    let compaction: (String, bool) =
        sqlx::query_as("SELECT summary,context_usable FROM st_compactions")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(compaction, ("old summary".into(), false));
    let usable: (bool, String) =
        sqlx::query_as("SELECT in_context,body->>'$.in_context' FROM st_messages WHERE seq=5")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(usable, (false, "false".into()));
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn read_after_restoring_scope_ids_resolves_the_public_key_again() {
    use stonetread_core::{MessageQuery, Store};
    let Some(database) = TestDatabase::create("st_restored_ids").await else {
        return;
    };
    let store = database.store();
    store
        .pool()
        .execute(
            "INSERT INTO st_execution_scopes(id,scope_key) VALUES(42,'one'),(43,'two');
      INSERT INTO st_threads(id,thread_key) VALUES(42,'one'),(43,'two');
      INSERT INTO st_messages(scope_id,seq,message_key,role,body) VALUES
      (42,1,'a','user',JSON_OBJECT('role','user','id','a','content','original')),
      (43,1,'b','user',JSON_OBJECT('role','user','id','b','content','restored'))",
        )
        .await
        .unwrap();
    let query = MessageQuery::new("one");
    assert_eq!(store.messages(&query).await.unwrap()[0].content, "original");
    let mut tx = store.pool().begin().await.unwrap();
    tx.execute(
        "DELETE FROM st_threads;
      UPDATE st_execution_scopes SET scope_key='three' WHERE id=42;
      UPDATE st_execution_scopes SET scope_key='one' WHERE id=43;
      INSERT INTO st_threads SELECT id,scope_key FROM st_execution_scopes",
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(store.messages(&query).await.unwrap()[0].content, "restored");
}

// A normal CI database has other writers. This test has its own explicit server URL
// and must be selected by name: it temporarily demotes the whole disposable server.
#[tokio::test]
#[ignore = "requires STONETREAD_DISPOSABLE_DEMOTION_MYSQL_URL pointing at a dedicated MySQL server"]
async fn demotion_replaces_the_writer_connection() {
    use stonetread_core::{ExecutionScope, Store, ThreadId};
    use stonetread_store::MysqlStore;
    let url = std::env::var("STONETREAD_DISPOSABLE_DEMOTION_MYSQL_URL").unwrap();
    let db = format!(
        "st_demotion_{}",
        ThreadId::generate().as_str().replace('-', "")
    );
    let admin = sqlx::MySqlPool::connect(&url).await.unwrap();
    admin
        .execute(AssertSqlSafe(format!("CREATE DATABASE {db}")))
        .await
        .unwrap();
    let options =
        MysqlStore::connect_options(&format!("{}/{}", url.trim_end_matches('/'), db)).unwrap();
    let pool = MysqlStore::pool_options()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    let store = MysqlStore::from_pool(pool.clone()).await.unwrap();
    store.migrate().await.unwrap();
    pool.execute(
        "INSERT INTO st_execution_scopes(id,scope_key) VALUES(1,'t');
      INSERT INTO st_threads(id,thread_key) VALUES(1,'t')",
    )
    .await
    .unwrap();
    let old: u64 = sqlx::query_scalar("SELECT CONNECTION_ID()")
        .fetch_one(&pool)
        .await
        .unwrap();
    admin
        .execute("SET GLOBAL super_read_only=ON")
        .await
        .unwrap();
    let refused = store
        .archive_thread(
            &ExecutionScope::from(ThreadId::from("t")),
            &|_: &stonetread_core::ThreadMoment| Vec::new(),
        )
        .await;
    admin
        .execute("SET GLOBAL super_read_only=OFF; SET GLOBAL read_only=OFF")
        .await
        .unwrap();
    let current = sqlx::query_scalar::<_, u64>("SELECT CONNECTION_ID()")
        .fetch_one(&pool)
        .await;
    pool.close().await;
    admin
        .execute(AssertSqlSafe(format!("DROP DATABASE {db}")))
        .await
        .unwrap();
    assert!(refused.is_err());
    assert_ne!(
        current.unwrap(),
        old,
        "a demoted connection must not be given back to the writer"
    );
}

/// DDL can succeed before the migration journal is marked complete. Retry the same
/// migration with live queue rows of both kinds and verify their distinct unique keys.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn dispatch_ddl_replay_keeps_both_queues_intact() {
    let Some(database) = TestDatabase::create("st_dispatch_upgrade").await else {
        return;
    };
    let store = database.store();
    store
        .pool()
        .execute(
            "INSERT INTO st_execution_scopes(id, scope_key) VALUES (71, 'plans');
         INSERT INTO st_threads(id, thread_key) VALUES (71,'plans');
         INSERT INTO st_runs(scope_id,run_key,agent_key,status,requested_by,request)
           VALUES (71,'ordinary','search','queued','user:one',JSON_OBJECT()),
                  (71,'plan-a','search','queued','user:one',JSON_OBJECT('dispatch_id','a')),
                  (71,'plan-b','search','queued','user:one',JSON_OBJECT('dispatch_id','b'));
         DELETE FROM st_migrations WHERE version > 7;
         UPDATE st_migrations SET success=FALSE WHERE version=7",
        )
        .await
        .unwrap();
    store.migrate().await.unwrap();
    let keys: Vec<String> = sqlx::query_scalar(
        "SELECT run_key FROM st_runs WHERE scope_id=71 AND status='queued' ORDER BY run_key",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(keys, ["ordinary", "plan-a", "plan-b"]);
    for (agent, request) in [("search", "{}"), ("summary", r#"{"dispatch_id":"a"}"#)] {
        let err = sqlx::query(
            "INSERT INTO st_runs(scope_id,run_key,agent_key,status,requested_by,request)
               VALUES (71,'conflict',?,'queued','user:one',?)",
        )
        .bind(agent)
        .bind(request)
        .execute(store.pool())
        .await
        .unwrap_err();
        assert_eq!(
            err.as_database_error().unwrap().kind(),
            sqlx::error::ErrorKind::UniqueViolation
        );
    }
}

/// The sub-agent migration can also stop between its DDL and its journal row. Running it
/// again keeps a sub-agent's scope linked to its parent and adds nothing twice.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn subagent_ddl_replay_keeps_the_parent_links() {
    let Some(database) = TestDatabase::create("st_subagent_upgrade").await else {
        return;
    };
    let store = database.store();
    store
        .pool()
        .execute(
            "INSERT INTO st_execution_scopes(id, scope_key) VALUES (81, 'parent');
         INSERT INTO st_execution_scopes(id, scope_key, parent_scope_id) VALUES (82, 'child', 81);
         DELETE FROM st_migrations WHERE version > 8;
         UPDATE st_migrations SET success=FALSE WHERE version=8",
        )
        .await
        .unwrap();
    store.migrate().await.unwrap();
    store.migrate().await.unwrap();
    let parent: Option<u64> =
        sqlx::query_scalar("SELECT parent_scope_id FROM st_execution_scopes WHERE id=82")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(parent, Some(81));
    let (columns, keys): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM information_schema.columns WHERE table_schema=DATABASE()
                   AND table_name='st_execution_scopes' AND column_name='parent_scope_id'),
                (SELECT COUNT(DISTINCT index_name) FROM information_schema.statistics
                   WHERE table_schema=DATABASE() AND table_name='st_execution_scopes'
                   AND column_name='parent_scope_id')",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!((columns, keys), (1, 1));
    let done: bool = sqlx::query_scalar("SELECT success FROM st_migrations WHERE version=8")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert!(done);
}

/// Recover an interrupted task table migration without replacing live task state.
/// Removing the owning execution scope must still remove its team.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn team_ddl_replay_preserves_the_revision_and_scope_link() {
    let Some(database) = TestDatabase::create("st_team_upgrade").await else {
        return;
    };
    let store = database.store();
    store
        .pool()
        .execute(
            "INSERT INTO st_execution_scopes(id, scope_key) VALUES (91, 'team');
             INSERT INTO st_agent_teams(root_key, scope_id, thread_key, revision, active, state)
               VALUES ('root', 91, 'team', 7, TRUE, JSON_OBJECT('task', 'pending'));
             DELETE FROM st_migrations WHERE version > 9;
             UPDATE st_migrations SET success=FALSE WHERE version=9",
        )
        .await
        .unwrap();
    store.migrate().await.unwrap();
    store.migrate().await.unwrap();
    let row: (bool, u64, bool, String) = sqlx::query_as(
        "SELECT success, revision, active, state->>'$.task'
         FROM st_migrations CROSS JOIN st_agent_teams WHERE version=9 AND root_key='root'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(row, (true, 7, true, "pending".into()));
    store
        .pool()
        .execute("DELETE FROM st_execution_scopes WHERE id=91")
        .await
        .unwrap();
    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM st_agent_teams")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(remaining, 0);
}

/// The original run total is still readable after adding scopes, dispatches and
/// teams. A missing team link is a conversation run, not an unowned private run.
#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn usage_reads_legacy_run_totals_after_upgrade() {
    use stonetread_core::{Author, RunKind, RunTotals, Store, ThreadId, Usage};
    let Some(database) = previous_database("st_usage_upgrade").await else {
        return;
    };
    let store = database.store();
    let totals = RunTotals {
        steps: 2,
        usage: Usage::new(29, 5).cached_tokens(7).reasoning_tokens(3),
    };
    sqlx::query(
        "INSERT INTO st_runs (thread_id, run_key, agent_key, status, requested_by, request, token_usage) \
         VALUES (71, 'legacy', 'agent', 'succeeded', 'user:old', '{}', ?)",
    )
    .bind(sqlx::types::Json(totals))
    .execute(store.pool()).await.unwrap();
    store.migrate().await.unwrap();
    store.migrate().await.unwrap();
    let report = database
        .second_store()
        .await
        .thread_usage(&ThreadId::from("kept"), &Author::user("old"))
        .await
        .unwrap();
    assert_eq!(report.usage, totals.usage);
    assert_eq!(report.runs.len(), 1);
    assert_eq!(report.runs[0].kind, RunKind::Thread);
    assert_eq!(report.runs[0].steps, 2);
    assert_eq!(report.runs[0].run_id, "legacy");
    assert!(!report.active);
    assert_eq!(report.tasks, []);
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn definitions_upgrade_from_nine_and_resume_interrupted_ddl() {
    let Some(database) = TestDatabase::create("st_agents_upgrade").await else {
        return;
    };
    let store = database.store();
    store
        .pool()
        .execute(
            "DROP TABLE st_agent_revisions; DROP TABLE st_agents;
        DELETE FROM st_migrations WHERE version>=10;
        INSERT INTO st_execution_scopes(id,scope_key) VALUES(82,'survives')",
        )
        .await
        .unwrap();
    store.migrate().await.unwrap();
    store.pool().execute("INSERT INTO st_agents(agent_key,revision,spec,updated_at) VALUES('kept',7,JSON_OBJECT(),UTC_TIMESTAMP(6));
        DROP TABLE st_agent_revisions; DELETE FROM st_migrations WHERE version>10; UPDATE st_migrations SET success=FALSE WHERE version=10").await.unwrap();
    store.migrate().await.unwrap();
    store.migrate().await.unwrap();
    let row: (u64, bool, i64) = sqlx::query_as(
        "SELECT a.revision,m.success,(SELECT COUNT(*) FROM st_agent_revisions)
          FROM st_agents a CROSS JOIN st_migrations m CROSS JOIN st_execution_scopes s
          WHERE a.agent_key='kept' AND m.version=10 AND s.scope_key='survives'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(row, (7, true, 0));
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn jobs_upgrade_resumes_without_losing_admitted_work() {
    let Some(db) = TestDatabase::create("st_jobs_upgrade").await else {
        return;
    };
    let store = db.store();
    store
        .pool()
        .execute("DROP TABLE st_jobs; DELETE FROM st_migrations WHERE version>=11")
        .await
        .unwrap();
    store.migrate().await.unwrap();
    store.pool().execute("INSERT INTO st_jobs (id,route,fingerprint,payload,depth,max_attempts,timeout_ms,state,due_at)
         VALUES ('job','handler',UNHEX(SHA2('event',256)),'event',0,3,30000,'queued',UTC_TIMESTAMP(6));
         DELETE FROM st_migrations WHERE version>11;
         UPDATE st_migrations SET success=FALSE WHERE version=11").await.unwrap();
    store.migrate().await.unwrap();
    store.migrate().await.unwrap();
    let row: (bool, Vec<u8>) = sqlx::query_as(
        "SELECT success,payload FROM st_migrations CROSS JOIN st_jobs
          WHERE version=11 AND id='job' AND state='queued'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(row, (true, b"event".to_vec()));
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn tool_destinations_preserve_proven_scope_and_invalidate_ambiguous_grants() {
    let Some(db) = previous_database("st_dest_upgrade").await else {
        return;
    };
    let store = db.store();
    store.pool().execute(r#"INSERT INTO st_tool_calls
    (thread_id, message_seq, ordinal, tool_call_key, run_id, name, arguments, runs_on, account, status)
    VALUES(71,4,0,'one',91,'enter','{}','server','local:v1:room:east','awaiting_approval'),
          (71,4,1,'two',91,'doors__enter','{}','toolset','door-pass-1','succeeded');
    INSERT INTO st_questions
      (id,question_key,thread_id,run_id,agent_key,kind,tool_call_key,gates_call,body,status,answered_by)
      VALUES(82,'local-qa',71,91,'agent','approval','one',1,
             '{"message":"Local","account":"local:v1:room:east"}','answered','user:kim'),
            (83,'owner-qa',71,91,'agent','approval','two',1,
             '{"message":"External","account":"door-pass-1","account_owner":{"id":"user:lee"}}','answered','user:kim');
    INSERT INTO st_grants (agent_key,grant_key,account,requested_by,thread_id,granted_by,question_id)
    VALUES('agent','local','local:v1:room:east','user:k',71,'user:kim',82),
          ('agent','remote','door-pass-1','user:k',71,'user:kim',83),
          ('agent','missing','door-pass-2','user:k',71,'user:lee',NULL)"#).await.unwrap();
    store.migrate().await.unwrap();
    // Replay after every DDL and DML committed, before the migration receipt.
    store
        .pool()
        .execute("DELETE FROM st_migrations WHERE version>12; UPDATE st_migrations SET success=FALSE WHERE version=12")
        .await
        .unwrap();
    store.migrate().await.unwrap();
    store
        .pool()
        .execute("UPDATE st_migrations SET success=FALSE WHERE version=14")
        .await
        .unwrap();
    store.migrate().await.unwrap();
    let named: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM st_grants WHERE agent_instance <> ''")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(named, 0);
    let local:(Option<String>,String,String)=sqlx::query_as("SELECT c.account,c.tool_target,q.body->>'$.target'
        FROM st_tool_calls c JOIN st_questions q ON c.tool_call_key=q.tool_call_key WHERE c.tool_call_key='one'")
        .fetch_one(store.pool()).await.unwrap();
    assert_eq!(
        local,
        (
            None,
            "local:v1:room:east".into(),
            "local:v1:room:east".into()
        )
    );
    let owner: String =
        sqlx::query_scalar("SELECT account_owner FROM st_tool_calls WHERE tool_call_key='two'")
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(owner, "user:lee");
    let grants:Vec<(String,String,String,String,bool)>=sqlx::query_as(
        "SELECT grant_key,account,account_owner,tool_target,revoked_at IS NULL FROM st_grants WHERE grant_key <> 'keep' ORDER BY grant_key")
        .fetch_all(store.pool()).await.unwrap();
    assert_eq!(
        grants,
        vec![
            (
                "local".into(),
                String::new(),
                String::new(),
                "local:v1:room:east".into(),
                true
            ),
            (
                "missing".into(),
                "door-pass-2".into(),
                String::new(),
                String::new(),
                false
            ),
            (
                "remote".into(),
                "door-pass-1".into(),
                "user:lee".into(),
                String::new(),
                true
            ),
        ]
    );
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn question_responder_indexes_existing_bodies_and_replays_committed_ddl() {
    let Some(db) = previous_database("st_question_upgrade").await else {
        return;
    };
    let store = db.store();
    store.pool().execute(r#"INSERT INTO st_questions
      (id,question_key,thread_id,run_id,agent_key,kind,gates_call,body,status)
      VALUES(82,'own',71,91,'agent','approval',1,
             '{"message":"Local","requested_by":{"id":"user:kim"}}','pending'),
            (83,'shared',71,91,'agent','approval',1,
             '{"message":"External","requested_by":{"id":"user:kim"},"account_owner":{"id":"user:lee"}}','pending')"#).await.unwrap();
    store.migrate().await.unwrap();
    store
        .pool()
        .execute(
            "DELETE FROM st_migrations WHERE version>13;
         UPDATE st_migrations SET success=FALSE WHERE version=13",
        )
        .await
        .unwrap();
    store.migrate().await.unwrap();
    store.migrate().await.unwrap();
    let responders: Vec<Option<String>> =
        sqlx::query_scalar("SELECT responder_key FROM st_questions ORDER BY id")
            .fetch_all(store.pool())
            .await
            .unwrap();
    assert_eq!(
        responders,
        [None, Some("user:kim".into()), Some("user:lee".into())]
    );
    let indexed: Vec<String> = sqlx::query_scalar(
        "SELECT column_name FROM information_schema.statistics
         WHERE table_schema=DATABASE() AND table_name='st_questions'
           AND index_name='ix_questions_responder' ORDER BY seq_in_index",
    )
    .fetch_all(store.pool())
    .await
    .unwrap();
    assert_eq!(indexed, ["responder_key", "status", "created_at", "id"]);
}
