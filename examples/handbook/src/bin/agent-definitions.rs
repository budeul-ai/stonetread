//! Local API example. The demo identity, model and allowed thread belong to this application.
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::Response,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use stonetread::{
    ErrorCode, Outcome, ResolveError,
    callbacks::BoxFuture,
    definition::{AgentSpecError, AgentStore, CheckedAgent, StoredAgent},
    store::MysqlStore,
};
use stonetread::{
    ModelProvider, Store,
    model::{ModelError, ModelRequest, ModelStream},
    prelude::*,
    testing::ScriptedProvider,
};

#[derive(Clone)]
struct App {
    rt: Runtime,
    definitions: Arc<dyn AgentStore>,
    store: Arc<dyn Store>,
}

type ApiError = (StatusCode, Json<Value>);
type Reply = Result<Json<Value>, ApiError>;

fn error(e: stonetread::Error) -> ApiError {
    let status = match e.code() {
        ErrorCode::AgentAlreadyExists | ErrorCode::AgentRevisionConflict => StatusCode::CONFLICT,
        ErrorCode::AgentNotFound => StatusCode::NOT_FOUND,
        ErrorCode::InvalidArgument | ErrorCode::InvalidId => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, Json(json!({"code":e.code().as_str()})))
}
fn invalid(e: AgentSpecError) -> ApiError {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"code":"INVALID_ARGUMENT","issues":e.issues})),
    )
}

async fn authenticate(request: Request, next: Next) -> Result<Response, StatusCode> {
    if request
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        != Some("Bearer demo-editor")
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(next.run(request).await)
}

fn expected(headers: &HeaderMap) -> Result<&str, ApiError> {
    headers
        .get("if-match")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix('"')?.strip_suffix('"'))
        .ok_or((
            StatusCode::PRECONDITION_REQUIRED,
            Json(json!({"code":"IF_MATCH_REQUIRED"})),
        ))
}

async fn check(app: &App, body: Bytes) -> Result<CheckedAgent, ApiError> {
    let spec = AgentSpec::from_json(body).map_err(invalid)?;
    // Restrict path keys and aliases at the application boundary.
    if !spec
        .key
        .as_str()
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        || spec.model != stonetread::definition::ModelRef::Alias("local".into())
        || !spec.subagents.is_empty()
    {
        return Err((StatusCode::FORBIDDEN, Json(json!({"code":"NOT_ALLOWED"}))));
    }
    app.rt.check_agent(spec).await.map_err(invalid)
}

async fn create(
    State(app): State<App>,
    body: Bytes,
) -> Result<(StatusCode, Json<StoredAgent>), ApiError> {
    let checked = check(&app, body).await?;
    let row = app
        .definitions
        .create(checked, &Author::user("editor"))
        .await
        .map_err(error)?;
    Ok((StatusCode::CREATED, Json(row)))
}
async fn update(
    State(app): State<App>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Reply {
    let checked = check(&app, body).await?;
    if checked.spec().key.as_str() != key {
        return Err(invalid(AgentSpecError::one(
            "key",
            "KEY_MISMATCH",
            "path and body must match",
        )));
    }
    let row = app
        .definitions
        .update(checked, expected(&headers)?, &Author::user("editor"))
        .await
        .map_err(error)?;
    Ok(Json(json!(row)))
}
async fn read(State(app): State<App>, Path(key): Path<String>) -> Reply {
    let key = AgentKey::from(key);
    let row = app
        .definitions
        .get(&key)
        .await
        .map_err(|e| error(e.into()))?
        .ok_or_else(|| error(ResolveError::not_found(&key).into()))?;
    Ok(Json(json!(row)))
}
async fn retire(
    State(app): State<App>,
    Path(key): Path<String>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    app.definitions
        .delete(&key.into(), expected(&headers)?, &Author::user("editor"))
        .await
        .map_err(error)?;
    Ok(StatusCode::NO_CONTENT)
}
async fn history(State(app): State<App>, Path(key): Path<String>) -> Reply {
    Ok(Json(json!(
        app.definitions
            .history(&key.into(), None, 50)
            .await
            .map_err(error)?
    )))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewRun {
    agent: String,
    message: String,
}

async fn run(State(app): State<App>, Json(body): Json<NewRun>) -> Reply {
    let handle = app
        .rt
        .run(
            RunRequest::new("t1", body.agent)
                .message(Message::user(body.message))
                .requested_by(Author::user("editor")),
        )
        .await
        .map_err(error)?;
    let result = handle.wait().await.map_err(error)?;
    if let Outcome::Failed(e) = result.outcome {
        return Err(error(e));
    }
    let row = app.store.run(&handle.run_ref()).await.map_err(error)?;
    let revision = row
        .and_then(|r| r.agent_snapshot)
        .and_then(|s| s.definition_revision);
    Ok(Json(
        json!({"runId":handle.run_ref().run_id,"revision":revision,"text":result.text()}),
    ))
}

// Echo only synthetic instructions to make revision changes easy to verify offline.
struct Local;
impl ModelProvider for Local {
    fn name(&self) -> &'static str {
        "scripted"
    }
    fn stream(&self, request: ModelRequest) -> BoxFuture<'_, Result<ModelStream, ModelError>> {
        Box::pin(async move {
            ScriptedProvider::new()
                .then_text(request.instructions())
                .stream(request)
                .await
        })
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let (store, definitions): (Arc<dyn Store>, Arc<dyn AgentStore>) =
        if let Ok(url) = std::env::var("STONETREAD_HANDBOOK_MYSQL_URL") {
            let db = MysqlStore::connect(&url).await?;
            db.migrate().await?;
            (Arc::new(db.clone()), Arc::new(db.agents()))
        } else {
            let db = MemoryStore::new();
            (Arc::new(db.clone()), Arc::new(db.agents()))
        };
    let rt = Runtime::builder()
        .model_provider(Local)
        .store(store.clone())
        .catalog(
            AgentCatalog::builder()
                .model("local", "scripted", "demo")
                .build()?,
        )
        .agent_source(definitions.clone())
        .agent_policy(|start, _| async move {
            if start.requested_by() == Some(&Author::user("editor")) {
                Ok(())
            } else {
                Err(ResolveError::new("not authorized"))
            }
        })
        .build()
        .await?;
    let app = Router::new()
        .route("/agents", post(create))
        .route("/agents/{key}", get(read).put(update).delete(retire))
        .route("/agents/{key}/history", get(history))
        .route("/threads/t1/runs", post(run))
        .layer(DefaultBodyLimit::max(256 * 1024))
        .layer(middleware::from_fn(authenticate))
        .with_state(App {
            rt: rt.clone(),
            store,
            definitions,
        });
    let port = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "8789".into())
        .parse::<u16>()?;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    println!("http://{}", listener.local_addr()?);
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    rt.shutdown().await;
    Ok(())
}
