//! The deskhand server. Run two of these against one MySQL database:
//!
//! ```text
//! deskhand --port 18081 --worker desk-a
//! deskhand --port 18082 --worker desk-b
//! ```
//!
//! `--scripted` swaps the real model for the directive model (see `model.rs`).

use std::path::PathBuf;
use std::time::Duration;

use deskhand::agents::DeskConfig;
use deskhand::model::{DirectiveModel, Recorder};
use deskhand::server::{self, App};
use deskhand::shop::Shop;
use stonetread::prelude::*;
use stonetread::{
    Compaction, ContextPolicy, ModelSpec, OutputSpeed, SummaryPolicy, shutdown_signal,
    store::MysqlStore,
};

struct Args {
    port: u16,
    worker: String,
    scripted: bool,
    db_url: String,
    carrier_url: Option<String>,
    context_window: u32,
    keep_recent: u32,
    lease_secs: u64,
    shutdown_secs: u64,
    chars_per_sec: f64,
    var_dir: PathBuf,
}

fn env_or<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn args() -> Args {
    let mut a = Args {
        port: 18081,
        worker: "desk-a".into(),
        scripted: false,
        db_url: std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "mysql://root:stonetread-root@127.0.0.1:3316/st_deskhand".into()),
        carrier_url: std::env::var("DESKHAND_CARRIER_URL").ok(),
        context_window: env_or("DESKHAND_CONTEXT_WINDOW", 131_072),
        keep_recent: env_or("DESKHAND_KEEP_RECENT", 20),
        lease_secs: env_or("DESKHAND_LEASE_SECS", 15),
        shutdown_secs: env_or("DESKHAND_SHUTDOWN_SECS", 20),
        chars_per_sec: env_or("DESKHAND_CHARS_PER_SEC", 0.0),
        var_dir: PathBuf::from(std::env::var("DESKHAND_VAR").unwrap_or_else(|_| "var".into())),
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--port" => a.port = it.next().and_then(|v| v.parse().ok()).unwrap_or(a.port),
            "--worker" => a.worker = it.next().unwrap_or(a.worker),
            "--scripted" => a.scripted = true,
            "--db" => a.db_url = it.next().unwrap_or(a.db_url),
            "--carrier" => a.carrier_url = it.next(),
            other => eprintln!("unknown argument {other}"),
        }
    }
    a
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,sqlx=warn".into()),
        )
        .with_ansi(false)
        .init();
    let a = args();
    std::fs::create_dir_all(&a.var_dir)?;
    let model = "qwen3.6-flash";

    let shop = Shop::connect(&a.db_url).await?;
    // DESKHAND_STORE_URL lets the framework's store go through another address (S8's proxy)
    // while the shop's own tables stay direct.
    let store_url = std::env::var("DESKHAND_STORE_URL").unwrap_or_else(|_| a.db_url.clone());
    let store = MysqlStore::connect(&store_url).await?;
    store.migrate().await?;

    let spec = ModelSpec::new().context_window(a.context_window);
    let record = a.var_dir.join(format!("model-requests-{}.jsonl", a.worker));
    let config = DeskConfig {
        model: model.into(),
        skills_dir: std::env::current_dir()?.join("skills"),
        carrier_url: a.carrier_url.clone(),
        max_tokens: env_or("DESKHAND_MAX_TOKENS", 600),
    };
    let mut builder = deskhand::desk_builder(shop.clone(), config, &a.worker).store(store);
    builder = if a.scripted {
        builder.model_provider(Recorder::new(
            DirectiveModel::new("qwen", spec.clone()),
            record,
            &a.worker,
        ))
    } else {
        builder.model_provider(Recorder::new(
            qwen_cloud()?.model(model, spec.clone()),
            record,
            &a.worker,
        ))
    };
    let speed = if a.chars_per_sec > 0.0 {
        OutputSpeed::chars_per_sec(a.chars_per_sec)
    } else {
        OutputSpeed::Unlimited
    };
    let runtime = builder
        .worker(stonetread::WorkerSettings {
            name: a.worker.clone(),
            lease_duration: Duration::from_secs(a.lease_secs),
            shutdown_timeout: Duration::from_secs(a.shutdown_secs),
            max_attempts: env_or("DESKHAND_MAX_ATTEMPTS", 5),
            observer_retry_for: Duration::from_secs(env_or(
                "DESKHAND_OBSERVER_RETRY_SECS",
                24 * 60 * 60,
            )),
            ..stonetread::WorkerSettings::default()
        })
        .limits(stonetread::ExecutionLimits {
            client_tool_timeout: Duration::from_secs(env_or("DESKHAND_CLIENT_TOOL_SECS", 120)),
            ..stonetread::ExecutionLimits::default()
        })
        .output_speed(speed)
        // WORKAROUND(D26): operations.md builds ContextPolicy as a struct literal; the type is
        // #[non_exhaustive] now (with a third field), so only its builder methods compile.
        .context_policy(
            ContextPolicy::new()
                .compaction(
                    Compaction::auto()
                        .trigger_at(0.8)
                        .keep_recent(a.keep_recent)
                        .summary_model(model),
                )
                .run_summary(SummaryPolicy::cut().request_chars(300).response_chars(600)),
        )
        .build()
        .await?;

    let app = App {
        runtime: runtime.clone(),
        shop,
        worker: a.worker.clone(),
    };
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", a.port)).await?;
    tracing::info!(port = a.port, worker = %a.worker, scripted = a.scripted, "deskhand listening");
    axum::serve(listener, server::router(app))
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            tracing::info!("shutdown signal: letting go of the runs");
            runtime.shutdown().await;
            tracing::info!("runtime shut down");
        })
        .await?;
    Ok(())
}
