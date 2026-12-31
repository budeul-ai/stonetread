# AG-UI & SSE 서버 예제 {#http-서버에-붙이기}

웹에서 보낸 메시지를 받아 Agent를 실행하고 답변을 SSE로 돌려주는 서버를 만든다. Agent가 하나면 `respond`로 요청을 처리할 수 있다. 회의록 예제에는 검색봇과 정리봇이 있어서 메시지에서 이름을 찾고, 호명된 순서로 run을 예약한다. 두 서버 모두 `MemoryStore`와 미리 준비한 모델 응답을 사용한다.

## Agent 하나를 등록한 서버 {#agent가-하나인-서버}

단일 Agent 서버는 로컬 사용자 `user:demo`의 요청을 `assistant`에 전달한다. `respond`는 새 사용자 메시지의 저장과 응답 run 예약을 한 트랜잭션으로 처리한다. 대화 스트림의 SSE ID는 재접속에 쓴다. 특정 요청의 결과만 필요하면 [`respond_run`](../components/streaming.mdx)을 사용한다.

**Rust**

```rust
use stonetread::agui;

let stream = agui::respond(
    &runtime,
    &thread,
    "assistant",
    &request,
    &Author::user("demo"),
    cursor.after,
)
.await
.map_err(http_error)?;
Ok(agui::sse(stream))
```

[전체 코드](../../examples/handbook/src/bin/streaming-server.rs)

**Python**

```python
from stonetread import agui

runtime: Runtime = request.app.state.runtime
stream = await agui.respond_thread(runtime, thread, "assistant", await request.body(), by="user:demo", after=after)
return sse_response(stream.as_sse())
```

[전체 코드](../../examples/handbook/python/streaming-server.py)

저장소 루트에서 Rust는 `cargo run --manifest-path examples/handbook/Cargo.toml --bin streaming-server`, Python은 `uv run --project examples/handbook python examples/handbook/python/streaming-server.py`로 실행한다. 서버가 뜨면 다른 터미널에서 요청을 보낸다. 스트림에 `안녕하세요!`와 `RUN_FINISHED`가 나타난다.

```sh
curl -sSN http://127.0.0.1:18086/threads/t1/runs \
  -H 'Content-Type: application/json' \
  -d '{"threadId":"t1","runId":"web-1","messages":[{"role":"user","id":"m1","content":"안녕"}],"tools":[],"context":[],"state":{},"forwardedProps":{}}'
```

## Agent를 여러 개 등록한 서버 {#agent가-여럿인-서버}

회의록 대화 `t1`의 참여자는 지영과 민수다. 로컬 서버의 고정 데모 토큰 `demo-jiyoung`과 `demo-minsu`가 각 참여자에 대응한다. 모든 thread 라우트가 토큰과 해당 대화의 멤버십을 확인한다. 운영 앱에서는 인증한 세션과 프로젝트 멤버십에서 이 정보를 읽는다.

`receive`는 인증한 글쓴이로 새 메시지와 질문의 답을 접수한다. 검색봇과 정리봇이 둘 다 호명되면 다음 run에 `starts_after`를 주어 앞 Agent가 마친 뒤 시작하게 한다. `received.messages`에 새 호명이 없으면 추가 run을 예약하지 않는다. 승인 응답은 `receive`가 원래 질문을 물은 Agent에게 전달한다.

**Rust**

```rust
agents.sort_by_key(|(at, _)| *at);
let mut previous = None;
for (_, agent) in agents {
    let mut request = RunRequest::new(thread, agent).requested_by(user.clone());
    if let Some(id) = previous {
        request = request.starts_after(id);
    }
    previous = Some(runtime.run(request).await?.run_id);
}
```

[전체 코드](../../examples/handbook/src/bin/app-server.rs)

**Python**

```python
previous = None
for _, agent in sorted(agents):
    run = await rt.run(thread, agent, requested_by=user, starts_after=previous)
    previous = run.run_id
```

[전체 코드](../../examples/handbook/python/app-server.py)

저장소 루트에서 한 언어를 골라 아래 서버를 시작한다. 전체 코드는 로컬에서 회의록을 한 번 검색한 뒤 게시 승인을 받는 모델 대본을 담고 있다. 같은 흐름을 처음부터 다시 보려면 서버를 재시작한다.

**Rust**

```sh
cargo run --manifest-path examples/handbook/Cargo.toml --bin app-server
```

