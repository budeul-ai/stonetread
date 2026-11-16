# HTTP 서버에 붙이기

> Python 바인딩은 2026-11-16에 멈췄다. 이 쪽의 Python 코드와 글은 그날까지의 구현과 결정을 적은 것이고, 그 가운데
> 일부는 아직 코드에 없다. 무엇을 돌려 보았는지는 [상태](../status.md)에 있다.

AG-UI 엔드포인트 다섯 개와 run 하나의 상태를 읽는 엔드포인트를 axum과 FastAPI로 만든다. Agent Navigator 서버의 모양이다.
agent가 하나뿐인 서버는 요청을 `Runtime::respond` 한 번으로 받는다([agent가 하나인 서버](#agent가-하나인-서버)).

StoneTread는 HTTP 서버를 갖지 않는다. 앱이 자기 서버(axum, FastAPI)에 엔드포인트를 만들고, 그
안에서 `Runtime`을 부른다. 인증과 "이 사람이 이 대화를 볼 수 있는가"는 앱의 일이다.

필요한 엔드포인트는 다섯이다. 여섯째는 run id만 가진 쪽(다시 연 페이지, 다른 pod의 일)을 위한 것이다.

| 엔드포인트 | 하는 일 | 웹에서 |
| --- | --- | --- |
| `POST /threads/{id}/runs` | 메시지를 받고 run을 시작한다. 클라이언트가 가진 위치 다음의 이벤트를 SSE로 준다. 답할 수 없는 사람의 답이 들어 있으면 403, 기억을 내놓지 않은 질문에 기억하게 답했으면 400 | `agent.runAgent()` |
| `POST /threads/{id}/messages` | run이 도는 중에 온 메시지와 질문의 답을 받고 run을 줄 세운다. SSE 없이 202를 돌려준다. 답할 수 없는 사람의 답이 들어 있으면 403, 기억을 내놓지 않은 질문에 기억하게 답했으면 400 | run이 도는 중에 보낼 때 |
| `GET /threads/{id}/events` | thread에 붙는다. 놓친 것과 도는 run을 SSE로 주고, 그 뒤에 다른 화면이 시작한 run도 준다. 화면이 떠나거나 서버가 닫는다고 알릴 때(`stonetread.closing`)까지 열려 있다 | `agent.connectAgent()` |
| `GET /threads/{id}` | 지금까지의 메시지, 열린 질문, 공유 상태. JSON의 키는 camelCase다(`threadId`, `messages`, `pendingQuestions`, `state`) | 화면을 처음 열 때 |
| `POST /threads/{id}/stop` | 도는 run과 줄 선 run을 멈춘다 | 중지 버튼 |
| `GET /threads/{id}/runs/{run_id}` | run 하나의 지금 상태(`"running"`, `"succeeded"` 같은 문자열). 이 프로세스가 시작하지 않은 run도 store에서 읽는다. 없는 run이면 404 | run id만 가진 화면이나 일 |

## agent가 하나인 서버

agent 하나가 모든 요청에 답하는 서버는 `/runs`를 `Runtime::respond` 한 번으로 받는다. Python에는 아직 `respond`가
없다(Python 바인딩이 멈춰 있다).

**Rust**

```rust
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::post;
use axum::Router;
use stonetread::agui;
use stonetread::prelude::*;

#[derive(Clone)]
struct App {
    runtime: Runtime, // 값싸게 복제되는 핸들이다
    db: Db,
}

#[derive(serde::Deserialize)]
struct After {
    after: Option<u64>, // 클라이언트가 적용한 마지막 순번
}

/// 요청을 받고, assistant의 run을 시작하고, 이어지는 이벤트를 준다.
async fn run(
    State(app): State<App>,
    me: User,
    Path(thread): Path<ThreadId>,
    Query(q): Query<After>,
    agui::Input(request): agui::Input,
) -> Result<agui::Sse, ApiError> {
    app.db.require_member(&thread, &me).await?;
    let events = app.runtime.respond(&thread, "assistant", &request, &me.author(), q.after).await?;
    Ok(agui::sse(events))
}

/// run이 도는 중에 온 메시지와 답을 받는다. 스트림을 주지 않으므로 respond가 아니라 둘을 부른다.
async fn post_message(
    State(app): State<App>,
    me: User,
    Path(thread): Path<ThreadId>,
    agui::Input(request): agui::Input,
) -> Result<StatusCode, ApiError> {
    app.db.require_member(&thread, &me).await?;
    let received = app.runtime.receive(&thread, &request, &me.author()).await?;
    if !received.messages.is_empty() {
        app.runtime
            .run(RunRequest::new(&thread, "assistant")
                .client_tools(received.client_tools)
                .requested_by(me.author()))
            .await?;
    }
    Ok(StatusCode::ACCEPTED)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let db = Db::connect(&std::env::var("DATABASE_URL")?).await?;
    let store = MysqlStore::connect(&std::env::var("DATABASE_URL")?).await?;
    store.migrate().await?;
    let agent = Agent::builder("assistant")
        .model("qwen3.7-plus")
        .instructions("너는 짧고 정확하게 답하는 조수다.")
        .build()?;
    let runtime = Runtime::builder()
        .store(store)
        .model_provider(qwen_cloud()?)
        .agent(agent)
        .build()
        .await?;

    // events, history, stop, run_status는 agent를 고르지 않으므로 아래 서버의 것을 그대로 붙인다.
    let router = Router::new()
        .route("/threads/{thread}/runs", post(run))
        .route("/threads/{thread}/messages", post(post_message))
        .with_state(App { runtime: runtime.clone(), db });

    let listener = tokio::net::TcpListener::bind("0.0.0.0:8080").await?;
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            runtime.shutdown().await;
        })
        .await?;
    Ok(())
}
```

- **`respond`는 세 부름이다.** 요청을 `receive`처럼 저장하고, 요청에 사람의 새 메시지가 있으면 그 agent의 run을
  시작하고, thread가 한가해질 때까지의 이벤트를 준다. run은 화면이 이 요청에 내놓은 도구를 받는다(빈 목록이면 없다).
  `after`가 없으면 스트림은 `join`으로 시작한다.
- **agent는 언제나 이름으로 준다.** 프레임워크는 agent를 고르지 않는다. 그 이름의 agent가 없으면 부름은 성공하고,
  run이 `AGENT_NOT_FOUND`로 실패해 스트림에 `RUN_ERROR`가 나온다. 이름이 id의 규칙에 맞지 않으면 아무것도 저장하기
  전에 `INVALID_ID`다.
- **새 메시지가 없는 요청은 run을 시작하지 않는다.** 답이나 클라이언트 도구의 결과만 실은 요청은 `receive`가 줄
  세운 run이 이어 가고, 두 번 온 같은 요청에는 한 번만 답한다. 스트림은 그래도 받는다.
- **오류는 `?` 하나다.** `ApiError`의 `From`이 [표](#오류를-http-상태로)대로 상태를 고른다. 답할 수 없는 사람의 답은
  403이고, 아무것도 저장되지 않는다.
- **저장과 시작은 두 번의 쓰기다.** 그 사이에 프로세스가 끝나거나 저장소가 실패하면 `respond`는 오류를 돌려주고(끝난
  프로세스는 아무것도 돌려주지 못한다), 메시지는 저장되고, 그 메시지에 답하는 run은 없다. 같은 요청을 다시 보내도 새
  메시지가 없어 run을 시작하지 않는다. 그 메시지는 사람이 다시 쓸 때 thread의 다음 run이 읽는다. 메시지를 답 없이 두면
  안 되는 앱은 `receive`와 `run`을 직접 부르고, `run`이 실패하면 다시 부른다.
- **둘을 직접 부를 때.** `respond`는 agent 하나가 요청 하나에 답하게 한다. 메시지 하나에 agent 여럿이 답하거나, 앱이
  메시지를 보고 agent를 고르거나, run 사이에 순서가 필요하면(`starts_after`), 아래의 서버처럼 `receive`, `run`,
  `subscribe`를 직접 부른다. 화면의 도구 가운데 일부만 넘기거나, run에 스킬이나 run id를 정하거나, 스트림이 없을
  때(`POST /messages`, 위의 `post_message`)도 그렇다.
- 나머지 엔드포인트(`events`, `history`, `stop`, `run_status`)는 agent를 고르지 않으므로 아래 서버의 것과 같다.

## agent가 여럿인 서버

메시지를 보고 누가 답할지를 앱이 고르는 서버다. Agent Navigator가 이렇다.

**Rust**

```rust
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use stonetread::agui::{self, RunAgentInput};
use stonetread::prelude::*;

#[derive(Clone)]
struct App {
    runtime: Runtime, // 값싸게 복제되는 핸들이다
    db: Db,
}

#[derive(serde::Deserialize)]
struct After {
    after: Option<u64>, // 클라이언트가 적용한 마지막 순번
}

/// 요청을 받는다. 답할 수 없는 사람의 답이 들어 있으면 `ANSWER_NOT_ALLOWED`, 기억을 내놓지 않은 질문에
/// "계속"이나 "항상"으로 답했으면 `REMEMBER_NOT_OFFERED`가 오고, 요청의 것은 메시지까지 아무것도 저장되지 않는다.
/// 승인은 기본으로 물은 run을 시킨 사람이나 toolset 계정의 주인이 한다.
async fn receive(app: &App, thread: &ThreadId, request: &RunAgentInput, me: &User) -> Result<Received, ApiError> {
    match app.runtime.receive(thread, request, &me.author()).await {
        Ok(received) => Ok(received),
        Err(e) if matches!(e.code(), ErrorCode::AnswerNotAllowed) => {
            Err(ApiError::Forbidden("이 질문에 답할 수 없습니다"))
        }
        Err(e) if matches!(e.code(), ErrorCode::RememberNotOffered) => {
            Err(ApiError::BadRequest("이 질문은 기억하게 답할 수 없습니다"))
        }
        Err(e) => Err(e.into()),
    }
}

/// 메시지를 받고, 답할 agent의 run을 시작하고, 이어지는 이벤트를 준다.
/// 본문은 `agui::Input`으로 읽는다. 그냥 serde인 `Json`은 클라이언트가 보내는 본문 가운데
/// 라이브러리가 받는 것(`forwardedProps: null`이 적힌 것, `Content-Type`이 없는 것)을 받지 않는다.
async fn run(
    State(app): State<App>,
    me: User,
    Path(thread): Path<ThreadId>,
    Query(q): Query<After>,
    agui::Input(request): agui::Input,
) -> Result<agui::Sse, ApiError> {
    app.db.require_member(&thread, &me).await?;

    // 요청을 통째로 받는다. 질문의 답, 클라이언트 도구의 결과, 새 메시지를 저장하고,
    // 답과 결과로 이어 갈 run은 줄에 세운다. 어느 agent가 답할지는 정하지 않는다.
    // me.author()는 서버가 확인한 사람이다. id와 이름을 함께 갖고, 메시지에 그대로 저장된다.
    let received = receive(&app, &thread, &request, &me).await?;

    // 사람의 새 메시지에 누가 답할지는 앱이 정한다. run에는 메시지를 주지 않으므로 requested_by를 준다.
    for agent in app.db.responders(&thread, &received.messages).await? {
        app.runtime
            .run(RunRequest::new(&thread, agent)
                .client_tools(received.client_tools.clone())
                .requested_by(me.author()))
            .await?;
    }

    // 클라이언트가 가진 위치에서 시작해, 이 요청이 일으킨 일이 끝날 때까지의 이벤트.
    // 위치를 보내지 않았으면 join으로 지금 상태 전체부터 준다. 연결이 끊겨도 run은 계속된다.
    let at = match q.after {
        Some(seq) => Subscribe::after(seq),
        None => Subscribe::join(),
    };
    Ok(agui::sse(app.runtime.subscribe(&thread, at.until_idle()).await?))
}

/// run이 도는 중에 사람이 보낸 메시지와 질문의 답을 받는다. SSE는 없다.
async fn post_message(
    State(app): State<App>,
    me: User,
    Path(thread): Path<ThreadId>,
    agui::Input(request): agui::Input,
) -> Result<StatusCode, ApiError> {
    app.db.require_member(&thread, &me).await?;
    let received = receive(&app, &thread, &request, &me).await?;
    // received.answers: 질문의 답으로 읽은 메시지. 물은 agent에게 이미 갔다.
    // received.messages: 보통 메시지. 누가 답할지는 앱이 정한다.
    for agent in app.db.responders(&thread, &received.messages).await? {
        // 같은 사람이 시킨 그 agent의 run이 돌고 있으면, 이 run은 그 run의 다음 단계에 합쳐진다.
        app.runtime
            .run(RunRequest::new(&thread, agent)
                .client_tools(received.client_tools.clone())
                .requested_by(me.author()))
            .await?;
    }
    Ok(StatusCode::ACCEPTED) // 뒤의 일은 이 화면에 이미 열린 스트림으로 온다
}

/// thread에 붙는다. 다른 화면이 시작한 run도 여기로 온다.
async fn events(
    State(app): State<App>,
    me: User,
    Path(thread): Path<ThreadId>,
    Query(q): Query<After>,
    headers: HeaderMap,
) -> Result<agui::Sse, ApiError> {
    app.db.require_member(&thread, &me).await?;
    // ?after=가 없으면, 브라우저의 EventSource가 다시 붙을 때 싣는 Last-Event-ID를 위치로 읽는다.
    let at = match q.after.or_else(|| agui::last_event_id(&headers)) {
        Some(seq) => Subscribe::after(seq), // 끊겼다 돌아왔다
        None => Subscribe::join(),          // 처음 붙는다
    };
    // until_idle을 붙이지 않는다. 열어 두어야 다른 화면이 나중에 시작한 run도 받는다.
    Ok(agui::sse(app.runtime.subscribe(&thread, at).await?))
}

/// 화면을 처음 열 때 읽는 것.
async fn history(
    State(app): State<App>,
    me: User,
    Path(thread): Path<ThreadId>,
) -> Result<Json<agui::ThreadSnapshot>, ApiError> {
    app.db.require_member(&thread, &me).await?;
    Ok(Json(app.runtime.snapshot(&thread).await?))
}

async fn stop(State(app): State<App>, me: User, Path(thread): Path<ThreadId>) -> Result<(), ApiError> {
    app.db.require_member(&thread, &me).await?;
    app.runtime.cancel_thread(&thread).await?;
    Ok(())
}

/// run 하나의 지금 상태. run id만 가진 쪽(다시 연 페이지, 다른 pod의 일)이 읽는다.
async fn run_status(
    State(app): State<App>,
    me: User,
    Path((thread, run)): Path<(ThreadId, RunId)>,
) -> Result<Json<RunStatus>, ApiError> {
    app.db.require_member(&thread, &me).await?;
    // 이 프로세스가 시작하지 않은 run도 store에서 읽는다. 없는 run은 RUN_NOT_FOUND(404)다.
    let handle = app.runtime.run_handle(&RunRef::new(thread, run)).await?;
    // status는 handle을 만들 때 읽은 것이다. 끝나기를 기다리는 handler는 handle.wait()를 쓴다.
    Ok(Json(handle.status))
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let db = Db::connect(&std::env::var("DATABASE_URL")?).await?;
    let gate_db = db.clone();
    // connect는 스키마를 올리지 않는다. migrate는 아직 올리지 않은 것만 올린다.
    let store = MysqlStore::connect(&std::env::var("DATABASE_URL")?).await?;
    store.migrate().await?;
    let runtime = Runtime::builder()
        .store(store)
        .model_provider(qwen_cloud()?)
        .agent_resolver(Instances::new(db.clone())) // 앱이 run마다 agent를 조립한다
        .observer("feed", Feed::new(db.clone()))    // observer는 이름으로 등록한다
        .data(db.clone())
        // 앱의 gate. 모든 도구 호출이 지나간다. 묻게 하거나 거절할 수만 있고, 도구가 묻는 것을 열지 못한다.
        .gate(move |_call: ToolCall, cx: ToolContext| {
            let db = gate_db.clone();
            async move {
                match cx.requested_by() {
                    Some(who) if db.is_member(cx.thread_id(), who).await => Gate::Open,
                    _ => Gate::deny("이 thread의 참여자가 시킨 일이 아니다"),
                }
            }
        })
        .build()
        .await?;

    let router = Router::new()
        .route("/threads/{thread}", get(history))
        .route("/threads/{thread}/runs", post(run))
        .route("/threads/{thread}/runs/{run}", get(run_status))
        .route("/threads/{thread}/messages", post(post_message))
        .route("/threads/{thread}/events", get(events))
        .route("/threads/{thread}/stop", post(stop))
        .with_state(App { runtime: runtime.clone(), db });

    let listener = tokio::net::TcpListener::bind("0.0.0.0:8080").await?;
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            // prelude의 stonetread::shutdown_signal(). SIGTERM이나 Ctrl-C가 오면 끝난다. 앱이 따로 쓰지 않는다.
            shutdown_signal().await;
            // HTTP 서버가 멈추기 전에 부른다. 이 pod의 구독을 먼저 끝내서 열린 SSE 응답을 닫고,
            // 돌리던 run을 내려놓는다(다른 pod가 바로 가져간다).
            runtime.shutdown().await;
        })
        .await?;
    Ok(())
}
```

**Python**

```python
import os
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager

from fastapi import Depends, FastAPI, Header, HTTPException, Request
from fastapi.responses import JSONResponse, StreamingResponse
from stonetread import (
    SSE_HEADERS,
    AnswerNotAllowedError,
    Gate,
    InvalidArgumentError,
    InvalidIdError,
    MysqlStore,
    Received,
    RememberNotOfferedError,
    Runtime,
    StoneTreadError,
    qwen_cloud,
)


@asynccontextmanager
async def lifespan(app: FastAPI) -> AsyncIterator[None]:
    db = await Db.connect(os.environ["DATABASE_URL"])

    async def app_gate(call, ctx):
        # 앱의 gate. 모든 도구 호출이 지나간다. 묻게 하거나 거절할 수만 있고, 도구가 묻는 것을 열지 못한다.
        who = ctx.requested_by
        if who is None or not await db.is_member(ctx.thread_id, who):
            return Gate.deny("이 thread의 참여자가 시킨 일이 아니다")
        return Gate.open()

    store = MysqlStore(os.environ["DATABASE_URL"])
    await store.migrate()  # 아직 올리지 않은 스키마만 올린다. 이미 올라가 있으면 아무것도 하지 않는다
    async with Runtime(
        store=store,
        model_providers=[qwen_cloud()],
        agent_resolver=Instances(db),  # 앱이 run마다 agent를 조립한다
        observers={"feed": Feed(db)},  # observer는 이름으로 등록한다
        data={"db": db},
        gate=app_gate,
        handle_signals=True,           # SIGTERM을 받으면 바로 구독을 끝내고 run을 내려놓는다
    ) as runtime:
        app.state.db, app.state.runtime = db, runtime
        yield


app = FastAPI(lifespan=lifespan)

# 아래 "오류를 HTTP 상태로"의 표. Rust의 ApiError가 하는 일이다. 표에 없는 코드는 서버의 잘못이라 500이다.
STATUS = {"INVALID_ID": 400, "INVALID_ARGUMENT": 400, "REMEMBER_NOT_OFFERED": 400,
          "ANSWER_NOT_ALLOWED": 403, "THREAD_NOT_FOUND": 404, "RUN_NOT_FOUND": 404,
          "QUESTION_NOT_PENDING": 409, "THREAD_ARCHIVED": 409, "THREAD_DELETED": 410,
          "SHUT_DOWN": 503}


@app.exception_handler(StoneTreadError)
async def stonetread_error(request: Request, error: StoneTreadError) -> JSONResponse:
    return JSONResponse({"code": error.code, "message": error.message}, status_code=STATUS.get(error.code, 500))


def sse(chunks: AsyncIterator[bytes]) -> StreamingResponse:
    # Rust의 응답과 같은 헤더(cache-control, x-accel-buffering)다. 프록시가 스트림을 모아 두지 않게 한다.
    return StreamingResponse(chunks, media_type="text/event-stream", headers=SSE_HEADERS)


async def receive(runtime: Runtime, thread: str, request: Request, me: User) -> Received:
    """답할 수 없는 답이나 기억을 내놓지 않은 질문에 기억하게 한 답이 있으면 아무것도 저장되지 않는다."""
    # 본문을 바이트로 넘긴다. request: dict로 받으면 FastAPI가 JSON Content-Type이 없는 본문에
    # handler를 부르기도 전에 422로 답한다. Rust의 agui::Input처럼 그런 본문도 읽는다.
    body = await request.body()
    try:
        return await runtime.receive(thread, body, by=me.author)  # 확인한 사람. id와 이름
    except AnswerNotAllowedError:
        raise HTTPException(403, "이 질문에 답할 수 없습니다")
    except RememberNotOfferedError:
        raise HTTPException(400, "이 질문은 기억하게 답할 수 없습니다")
    except (InvalidIdError, InvalidArgumentError) as e:
        # 읽지 못하는 본문이나 틀린 id. Rust의 agui::Input도 400이다. 까닭을 함께 돌려준다
        raise HTTPException(400, f"AG-UI 요청이 아닙니다: {e}")


@app.post("/threads/{thread}/runs")
async def run(thread: str, request: Request, after: int | None = None, me: User = Depends(current_user)):
    """메시지를 받고, 답할 agent의 run을 시작하고, 이어지는 이벤트를 준다."""
    db, runtime = app.state.db, app.state.runtime
    await db.require_member(thread, me)

    # 요청을 통째로 받는다. 질문의 답, 클라이언트 도구의 결과, 새 메시지를 저장하고,
    # 답과 결과로 이어 갈 run은 줄에 세운다. 어느 agent가 답할지는 정하지 않는다.
    received = await receive(runtime, thread, request, me)

    # 사람의 새 메시지에 누가 답할지는 앱이 정한다.
    for agent in await db.responders(thread, received.messages):
        await runtime.run(thread, agent, client_tools=received.client_tools, requested_by=me.author)

    # 클라이언트가 가진 위치에서 시작해, 이 요청이 일으킨 일이 끝날 때까지의 이벤트.
    # after가 없으면 join으로 지금 상태 전체부터 준다. 연결이 끊겨도 run은 계속된다.
    return sse(runtime.sse(thread, after=after, until_idle=True))


@app.post("/threads/{thread}/messages", status_code=202)
async def post_message(thread: str, request: Request, me: User = Depends(current_user)):
    """run이 도는 중에 사람이 보낸 메시지와 질문의 답을 받는다. SSE는 없다."""
    db, runtime = app.state.db, app.state.runtime
    await db.require_member(thread, me)
    received = await receive(runtime, thread, request, me)
    # received.answers: 질문의 답으로 읽은 메시지. 물은 agent에게 이미 갔다.
    # received.messages: 보통 메시지. 누가 답할지는 앱이 정한다.
    for agent in await db.responders(thread, received.messages):
        # 같은 사람이 시킨 그 agent의 run이 돌고 있으면, 이 run은 그 run의 다음 단계에 합쳐진다.
        await runtime.run(thread, agent, client_tools=received.client_tools, requested_by=me.author)
    # 뒤의 일은 이 화면에 이미 열린 스트림으로 온다


@app.get("/threads/{thread}/events")
async def events(
    thread: str,
    after: int | None = None,
    last_event_id: str | None = Header(None),  # Last-Event-ID 헤더
    me: User = Depends(current_user),
):
    """thread에 붙는다. 다른 화면이 시작한 run도 여기로 온다."""
    await app.state.db.require_member(thread, me)
    # ?after=가 없으면, 브라우저의 EventSource가 다시 붙을 때 싣는 Last-Event-ID를 위치로 읽는다.
    value = (last_event_id or "").strip()
    if after is None and value.isascii() and value.isdigit():
        after = int(value)
    # until_idle을 주지 않는다. 열어 두어야 다른 화면이 나중에 시작한 run도 받는다.
    return sse(app.state.runtime.sse(thread, after=after))


@app.get("/threads/{thread}")
async def history(thread: str, me: User = Depends(current_user)):
    """화면을 처음 열 때 읽는 것."""
    await app.state.db.require_member(thread, me)
    return await app.state.runtime.snapshot(thread)  # Rust의 응답과 같은 camelCase JSON의 dict. 그대로 돌려준다


@app.post("/threads/{thread}/stop")
async def stop(thread: str, me: User = Depends(current_user)):
    await app.state.db.require_member(thread, me)
    await app.state.runtime.cancel_thread(thread)


@app.get("/threads/{thread}/runs/{run_id}")
async def run_status(thread: str, run_id: str, me: User = Depends(current_user)):
    """run 하나의 지금 상태. run id만 가진 쪽(다시 연 페이지, 다른 pod의 일)이 읽는다."""
    await app.state.db.require_member(thread, me)
    # 이 프로세스가 시작하지 않은 run도 store에서 읽는다. 없는 run의 RunNotFoundError는 위의 처리기가 404로 바꾼다
    handle = await app.state.runtime.run_handle(thread, run_id)
    return handle.status  # "running" 같은 문자열. 끝나기를 기다리려면 await handle.wait()
```

## 한 요청이 지나가는 길

`POST /threads/t1/runs?after=41`에 "@검색봇 지난주 회의록 찾아 줘"가 왔을 때다. 이 화면은 41번
이벤트까지 적용했다.

1. `receive`는 질문의 답, 기다리던 클라이언트 도구의 결과, thread에 없는 사람의 메시지만 받는다. 이번에는
   새 사용자 메시지 하나다. 클라이언트가 함께 보낸 나머지 메시지는 버린다.
2. `receive`가 그 메시지를 thread에 저장한다. 글쓴이는 요청이 주장한 값이 아니라 서버가 확인한
   사람(`by`)이고, 그 사람의 이름도 함께 저장된다.
3. 앱이 `received.messages`를 보고 답할 agent를 고른다. 호명된 검색봇 하나다.
4. `run`이 검색봇의 run을 만든다. 이 thread에 도는 run이 없으니 바로 시작한다.
5. 응답은 42번부터다. 방금 저장한 메시지와 검색봇의 run이 차례로 나온다. run이 끝나고, 지금 시작할 수
   있는 run이 없고, 끝난 run의 observer를 한 번씩 불러 보았으면 thread가 한가하다. 그때
   스트림이 끝난다(`until_idle`).

`after`가 없으면 응답은 `join`으로 시작한다. 지금 상태 전체를 먼저 받고 그 뒤를 받는다. 화면이 이미
가진 것을 다시 받으면 글자가 두 번 붙으므로, 위치를 아는 화면은 언제나 보낸다.

agent가 하나인 서버에서는 1부터 5까지가 `respond` 안에서 일어난다. 3번의 agent는 handler가 준 이름이고, 사람의 새
메시지가 있을 때만 run이 생긴다.

요청에 질문의 답이나 클라이언트 도구의 결과가 있었다면, `receive`가 그것도 저장하고 그 도구를 부른
agent의 run을 줄에 세운다. 답은 저장하기 전에 확인한다. 답한 사람(`by`)이 그 질문에 답할 수 없으면(기본은 물은
run을 시킨 사람, toolset 계정의 주인이 있으면 그 주인) 요청의 것은 새 메시지까지 아무것도 저장되지 않고
`ANSWER_NOT_ALLOWED`가 온다. 기억을 내놓지 않은 질문에 "계속"이나 "항상"으로 답했어도 요청 전체를 받지 않고
`REMEMBER_NOT_OFFERED`가 온다. 핸들러는 앞의 것을 403으로, 뒤의 것을 400으로 바꾼다. 더는 열려 있지 않은 질문을
가리키는 답은 건너뛰고(`received.skipped_answers`) 나머지를 받는다. `answer()`도 같은 확인을 한다. 같은 사람이 시킨 그 agent의 run이 이미 줄 서 있었다면 그 run이다. handle은
`received.continued`에 있다. 답과 결과와 새 메시지가 한 요청에 함께 와도 하나도 빠지지 않는다.

같은 thread를 연 다른 화면은 `GET /threads/t1/events`로 같은 이벤트를 같은 순번으로 받는다.

### 요청의 본문

`/runs`와 `/messages`의 본문은 AG-UI의 `RunAgentInput`이다. `threadId`, `runId`, `messages`가 있어야 한다. 표준
클라이언트는 셋을 언제나 보내고, 서버는 앞의 둘을 보지 않는다(thread는 경로의 것이고, 응답의 run은 서버의 id를
갖는다). `forwardedProps`와 `state`가 `null`이면 없는 것으로 읽는다. `agui::Input`은 본문을 16 MiB까지 읽는다. 그보다 큰 본문을 받을 route는
`.layer(Extension(agui::InputLimit::mib(n)))`로 한도를 바꾼다. 한도를 넘는 본문에는 413으로 답한다.

응답의 `runId` 가운데 둘은 선 위에만 있고 빈칸을 품는다. 감싸는 run의 `news <uuid>`와 따라잡기의
`catch-up <thread> <위치>`다. 둘 다 StoneTread가 저장하는 run이 아니다([출력부](../design/output.md#run이-아닌-소식)).
화면이 `runId`를 URL이나 로그의 키에 넣는다면 인코딩한다.

화면의 승인 카드에서 온 답은 `resume`에 실려 온다. 열린 interrupt 하나에 항목 하나다.

```json
{
  "threadId": "t-1",
  "runId": "r-7",
  "messages": [],
  "resume": [
    {"interruptId": "<question id>", "status": "resolved", "payload": {"approved": true, "remember": "thread"}}
  ]
}
```

- `interruptId`는 질문의 id다(`PendingQuestion`의 `id`).
- `"status": "cancelled"`인 항목은 건너뛴다. 아무것에도 답하지 않고, 질문은 열린 채다.
- 승인은 `{"approved": true}`다. 기억하게 내놓은 질문이면 `"remember": "thread"`나 `"always"`를 더할 수 있다.
  `{"approved": false}`는 거절이고 `"reason"`을 함께 실을 수 있다. `resolved`인데 `payload`가 없으면 승인을 거절한
  것이다.
- 표준 클라이언트는 열린 interrupt마다 항목을 하나씩 보낸다. 두 agent의 승인이 열려 있을 때 하나에 답하면 다른
  하나는 `cancelled`로 온다. 그래서 `cancelled`를 거절로 읽지 않는다.

## 오류를 HTTP 상태로

`Runtime`의 부름이 돌려주는 오류 가운데 요청을 보낸 쪽의 잘못인 것과, 이 예제의 `ApiError`가 바꾸는 HTTP
상태다. 나머지는 서버의 잘못이라 500이다.

| 코드 | 어디서 | 상태 |
| --- | --- | --- |
| `INVALID_ID`, `INVALID_ARGUMENT` | 모든 부름 | 400 |
| `REMEMBER_NOT_OFFERED` | `receive`, `respond`, `answer` | 400 |
| `ANSWER_NOT_ALLOWED` | `receive`, `respond`, `answer` | 403 |
| `THREAD_NOT_FOUND`, `RUN_NOT_FOUND` | `cancel`, `run_handle`, run handle에서 읽기 | 404 |
| `QUESTION_NOT_PENDING` | `answer` | 409 |
| `THREAD_ARCHIVED` | `run`, `receive`, `respond`, `append`, `answer` | 409 |
| `THREAD_DELETED` | `run`, `receive`, `respond`, `subscribe`, `snapshot` | 410 |
| `SHUT_DOWN` | 이 프로세스가 `shutdown()`을 마친 뒤, 실행부가 필요한 모든 부름 | 503 |
| 그 밖 | | 500 |

Python은 위의 `STATUS`와 `StoneTreadError`의 처리기 하나로 같은 표를 쓴다. 예외마다 `code`가 있다. handler가 직접
잡는 것(`receive`의 403과 400)은 그 handler의 글로 답한다. 스트림을 여는 데 실패한 것(`THREAD_DELETED`,
`SHUT_DOWN`)도 `runtime.sse(..)`를 부를 때 일어나서, 응답이 시작되기 전에 이 처리기가 410과 503으로 바꾼다.

앱의 hook(resolver, `ContextSource`, 스킬을 가져오는 함수, 인증 정보 함수, gate, `may_answer`, observer)이 실패하면
화면이 읽는 글은 정해져 있다. 자기 글을 밖으로 싣는 것은 `StoneTreadError`와 `ToolError`뿐이다. Python에서 그 밖의
예외는 `"<hook> failed with <ClassName> (details in the server log, ref <8 hex>)"`가 된다(run의 `RUN_ERROR` 같은 데서).
예외의 글과 traceback은 같은 ref로 서버의 로그에 있다([운영](operations.md#로그)). 도구는 다르다. 도구가 던진 것은
모델이 읽는다([도구 만들기](tools.md)).

아무도 쓴 적이 없는 thread의 `cancel_thread`는 멈출 것이 없으니 `Ok(())`이고, 그 thread의 `snapshot`과
`subscribe`는 빈 thread를 준다. 그래서 화면을 처음 연 사람이 중지를 눌러도 404가 되지 않는다. `SHUT_DOWN`은
배포로 내려가는 pod의 것이다. 503을 받은 클라이언트는 다른 pod로 다시 보낸다([운영](operations.md#내릴-때)).

### 스트림이 닫힐 때

- **서버가 내려갈 때.** `shutdown()`이 이 pod의 구독을 끝내면, 열린 SSE 응답은 `CUSTOM` `stonetread.closing`
  (`{"reason": "shutdown", "lastEventSeq": <위치>}`)을 보내고 끝난다. 화면은 `Last-Event-ID`로 다시 붙고, 다른 pod가
  답한다. 내려가는 동안 새로 연 `/events`나 `/runs`의 스트림은 503이다(`SHUT_DOWN`).
- **thread를 지웠을 때.** 그 thread의 스트림은 `"reason": "thread_deleted"`로 끝난다. 다시 붙으면 410이다. 지운 pod에
  붙은 화면은 지우기 앞의 이벤트를 먼저 받는다. 다른 pod에 붙은 화면은 마지막 이벤트 없이 닫기만 받을 수 있다. 그
  pod가 따라 읽기 전에 지우기가 이벤트를 지우기 때문이고, 지우기의 한계다.
- **말없이 끊길 때.** 죽은 pod는 아무것도 보내지 못한다. 그래서 `/events`의 스트림이 끝나거나, run 요청의 스트림이
  run 안에서 끝나면 화면은 다시 붙는다.

## 일하는 중에 보내기

검색봇이 도는 중에 사람이 "작년 것도"라고 더 쓰거나, agent가 기다리지 않고 물은 질문에 답할 때다.
이때 화면은 `runAgent()`를 또 부르지 않고 `POST /threads/{id}/messages`로 보낸다. run이 도는 중에
표준 클라이언트의 `runAgent()`를 또 부르면 요청은 둘 다 나가지만, 먼저 시작한 run이 끝날 때 자기가 알던
메시지 목록으로 덮어써서 두 번째 메시지와 그 답이 화면에서 사라진다. `isRunning`도 먼저 run이 도는
중에 false가 된다. 실제 클라이언트로 확인했다
([도는 run에 온 입력과 기다리지 않는 질문](../design/mid-run-input.md#일하는-중에-화면이-보내는-방법)).

- **받는 것은 `/runs`와 같다.** 요청의 모양도 `RunAgentInput`이고(본문은 같은 `agui::Input`으로 읽는다) `receive`와 `run`을 부르는 것도 같다.
  다른 것은 SSE를 돌려주지 않는다는 것뿐이다. 그 화면에는 이미 열린 스트림(자기가 시작한 run의 응답이나
  thread 구독)이 있어서, 보낸 메시지와 그 뒤의 일은 그 스트림으로 온다. agent가 하나인 서버의 `/messages`도
  `respond`가 아니라 `receive`와, 새 메시지가 있을 때의 `run`이다(위의 `post_message`).
- **`received.answers`와 `received.messages`.** 메시지의 `metadata.stonetread.questionId`에 질문의 id가
  실려 있으면 `receive`가 그것을 답으로 읽는다. 답은 프레임워크가 물은 agent에게 전하므로 앱이 할 일이
  없다(`answers`). 나머지는 보통 메시지이고, 누가 답할지는 앱이 고른다(`messages`).
- **도는 run이 다음 단계에서 읽는다.** 같은 사람이 같은 agent에게 더 보낸 메시지와, 그 agent가 물은 질문의
  답은 도는 run이 모델을 부르기 직전에 읽는다. 그 메시지로 줄 선 run은 `merged`가 되고 시작하지 않는다.
  다른 사람의 요청은 합치지 않고 차례를 기다린다([결정 G, I](../design/decisions.md)). 자세한 것은
  [여러 agent가 있는 thread](multi-agent.md#돌고-있는-agent를-다시-부를-때)에 있다.

## 웹에서

웹은 표준 `HttpAgent`를 상속해 `run()`과 `connect()`를 바꾼다. 둘 다 SSE를 직접 읽어서 언제나 자기
위치를 안다. 표준 파서는 `id:` 줄을 버리기 때문이다. 화면이 열려 있는 동안 thread 구독을 열어 두고,
`isRunning`은 `RUN_STARTED`와 `RUN_FINISHED`로 직접 켜고 끈다([결정 F](../design/decisions.md)). 사람이
보낼 때는 `isRunning`을 보고 `runAgent()`와 `POST /threads/{id}/messages` 가운데 하나를 고른다. 표준
클라이언트가 스트림에 두는 제약과 그에 따른 연결 방식은 [출력부](../design/output.md)에 적었다.

```ts
class ThreadAgent extends HttpAgent {
  private lastSeq = 0;

  // runAgent()가 부른다. POST /threads/{id}/runs 에 가진 위치를 실어 보낸다.
  run(request: RunAgentInput): Observable<BaseEvent> {
    const init = { method: "POST", body: JSON.stringify(request) };
    return readSse(`${base}/threads/${request.threadId}/runs${this.at()}`, init, this.remember);
  }

  // connectAgent()가 부른다. thread에 붙어 놓친 것과 도는 run을 받는다.
  protected connect(request: RunAgentInput): Observable<BaseEvent> {
    return readSse(`${base}/threads/${request.threadId}/events${this.at()}`, {}, this.remember);
  }

  private at = () => (this.lastSeq ? `?after=${this.lastSeq}` : "");
  private remember = (seq: number) => {
    this.lastSeq = seq;
  };
}
```

## 이 예제가 설계에 요구하는 것

- **요청을 받는 일은 프레임워크가 한다.** AG-UI 클라이언트는 자기가 가진 메시지를 매번 전부
  보낸다. 그 가운데 무엇이 새것인지, 질문의 답인지, 도구 결과인지 가리는 일은 모든 앱이 똑같이 해야
  한다. 셋이 한 요청에 함께 올 수 있어서(CopilotKit은 승인의 답과 클라이언트 도구의 결과를 한 요청에
  보낸다) 따로 처리하면 하나를 놓친다. 그래서 요청을 통째로 받는 `receive` 하나로 둔다.
- **누가 답할지는 앱이 정한다.** 프레임워크는 호명 규칙을 모른다. `receive`는 저장만 하고 run을
  고르지 않는다. agent가 하나여도 handler가 그 이름을 준다. `respond`도 고르지 않는다.
- **질문에 답해도 되는 사람은 프레임워크가 본다.** 화면의 승인 카드에서 온 답(`resume`)과 앱의 답
  엔드포인트에서 온 답(`answer()`)이 같은 확인을 지난다. 안 되는 답이 든 요청은 통째로 받지 않으므로, 핸들러는
  `ANSWER_NOT_ALLOWED`를 403으로, `REMEMBER_NOT_OFFERED`를 400으로 바꾸기만 한다. 규칙을 바꾸려면 `Runtime`에 `may_answer`를 준다.
- **모든 도구 호출이 앱의 gate를 지난다.** 이 앱은 thread의 참여자가 시킨 일만 도구를 쓰게 한다. 앱의 gate는
  묻게 하거나 거절할 수만 있고, 거절하면 이유가 모델에게 가고 run은 계속된다. toolset 도구를 여는 것은 toolset의
  gate다([스킬과 toolset 쓰기](skills-and-toolsets.md)).
- **응답 스트림은 thread 구독이다.** "클라이언트가 가진 위치 다음부터, thread가 한가해질 때까지"라는
  구독일 뿐이라, 메시지 하나가 agent 둘을 불러도 응답 하나에 차례로 나온다.
  위치는 클라이언트가 보낸다. 서버가 짐작하면 화면이 가진 것을 다시 보내거나 빠뜨린다.
- **일하는 중에 온 것은 따로 받는다.** run이 도는 중에 `runAgent()`를 또 부르면 화면에서 메시지가
  사라진다. 그래서 SSE 없는 `POST /threads/{id}/messages`가 있고, 뒤의 일은 이미 열린 스트림으로 온다.
- **observer는 이름으로 등록한다.** 끝난 run을 observer마다 따로 알리고 다시 시도하기 때문이다.
- **`shutdown`은 HTTP 서버보다 먼저 부른다.** 이 pod의 구독을 끝내야 열린 SSE 응답이 닫히고, HTTP
  서버가 기다릴 것이 없어진다. axum에서는 `with_graceful_shutdown` 안에서 부른다. uvicorn은 열린
  연결이 닫힌 뒤에야 lifespan을 나가므로, Python에서는 `handle_signals=True`가 신호를 받는 즉시
  `shutdown`을 시작하고 그다음 원래의 신호 처리기를 부른다.
- **run은 id로 다시 잡는다.** 다시 연 페이지나 다른 pod는 run을 시작할 때 받은 handle을 갖지 않는다.
  `run_handle`은 store를 한 번 읽어, 어느 프로세스가 시작한 run이든 handle을 준다. `current_status()`와 `wait()`도
  그 handle로 쓴다. 읽기만 하므로 `shutdown()` 뒤에도 된다(`wait()`는 그때 끝난 run의 결과만 주고, 아니면 `SHUT_DOWN`이다).
- **`Runtime`은 값싸게 복제되는 핸들이어야 한다.** 요청마다 핸들러에 넘겨진다.
- **Python 앱의 HTTP 서버는 앱이 고른다.** StoneTread는 서버를 띄우지 않고 SSE 바이트를 내는
  `runtime.sse(...)`만 준다([결정 E](../design/decisions.md)).
