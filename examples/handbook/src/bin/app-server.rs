use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::json;
use stonetread::agui;
use stonetread::prelude::*;
use stonetread::testing::{Reply, ScriptedProvider};
use stonetread::{agui::Subscribe, shutdown_signal};

type HttpError = (StatusCode, String);

#[derive(Deserialize)]
struct Cursor {
    after: Option<u64>,
}

// 로컬 데모의 두 토큰은 같은 프로젝트 대화 t1의 참여자다.
async fn member(mut request: Request, next: Next) -> Result<Response, StatusCode> {
    let user = match request
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok())
    {
        Some("Bearer demo-jiyoung") => Author::user("jiyoung").name("지영"),
        Some("Bearer demo-minsu") => Author::user("minsu").name("민수"),
        _ => return Err(StatusCode::UNAUTHORIZED),
    };
    if request.uri().path().split('/').nth(2) != Some("t1") {
        return Err(StatusCode::FORBIDDEN);
    }
    request.extensions_mut().insert(user);
    Ok(next.run(request).await)
}

fn http_error(e: stonetread::Error) -> HttpError {
    let status = match e.code() {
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
    (status, e.code().as_str().to_owned())
}

async fn dispatch(
    runtime: &Runtime,
    thread: &ThreadId,
    input: &agui::RunAgentInput,
    user: Author,
) -> stonetread::Result<()> {
    let received = agui::receive(runtime, thread, input, &user).await?;
    let text = received
        .messages
        .iter()
        .map(Message::text)
        .collect::<Vec<_>>()
        .join("\n");
    let mut agents = [("검색봇", "search"), ("정리봇", "summary")]
        .into_iter()
        .filter_map(|(name, key)| text.find(&format!("@{name}")).map(|at| (at, key)))
        .collect::<Vec<_>>();
    agents.sort_by_key(|(at, _)| *at);
    let mut previous = None;
    for (_, agent) in agents {
        let mut request = RunRequest::new(thread, agent).requested_by(user.clone());
        if let Some(id) = previous {
            request = request.starts_after(id);
        }
        previous = Some(runtime.run(request).await?.run_id);
    }
    Ok(())
}

fn at(after: Option<u64>) -> Subscribe {
    after.map_or_else(Subscribe::join, Subscribe::after)
}

async fn runs(
    State(rt): State<Runtime>,
    Extension(user): Extension<Author>,
    Path(t): Path<ThreadId>,
    Query(cursor): Query<Cursor>,
    agui::Input(body): agui::Input,
) -> Result<agui::Sse, HttpError> {
    let events = agui::subscribe(&rt, &t, at(cursor.after).until_idle())
        .await
        .map_err(http_error)?;
    dispatch(&rt, &t, &body, user).await.map_err(http_error)?;
    Ok(agui::sse(events))
}

async fn messages(
    State(rt): State<Runtime>,
    Extension(user): Extension<Author>,
    Path(t): Path<ThreadId>,
    agui::Input(body): agui::Input,
) -> Result<StatusCode, HttpError> {
    dispatch(&rt, &t, &body, user).await.map_err(http_error)?;
    Ok(StatusCode::ACCEPTED)
}

async fn events(
    State(rt): State<Runtime>,
    Path(t): Path<ThreadId>,
    Query(cursor): Query<Cursor>,
    headers: HeaderMap,
) -> Result<agui::Sse, HttpError> {
    let after = cursor.after.or_else(|| agui::last_event_id(&headers));
    Ok(agui::sse(
        agui::subscribe(&rt, &t, at(after))
            .await
            .map_err(http_error)?,
    ))
}

async fn history(
    State(rt): State<Runtime>,
    Path(t): Path<ThreadId>,
) -> Result<Json<agui::ThreadSnapshot>, HttpError> {
    Ok(Json(agui::snapshot(&rt, &t).await.map_err(http_error)?))
}

async fn stop(State(rt): State<Runtime>, Path(t): Path<ThreadId>) -> Result<StatusCode, HttpError> {
    rt.cancel_thread(&t).await.map_err(http_error)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn status(
    State(rt): State<Runtime>,
    Path((t, run)): Path<(ThreadId, RunId)>,
) -> Result<Json<RunStatus>, HttpError> {
    Ok(Json(
        rt.run_handle(&RunRef::new(t, run))
            .current_status()
            .await
            .map_err(http_error)?,
    ))
}

/// 회의록 게시를 기록한다.
#[tool(approval)]
async fn publish(title: String) -> ToolResult<String> {
    Ok(format!("{title} 게시 완료"))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .script("search", [Reply::text("지난주 회의록을 찾았습니다.")])
        .script(
            "summary",
            [
                Reply::call("publish", json!({"title":"주간 회의록"})),
                Reply::text("회의록을 게시했습니다."),
            ],
        );
    let rt = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model)
        .agent(
            Agent::builder("search")
                .name("검색봇")
                .model("scripted:search")
                .build()?,
        )
        .agent(
            Agent::builder("summary")
                .name("정리봇")
                .model("scripted:summary")
                .tool(publish)
                .build()?,
        )
        .build()
        .await?;
    let app = Router::new()
        .route("/threads/{thread}/runs", post(runs))
        .route("/threads/{thread}/messages", post(messages))
        .route("/threads/{thread}/events", get(events))
        .route("/threads/{thread}", get(history))
        .route("/threads/{thread}/stop", post(stop))
        .route("/threads/{thread}/runs/{run}", get(status))
        .route_layer(middleware::from_fn(member))
        .route(
            "/",
            get(|| async {
                "StoneTread 회의록 데모. 이 페이지의 개발자 콘솔에서 웹 예제를 실행하세요."
            }),
        )
        .with_state(rt.clone());
    let address = "127.0.0.1:18107";
    let listener = tokio::net::TcpListener::bind(address).await?;
    println!("http://{address}");
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            rt.shutdown().await;
        })
        .await?;
    Ok(())
}
