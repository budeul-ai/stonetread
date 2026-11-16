//! Group 4.15 of the phase 3 brief: core's limits (2.13). The engine cuts what it can cut and
//! never sends the store a value the store would refuse.

#![allow(
    clippy::many_single_char_names,
    clippy::unwrap_used,
    clippy::missing_panics_doc
)]

mod support;

use std::sync::Arc;

use stonetread_core::limits::MAX_ERROR_TEXT_LEN;
use stonetread_core::{ClientToolResult, Error, ErrorCode, RunFinish, RunStatus, ToolCallId};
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

/// Cut as 7A.81 says: within the limit, valid UTF-8 (a `String`), ending with "…".
fn assert_cut(text: &str) {
    assert!(text.len() <= MAX_ERROR_TEXT_LEN, "{} bytes", text.len());
    assert!(text.ends_with('…'));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_observer_name_beyond_its_limit_is_refused_at_build() {
    let refused = builder()
        .observer("o".repeat(65), Arc::new(TestObserver::default()))
        .start()
        .await;
    assert_eq!(refused.err().unwrap().code(), ErrorCode::InvalidArgument);
    let engine = builder()
        .observer("o".repeat(64), Arc::new(TestObserver::default()))
        .start()
        .await
        .unwrap();
    engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_name_beyond_its_limit_is_refused_at_build() {
    let settings = EngineSettings {
        worker_name: "w".repeat(129),
        ..EngineSettings::default()
    };
    let refused = builder().settings(settings).start().await;
    assert_eq!(refused.err().unwrap().code(), ErrorCode::InvalidArgument);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_error_text_too_long_for_the_store_is_cut_not_refused() {
    let h = Setup::new(1).observer("feed").memory().await;
    let t = thread("t");
    let long = "가".repeat(100_000 / 3 + 1);
    let mut finish = RunFinish::new(RunStatus::Failed);
    finish.error = Some(Error::new(ErrorCode::ModelFailed, long.clone()));
    h.body.script("a", vec![Act::End(finish)]);
    h.observer.fail_next_with(long.clone());
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_status(&run.run_ref(), RunStatus::Failed).await;
    let record = h.run(&run.run_ref()).await;
    let error = record.error.unwrap();
    assert_eq!(error.code(), ErrorCode::ModelFailed);
    assert_cut(error.message());
    assert!(long.starts_with(error.message().trim_end_matches('…')));
    // The finishing engine's own delivery records the failure; no sweep is due before the
    // row's hold, so a tick would wait for nothing.
    wait_until("the observer's failure to be recorded", || async {
        !h.a().store.observer_errors().is_empty()
    })
    .await;
    let errors = h.a().store.observer_errors();
    assert_eq!(errors.len(), 1);
    assert_cut(&errors[0]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_tool_result_too_long_is_cut_before_it_is_stored() {
    let h = Harness::memory(1).await;
    let t = thread("t");
    let call = ToolCallId::from("c1");
    h.body.script(
        "a",
        vec![
            support::call("c1", "open", false),
            ends_on(RunStatus::Succeeded, vec![client_tool(&call)]),
        ],
    );
    let run = h.a().engine.run(ask(&t, "a")).await.unwrap();
    h.wait_status(&run.run_ref(), RunStatus::Succeeded).await;
    h.wait_ended(&run.run_ref(), 1).await;
    h.body.script("a", vec![end(RunStatus::Succeeded)]);
    let big = "나".repeat(1024 * 1024);
    h.a()
        .engine
        .submit_tool_results(&t, vec![ClientToolResult::new("c1", big.clone())])
        .await
        .unwrap();
    let stored = h.call(&t, &call).await;
    let result = h
        .messages(&t)
        .await
        .into_iter()
        .find(|message| Some(message.seq) == stored.result_seq)
        .unwrap();
    let content = result.message.content;
    assert!(content.len() <= 1024 * 1024, "{} bytes", content.len());
    let (kept, marker) = content.rsplit_once('\n').unwrap();
    assert!(big.starts_with(kept));
    assert_eq!(
        marker,
        format!(
            "[Cut: the result was {} bytes; only the first {} bytes are kept.]",
            big.len(),
            kept.len()
        )
    );
}
