# Scheduling과 실행 중 입력

같은 대화에서 검색봇이 일할 때 지영이 “PDF만”을 덧붙였다. 민수도 “작년 자료도”라고 요청했다. 워커는 누구의 요청을 합칠지, 어떤 요청을 기다리게 할지, 현재 실행이 끝나면 누구를 먼저 시작할지 결정한다. [실행 예제](../examples/multi-agent.md) · [멀티 Agent 실행 계획](multi-agent.md)

## 현재 동작

### 접수, 시작, 병합

| 시점 | 판단 기준 | 결과 |
| --- | --- | --- |
| 접수 | 대화에 같은 Run ID가 있음 | 기존 실행을 반환한다. 별도 실행을 원하는 요청은 고유한 ID를 사용한다. |
| 접수 | 같은 대화·Agent·요청자에게 대기 Run이 있음 | 기존 대기 Run에 합친다. 선택한 Skill은 합집합, 화면 도구는 마지막에 명시한 목록을 쓴다. 새로 지정한 Run ID는 `merged` 행으로 남는다. |
| 시작 | 실행 범위가 열려 있고 실행 중인 Run이 없으며 이 Agent가 차단 질문을 기다리지 않음 | 선행 조건도 풀렸다면 시작할 수 있다. 대화별 동시 실행 수는 1이다. 서로 다른 대화는 워커의 `worker.max_concurrent_runs` 범위에서 병행한다. 기본값은 64다. |
| 모델 호출 직전 | 같은 요청자·Agent의 일반 대기 Run이 있고 실행 중 입력 읽기가 켜짐 | 별도 선행 조건·지정 Skill·이어가기 작업이 없을 때만 실행 중인 Run으로 병합한다. |
| 마지막 답변 작성 중 | 새 입력을 읽을 모델 단계가 남지 않음 | 대기 Run은 따로 실행한다. 아직 읽지 않은 질문 답변은 종료 트랜잭션에서 읽을 Run을 확보한다. |

접수할 때 기존 **대기 Run에 합치는 동작**과 다음 모델 호출 전에 **실행 중인 Run이 가져가는 동작**은 시점과 조건이 다르다. `read_messages_while_running(false)`는 두 번째 동작만 끈다. 다른 요청자의 실행은 병합하지 않는다. 읽기 경계 안의 공용 대화 내용은 공유한다.

**Rust**

```rust
let first = runtime.run(request("jiyoung", "회의록을 찾아 줘")).await?;
pause.entered().await;
let more = runtime.run(request("jiyoung", "PDF만")).await?;
let waiting = runtime.run(request("minsu", "작년 것도")).await?;
let again = runtime.run(request("minsu", "11월은 빼고")).await?;
assert_eq!(waiting.run_id, again.run_id);
pause.release();
assert_eq!(first.wait().await?.text(), more.wait().await?.text());
```

[전체 코드](../../examples/handbook/src/bin/app-request-queue.rs)

**Python**

```python
first = await request("jiyoung", "회의록을 찾아 줘")
try:
    await asyncio.wait_for(pause.entered(), 5)
    more = await request("jiyoung", "PDF만")
    waiting = await request("minsu", "작년 것도")
    again = await request("minsu", "11월은 빼고")
    assert waiting.run_id == again.run_id
finally:
    pause.release()
assert (await first.wait()).text == (await more.wait()).text
```

[전체 코드](../../examples/handbook/python/app-request-queue.py)

### 선행 Run과 시작 순서

`starts_after(A)`는 A가 `queued` 또는 `running`이거나 A에 열린 차단 질문이 있으면 기다린다. Client Tool 결과나 [서브에이전트](subagents.md)를 기다리는 `succeeded`도 포함한다. 반대로 차단이 해소된 `failed`나 `cancelled`는 다음 실행을 막지 않는다. A가 병합되거나 다른 Run으로 이어지면 대기 대상도 같은 트랜잭션에서 옮긴다.

