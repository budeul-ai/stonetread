# 도는 run에 온 입력과 기다리지 않는 질문

배포 Agent가 빌드를 진행하는 동안 사용자에게 “스테이징부터 할까요?”라고 물을 수 있다. 답이 당장 필요할 때는 run을 중단하고, 빌드를 계속할 수 있으면 질문을 열어 둔 채 다음 단계에서 답을 읽는다. 아래 규칙은 메시지를 받은 시점과 실제 모델 요청에 들어가는 시점을 구별한다. [Runtime & Run](../components/runtime.mdx)

## 규칙 하나: run은 단계마다 자기에게 온 새 입력을 읽는다

단계(step)는 모델 호출 하나와 그 호출이 부른 도구의 실행이다. run은 단계를 시작하기 직전, 곧 모델을
부르기 직전에 자기에게 온 새 입력이 있는지 본다. 자기에게 온 입력은 둘이다.

1. 이 Agent가 이 thread에서 기다리지 않고 물은 질문에 온 답.
2. 같은 사람이 같은 Agent에게 시킨, 줄 서 있는 run. 곧 그 사람이 Agent가 일하는 중에 더 보낸 메시지다. 그 줄 선
   run에 `starts_after`나 고른 Skill이 있거나, 그 run이 멈춘 단계를 이어 가는 run이면 합치지 않는다. 그 run은 뒤에
   따로 돈다.

있으면 run의 쓰기 확인과 함께 한 트랜잭션으로 세 가지를 한다.

- run이 읽는 경계(`input_through_seq`)를 thread의 지금 메시지 순번으로 올린다.
- 그 답에 "이 run이 읽었다"고 적는다.
- 줄 서 있던 그 run을 `merged`로 바꾸고, 어느 run에 합쳐졌는지 적는다.

그다음 현재 경계로 모델 요청을 만든다. 해당 run이 받을 새 입력이 있는 단계에서만 경계를 올린다. 모델 호출 행은 매 단계 기록한다.

run이 시작할 때도 같은 답을 읽는다. Agent를 조립한 뒤의 준비 쓰기가 첫 경계를 thread의 마지막 메시지 순번으로
두고, 그 Agent에게 답은 왔는데 아무 run도 읽지 않은 질문(물은 run을 시킨 사람이 이 run의 것과 같은 것)에 이 run이
읽었다고 적는다. 그래서 이 run을 끝내는 트랜잭션이 그 답을 읽을 run을 또 줄 세우지 않는다.

이 경계가 실행 중 다음 동작을 보장한다.

- **잃지 않는다.** run이 마지막 답을 쓰는 중이면 다음 단계가 없어서 읽지 못한다.  줄 선 run은 이 run이 끝난 뒤에 시작하고, 읽히지 않은 답은 그 Agent의 새 run을 만든다. run을
  끝내는 트랜잭션이 읽히지 않은 답을 처리할 run을 예약한다.
- **남의 것은 가져오지 않는다.** 다른 사람이 시킨 run과 다른 Agent에게 온 메시지는 합치지 않는다. 다만
  경계가 올라가면 그 사이에 thread에 쌓인 다른 메시지도 보인다. 새 run이 시작할 때 보는 것과 같다.
- **인계해도 같다.** 경계는 run 행에 적혀 있고, 올리는 것이 확인을 거친 쓰기다. 인계받은 pod도 같은
  context를 만든다. 모델을 부를 때마다 그때의 경계를 `st_model_calls`에 남겨서, 어느 호출이 어디까지
  읽었는지 뒤에 알 수 있다.
- **순서.** 도구 호출과 그 결과 사이에 저장된 메시지는 지금 규칙대로 그 덩어리 뒤로 옮겨 읽는다.
- **합쳐진 run.** `run()`이 돌려주는 handle의 상태는 `queued`다. 도는 run이 다음 단계에서 그 입력을 읽으면
  `merged`가 된다. `merged`가 된 run은 시작하지 않는다. 그 handle의 `wait()`는 실제 실행한 run의 종료 결과를 반환한다. 완료 알림 행도 실제 실행한 run에만 생긴다. RunObserver 전달은 재시도될 수 있다.
