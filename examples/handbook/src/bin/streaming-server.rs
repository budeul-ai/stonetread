use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use serde::Deserialize;
use stonetread::agui;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{ErrorCode, Subscribe, shutdown_signal};

#[derive(Deserialize)]
struct Cursor {
    after: Option<u64>,
}

fn http_error(error: stonetread::Error) -> (StatusCode, String) {
    let status = match error.code() {
        ErrorCode::InvalidId | ErrorCode::InvalidArgument | ErrorCode::RememberNotOffered => {
            StatusCode::BAD_REQUEST
        }
        ErrorCode::AnswerNotAllowed => StatusCode::FORBIDDEN,
        ErrorCode::ThreadNotFound | ErrorCode::RunNotFound => StatusCode::NOT_FOUND,
        ErrorCode::ThreadArchived | ErrorCode::QuestionNotPending => StatusCode::CONFLICT,
        ErrorCode::ThreadDeleted => StatusCode::GONE,
        ErrorCode::ShutDown => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, error.to_string())
}

async fn start(
    State(runtime): State<Runtime>,
    Path(thread): Path<ThreadId>,
    Query(cursor): Query<Cursor>,
    agui::Input(request): agui::Input,
) -> Result<agui::Sse, (StatusCode, String)> {
    let stream = runtime
        .respond_thread(
            &thread,
            "assistant",
            &request,
            &Author::user("demo"),
            cursor.after,
        )
        .await
        .map_err(http_error)?;
    Ok(agui::sse(stream))
}

async fn events(
    State(runtime): State<Runtime>,
    Path(thread): Path<ThreadId>,
    Query(cursor): Query<Cursor>,
    headers: HeaderMap,
) -> Result<agui::Sse, (StatusCode, String)> {
    let after = cursor.after.or_else(|| agui::last_event_id(&headers));
    let at = after.map_or_else(Subscribe::join, Subscribe::after);
    let stream = runtime.subscribe(&thread, at).await.map_err(http_error)?;
    Ok(agui::sse(stream))
}

async fn accept(
    State(runtime): State<Runtime>,
    Path(thread): Path<ThreadId>,
    agui::Input(request): agui::Input,
) -> Result<StatusCode, (StatusCode, String)> {
    let me = Author::user("demo");
    let received = runtime
        .receive(&thread, &request, &me)
        .await
        .map_err(http_error)?;
    if !received.messages.is_empty() {
        let run = RunRequest::new(&thread, "assistant")
            .requested_by(me)
            .client_tools(received.client_tools);
        runtime.run(run).await.map_err(http_error)?;
    }
    Ok(StatusCode::ACCEPTED)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then_text("안녕하세요!")
        .then_text("추가 메시지를 받았습니다.");
    let agent = Agent::builder("assistant").model("scripted").build()?;
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model)
        .agent(agent)
        .build()
        .await?;
    let routes = Router::new()
        .route("/threads/{thread}/runs", post(start))
        .route("/threads/{thread}/events", get(events))
        .route("/threads/{thread}/messages", post(accept))
        .with_state(runtime.clone());
    let address = "127.0.0.1:18086";
    let listener = tokio::net::TcpListener::bind(address).await?;
    println!("http://{address}");
    axum::serve(listener, routes)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            runtime.shutdown().await;
        })
        .await?;
    Ok(())
}
