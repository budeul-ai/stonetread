# Multi-Agent 실행 계획

한 사용자가 “회의록을 찾아서 요약해 줘”라고 보냈다. 검색이 성공한 뒤에만 요약하고 싶다면 `dispatch`에 메시지와 실행 순서를 함께 넘긴다. 앱이 정한 순서대로 Runtime이 실행하고, 서버가 달라져도 같은 메시지 ID로 진행 상태를 조회한다.

## 호출 방법

`search`와 `summary`를 등록한 Runtime에서 실행한다. `m1`은 이 대화에서 재전송해도 바뀌지 않는 사용자 메시지 ID다.

**Rust**

```rust
let plan = DispatchPlan::start("search").then_on_success("summary");
let msg = Message::user("회의록을 요약해 줘").id("m1").author(Author::user("sam"));
let job = rt.dispatch(&thread, msg, plan).await?;
let state = job.wait().await?;
if let Some(answer) = state.final_message {
    println!("{}", answer.text());
}
```

[전체 코드](../../examples/handbook/src/bin/runtime-dispatch.rs)

**Python**

```python
plan = DispatchPlan.start("search").then_on_success("summary")
msg = Message.user("회의록을 요약해 줘", id="m1", author="user:sam")
job = await rt.dispatch(thread, msg, plan=plan)
state = await job.wait()
if state.final_message is not None:
    print(state.final_message.text)
```

[전체 코드](../../examples/handbook/python/runtime-dispatch.py)

| 호출 | 동작 |
| --- | --- |
| `dispatch` | 작성자가 있는 일반 공개 사용자 메시지 한 건과 순차 계획을 저장한 뒤 핸들을 반환한다. 같은 요청으로 재시도하면 `replayed`가 참이다. |
| `dispatch_handle(thread, message_id)` | 기존 계획을 찾아 다시 연다. Rust는 대화 ID를 참조로 받는다. |
| `job.snapshot()` | 입력 순번과 단계별 Agent·상태·최초/현재 Run ID·종료 이유를 읽는다. |
| `job.wait()` | `waiting_input` 또는 최종 상태까지 기다린다. 차단 항목에 답한 뒤 다시 호출한다. 대기 취소나 연결 종료는 작업을 취소하지 않는다. |
| `job.cancel()` | 대화 잠금 안에서 현재 단계를 찾아 중지하고 다음 실행 예약을 막는다. 반복해도 안전하다. |

`final_message`는 마지막 단계가 성공했을 때만 해당 Run의 마지막 완전한 공개 답변을 반환한다. 도구 호출이 붙은 진행 문구, 빈 본문과 불완전한 메시지는 제외한다. 알맞은 글이 없으면 `None`이다. 검색에서 실제로 자료를 찾았는지는 앱의 업무 조건이다.

[전체 Rust 테스트](../../crates/stonetread/tests/dispatch.rs) · [전체 Python 테스트](../../crates/stonetread-py/tests/test_dispatch.py)

## 실행 순서 선택

| 필요한 동작 | 사용할 API |
| --- | --- |
| 같은 요청자가 보낸 추가 입력을 합쳐 처리 | `run`, `respond` 또는 `agui::accept` |
| 앞 실행이 끝나면 실패·개별 취소 후에도 다음 작업 허용 | `RunRequest::starts_after` 또는 Python `starts_after=` |
| 검색이 성공해야 요약을 시작 | `DispatchPlan`의 `then_on_success` |
| 화면에서 여러 메시지와 질문 답변을 한 번에 접수 | `agui::dispatch` |

