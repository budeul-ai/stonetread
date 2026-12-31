//! Checks that the engine truncates oversized values where possible and sends the store only
//! values it can accept.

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

/// Truncates to within the limit, valid UTF-8 (a `String`), ending with "…".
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
        worker: stonetread_engine::WorkerSettings {
            name: "w".repeat(129),
            ..stonetread_engine::WorkerSettings::default()
        },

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

/// A fixed agent's model spec that breaks its rule (here an output speed below zero) is refused
/// with `INVALID_ARGUMENT` when the engine is built, not at the first run.
#[tokio::test]
async fn a_bad_model_spec_is_refused_at_build() {
    use stonetread_core::{ModelSpec, OutputSpeed};
    use stonetread_model_provider::scripted::ScriptedProvider;
    let build = |speed: f64| {
        let model = ScriptedProvider::new()
            .spec(ModelSpec::new().output_speed(OutputSpeed::chars_per_sec(speed)));
        Engine::builder()
            .store(Arc::new(MemoryStore::new()))
            .translator(Arc::new(TestTranslator::default()))
            .model_provider(Arc::new(model))
            .agent(agent("a").build().unwrap())
            .manual_ticks()
            .start()
    };
    let refused = build(-1.0).await.err().unwrap();
    assert_eq!(refused.code(), ErrorCode::InvalidArgument, "{refused}");
    assert!(refused.message().contains("agent `a`"), "{refused}");
    let engine = build(20.0).await.unwrap();
    engine.shutdown().await;
}

/// A resolver's agent is first seen at its run's start: a model spec that breaks its rule fails
/// that run with `AGENT_SETUP_FAILED`, the message naming what is wrong.
#[tokio::test]
async fn a_bad_model_spec_of_a_resolved_agent_fails_its_run() {
    use stonetread_core::{ModelSpec, OutputSpeed};
    use stonetread_model_provider::scripted::ScriptedProvider;
    let model = ScriptedProvider::new()
        .spec(ModelSpec::new().output_speed(OutputSpeed::chars_per_sec(-1.0)));
    let resolver = TestResolver::with(vec![agent("a").build().unwrap()]);
    let h = Harness::agents(1, Parts::new(&model).resolver(resolver)).await;
    let t = thread("t");
    let result = h
        .a()
        .engine
        .run(ask(&t, "a"))
        .await
        .unwrap()
        .wait()
        .await
        .unwrap();
    let error = failure(&result);
    assert_eq!(error.code(), ErrorCode::AgentSetupFailed, "{error}");
    assert!(error.message().contains("output speed"), "{error}");
    assert!(model.requests().is_empty(), "the model is not asked");
}
