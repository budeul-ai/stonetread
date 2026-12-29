//! Loopback-only demo of an editor and a separate live run API on the same runtime.
//! Use a disposable database. Only the scripted provider and a local test tool are registered.
use axum::{Router, http::HeaderMap};
use serde_json::json;
use std::{error::Error, net::Ipv4Addr};
use stonetread::{
    ModelProvider,
    model::{ChatMessage, ModelError, ModelRequest, ModelStream},
    prelude::*,
    testing::ScriptedProvider,
};
use stonetread_admin::{Access, Admin, RunAction, RunApi};

type DemoResult<T> = Result<T, Box<dyn Error>>;

struct Local;
impl ModelProvider for Local {
    fn name(&self) -> &'static str {
        "scripted"
    }

    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        Box::pin(async move {
            let result = request
                .messages()
                .iter()
                .rev()
                .find_map(|m| match m {
                    ChatMessage::Tool { content, .. } => Some(Some(content.as_str())),
                    ChatMessage::User {
                        framework: None, ..
                    } => Some(None),
                    _ => None,
                })
                .flatten();
            let provider = ScriptedProvider::new();
            let answer = if let Some(result) = result {
                provider.then_text(format!("Tool result: {result}"))
            } else if request.tools.iter().any(|t| t.name == "service_status") {
                provider.then_call("service_status", json!({}))
            } else {
                provider.then_text("No service_status tool is enabled.")
            };
            answer.stream(request).await
        })
    }
}

fn builder() -> stonetread::Result<stonetread::RuntimeBuilder> {
    // Shared input schema for the cross-language approval test.
    let schema = json!({
        "type":"object", "properties":{}, "required":[], "additionalProperties":false
    });
    let catalog = AgentCatalog::builder()
        .model("local", "scripted", "offline")
        .tool(
            Tool::builder("service_status")
                .description("Read the demo service status")
                .input_schema(schema)
                .function(|_, _| async { Ok("healthy") })
                .approval(),
        )
        .build()?;
    Ok(Runtime::builder()
        .model_provider(Local)
        .catalog(catalog)
        .require_declared_permissions())
}

async fn runtime() -> DemoResult<Runtime> {
    if let Ok(url) = std::env::var("STONETREAD_RUN_DEMO_MYSQL_URL") {
        #[cfg(not(feature = "mysql"))]
        {
            drop(url);
            return Err("start the demo with --features mysql".into());
        }
        #[cfg(feature = "mysql")]
        {
            let db = url::Url::parse(&url)?;
            if db.scheme() != "mysql"
                || db.host_str() != Some("127.0.0.1")
                || db.path().len() <= 1
                || db.query().is_some()
            {
                return Err("use a dedicated local MySQL database on 127.0.0.1".into());
            }
            let store = MysqlStore::connect(&url).await?;
            store.migrate().await?;
            return Ok(builder()?
                .agent_source(store.agents())
                .store(store)
                .build()
                .await?);
        }
    }
    let store = MemoryStore::new();
    Ok(builder()?
        .agent_source(store.agents())
        .store(store)
        .build()
        .await?)
}

fn bearer(headers: &HeaderMap, token: &str) -> bool {
    headers.get("authorization").is_some_and(|v| v == token)
}

#[tokio::main]
async fn main() -> DemoResult<()> {
    let port = std::env::var("STONETREAD_RUN_DEMO_PORT")
        .unwrap_or_else(|_| "8790".to_owned())
        .parse::<u16>()?;
    let local = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    let runtime = runtime().await?;
    // These public demo identities are for synthetic data on this isolated server only.
    let admin = Admin::from_runtime(runtime.clone(), |h| async move {
        bearer(&h, "Bearer demo-editor")
            .then(|| Access::read(Author::user("editor")).edit().delete())
    })?;
    let runs = RunApi::new(runtime.clone(), |h, action| async move {
        // One local demo user owns all these test conversations. A real host checks
        // the thread and agent in action against its own membership records.
        let allowed = match action {
            RunAction::Create { .. }
            | RunAction::Start { .. }
            | RunAction::ReadThread { .. }
            | RunAction::ReadRun { .. }
            | RunAction::Resume { .. } => bearer(&h, "Bearer demo-user"),
            _ => false,
        };
        allowed.then(|| Author::user("demo"))
    })?;
    let app = Router::new()
        .nest("/admin", admin.router())
        .nest("/api", runs.router());
    println!("http://{}", local.local_addr()?);
    let result = axum::serve(local, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await;
    runtime.shutdown().await;
    result?;
    Ok(())
}
