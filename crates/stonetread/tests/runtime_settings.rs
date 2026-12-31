//! The builder and the Python binding pass these values to the same engine.
use std::time::Duration;
use stonetread::{
    Agent, AgentCatalog, AgentSpec, ErrorCode, ExecutionLimits, MemoryStore, Runtime,
    WorkerSettings, testing::ScriptedProvider,
};

#[tokio::test]
async fn the_standard_builder_needs_no_tuning() -> anyhow::Result<()> {
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(ScriptedProvider::new())
        .agent(Agent::builder("desk").model("scripted").build()?)
        .build()
        .await?;
    runtime.shutdown().await;
    Ok(())
}

#[test]
fn defaults_unbounded_and_zero_are_distinct() -> stonetread::Result<()> {
    let worker = WorkerSettings::default();
    worker.validate()?;
    assert_eq!(worker.store_retry_for, None);
    assert_eq!(worker.lease_duration, Duration::from_secs(15));
    assert_eq!(worker.max_attempts, 5);
    let limits = ExecutionLimits::default();
    limits.validate()?;
    assert_eq!(limits.client_tool_timeout, Duration::from_secs(60));
    assert_eq!(limits.operation_timeout, None);
    assert_eq!(limits.question_timeout, None);
    assert_eq!(limits.operation_max_tokens, None);
    for (value, field) in [
        (
            ExecutionLimits {
                operation_max_tokens: Some(0),
                ..limits.clone()
            },
            "limits.operation_max_tokens",
        ),
        (
            ExecutionLimits {
                operation_max_model_calls: Some(0),
                ..limits.clone()
            },
            "limits.operation_max_model_calls",
        ),
        (
            ExecutionLimits {
                question_timeout: Some(Duration::ZERO),
                ..limits
            },
            "limits.question_timeout",
        ),
    ] {
        let error = value.validate().expect_err("zero is not unbounded");
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
        assert!(error.message().starts_with(field), "{error}");
    }
    let invalid = WorkerSettings {
        store_retry_for: Some(Duration::ZERO),
        ..worker
    };
    assert!(
        invalid
            .validate()
            .expect_err("zero is not the default retry schedule")
            .message()
            .starts_with("worker.store_retry_for")
    );
    Ok(())
}

#[tokio::test]
async fn validator_uses_definition_settings_without_a_worker_or_store() -> anyhow::Result<()> {
    let catalog = AgentCatalog::builder()
        .model("local", "scripted", "demo")
        .build()?;
    let builder = || {
        Runtime::builder()
            .catalog(catalog.clone())
            .model_provider(ScriptedProvider::new())
    };
    let invalid = ExecutionLimits {
        hook_timeout: Some(Duration::ZERO),
        ..ExecutionLimits::default()
    };
    let validator = builder().limits(invalid.clone()).build_validator().await;
    let runtime = builder()
        .limits(invalid)
        .store(MemoryStore::new())
        .build()
        .await;
    let Err(error) = validator else {
        anyhow::bail!("validator accepted a zero hook timeout");
    };
    assert!(error.message().starts_with("limits.hook_timeout"));
    assert_eq!(
        runtime.expect_err("same validation").message(),
        error.message()
    );

    let limits = ExecutionLimits {
        hook_timeout: Some(Duration::from_secs(1)),
        ..ExecutionLimits::default()
    };
    let checked = builder()
        .limits(limits)
        .build_validator()
        .await?
        .check(AgentSpec::from_yaml(
            "key: guide\nmodel: local\ninstructions: Plan visits",
        )?)
        .await?;
    assert_eq!(checked.spec().key.as_str(), "guide");
    Ok(())
}
