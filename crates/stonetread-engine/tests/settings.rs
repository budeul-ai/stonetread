//! Group 4.13: settings and the builder (api.md "`Runtime`": what `build()` refuses).

// In the scenarios, `h` is the harness, `t` a thread, and `a`, `b`, and `r` runs.
#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use stonetread_core::{ErrorCode, Result};
use stonetread_engine::{Engine, EngineBuilder, EngineSettings};
use stonetread_store::MemoryStore;
use support::*;

fn builder() -> EngineBuilder {
    Engine::builder()
        .store(Arc::new(MemoryStore::new()))
        .translator(Arc::new(TestTranslator::default()))
        .body(Arc::new(ScriptedBody::default()))
        .manual_ticks()
}

fn named(name: &str) -> EngineSettings {
    EngineSettings {
        worker: stonetread_engine::WorkerSettings {
            name: name.to_owned(),
            ..stonetread_engine::WorkerSettings::default()
        },
        ..EngineSettings::default()
    }
}

async fn refused(result: Result<Engine>) {
    match result {
        Ok(engine) => {
            engine.shutdown().await;
            panic!("it was accepted");
        }
        Err(error) => assert_eq!(error.code(), ErrorCode::InvalidArgument, "{error}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_name_with_a_space_is_refused() {
    for name in ["pod 1", "pod-1 ", &"p".repeat(129), ""] {
        refused(builder().settings(named(name)).start().await).await;
    }
    let engine = builder().settings(named("pod-1")).start().await.unwrap();
    assert_eq!(engine.worker_name(), "pod-1");
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_observer_name_with_a_space_is_refused() {
    for name in ["feed ", "my feed", &"f".repeat(65)] {
        let observer = Arc::new(TestObserver::default());
        refused(builder().observer(name, observer).start().await).await;
    }
    let engine = builder()
        .observer("feed", Arc::new(TestObserver::default()))
        .start()
        .await
        .unwrap();
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_observers_with_one_name_are_refused() {
    let result = builder()
        .observer("feed", Arc::new(TestObserver::default()))
        .observer("feed", Arc::new(TestObserver::default()))
        .start()
        .await;
    refused(result).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_refuse_a_zero_duration_and_a_lease_shorter_than_three_cycles() {
    let changes: [fn(&mut EngineSettings); 4] = [
        |settings| settings.worker.flush_interval = Duration::ZERO,
        |settings| settings.worker.lease_duration = settings.worker.flush_interval * 2,
        |settings| settings.worker.max_attempts = 0,
        |settings| settings.worker.max_concurrent_runs = 0,
    ];
    for change in changes {
        let mut settings = EngineSettings::default();
        change(&mut settings);
        assert_eq!(
            settings.validate().unwrap_err().code(),
            ErrorCode::InvalidArgument
        );
        refused(builder().settings(settings).start().await).await;
    }
}