`receive` 직후 앱을 중단하고 같은 입력을 다시 보내면 새 메시지는 0건이다. 별도 `run`을 아직 호출하지 않았다면 복구할 예약도 없다. 또한 일반 큐는 [같은 요청자의 여러 예약을 합칠 수 있다](scheduling.md#선행-run과-시작-순서). 서로 다른 Run ID를 지정해도 먼저 지정한 선행 조건이 달라질 수 있다. 계획은 이 두 경우를 처리한다.

## 저장과 복구

1. **접수** · 일반 메시지, 대화 이벤트, 전체 계획과 첫 대기 Run을 하나의 트랜잭션에 저장한다. 후속 단계는 `pending`이며 아직 Run이 없다. 커밋한 뒤 워커를 깨운다. 지원하지 않는 Store는 쓰기 전에 거절한다.
2. **시작** · 실행 범위 잠금 안에서 실행 가능한지 다시 확인하고, Run 시작과 단계 상태, 담당권과 시작 이벤트를 함께 기록한다. 동시에 같은 대화의 Run 두 개가 실행될 수 없다.
3. **진행** · 실제 Run은 기존 RunLoop와 인계 절차를 사용한다. 종료 트랜잭션 안에서 결과와 다음 단계를 확정한다. 커밋 직후 워커가 멈춰도 주기 점검이 준비된 Run을 찾는다.
4. **복구** · MySQL을 공유하는 다른 Runtime에서 원래 메시지 ID로 다시 연다. MemoryStore는 같은 인스턴스를 사용해야 한다. 진행 중인 외부 작업의 중복 방지는 해당 업무 앱에서 처리한다.

| 상황 | 현재 단계 | 후속 단계 |
| --- | --- | --- |
| 성공, 남은 차단 항목 없음 | `succeeded` | 다음 하나만 `ready`로 바꾸고 Run 생성. 마지막이면 계획 성공 |
| 열린 차단 질문, Client Tool 결과 대기 | `waiting_input`. Run이 성공해도 차단 항목이 우선 | `pending` 유지 |
| [서브에이전트](subagents.md#실행-계획-안의-delegate_task)만 기다림 | `running`. Run이 성공으로 끝났어도 단계는 자식이 일하는 동안 계속된다 | `pending` 유지 |
| 답 또는 도구 결과 도착 | 같은 단계에 이어가기 Run을 연결한다. 모든 차단 조건을 해소해야 시작한다. | 이전 단계의 후속 Run까지 성공해야 시작 |
| 실패, 취소, 이어갈 작업 없이 만료 | `failed` 또는 `cancelled`와 이유를 기록 | 미실행 단계는 `skipped`, 모델 호출 없음 |

현재 단계에서 비차단 질문에 대한 답과 승인이 함께 도착하거나 순서가 바뀌어도 같은 후속 Run 하나에 모은다. 승인 전에는 예약만 하고 실행하지 않는다. 비차단 질문은 완료한 계획을 다시 열지 않는다. 실행할 단계가 남은 채 대화가 보관되면 `wait`가 `THREAD_ARCHIVED`를 반환한다. 보관된 계획은 명시적으로 취소할 수 있다. 담당 워커가 바뀌어 `attempt`가 증가해도 Run ID는 유지된다. 취소와 완료가 경쟁하면 실행 범위 잠금에서 결정한 순서를 따른다. 작업 취소가 먼저 기록되면 부분 답변으로 예약한 후속 Run도 취소한다. 늦게 도착한 종료 쓰기는 새 Client Tool 대기나 다음 단계를 만들 수 없다.

## AG-UI와 외부 채널

`agui::dispatch`는 화면의 전체 이력을 받아도 저장소가 새로 접수한 일반 메시지에만 계획을 만든다. `[m1, m2]` 뒤에 `[m2, m3]`가 오면 `m3`만 새로 예약한다. 질문 답변과 도구 결과는 원래 Run에 이어진다. 새 일반 메시지에 계획이 빠져 있으면 해당 요청 전체를 롤백한다. 반환하는 목록에는 새 계획의 핸들만 들어 있다.

**Rust**

```rust
use stonetread::agui;

let jobs = agui::dispatch(&rt, &thread, &request, &me, |message, _tools| {
    let plan = DispatchPlan::start("search");
    if message.text().contains("요약") {
        plan.then_on_success("summary")
    } else {
        plan
    }
}).await?;
```

**Python**

```python
from stonetread import agui

jobs = await agui.dispatch(
    rt, thread, request, by="user:sam",
    plans={"m3": DispatchPlan.start("search").then_on_success("summary")},
)
```

Rust의 라우팅 함수는 트랜잭션 밖에서 후보별로 동작한다. 이력도 후보에 포함될 수 있으므로 부수 효과를 두지 않는다. `client_tools`는 가장 최근에 추가한 단계에만 적용한다. `run.dispatch()`로 Observer가 실행의 소속을 확인하면 같은 작업을 두 번 예약하는 일을 피할 수 있다. [Deskhand 서버](../../examples/deskhand/src/server.rs)

일반 `dispatch`에 같은 키로 작성자 ID·본문·메타데이터·계획을 바꿔 다시 제출하면 거절한다. AG-UI 이력은 기존 메시지 ID를 건너뛴다. 둘 다 새 작업을 의도할 때는 새 ID가 필요하다. 외부 전달은 [공개 출력과 최종 답변](runtime.md#공개-출력과-최종-답변)을 구분한다.

## 대기 중인 입력과 답변 순서

`dispatch`와 `agui::dispatch`는 계획에 지정된 메시지를 기준으로 모델 요청을 구성한다. 대화에 A, B, C가 연달아 접수되고 A의 답이 뒤늦게 저장되면 각 요청은 아래 순서로 읽힌다.

| 실행 | 모델이 읽는 순서 |
| --- | --- |
| B의 첫 단계 | A → A의 답 → B |
| B의 도구 실행 후 | A → A의 답 → B → 도구 호출과 결과 |
| C의 첫 단계 | A → A의 답 → B → 도구 호출과 결과 → B의 답 → C |
| C의 `then_on_success` | 앞선 대화 → C → 앞 단계의 답 |

뒤에서 대기하는 계획의 입력은 현재 모델 요청과 압축 대상에서 제외한다. 이전 단계가 도구 결과를 남기고 취소되면 다음 입력 앞에 그 결과가 남는다. 승인 뒤 다른 워커가 이어받을 때도 저장된 `dispatch_id`로 입력과 실행을 연결한다. 압축이 해당 입력까지 포함하면 계획의 입력 순번으로 원문을 복원한다.

이 순서는 Rust와 Python의 모델 요청에 기본 적용된다. 저장된 메시지와 공개 이벤트의 순번, 일반 `run`의 문맥 구성은 유지한다. 요청을 직접 재정렬하던 앱에서는 중복 삽입에 주의한다.

## 데이터 구조와 배포

- [마이그레이션 7](../../crates/stonetread-store/migrations/0007_dispatch.sql)은 `st_dispatches`에 대화와 메시지 ID별로 계획, 단계 상태, 입력 순번과 비교 정보를 저장한다. [공통 상태 전이](../../crates/stonetread-store/src/dispatch.rs)는 두 저장소에서 동일하다.
- `st_runs.request.dispatch_id`는 계획에 속한 Run과 차단 후속 Run에만 있다. 고유 인덱스로 일반 대기열과 계획별 대기열을 구분한다. 이전 실행에 계획을 소급 생성하지 않는다.
- 한 계획은 **1~64단계의 순차 실행**을 지원한다. 같은 Agent의 반복도 가능하다. 모델은 시작 시점까지의 공용 대화에서 이번 계획이 읽을 메시지를 고른다.
- 마이그레이션 포함 변경은 main에 병합한 커밋으로 배포한다. 스키마 적용 뒤 모든 워커가 새 실행 규칙을 지원할 때 계획 접수를 시작한다. 이전 버전으로 복귀하려면 먼저 신규 계획 접수를 중단하고 미완료 계획을 정리한다.

## 제안 · 대화만 저장하거나 호명된 Agent에게 응답 요청하기 {#routed-response}

**설계 제안이며 아직 구현하지 않았다.** 현재 공개 API를 사용한 그룹 대화에서 확인한 요구사항이다. 사람 사이의 발화도 다음 Agent 요청의 문맥이다. 어느 인스턴스가 답할지는 앱이 인증한 발화자, 대화 참여자와 실제 호명 위치를 확인해 정한다.

| 새 발화의 수신자 | 현재 사용할 API | 앱에 남는 처리 |
| --- | --- | --- |
| 0명 | `append` | 메시지만 저장하고 모델 호출 없이 HTTP 요청의 시작·종료를 반환한다. |
| 1명 | `respond_run` | 브라우저의 `runId` 아래에서 응답과 승인 질문을 받는다. |
| 여러 명 | `dispatch` 또는 `agui::dispatch`와 `subscribe` | 메시지 ID로 계획을 찾고 응답 순서, 발신자 표시, HTTP 요청 단위의 종료와 취소를 조합한다. |

`agui::dispatch`의 계획 누락은 오류다. “대화만 저장”을 누락된 계획으로 표현하면 라우팅 오류가 정상 처리로 보일 수 있다. 또 대화 전체 구독에는 동시에 시작된 다른 사람의 실행도 포함될 수 있다. 한 요청의 응답을 구성하려면 저장된 실행 소속을 알아야 한다.

### 제안하는 입출력

다음은 API의 형태를 검토하기 위한 의사 코드다. Rust와 Python에서 같은 의미로 제공할 수 있다.

```text
respond_routed(thread, request, authenticated_author, route)
  route(message) -> StoreOnly | Dispatch(plan)
  result -> 해당 요청의 AG-UI 스트림
```

1. 앱이 후보 메시지마다 명시적 경로를 반환한다. 호명과 참여 자격, 인스턴스별 기억 조회는 앱이 담당한다. 프레임워크가 메시지에서 이름을 찾아 권한을 부여하지 않는다.
2. Store는 새 일반 메시지, 경로, 첫 실행 예약과 요청 접수 기록을 한 번에 반영한다. `StoreOnly`에는 실행·모델 비용이 없다. 기존 이력과 질문 응답에는 새 계획을 만들지 않는다. `resume`은 원래 승인자와 원래 실행의 조건을 따른다.
3. 같은 대화·요청 ID와 같은 입력을 재전송하면 기록된 결과를 재사용한다. 발화자, 새 메시지 내용·ID 또는 계획이 바뀌면 충돌로 거절한다. 새 요청 ID에서 과거 메시지 ID가 다시 와도 같은 작업을 반복하지 않는다.
4. 스트림은 요청 ID로 한 번 시작하고 한 번 끝난다. 저장만 한 경우 성공으로 끝낸다. 실행이 있으면 해당 계획과 이어지는 실행의 공개 이벤트만 전달한다. 작성자와 도구 호출 ID를 보존하며 내부 추론·숨긴 메시지·다른 요청의 결과를 섞지 않는다.
5. 중단은 해당 요청에 속한 실행과 대기 중인 후속 단계에 적용한다. 이미 저장한 발화와 답은 유지한다. 연결 해제, 재접속, 사용자 취소를 서로 구별한다.

### 구현 전 확인할 동작

두 발화자가 같은 대화에서 동시에 요청한 경우, 0명·1명·여러 명이 섞인 배치, 접수 직후 통신 단절, 다른 워커의 인계, 첫 실행이 승인 대기 중인 계획, 늦게 도착한 중단 요청을 검증한다. 현재의 `agui::dispatch` 누락 검사와 `respond_run` 재전송 규칙은 보존한다. 저장 구조 변경과 동시 실행 순서는 별도 검토가 필요하다.
