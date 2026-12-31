//! A worker process is killed after opening a model call in MySQL. Its successor has no
//! process-local state in common with it and must charge the first call to the same operation.
#![allow(clippy::unwrap_used)]

mod support;

use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use stonetread_core::{ErrorCode, RunRef, RunStatus, Store};
use stonetread_engine::{Engine, EngineSettings};
use stonetread_model_provider::scripted::{Pause, Reply, ScriptedProvider};
use stonetread_store::{MysqlStore, testing::TestDatabase};
use support::{TestTranslator, agent, ask, thread, wait_until};

const CHILD_DB: &str = "STONETREAD_PROCESS_TAKEOVER_DATABASE";

async fn worker(store: MysqlStore, name: &str, model: ScriptedProvider) -> Engine {
    Engine::builder()
        .store(Arc::new(store))
        .translator(Arc::new(TestTranslator::default()))
        .model_provider(Arc::new(model))
        .agent(agent("a").build().unwrap())
        .settings(EngineSettings {
            worker: stonetread_engine::WorkerSettings {
                name: name.to_owned(),
                lease_duration: Duration::from_millis(500),
                flush_interval: Duration::from_millis(10),
                ..stonetread_engine::WorkerSettings::default()
            },
            limits: stonetread_engine::ExecutionLimits {
                operation_max_model_calls: Some(1),
                ..stonetread_engine::ExecutionLimits::default()
            },
            sweep_interval: Duration::from_millis(50),
            ..EngineSettings::default()
        })
        .start()
        .await
        .unwrap()
}

struct OwnedChild(Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg_attr(
    not(stonetread_test_mysql),
    ignore = "requires STONETREAD_TEST_MYSQL_URL"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_inflight_model_call_still_counts_after_its_worker_process_is_killed() {
    let t = thread("multi-process");
    if let Some(url) = std::env::var_os(CHILD_DB) {
        let store = MysqlStore::connect(url.to_str().unwrap()).await.unwrap();
        let model =
            ScriptedProvider::new().then(Reply::text("unreached").pause_after(0, Pause::new()));
        let first = worker(store, "first", model).await;
        first
            .run(ask(&t, "a").run_id("owned"))
            .await
            .unwrap()
            .wait()
            .await
            .unwrap();
        return;
    }
    let Some(db) = TestDatabase::create("st_process_takeover").await else {
        return;
    };
    let store = db.store();
    let mut child = OwnedChild(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "an_inflight_model_call_still_counts_after_its_worker_process_is_killed",
            ])
            .env(CHILD_DB, db.url())
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let run = RunRef::new(t, "owned");
    wait_until("the child to commit its first model call", || async {
        !store.model_calls(&run).await.unwrap().is_empty()
    })
    .await;
    child.0.kill().unwrap();
    assert!(!child.0.wait().unwrap().success());
    let next = worker(store.clone(), "second", ScriptedProvider::new()).await;
    wait_until("the new worker to finish", || async {
        store
            .run(&run)
            .await
            .unwrap()
            .is_some_and(|r| r.status.is_finished())
    })
    .await;
    let completed = store.run(&run).await.unwrap().unwrap();
    assert_eq!(
        (
            completed.status,
            completed.attempt,
            completed.failed_attempts
        ),
        (RunStatus::Failed, 2, 1)
    );
    assert_eq!(completed.error.unwrap().code(), ErrorCode::BudgetExceeded);
    let calls = store.model_calls(&run).await.unwrap();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].finished_at.is_some() && calls[0].usage_estimated);
    assert_eq!(next.worker_status().await.unwrap().takeovers, 1);
    next.shutdown().await;
}
