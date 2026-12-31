//! The HTTP server: the five endpoints of the server page, an answer endpoint for the feed,
//! and a few admin endpoints the scenarios use.

use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use stonetread::agui;
use stonetread::prelude::*;
use stonetread::{ErrorCode, Remember, Subscribe, dispatch::DispatchPlan};

use crate::shop::Shop;

/// The client tools this app lets a screen give to a run.
pub const SCREEN_TOOLS: [&str; 1] = ["confirm_address"];

#[derive(Clone)]
pub struct App {
    pub runtime: Runtime,
    pub shop: Shop,
    pub worker: String,
}

/// The person behind a request. A real app checks a session; this demo trusts `X-User`.
pub struct User {
    pub id: String,
    pub name: Option<String>,
}

impl User {
    pub fn author(&self) -> Author {
        let a = Author::new(format!("user:{}", self.id));
        match &self.name {
            Some(n) => a.name(n.clone()),
            None => a,
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for User {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let id = parts
            .headers
            .get("x-user")
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.is_empty())
            .ok_or(ApiError::Status(
                StatusCode::UNAUTHORIZED,
                "send X-User".into(),
            ))?;
        let name = parts
            .headers
            .get("x-user-name")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        Ok(User {
            id: id.to_owned(),
            name,
        })
    }
}

#[derive(Debug)]
pub enum ApiError {
    Status(StatusCode, String),
    St(stonetread::Error),
    Other(String),
}

impl From<stonetread::Error> for ApiError {
    fn from(e: stonetread::Error) -> Self {
        ApiError::St(e)
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        ApiError::Other(e.to_string())
    }
}

/// The table of the server page "오류를 HTTP 상태로".
pub fn status_of(code: ErrorCode) -> StatusCode {
    match code {
        ErrorCode::InvalidId | ErrorCode::InvalidArgument | ErrorCode::RememberNotOffered => {
            StatusCode::BAD_REQUEST
        }
        ErrorCode::AnswerNotAllowed => StatusCode::FORBIDDEN,
        ErrorCode::ThreadNotFound | ErrorCode::RunNotFound | ErrorCode::ToolCallNotFound => {
            StatusCode::NOT_FOUND
        }
        ErrorCode::QuestionNotPending | ErrorCode::ThreadArchived => StatusCode::CONFLICT,
        ErrorCode::ThreadDeleted => StatusCode::GONE,
        ErrorCode::ShutDown => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, body) = match self {
            ApiError::Status(s, m) => (s, serde_json::json!({"error": m})),
            ApiError::St(e) => (
                status_of(e.code()),
                serde_json::json!({"error": e.message(), "code": e.code().as_str()}),
            ),
            ApiError::Other(m) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::json!({"error": m}),
            ),
        };
        (status, Json(body)).into_response()
    }
}

#[derive(serde::Deserialize)]
pub struct After {
    after: Option<u64>,
    /// `follow=1`: keep the subscription open (a screen watching the thread) instead of
    /// ending it when the thread is idle (output.md "끝나는 방법": "열어 둔다").
    follow: Option<u8>,
}

/// A mention only applies to its own message. Repeated mentions call an agent once.
fn responders(text: &str) -> (&'static str, Option<&'static str>) {
    match (text.find("@support"), text.find("@ops")) {
        (Some(support), Some(ops)) if ops < support => ("ops", Some("support")),
        (Some(_), Some(_)) => ("support", Some("ops")),
        (None, Some(_)) => ("ops", None),
        _ => ("support", None),
    }
}

/// Only use the regular mergeable queue when every candidate targets the same agent.
/// The Store decides which IDs are new under the conversation lock.
fn common_agent(request: &agui::RunAgentInput) -> Option<&'static str> {
    let mut route = None;
    for message in &request.messages {
        let agui::Message::User(user) = message else {
            continue;
        };
        let text = user.content.to_text();
        if text.is_empty() {
            continue;
        }
        let (first, next) = responders(&text);
        if next.is_some() || route.is_some_and(|previous| previous != first) {
            return None;
        }
        route = Some(first);
    }
    // Resumes and client tool results can continue a run without any new message.
    Some(route.unwrap_or("support"))
}

fn route_message(message: &Message, tools: &[agui::Tool]) -> DispatchPlan {
    let (first, next) = responders(message.text());
    let mut plan = DispatchPlan::start(first);
    if first == "support" {
        plan = plan.client_tools(tools.iter().cloned());
    }
    if let Some(agent) = next {
        plan = plan.then_on_success(agent);
        if agent == "support" {
            plan = plan.client_tools(tools.iter().cloned());
        }
    }
    plan
}