한 대기 Run이 저장하는 선행 ID는 하나다. MemoryStore와 MySQL에서 다른 Run이 대화를 사용하는 동안 같은 요청자가 요약을 두 번 예약해 확인했다.

| 요청 | 반환한 Run ID | 저장된 선행 ID |
| --- | --- | --- |
| `summary1`이 검색 A 뒤에 시작 | `summary1` | A |
| `summary2`가 검색 B 뒤에 시작 | `summary1` | B |

실제로 요약 모델은 한 번 호출됐다. 같은 요청자가 이 Run에 추가 요청을 합치면서 새 `starts_after`를 지정하면 기존 의존성이 바뀔 수 있다. 생략하면 유지한다. 직접 자기 참조는 무시하고 여러 단계를 거치는 순환은 거절한다. 이어가기 Run은 선행 ID를 비우며 이후 요청의 선행 ID도 받지 않는다. [요청 병합](../../crates/stonetread-store/src/memory/request.rs) · [선행 조건 테스트](../../crates/stonetread-engine/tests/starts_after.rs)

- 접수 직후에는 로컬 워커가 시작을 시도한다. 종료 직후 `start_next`는 같은 대화의 이어가기 Run을 우선하고 그 안에서 생성 시각순으로 시도한다.
- 주기 점검은 가용 수와 점검 상한(50) 중 작은 값만큼 시작 후보를 가져온다. [MemoryStore](../../crates/stonetread-store/src/memory/sweeps.rs)는 삽입 순서, [MySQL](../../crates/stonetread-store/src/mysql/sweeps.rs)은 행 ID를 같은 우선순위 안에서 쓴다. 여러 시작 경로와 워커가 경쟁하므로 전역 선착순은 보장하지 않는다.
- [RunQueue](../../crates/stonetread-engine/src/queue.rs)가 로컬 실행 자리를 확보하고 Store가 트랜잭션 안에서 조건을 재검사한다. [메모리 판정](../../crates/stonetread-store/src/memory/state.rs) · [MySQL 판정](../../crates/stonetread-store/src/mysql/own.rs)

### 모델이 읽은 범위

