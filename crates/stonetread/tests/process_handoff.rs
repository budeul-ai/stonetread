//! Kill a real worker after an application effect has committed, then recover its run.
#![allow(clippy::unwrap_used)]
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use stonetread::prelude::*;
use stonetread::store::MysqlStore;
use stonetread::testing::ScriptedProvider;
use stonetread_store::testing::TestDatabase;

const CHILD_DATABASE: &str = "STONETREAD_QA_CHILD_DATABASE";

struct ChildWorker(Child);
impl Drop for ChildWorker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn worker(store: &MysqlStore, name: &str) -> anyhow::Result<Runtime> {
    let pool = store.pool().clone();
    let reserve = Tool::builder("record_booking")
        .description("Record one booking")
        .input_schema(serde_json::json!({"type":"object"}))
        .function(move |_, _| {
            let pool = pool.clone();
            async move {
                sqlx::query("INSERT INTO qa_bookings () VALUES ()")
                    .execute(&pool)
                    .await
                    .unwrap();
                std::future::pending::<std::result::Result<String, ToolError>>().await
            }
        });
    let model = if name == "leaving" {
        ScriptedProvider::new().then_call("record_booking", serde_json::json!({}))
    } else {
        ScriptedProvider::new().then_text("checked the incomplete call")
    };
    Ok(Runtime::builder()
        .store(store.clone())
        .worker(stonetread::WorkerSettings {
            name: name.to_owned(),
            lease_duration: Duration::from_millis(600),
            flush_interval: Duration::from_millis(15),
            ..stonetread::WorkerSettings::default()
        })
        .model_provider(model)
        .agent(
            Agent::builder("assistant")
                .model("scripted")
                .tools([reserve])
                .build()?,
        )
        .build()
        .await?)
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test]
async fn durable_tool_effect_survives_a_worker_process_exit() -> anyhow::Result<()> {
    let thread = ThreadId::from("booking");
    let run = RunRef::new(&thread, "work");
    if let Ok(url) = std::env::var(CHILD_DATABASE) {
        let store = MysqlStore::connect(&url).await?;
        let runtime = worker(&store, "leaving").await?;
        runtime
            .run(
                RunRequest::new(&thread, "assistant")
                    .run_id("work")
                    .message(Message::user("book").author("user:test")),
            )
            .await?
            .wait()
            .await?;
        anyhow::bail!("the child worker finished before it was stopped");
    }
    let Some(db) = TestDatabase::create("st_process_handoff").await else {
        return Ok(());
    };
    let store = db.store();
    sqlx::query("CREATE TABLE qa_bookings (id BIGINT AUTO_INCREMENT PRIMARY KEY)")
        .execute(store.pool())
        .await?;
    let mut child = ChildWorker(
        Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "durable_tool_effect_survives_a_worker_process_exit",
                "--nocapture",
            ])
            .env(CHILD_DATABASE, db.url())
            .stdout(Stdio::null())
            .spawn()?,
    );
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM qa_bookings")
                .fetch_one(store.pool())
                .await?;
            if count == 1 {
                break;
            }
            if let Some(status) = child.0.try_wait()? {
                anyhow::bail!("child exited: {status}")
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    child.0.kill()?;
    child.0.wait()?;
    let survivor = worker(&store, "surviving").await?;
    let result = tokio::time::timeout(
        Duration::from_secs(20),
        survivor.run_handle(&run).await?.wait(),
    )
    .await??;
    assert_eq!(result.text(), "checked the incomplete call");
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM qa_bookings")
        .fetch_one(store.pool())
        .await?;
    assert_eq!(count, 1);
    survivor.shutdown().await;
    Ok(())
}