**Python**

```sh
uv run --project examples/handbook python examples/handbook/python/app-server.py
```

| 엔드포인트 | 반환하는 값 |
| --- | --- |
| `POST /threads/t1/runs` | 새 입력을 접수하고 thread가 한가해질 때까지 SSE로 응답 |
| `POST /threads/t1/messages` | 입력을 접수한 뒤 HTTP 202. 진행 상황은 열려 있는 구독으로 전송 |
| `GET /threads/t1/events` | 다른 화면이 시작한 run도 포함하는 장기 SSE 구독 |
| `GET /threads/t1` | `messages`, `pendingQuestions`, 공유 상태를 포함한 스냅숏 |
| `POST /threads/t1/stop` | 실행 중이거나 대기 중인 run을 취소한 뒤 HTTP 204 |
| `GET /threads/t1/runs/{run_id}` | 저장된 run의 현재 상태. 없는 run은 HTTP 404 |

## 한 요청이 지나가는 길

새로 시작한 서버에서 아래 명령을 실행한다. 브라우저에서도 같은 흐름을 실행할 수 있다. [웹에서](#웹에서)

```sh
base=http://127.0.0.1:18107/threads/t1
auth='Authorization: Bearer demo-jiyoung'
curl -sSN "$base/runs" -H "$auth" -H 'Content-Type: application/json' \
  -d '{"threadId":"t1","runId":"web-1","messages":[{"role":"user","id":"m1","content":"@검색봇 @정리봇 지난주 회의록 찾아서 게시해 줘"}],"tools":[],"context":[],"state":{},"forwardedProps":{}}'
curl -sS "$base" -H "$auth"
```

1. 서버가 출력을 구독한 뒤 메시지를 접수한다. 검색봇은 “지난주 회의록을 찾았습니다.”라고 답한다.
2. 정리봇은 검색봇의 답을 읽고 `publish`를 호출한다. 승인 질문이 열리고, 지금 시작할 run이 없어 요청의 SSE 응답이 끝난다.
3. 스냅숏의 `pendingQuestions`에 `kind: "approval"`, `tool: "publish"`, 요청자 `user:jiyoung`이 남는다.
4. 지영이 승인하면 이어지는 run이 서버 도구를 실행하고 “회의록을 게시했습니다.”라고 답한다. 이 예제의 게시 도구는 결과를 반환하는 로컬 대역이다.

### 요청의 본문

`/runs`와 `/messages`는 AG-UI의 `RunAgentInput`을 받는다. `threadId`와 `runId`를 요청에 넣고, 서버는 경로의 thread와 저장소가 부여한 run ID를 사용한다. 질문의 답은 `resume`에 넣는다. 첫 요청 뒤 같은 터미널에서 아래 명령으로 열린 질문을 승인할 수 있다. 질문 ID를 읽는 데 Python 3를 사용한다.

```sh
question=$(curl -sSf "$base" -H "$auth" | python3 -c 'import json,sys; print(json.load(sys.stdin)["pendingQuestions"][0]["id"])')
curl -sSN "$base/runs" -H "$auth" -H 'Content-Type: application/json' \
  -d "{\"threadId\":\"t1\",\"runId\":\"web-2\",\"messages\":[],\"tools\":[],\"context\":[],\"state\":{},\"forwardedProps\":{},\"resume\":[{\"interruptId\":\"$question\",\"status\":\"resolved\",\"payload\":{\"approved\":true}}]}"
```

- 거절에는 `{"approved": false, "reason": "..."}`를 보낸다. 사용자가 응답을 취소한 `status: "cancelled"`는 열린 질문을 유지한다.
- 유효한 새 메시지와 답을 한 요청에 담을 수 있다. 응답 권한이 없는 사람이 보낸 답은 요청 전체를 거절한다. 이미 닫힌 질문에 대한 AG-UI 답은 건너뛰고 남은 입력을 접수한다.
- 이 다중 Agent 서버의 본문 한도는 16 MiB다. Rust는 `agui::Input`을 사용하고, Python은 본문을 읽으며 크기를 확인한다.

## 오류를 HTTP 상태로

| 상태 | 이 서버에서의 의미 |
| --- | --- |
| 400 | ID 또는 인자가 잘못되었거나, 기억을 제안하지 않은 질문에 기억하도록 응답 |
| 401 | 누락되거나 등록되지 않은 데모 토큰 |
| 403 | 다른 프로젝트 대화에 접근하거나 응답 권한이 없는 사용자가 질문에 답함 |
| 404 | 조회한 run 또는 필요한 thread 기록이 없음 |
| 409 | 보관된 thread에 쓰기를 시도하거나, 열린 질문이 필요한 API에 닫힌 질문을 전달 |
| 410 | 삭제된 thread |
| 413 | 요청 본문이 크기 한도를 초과 |
| 503 | 종료 중인 Runtime에 작업 또는 구독을 요청 |
| 500 | 앱이 별도로 매핑하지 않은 Runtime 오류 |

승인 전 `demo-minsu`가 같은 질문에 답하면 403이고, 지영의 질문은 열려 있다. HTTP 응답이 이미 시작된 뒤의 run 실패는 SSE의 `RUN_ERROR`로 확인한다.

### 스트림이 닫힐 때

`/runs`는 현재 시작 가능한 작업과 완료 알림을 처리한 뒤 닫힌다. `/events`는 한가한 동안에도 새 이벤트를 기다린다. 정상 종료 시 `stonetread.closing`으로 이유와 마지막 위치가 전달될 수 있다. 네트워크가 끊어지면 마지막으로 적용한 이벤트 순번으로 다시 구독한다. [스트리밍과 재접속](../components/streaming.mdx)

## 일하는 중에 보내기

구독이 열린 화면은 새 메시지를 `/messages`로 보낸다. 서버는 같은 입력 접수 함수를 호출해 질문 응답과 사용자 메시지를 처리하고 202를 반환한다. 새 메시지가 같은 사용자의 같은 Agent에게 가면 실행 중인 run이 다음 단계에서 읽을 수 있다. [실행 중 추가 입력](../design/scheduling.md)

**Rust**

```rust
dispatch(&rt, &t, &body, user).await.map_err(http_error)?;
Ok(StatusCode::ACCEPTED)
```

[전체 코드](../../examples/handbook/src/bin/app-server.rs)

**Python**

```python
@app.post("/threads/{thread}/messages")
async def messages(thread: str, request: Request, user: Author = Depends(member)):
    await dispatch(request.app.state.runtime, thread, request, user)
    return Response(status_code=202)
```

[전체 코드](../../examples/handbook/python/app-server.py)

## 웹에서

새로 시작한 다중 Agent 서버의 [로컬 페이지](http://127.0.0.1:18107/)를 열고 개발자 콘솔에서 아래 **전체 코드**를 복사해 실행한다. 검색과 게시 요청이 전송되고, 콘솔에 각 SSE 이벤트와 승인 대상이 표시된다. 게시할 내용을 확인한 뒤 `await meeting.approve()`를 실행한다. `await meeting.snapshot()`에서 정리봇의 최종 답과 비어 있는 `pendingQuestions`를 확인할 수 있다.

```js
window.meeting = client;
await client.run("@검색봇 @정리봇 지난주 회의록 찾아서 게시해 줘");
```

[전체 코드](../../examples/handbook/web/thread-client.js)

다른 화면의 작업을 보려면 콘솔에서 `const watcher = new AbortController()`와 `meeting.watch(watcher.signal)`을 차례로 실행한다. `await meeting.send("추가 메모")`가 202를 반환하면 열린 구독에서 이벤트를 확인할 수 있다. `watcher.abort()`는 이 화면의 구독을 닫고, `await meeting.stop()`은 대화의 작업을 취소한다.

## 배포와 재접속

다중 Agent 서버는 Rust의 graceful shutdown과 Python의 `handle_signals=True`를 사용해 열린 SSE 구독을 종료한다. 예제는 메모리 저장소를 사용하므로 재시작하면 대화가 초기화된다. 여러 프로세스가 같은 영속 저장소에 연결하면 다른 워커에서 run 상태를 조회하고 작업을 이어갈 수 있다. [운영 예제](operations.md)

재접속할 때는 마지막으로 적용한 SSE `id`를 `?after=`나 `Last-Event-ID`로 보낸다. 위치가 없으면 `join` 스냅숏으로 현재 대화를 복원한다. 하나의 run 중간으로 돌아오는 구독에는 이벤트를 해석하는 데 필요한 시작 프레임이 앞설 수 있다. 번호가 없는 프레임을 받아도 마지막으로 적용한 위치는 유지한다.
