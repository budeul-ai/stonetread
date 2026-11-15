# HTTP 서버에 붙이기

AG-UI 엔드포인트 다섯 개를 axum과 FastAPI로 만든다. Agent Navigator 서버의 모양이다.

> **설계 스케치**
>
> 아직 구현되지 않은 API다. 이름과 모양을 정하려고 쓴 예제다.

StoneTread는 HTTP 서버를 갖지 않는다. 앱이 자기 서버(axum, FastAPI)에 엔드포인트를 만들고, 그
안에서 `Runtime`을 부른다. 인증과 "이 사람이 이 대화를 볼 수 있는가"는 앱의 일이다.

필요한 엔드포인트는 다섯이다.

| 엔드포인트 | 하는 일 | 웹에서 |
| --- | --- | --- |
| `POST /threads/{id}/runs` | 메시지를 받고 run을 시작한다. 클라이언트가 가진 위치 다음의 이벤트를 SSE로 준다. 답할 수 없는 사람의 답이 들어 있으면 403, 기억을 내놓지 않은 질문에 기억하게 답했으면 400 | `agent.runAgent()` |
| `POST /threads/{id}/messages` | run이 도는 중에 온 메시지와 질문의 답을 받고 run을 줄 세운다. SSE 없이 202를 돌려준다. 답할 수 없는 사람의 답이 들어 있으면 403, 기억을 내놓지 않은 질문에 기억하게 답했으면 400 | run이 도는 중에 보낼 때 |
| `GET /threads/{id}/events` | thread에 붙는다. 놓친 것과 도는 run을 SSE로 준다 | `agent.connectAgent()` |
| `GET /threads/{id}` | 지금까지의 메시지, 열린 질문, 공유 상태 | 화면을 처음 열 때 |
| `POST /threads/{id}/stop` | 도는 run과 줄 선 run을 멈춘다 | 중지 버튼 |

## 서버

**Rust**

```rust
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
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

/// 요청을 받는다. 답할 수 없는 사람의 답이 들어 있으면 ANSWER_NOT_ALLOWED, 기억을 내놓지 않은 질문에
/// "계속"이나 "항상"으로 답했으면 REMEMBER_NOT_OFFERED가 오고, 요청의 것은 메시지까지 아무것도 저장되지 않는다.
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
async fn run(
    State(app): State<App>,
    me: User,
    Path(thread): Path<ThreadId>,
    Query(q): Query<After>,
    Json(request): Json<RunAgentInput>,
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
    Json(request): Json<RunAgentInput>,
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
) -> Result<agui::Sse, ApiError> {
    app.db.require_member(&thread, &me).await?;
    let at = match q.after {
        Some(seq) => Subscribe::after(seq), // 끊겼다 돌아왔다
        None => Subscribe::join(),          // 처음 붙는다
    };
    Ok(agui::sse(app.runtime.subscribe(&thread, at.until_idle()).await?))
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

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let db = Db::connect(&std::env::var("DATABASE_URL")?).await?;
    let gate_db = db.clone();
    let runtime = Runtime::builder()
        .store(MysqlStore::connect(&std::env::var("DATABASE_URL")?).await?)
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
        .route("/threads/{thread}/messages", post(post_message))
        .route("/threads/{thread}/events", get(events))
        .route("/threads/{thread}/stop", post(stop))
        .with_state(App { runtime: runtime.clone(), db });

    let listener = tokio::net::TcpListener::bind("0.0.0.0:8080").await?;
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            // HTTP 서버가 멈추기 전에 부른다. 돌리던 run을 내려놓고(다른 pod가 바로 가져간다),
            // 이 pod의 구독을 끝내서 열린 SSE 응답이 닫힌다.
            runtime.shutdown().await;
        })
        .await?;
    Ok(())
}
```

**Python**