- **끝이 있다.** 사람이 계속 말을 걸어도 run은 단계 수의 한도에서 끝난다. 그 뒤의 메시지는 다음 run이
  읽는다.

예다. Agent X가 빌드를 돌리면서 질문을 던지고, 빌드가 도는 중에 답이 온다.

| seq | thread에 저장되는 것 | run A (Agent X, 시킨 사람 kim) |
| --- | --- | --- |
| 10 | kim: "릴리스 준비해서 배포해 줘" | 시작한다. 경계 10 |
| 11 | X: 도구 호출 `build()`와 `ask_user(wait=false)` | 단계 1 |
| 12 | 도구 결과 `ask_user`: 물었다 | 바로 돌아온다. 화면에 질문 카드가 뜬다 |
| 13 | kim: "스테이징부터" (질문의 답) | `build()`가 도는 중에 왔다 |
| 14 | 도구 결과 `build`: ok | |
| | | 단계 2 직전에 답을 읽는다. 경계 14 |
| 15 | X: 도구 호출 `deploy(staging)` | 단계 2 |

단계 2의 모델 요청은 `10, 11, 12, 14, 13` 순서다. 도구 결과 둘이 호출 바로 뒤에 오고, 답이 그 뒤다.

## 기다리지 않는 질문

질문을 명시적으로 기록하면 화면에 선택지가 있는 카드를 표시할 수 있다. 같은 대화에 Agent가 여러 개 있어도 질문 ID로 답을 물은 Agent에게 전달하며, 접속한 화면들이 같은 질문 상태를 조회한다.

| | 기다리는 질문 | 기다리지 않는 질문 |
| --- | --- | --- |
| 묻는 법 | `ask_user(wait=true)`, 도구의 `PermissionDecision::input` | `ask_user(wait=false)`, 도구 안에서 `cx.post_question(...)` |
| run | interrupt로 끝난다 | 계속한다. 도구 호출은 "물었다"로 바로 성공한다 |
| 그 Agent의 줄 선 run | 답이 올 때까지 시작하지 않는다 | 붙잡지 않는다 |
| 화면 | AG-UI interrupt다. 열려 있는 동안 표준 클라이언트는 새 메시지를 보내지 못한다 | activity 메시지(질문 카드, 종류 `stonetread.question`)다. 사람은 계속 말할 수 있다 |
| 답이 오는 길 | 요청의 `resume`에 실려 온다 | 사람의 메시지로 온다. 어느 질문의 답인지 표시가 붙는다 |
| 답이 온 뒤 | 그 Agent의 다음 run이 그 도구부터 실행한다 | 물은 run과 시킨 사람이 같은 run이 읽는다. 물은 run이 돌고 있으면 그 run의 다음 단계가, 끝났으면 그 사람의 일을 하는 그 Agent의 run(도는 것, 줄 선 것, 없으면 새로 만든 것)이 읽는다 |

- **누가 고르는가.** `wait`는 모델이 `ask_user`를 부를 때 고른다. 답 없이는 한 걸음도 못 가면 기다리고,
  가정을 두고 계속할 수 있으면 기다리지 않는다. 모델이 `wait`를 빼고 부르면 기다린다. 답을 바라고 물었다고
  본다. 앱은 `ask_user`를 넣을 때 한쪽으로 고정할 수 있다.
- **답하는 길은 둘이다.** 화면은 사람의 메시지에 질문의 id를 실어 보내고(`metadata.stonetread.questionId`),
  `receive`가 그것을 답으로 읽는다. 앱은 `runtime.answer(...)`를 부를 수도 있고, 그러면 프레임워크가 답한
  사람의 메시지를 만들어 넣는다. 그 답은 `Answer::reply(..)`다. 승인이나 거절(`approve`, `reject`)로 답하면
  INVALID_ARGUMENT다. 어느 쪽이든 thread에는 사람의 메시지 하나가 남고 질문은 닫힌다. 먼저
  온 답 하나만 받는 것은 승인과 같다. 이미 닫혔거나 없는 질문을 가리키는 메시지는 보통 메시지로 저장하고,
  요청은 실패시키지 않는다.