async fn join(app: &App, thread: &ThreadId, me: &User) -> Result<(), ApiError> {
    app.shop
        .add_member(thread.as_str(), &format!("user:{}", me.id))
        .await?;
    Ok(())
}

/// Atomically store the input and its reservations, then let the caller open SSE if needed.
async fn take(
    app: &App,
    thread: &ThreadId,
    mut request: agui::RunAgentInput,
    me: &User,
) -> Result<(), ApiError> {
    join(app, thread, me).await?;
    let agent = common_agent(&request);
    // Filter the screen offer before admission so it also applies to continuations.
    request
        .tools
        .retain(|tool| agent != Some("ops") && SCREEN_TOOLS.contains(&tool.name.as_str()));
    if let Some(agent) = agent {
        app.runtime
            .accept_agui(thread, agent, &request, &me.author())
            .await?;
    } else {
        app.runtime
            .dispatch_agui(thread, &request, &me.author(), route_message)
            .await?;
    }
    Ok(())
}

async fn run(
    State(app): State<App>,
    me: User,
    Path(thread): Path<ThreadId>,
    Query(q): Query<After>,
    agui::Input(request): agui::Input,
) -> Result<agui::Sse, ApiError> {
    take(&app, &thread, request, &me).await?;
    let at = match q.after {
        Some(seq) => Subscribe::after(seq),
        None => Subscribe::join(),
    };
    Ok(agui::sse(
        app.runtime.subscribe(&thread, at.until_idle()).await?,
    ))
}

async fn post_message(
    State(app): State<App>,
    me: User,
    Path(thread): Path<ThreadId>,
    agui::Input(request): agui::Input,
) -> Result<StatusCode, ApiError> {
    take(&app, &thread, request, &me).await?;
    Ok(StatusCode::ACCEPTED)
}

async fn events(
    State(app): State<App>,
    me: User,
    Path(thread): Path<ThreadId>,
    Query(q): Query<After>,
    headers: HeaderMap,
) -> Result<agui::Sse, ApiError> {
    join(&app, &thread, &me).await?;
    let at = match q.after.or_else(|| agui::last_event_id(&headers)) {
        Some(seq) => Subscribe::after(seq),
        None => Subscribe::join(),
    };
    // `follow=1` keeps the subscription open, as server.md's events handler now does (D2, fixed
    // in round 2). Without it the stream ends when the thread is idle, which the scenario scripts
    // use to read "everything so far" and stop.
    let at = if q.follow == Some(1) {
        at
    } else {
        at.until_idle()
    };
    Ok(agui::sse(app.runtime.subscribe(&thread, at).await?))
}

async fn history(
    State(app): State<App>,
    me: User,
    Path(thread): Path<ThreadId>,
) -> Result<Json<agui::ThreadSnapshot>, ApiError> {
    join(&app, &thread, &me).await?;
    Ok(Json(app.runtime.snapshot(&thread).await?))
}

