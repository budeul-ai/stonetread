use std::{env, sync::Arc, time::Duration};
use stonetread::{
    Compaction, ContextPolicy, ModelSpec, OutputSpeed, SummaryPolicy, prelude::*,
    store::MysqlStore, testing::ScriptedProvider,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let store: Arc<dyn Store> = match env::var("STONETREAD_HANDBOOK_MYSQL_URL") {
        Ok(url) => {
            let mysql = MysqlStore::connect(&url).await?;
            mysql.migrate().await?;
            Arc::new(mysql)
        }
        Err(env::VarError::NotPresent) => Arc::new(MemoryStore::new()),
        Err(error) => return Err(error.into()),
    };

    let worker = env::var("POD_NAME").unwrap_or_else(|_| "local".into());
    let model = ScriptedProvider::new()
        .spec(
            ModelSpec::new()
                .context_window(131_072)
                .output_speed(OutputSpeed::chars_per_sec(60)),
        )
        .then_text("배포 준비를 마쳤습니다.");
    let policy = ContextPolicy::new()
        .compaction(
            Compaction::auto()
                .trigger_at(0.8)
                .keep_recent(20)
                .summary_model("scripted:summary"),
        )
        .run_summary(SummaryPolicy::cut().request_chars(400).response_chars(800));
    let runtime = Runtime::builder()
        .store(store)
        .worker(WorkerSettings {
            name: worker.clone(),
            max_concurrent_runs: 200,
            ..WorkerSettings::default()
        })
        .limits(ExecutionLimits {
            operation_max_model_calls: Some(12),
            operation_timeout: Some(Duration::from_secs(180)),
            ..ExecutionLimits::default()
        })
        .model_provider(model)
        .output_speed(OutputSpeed::Unlimited)
        .context_policy(policy)
        .agent(Agent::builder("writer").model("scripted").build()?)
        .build()
        .await?;
    let thread = ThreadId::generate();
    let run = runtime
        .run(RunRequest::new(&thread, "writer").message("배포 상태를 알려 줘."))
        .await?;
    let result = run.wait().await?;
    assert_eq!(result.outcome, Outcome::Succeeded);
    println!("{worker} → {}", result.text());
    runtime.shutdown().await;
    Ok(())
}