- **모델이 읽는 것.** 답은 이름을 붙인 user 메시지이고, 앞에 어느 질문의 답인지가 붙는다.
- **누가 답을 읽는가.** 그 Agent의 run 가운데 시킨 사람이 물은 run의 것과 같은 run이다. 물은 run이 아직 돌고
  있으면 그 run이 읽는다. 아니면 그 Agent의 도는 run이 그 사람의 것이면 그 run이, 아니면 그 사람의 줄 선 run이,
  그것도 없으면 물은 run을 이어 가는 새 run이 읽는다. 다른 사람이 시킨 run은 그 답을 읽지 않는다.
- **run이 끝난 뒤.** 열린 질문은 열린 채로 둔다. 답이 오면 위의 차례로 읽을 run을 정하고, 새로 만드는 run은
  물은 run을 이어 가는 것으로 적고(`continues_run_id`) 그 요청(Client Tool, 시킨 사람)을 물려받는다. 승인을
  이어 가는 run과 같은 규칙이다. 따로 "답을 기다리는" 동작은 없다. 더 할 일이 없으면 Agent는 run을 끝내면 된다.
- **닫히는 때.** 답이 왔을 때, 만료됐을 때(`expires_in`), 그 run이나 thread를 중지했을 때다. 만료돼도 물은
  도구 호출은 그대로다. 호출은 이미 "물었다"로 성공했다.
- **막는 것이 없다.** 열린 질문은 그 Agent의 다음 run을 붙잡지 않고, thread가 한가한지를 정하는 데도
  들지 않는다. 구독이 질문 때문에 열려 있지 않는다.
- **쓰는 모양과 키.** 모양은 둘이다. `ask_user(wait=false)`는 질문, "물었다"는 도구 결과, 카드를 한
  트랜잭션으로 쓴다. 도구 안의 `cx.post_question`은 물을 때 질문과 카드를 한 트랜잭션으로 쓰고, 도구의 결과는
  도구가 돌아올 때 쓴다. 그 사이에 프로세스가 죽으면 질문은 열린 채 남고 호출은 보통의 규칙대로 `unknown`이
  된다. 질문의 키는 그 도구 호출의 키에서 온다: 도구가 남긴 n번째 질문은 `<tool call 키>:q<n>`이다
  (`QuestionId::posted(&call, n)`). `ask_user(wait=false)`의 질문은 `<tool call 키>:q1`이다. 다시 실행되는
  도구는 n을 1부터 다시 세며 같은 차례로 물어야 하고, 그러면 키가 되풀이되어 질문이 두 번 생기지 않는다.