```python
import os
from contextlib import asynccontextmanager

from fastapi import Depends, FastAPI, HTTPException
from fastapi.responses import StreamingResponse
from stonetread import AnswerNotAllowedError, Gate, MysqlStore, RememberNotOfferedError, Runtime, qwen_cloud


@asynccontextmanager
async def lifespan(app: FastAPI):
    db = await Db.connect(os.environ["DATABASE_URL"])

    async def app_gate(call, ctx):
        # 앱의 gate. 모든 도구 호출이 지나간다. 묻게 하거나 거절할 수만 있고, 도구가 묻는 것을 열지 못한다.
        who = ctx.requested_by
        if who is None or not await db.is_member(ctx.thread_id, who):
            return Gate.deny("이 thread의 참여자가 시킨 일이 아니다")
        return Gate.open()

    async with Runtime(
        store=MysqlStore(os.environ["DATABASE_URL"]),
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


def sse(chunks) -> StreamingResponse:
    return StreamingResponse(chunks, media_type="text/event-stream")


async def receive(runtime, thread: str, request: dict, me: User):
    """답할 수 없는 답이나 기억을 내놓지 않은 질문에 기억하게 한 답이 있으면 아무것도 저장되지 않는다."""
    try:
        return await runtime.receive(thread, request, by=me.author)  # 확인한 사람. id와 이름
    except AnswerNotAllowedError:
        raise HTTPException(403, "이 질문에 답할 수 없습니다")
    except RememberNotOfferedError:
        raise HTTPException(400, "이 질문은 기억하게 답할 수 없습니다")


@app.post("/threads/{thread}/runs")
async def run(thread: str, request: dict, after: int | None = None, me: User = Depends(current_user)):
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
async def post_message(thread: str, request: dict, me: User = Depends(current_user)):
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
async def events(thread: str, after: int | None = None, me: User = Depends(current_user)):
    """thread에 붙는다. 다른 화면이 시작한 run도 여기로 온다."""
    await app.state.db.require_member(thread, me)
    return sse(app.state.runtime.sse(thread, after=after, until_idle=True))


@app.get("/threads/{thread}")
async def history(thread: str, me: User = Depends(current_user)):
    """화면을 처음 열 때 읽는 것."""
    await app.state.db.require_member(thread, me)
    return await app.state.runtime.snapshot(thread)  # AG-UI 모양의 dict


@app.post("/threads/{thread}/stop")
async def stop(thread: str, me: User = Depends(current_user)):
    await app.state.db.require_member(thread, me)
    await app.state.runtime.cancel_thread(thread)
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

요청에 질문의 답이나 클라이언트 도구의 결과가 있었다면, `receive`가 그것도 저장하고 그 도구를 부른
agent의 run을 줄에 세운다. 답은 저장하기 전에 확인한다. 답한 사람(`by`)이 그 질문에 답할 수 없으면(기본은 물은
run을 시킨 사람, toolset 계정의 주인이 있으면 그 주인) 요청의 것은 새 메시지까지 아무것도 저장되지 않고
`ANSWER_NOT_ALLOWED`가 온다. 기억을 내놓지 않은 질문에 "계속"이나 "항상"으로 답했어도 요청 전체를 받지 않고
`REMEMBER_NOT_OFFERED`가 온다. 핸들러는 앞의 것을 403으로, 뒤의 것을 400으로 바꾼다. 더는 열려 있지 않은 질문을
가리키는 답은 건너뛰고(`received.skipped_answers`) 나머지를 받는다. `answer()`도 같은 확인을 한다. 같은 사람이 시킨 그 agent의 run이 이미 줄 서 있었다면 그 run이다. handle은
`received.continued`에 있다. 답과 결과와 새 메시지가 한 요청에 함께 와도 하나도 빠지지 않는다.

같은 thread를 연 다른 화면은 `GET /threads/t1/events`로 같은 이벤트를 같은 순번으로 받는다.

## 일하는 중에 보내기

검색봇이 도는 중에 사람이 "작년 것도"라고 더 쓰거나, agent가 기다리지 않고 물은 질문에 답할 때다.
이때 화면은 `runAgent()`를 또 부르지 않고 `POST /threads/{id}/messages`로 보낸다. run이 도는 중에
표준 클라이언트의 `runAgent()`를 또 부르면 요청은 둘 다 나가지만, 먼저 시작한 run이 끝날 때 자기가 알던
메시지 목록으로 덮어써서 두 번째 메시지와 그 답이 화면에서 사라진다. `isRunning`도 먼저 run이 도는
중에 false가 된다. 실제 클라이언트로 확인했다
([도는 run에 온 입력과 기다리지 않는 질문](../design/mid-run-input.md#일하는-중에-화면이-보내는-방법)).

- **받는 것은 `/runs`와 같다.** 요청의 모양도 `RunAgentInput`이고 `receive`와 `run`을 부르는 것도 같다.
  다른 것은 SSE를 돌려주지 않는다는 것뿐이다. 그 화면에는 이미 열린 스트림(자기가 시작한 run의 응답이나
  thread 구독)이 있어서, 보낸 메시지와 그 뒤의 일은 그 스트림으로 온다.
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
  고르지 않는다.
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
- **`Runtime`은 값싸게 복제되는 핸들이어야 한다.** 요청마다 핸들러에 넘겨진다.
- **Python 앱의 HTTP 서버는 앱이 고른다.** StoneTread는 서버를 띄우지 않고 SSE 바이트를 내는
  `runtime.sse(...)`만 준다([결정 E](../design/decisions.md)).