async fn stop(
    State(app): State<App>,
    me: User,
    Path(thread): Path<ThreadId>,
) -> Result<StatusCode, ApiError> {
    join(&app, &thread, &me).await?;
    app.runtime.cancel_thread(&thread).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum Choice {
    Once,
    Thread,
    Always,
    Reject,
}

#[derive(serde::Deserialize)]
struct AnswerBody {
    choice: Choice,
    reason: Option<String>,
}

/// Answers one question (the feed's approval card).
async fn answer(
    State(app): State<App>,
    me: User,
    Path((thread, question)): Path<(ThreadId, String)>,
    Json(body): Json<AnswerBody>,
) -> Result<Json<serde_json::Value>, ApiError> {
    join(&app, &thread, &me).await?;
    let a = match body.choice {
        Choice::Once => Answer::approve(question.as_str()),
        Choice::Thread => Answer::approve(question.as_str()).remember(Remember::Thread),
        Choice::Always => Answer::approve(question.as_str()).remember(Remember::Always),
        Choice::Reject => Answer::reject(question.as_str()).reason(body.reason.unwrap_or_default()),
    };
    let continued_run = app.runtime.answer(&thread, [a], &me.author()).await?;
    Ok(Json(
        serde_json::json!({"run_id": continued_run.run_id.to_string(), "status": format!("{:?}", continued_run.status)}),
    ))
}

/// Every stored message, hidden ones too (what an agent knew).
async fn stored(
    State(app): State<App>,
    Path(thread): Path<ThreadId>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let messages = app.runtime.stored_messages(&thread).await?;
    let out: Vec<serde_json::Value> = messages
        .iter()
        .map(|m| {
            serde_json::json!({
                "seq": m.seq,
                "run_id": m.run_id.as_ref().map(ToString::to_string),
                "role": format!("{:?}", m.role),
                "author": m.author.as_ref().map(|a| a.id().to_owned()),
                "visible": m.visible,
                "in_context": m.in_context,
                "for_agent": m.for_agent.as_ref().map(ToString::to_string),
                "incomplete": m.incomplete,
                "tool_call_id": m.tool_call_id.as_ref().map(ToString::to_string),
                "tool_calls": m.tool_calls.iter().map(|c| serde_json::json!({"id": c.id.to_string(), "name": c.name, "arguments": c.arguments})).collect::<Vec<_>>(),
                "bytes": m.content.len(),
                "content": m.content.chars().take(600).collect::<String>(),
            })
        })
        .collect();
    Ok(Json(serde_json::Value::Array(out)))
}

async fn archive(
    State(app): State<App>,
    Path(thread): Path<ThreadId>,
) -> Result<StatusCode, ApiError> {
    app.runtime.archive_thread(&thread).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove(
    State(app): State<App>,
    Path(thread): Path<ThreadId>,
) -> Result<StatusCode, ApiError> {
    app.runtime.delete_thread(&thread).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn set_flag(
    State(app): State<App>,
    Path(name): Path<String>,
    body: String,
) -> Result<StatusCode, ApiError> {
    app.shop.set_flag(&name, Some(body.trim())).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn clear_flag(
    State(app): State<App>,
    Path(name): Path<String>,
) -> Result<StatusCode, ApiError> {
    app.shop.set_flag(&name, None).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn effects(State(app): State<App>) -> Result<Json<serde_json::Value>, ApiError> {
    Ok(Json(
        serde_json::to_value(app.shop.effects().await?).unwrap_or_default(),
    ))
}

async fn feed(
    State(app): State<App>,
    Path(user): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Ok(Json(
        serde_json::to_value(app.shop.feed_for(&user).await?).unwrap_or_default(),
    ))
}

async fn whoami(State(app): State<App>) -> Json<serde_json::Value> {
    Json(serde_json::json!({"worker": app.worker}))
}

async fn last_seq(
    State(app): State<App>,
    Path(thread): Path<ThreadId>,
) -> Result<Json<u64>, ApiError> {
    Ok(Json(app.runtime.last_event_seq(&thread).await?))
}

/// The framework's rows of one thread, read from the same database (scenario tooling only).
async fn admin_runs(
    State(app): State<App>,
    Path(thread): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    use sqlx::Row;
    let Some(pool) = app.shop.mysql_pool() else {
        return Ok(Json(serde_json::json!([])));
    };
    let rows = sqlx::query(
        "SELECT r.run_key, r.agent_key, CAST(r.status AS CHAR), r.attempt, r.failed_attempts, r.lease_owner, \
         r.error_code, r.error_message, CAST(r.finished_at AS CHAR) FROM st_runs r JOIN st_threads t ON r.scope_id = t.id \
         WHERE t.thread_key = ? ORDER BY r.id",
    )
    .bind(&thread)
    .fetch_all(pool)
    .await?;
    let out: Vec<serde_json::Value> = rows
        .iter()
        .map(|r| {
            serde_json::json!({
                "run": r.get::<String, _>(0), "agent": r.get::<String, _>(1), "status": r.get::<String, _>(2),
                "attempt": r.get::<u32, _>(3), "failed_attempts": r.get::<u32, _>(4),
                "owner": r.get::<Option<String>, _>(5), "error_code": r.get::<Option<String>, _>(6),
                "error": r.get::<Option<String>, _>(7), "finished_at": r.get::<Option<String>, _>(8),
            })
        })
        .collect();
    Ok(Json(serde_json::Value::Array(out)))
}

pub fn router(app: App) -> Router {
    Router::new()
        .route("/threads/{thread}", get(history).delete(remove))
        .route("/threads/{thread}/runs", post(run))
        .route("/threads/{thread}/messages", post(post_message))
        .route("/threads/{thread}/events", get(events))
        .route("/threads/{thread}/stop", post(stop))
        .route(
            "/threads/{thread}/questions/{question}/answer",
            post(answer),
        )
        .route("/threads/{thread}/stored", get(stored))
        .route("/threads/{thread}/archive", post(archive))
        .route("/threads/{thread}/last-seq", get(last_seq))
        .route("/admin/flags/{name}", post(set_flag).delete(clear_flag))
        .route("/admin/effects", get(effects))
        .route("/admin/feed/{user}", get(feed))
        .route("/admin/whoami", get(whoami))
        .route("/admin/runs/{thread}", get(admin_runs))
        .with_state(app)
}