- **화면.** 카드의 id는 `card-`에 질문의 id를 붙인 것이다. 카드는 같은 id의 activity 메시지를 갈아 끼워
  상태를 바꾼다(열림, 답함, 만료, 취소). 질문을 남긴
  뒤의 변화(답, 만료)는 그때 thread에 도는 run이 있으면 그 run 안에, 없으면 감싸는 run 안에 싣는다
  ([stonetread-agui](output.md#run이-아닌-소식)). AG-UI의 interrupt가 아니므로
  `RUN_FINISHED`에 싣지 않는다.

## 일하는 중에 화면이 보내는 방법

이 예제의 화면은 같은 클라이언트에서 응답 스트림을 이미 읽고 있을 때 추가 입력을 별도 HTTP 요청으로 보낸다. 검증에 사용한 클라이언트에서는 `runAgent()`를 중첩 호출하면 먼저 시작한 요청이 메시지 목록을 덮어쓰고 두 번째 호출 종료 시 `isRunning`도 바뀌었다. [검증 버전과 재현 결과](../reference/agui-client-probes.md#15-sending-while-a-run-is-in-progress)

| 엔드포인트 | 하는 일 | 화면에서 부르는 때 |
| --- | --- | --- |
| `POST /threads/{id}/messages` | 메시지를 받고 run을 줄 세운다. `receive`와 `run`을 부르는 것은 `/runs`와 같고, SSE를 돌려주지 않는다 | run이 도는 중에 사람이 메시지를 보내거나 질문에 답할 때 |

그 화면에는 이미 열린 스트림이 있다. 자기가 시작한 run의 응답이거나 thread에 붙은 구독이다. 보낸 메시지와
그 뒤의 일은 그 스트림으로 온다. 웹의 Agent 클래스가 `isRunning`을 보고 `runAgent()`와 이 요청 가운데
하나를 고른다. 질문의 답은 메시지의 `metadata.stonetread.questionId`에 질문의 id를 싣는다. 보내는 메시지의
`metadata`와 `name`이 서버까지 오는 것도 확인했다.

## 쓰는 모양

릴리스 준비 도구가 수신자에게 보낼지 묻고 작업을 계속한다. 전체 프로그램은 먼저 내장 `ask_user`가 배포 날짜를 기다리고, 날짜를 받은 뒤 앱 도구가 별도 질문을 남기는 두 경로를 실행한다.

**Rust**

```rust
/// 릴리스 노트의 수신자를 묻고 준비를 계속한다.
#[tool]
async fn plan_release(cx: &ToolContext, version: String) -> ToolResult<String> {
    let question = cx
        .post_question(Question::new("고객에게도 보낼까요?").choices(["보낸다", "보내지 않는다"]))
        .await?;
    Ok(format!("{version} 준비 시작. 수신자 질문 {}", question.id))
}
```

[전체 코드](../../examples/handbook/src/bin/app-release-question.rs)

**Python**

```python
@tool
async def plan_release(ctx: ToolContext, version: str) -> str:
    """릴리스 노트의 수신자를 묻고 준비를 계속한다."""
    question = await ctx.post_question("고객에게도 보낼까요?", choices=["보낸다", "보내지 않는다"])
    return f"{version} 준비 시작. 수신자 질문 {question.id}"
```

[전체 코드](../../examples/handbook/python/app-release-question.py)

이미 SSE 연결을 열어 둔 화면은 사용자 메시지나 질문의 답을 HTTP 서버의 `/messages`에 보낸다. `dispatch` 안의 `receive`가 질문에 보낸 답을 처리하고, 앱은 새 일반 메시지에서 호명한 Agent를 고른다. 전체 서버는 추가 통지용 SSE 응답을 만들지 않고 HTTP 202를 반환한다. [서버와 웹 클라이언트](../examples/server.md)

**Rust**

```rust
async fn messages(
    State(rt): State<Runtime>,
    Extension(user): Extension<Author>,
    Path(t): Path<ThreadId>,
    agui::Input(body): agui::Input,
) -> Result<StatusCode, HttpError> {
    dispatch(&rt, &t, &body, user).await.map_err(http_error)?;
    Ok(StatusCode::ACCEPTED)
}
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

응답을 접수한 `answer()`는 그 답을 읽을 run의 handle을 반환한다. 빌드 도구를 잠시 멈춰 둔 상태에서 답을 보내면, 같은 run의 다음 단계에서 모델 요청에 답이 들어가는지 검증할 수 있다. [Rust와 Python 비차단 질문 테스트](../examples/testing.md#기다리지-않는-질문의-답을-다음-단계에서-읽는지)

## 옵션과 저장 기록

`Agent::builder(..).read_messages_while_running(false)` 또는 Python `read_messages_while_running=False`를 지정하면 새 일반 메시지는 다음 run이 읽는다. 열린 질문의 답은 그 설정과 별개로 현재 run이 읽을 수 있다. `wait=false`로 남긴 질문은 Store에서 `blocking = 0`을 사용한다. [Store](storage.md)