준비 단계에서 마지막 메시지 순번을 `input_through_seq`로 저장한다. 이후 모델 호출 직전에 병합 가능한 요청이나 같은 요청자에게 온 비차단 질문 답변이 있으면 읽기 경계를 높이고, `read_by_run_id`와 `merged_into_run_id`를 해당 행에 기록한다. 모델 호출마다 읽기 경계를 남긴다. 인계받은 워커는 이 경계를 복원하고, 도구 호출과 결과 사이에 온 입력은 그 묶음 뒤에 배치한다. [RunLoop](runtime.md#agent-loop-run-하나가-무엇을-하는가)

## 계획 단계의 시작

[실행 계획](multi-agent.md)의 미확정 단계에는 Run이 없다. 첫 단계와 성공 조건이 충족된 단계에만 전용 대기 Run을 만든다. 이 방식은 현재의 시작 후보 조회, 담당권, 취소와 인계를 재사용한다.

1. **대기열을 구분한다.** `st_runs.request.dispatch_id`를 통해 메시지별 계획을 식별한다. MySQL의 `uq_runs_one_queued`는 일반 대기 Run에만 적용하고, 별도 고유 인덱스로 계획당 대기 Run을 하나로 제한한다. 두 인덱스 모두 대기 상태에만 값이 생기는 생성 열을 사용한다. 기존 `uq_runs_one_running`은 모든 Run에 그대로 적용한다. MemoryStore에도 같은 조건을 둔다.
2. **일반 입력과 분리한다.** 일반 요청 흡수·단계 직전 병합·일반 이어가기 후보 조회에서 전용 Run을 제외한다. 전용 Run도 일반 대기 Run을 읽어 합치지 않는다. 계획에 속한 차단 답변은 원래 단계의 후속 Run을 만들거나 갱신한다. `answer`는 기존처럼 그 Run의 핸들을 반환한다.
3. **모든 시작 경로에 같은 판정을 쓴다.** 접수 직후, 종료 직후, 주기 점검에서 계획 취소 여부, 현재 단계의 `ready` 상태와 연결된 Run ID를 확인한다. 현재 Run이 끝났는데 선행 조건이 남으면 새 Run을 만들지 않는다. 실제 시작은 실행 범위 잠금 안에서 한 번 더 판정한다. 두 저장소 모두 실행 범위 안에서 계획과 실행 행을 함께 갱신한다.
4. **워커가 멈춰도 복구한다.** 종료 쓰기와 다음 단계 예약을 함께 커밋한다. 커밋 직후 알림이 유실되면 `startable_runs`가 찾고, 시작 후 담당 워커가 사라지면 기존 [인계 절차](runtime.md#담당과-인계)를 따른다. 주기 점검이나 Observer를 통해 성공 조건을 뒤늦게 만드는 경로는 두지 않는다.

### 대기 이유와 부하 검증

보관된 대화에서 다음 단계를 시작할 수 없으면 `THREAD_ARCHIVED`를 반환한다. `job.snapshot()`은 선행 작업을 기다리는 `pending`, 답을 받는 `waiting_input`, 대기 Run이 생긴 `ready`를 구분한다. 워커 자리가 없는 경우는 개별 Run의 영속 상태로 추정하지 않고 `WorkerStatus`와 함께 본다.

| 시나리오 | 통과 기준 |
| --- | --- |
| A와 B가 같은 요약 Agent를 각각 예약하고 A만 실패 | A의 요약은 건너뛰고 B의 요약만 시작한다. 기존 일반 요청의 선행 조건도 보존한다. |
| 두 워커가 같은 후보를 읽은 직후 취소 또는 인계 | 시작이 한 번만 커밋되고 이전 워커의 늦은 쓰기는 거절된다. |
| 한 대화에 준비된 작업이 몰리고 다른 대화도 대기 | 대화별 실행 수, 후보 대비 시작 수, 빈 실행 자리, 일반·이어가기 대기 시간 p95/p99를 현재 구현과 비교한다. |

먼저 대화별 후보 하나를 뽑는 조회를 실험한다. 같은 대화의 여러 후보가 조회 한도를 채울 수 있기 때문이다. MySQL 조회 계획과 읽은 행 수, 실제 시작 지연을 함께 비교한 뒤 적용한다. 이어가기 우선순위 변경은 측정 후 별도 결정한다. [라이브러리와 자체 구현 범위](open-source.md)

## 현재 SDK의 비차단 질문과 실행 중 입력

릴리스 준비 중 “스테이징부터 할까요?”라는 질문을 보냈다고 하자. 답 없이 진행할 수 있으면 질문을 열어 두고 다음 단계에서 답을 읽는다. 답이 즉시 필요한 경우에는 실행을 중단한다.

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

### 질문이 실행을 멈추는 조건

질문을 명시적으로 기록하면 화면에 선택지가 있는 카드를 표시할 수 있다. 같은 대화에 Agent가 여러 개 있어도 질문 ID로 답을 물은 Agent에게 전달하며, 접속한 화면들이 같은 질문 상태를 조회한다.

| | 기다리는 질문 | 기다리지 않는 질문 |
| --- | --- | --- |
| 묻는 법 | `ask_user(wait=true)`, 도구의 `PermissionDecision::input` | `ask_user(wait=false)`, 도구 안에서 `cx.post_question(...)` |
| run | interrupt로 끝난다 | 계속한다. 도구 호출은 "물었다"로 바로 성공한다 |
| 그 Agent의 줄 선 run | 답이 올 때까지 시작하지 않는다 | 붙잡지 않는다 |
| 화면 | AG-UI interrupt다. 열려 있는 동안 표준 클라이언트는 새 메시지를 보내지 못한다 | activity 메시지(질문 카드, 종류 `stonetread.question`)다. 사람은 계속 말할 수 있다 |
| 답이 오는 길 | 요청의 `resume`에 실려 온다 | 사람의 메시지로 온다. 어느 질문의 답인지 표시가 붙는다 |
| 답이 온 뒤 | 그 Agent의 다음 run이 그 도구부터 실행한다 | 물은 run과 시킨 사람이 같은 run이 읽는다. 물은 run이 돌고 있으면 그 run의 다음 단계가, 끝났으면 그 사람의 일을 하는 그 Agent의 run(도는 것, 줄 선 것, 없으면 새로 만든 것)이 읽는다 |

- `ask_user`의 `wait`를 생략하면 기본값은 `true`다. 앱은 등록할 때 한 가지 방식으로 고정할 수 있다.
- 비차단 답변에는 `metadata.stonetread.questionId` 또는 `Answer::reply`를 사용한다. 먼저 온 답만 질문을 닫는다. 없는 질문이나 닫힌 질문을 가리키는 사용자 메시지는 일반 글로 남는다. 모델에는 질문을 표시한 사용자 메시지로 전달한다.
- 물어본 Run이 진행 중이면 다음 단계에서 답을 읽는다. 이미 끝났다면 같은 Agent·요청자의 실행 중 Run, 대기 Run, 새 이어가기 Run 순으로 찾는다. 질문의 답을 읽었는지는 준비와 단계 시작 때 기록한다.
- 비차단 질문은 답변·만료·취소로 닫힌다. 미해결 상태로도 대화가 한가해질 수 있다. 카드 ID는 `card-` 뒤에 질문 ID를 붙여 만든다. 상태가 바뀌면 같은 카드의 내용을 갱신한다. [출력 설계](output.md#run이-아닌-소식)
- `ask_user(wait=false)`는 질문·도구 결과·카드를 함께 저장한다. `cx.post_question`은 질문과 카드를 먼저 남긴다. 이후 도구가 끝나기 전에 워커가 멈추면 질문이 남고 호출 결과는 불명일 수 있다. 같은 호출에서 같은 순서로 질문하면 `QuestionId::posted`가 같은 ID를 만들어 중복 생성을 막는다.

## 일하는 중에 화면이 보내는 방법

이 예제의 화면은 같은 클라이언트에서 응답 스트림을 이미 읽고 있을 때 추가 입력을 별도 HTTP 요청으로 보낸다. 검증에 사용한 클라이언트에서는 `runAgent()`를 중첩 호출하면 먼저 시작한 요청이 메시지 목록을 덮어쓰고 두 번째 호출 종료 시 `isRunning`도 바뀌었다. [검증 버전과 재현 결과](../reference/agui-client-probes.md#15-sending-while-a-run-is-in-progress)

| 엔드포인트 | 하는 일 | 화면에서 부르는 때 |
| --- | --- | --- |
| `POST /threads/{id}/messages` | 메시지를 받고 run을 줄 세운다. `receive`와 `run`을 부르는 것은 `/runs`와 같고, SSE를 돌려주지 않는다 | run이 도는 중에 사람이 메시지를 보내거나 질문에 답할 때 |

그 화면에는 이미 열린 스트림이 있다. 자기가 시작한 run의 응답이거나 thread에 붙은 구독이다. 보낸 메시지와
그 뒤의 일은 그 스트림으로 온다. 웹의 Agent 클래스가 `isRunning`을 보고 `runAgent()`와 이 요청 가운데
하나를 고른다. 질문의 답은 메시지의 `metadata.stonetread.questionId`에 질문의 id를 싣는다. 보내는 메시지의
`metadata`와 `name`이 서버까지 오는 것도 확인했다.

## 비차단 질문 예제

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

이미 SSE 연결을 열어 둔 화면은 사용자 메시지나 질문의 답을 HTTP 서버의 `/messages`에 보낸다. 예제 앱의 지역 함수 `dispatch` 안의 `receive`가 질문에 보낸 답을 처리하고, 앱은 새 일반 메시지에서 호명한 Agent를 고른다. 전체 서버는 추가 통지용 SSE 응답을 만들지 않고 HTTP 202를 반환한다. [서버와 웹 클라이언트](../examples/server.md)

**Rust**

```rust
use stonetread::agui;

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
