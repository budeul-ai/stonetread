# Runtime::respond 설계 {#respond의-입력-접수와-run-예약}

단일 agent용 `Runtime::respond`는 새 일반 메시지와 그 메시지를 처리할 run을 같은 저장소 트랜잭션에 기록한다. 저장소는 새 run을 예약하거나 같은 agent·요청자의 대기 run에 요청을 합친다. 커밋 후 실행 조건을 확인하고 구독을 연다. [Rust 구현](../../crates/stonetread/src/runtime.rs)

## 요청별 응답과 대화 구독

AG-UI Rust SDK 1.0의 `Thread`는 POST 본문에 보낸 `runId`가 응답의 `RUN_STARTED`에 나타나야 요청의 성공·실패·승인 대기를 확정한다. `protocolVersion: "1.0"`인 요청에 커서가 없으면 Rust와 Python의 `respond`가 요청별 응답을 반환한다. 서버에 전달한 thread와 본문 thread가 일치해야 한다. Rust에서는 `respond_run`으로 이 동작을 명시할 수 있다.

새 일반 메시지의 실제 run은 요청 ID로 생성한다. 대기 run에 흡수된 입력이나 승인을 이어가는 입력은 기존 run을 사용한다. 저장소는 요청자와 agent, 요청 ID, 실제 처리 run의 관계를 입력과 같은 트랜잭션에서 기록한다. 같은 요청이 다시 도착하면 커밋된 작업의 결과를 재생한다. 같은 요청 ID에 다른 새 입력이 오거나 승인 답·도구 결과를 바꿔 재전송하면 트랜잭션 전체가 거절된다. 재전송을 확인할 때 일반 메시지는 원래 접수한 ID를 사용하고 승인·도구 결과는 실제 입력 값도 대조한다. 요청별로 투영한 시작과 종료 이벤트는 그 화면의 요청 ID를 사용한다. 실행의 실패·취소와 이 요청의 처리 run들이 낸 승인·대기 도구를 종결 결과에 반영한다. 처리 run이 둘이면 양쪽 질문을 모은다. 후속 대화의 승인은 이미 성공한 요청의 결과를 바꾸지 않는다. 이벤트가 보존 기간을 넘긴 경우에는 클라이언트가 보낸 이력과 이 요청의 실행이 저장한 메시지로 복원한다.

대화 전체를 따라가는 화면은 Rust와 Python의 `respond_thread` 또는 `subscribe`를 사용한다. `respond`에 `after`를 주거나 버전 선언이 없는 기존 요청을 보내도 대화 전체 구독이 열린다. 대화 구독은 실제 저장 이벤트 순번을 SSE ID에 담는다. 요청별 응답은 그 순번을 발급하지 않으므로 대화 재접속에는 대화 구독에서 마지막으로 적용한 순번을 사용한다.

## 보장의 단위

- 저장소가 **이번 트랜잭션에서 처음 저장한 일반 사람 메시지**가 하나 이상이면, 명시한 agent와 요청자에게 응답을 한 번 예약한다. 한 요청에 새 메시지가 셋이어도 예약 판단은 한 번이다. 접수의 기준점은 커밋이다.
- 이미 저장한 메시지, 비차단 질문의 답으로 저장한 메시지, 승인·거절, Client Tool 결과만 온 요청은 추가 응답을 예약하지 않는다. 입력 처리에서 결정한 기존 이어가기 run과 답을 읽을 run은 정상적으로 기록한다.
- 대화 전체 응답은 thread 구독이다. `after=None`은 join, 값이 있으면 그 위치에서 재개하고 thread가 한가해지면 끝난다. 저장소가 예약을 커밋한 뒤에도 구독 열기는 실패할 수 있다.
- 예약한 run이 실제 답을 내는 데에는 실행 가능한 워커, 유효한 agent, 모델과 도구가 필요하다. 취소·삭제·모델 오류·인계도 여전히 가능하다. 커밋 뒤 프로세스가 종료되어도 복구하려면 워커들이 MySQL 같은 영속 저장소를 공유해야 한다. `MemoryStore`는 살아 있는 저장소 인스턴스 안에서 원자성을 제공한다.

## API와 소유권

Python의 비동기 `respond()`는 Rust 메서드를 호출하고 이미 열린 구독을 반환한다. 앱은 경로에서 얻은 thread, 인증한 `by`, 응답할 agent를 전달한다. 대화 전체 응답에서는 서버가 생성한 run ID로 응답 run을 식별한다. `after`는 화면이 마지막으로 적용한 출력 이벤트 순번이다. [요청 변환](../../crates/stonetread-agui/src/request.rs) · [Python 설계](python-bindings.md)

저장소의 입력 접수와 응답 예약 인터페이스는 `record_response`다.

```rust
fn record_response<'a>(
    &'a self,
    input: ThreadInput,
    agent: AgentKey,
    candidate_run_id: RunId,
    plan: EventPlan<'a>,
) -> StoreFuture<'a, ResponseRecorded>;

pub struct ResponseRecorded {
    pub request_runs: Vec<RunId>,
    pub input: InputOutcome,
    pub response_run: Option<RunRecord>,
}
```

`input.by`와 `input.client_tools`는 `respond`에서 둘 다 필요하다. 도구를 제시하지 않은 화면은 `Some([])`를 보낸다. `response_run`은 실제로 생성되거나 요청을 흡수한 run이다. 중복 제출로 새 일반 메시지가 없으면 `None`이다. `Runtime::respond`는 저장 뒤 thread 구독을 반환한다. [현재 반환 타입과 요청 규칙](../../crates/stonetread-core/src/store.rs)

모든 `Store`는 `record_response`를 구현한다. `Waking`은 연산 전체를 위임하고 커밋에 성공한 후 thread를 깨운다. [Store 계약](../../crates/stonetread-core/src/store.rs) · [Waking 구현](../../crates/stonetread-agui/src/waking.rs)

## 입력에서 커밋까지

1. `Runtime::respond`는 `AgentKey`를 먼저 검증한다. thread와 요청자 검증, AG-UI 변환, 사용자 메시지의 author 지정, 입력 역할·ID 검사, 질문 종류·`may_answer`·기억 가능한 승인 범위 검사, Client Tool 결과 길이 제한은 `receive`와 공유한다. `Questions::prepare`에서 권한을 확인하고 `ThreadInput`을 조립한다. 앱 hook은 트랜잭션과 thread 잠금 밖에서 기다린다. Engine은 대화 전체 응답이면 후보 run ID를 한 번 생성하고, 요청별 응답이면 검증한 요청 ID를 사용한다. [입력 검증](../../crates/stonetread-engine/src/engine.rs) · [질문 분류와 권한 검사](../../crates/stonetread-engine/src/questions.rs)
2. `MemoryStore`는 `World::transact` 한 번에서 입력 처리와 응답 예약을 호출한다. `MysqlStore`는 실행 범위 행을 먼저 잠그고, 같은 트랜잭션에서 입력을 처리하고 필요한 run을 예약한 뒤 커밋한다. [MemoryStore 트랜잭션](../../crates/stonetread-store/src/memory/state.rs) · [MysqlStore 트랜잭션](../../crates/stonetread-store/src/mysql/tx.rs)
3. 먼저 입력 규칙 A1–A10, C1–C3을 적용한다. 잠금을 얻은 시점의 질문·도구 상태와 권한 검사 때의 `QuestionMessage` 분류를 함께 사용한다. 이미 닫힌 명시적 답은 `receive`의 skip 규칙을 따르고, 일반 글로 분류한 메시지가 새 질문을 우연히 닫지 않도록 한다. 답·도구 결과·grant·카드 변경·이어가기·이벤트는 하나의 입력 결과다. [MemoryStore 입력](../../crates/stonetread-store/src/memory/input.rs) · [MysqlStore 입력](../../crates/stonetread-store/src/mysql/input.rs)
4. **`input_outcome.messages`가 비어 있지 않을 때만** 기존 R1–R6의 예약 로직을 호출한다. `NewRun`은 같은 thread, 지정한 agent, `input.by`와 그 표시 이름, 화면의 `Some(client_tools)`, `run_id_given=false`, 빈 `messages`와 `skills`, `starts_after=None`으로 만든다. 입력 단계가 이미 저장한 메시지와 이벤트를 다시 추가하지 않는다. 새 후보 ID가 우연히 기존 ID와 충돌해 R2의 `Existing`이 나온다면 전체를 롤백하고 오류로 처리한다. 관계없는 기존 run에 새 글을 배정해서는 안 된다. [MemoryStore 예약](../../crates/stonetread-store/src/memory/request.rs) · [MysqlStore 예약](../../crates/stonetread-store/src/mysql/request.rs) · [현재 요청 생성](../../crates/stonetread-engine/src/queue.rs)
5. 커밋 이후에만 이어가기·읽기 run과 응답 run을 시작 대상으로 넘긴다. 같은 `RunRef`는 한 번만 포함하고, 흡수가 있었다면 최종 저장 상태를 기준으로 삼는다. 로컬 시작은 기존 시작 조건과 lease 획득을 따른다. 시작이 지연되거나 등록한 워커가 사라지면 `startable_runs`를 조회하는 워커가 맡는다. 모델 실행과 SSE 구독은 thread 행의 잠금을 잡지 않는다.

## 동시 실행과 재전송

메시지의 중복 키는 `(scope_id, for_agent_key, message_key)`다. AG-UI의 일반 사용자 메시지는 공용 범위를 쓴다. 같은 키로 본문이나 글쓴이를 바꾸어 다시 보내도 먼저 커밋한 메시지가 기준이다. 서로 다른 사람에게는 run 대기 키 `(scope_id, agent_key, requested_by)`를 적용한다. thread 전체에서 동시에 도는 run은 하나다. [고유 키와 제약](../../crates/stonetread-store/migrations/0001_init.sql)

| 두 요청의 관계 | 커밋 결과 |
| --- | --- |
| 같은 메시지 ID를 동시에 보내거나 응답을 잃고 재전송 | 먼저 접수한 트랜잭션이 메시지와 예약을 남긴다. 나중 요청은 같은 입력분으로 새 응답을 예약하지 않고 구독을 연다. 대화 구독의 `after`만 바꿔도 새 모델 작업은 생기지 않는다. 요청별 응답은 검증한 요청 ID로 저장된 결과를 전달한다. |
| 같은 ID, 서로 다른 agent 또는 요청자 | 먼저 커밋한 요청의 agent·요청자가 응답을 맡는다. 한 메시지로 여러 agent를 부르는 앱은 기존 `receive` 뒤에 명시적으로 각각 `run`을 요청한다. |
| `[u1, u2]`와 `[u2, u3]` | 각 요청이 새로 저장한 일반 메시지가 있을 때만 응답 예약을 판단한다. `u2`는 먼저 커밋한 요청이 저장한다. 텍스트가 같아도 새 ID를 보내면 새 입력으로 접수한다. |
| 같은 agent·요청자의 run이 이미 대기 중 | R3에 따라 해당 run에 흡수한다. 앱이 지정한 run ID가 없으므로 흡수 사실만을 위한 `merged` 행은 만들지 않는다. 이미 도는 run이 새 대기 run을 읽고 합치는 시점은 기존 `begin_step`과 `read_messages_while_running`이 정한다. |
| 승인과 새 일반 글이 동시에 오고 같은 agent·요청자가 이어감 | 이번 트랜잭션이 만든 이어가기 run이 아직 대기 중이므로 새 예약을 흡수할 수 있다. `continues`는 남고 도구는 한 번 실행된다. 이어가는 run은 원래 스냅숏의 도구 정의 가운데 이번 화면도 제시한 이름만 사용한다. [도구 목록 결정](../../crates/stonetread-engine/src/assemble.rs) |
| 답을 이어갈 agent·요청자와 새 글에 답할 agent·요청자가 다름 | 이어가기와 일반 응답을 각자 기록한다. 둘의 시작 차례와 허용 조건은 기존 큐가 결정한다. `Some([])`이면 이어가는 run에서도 Client Tool을 제시하지 않는다. |

`respond`가 반환하는 구독은 커밋된 대화의 이벤트를 전달한다. 같은 메시지 ID로 다시 보내거나 마지막 이벤트 순번으로 재접속할 수 있다.

## 장애와 운영 경계

| 시점 | 결과와 복구 |
| --- | --- |
| 검증 거부 또는 커밋 전 쓰기 실패 | 이번 요청의 메시지·질문·grant·도구 결과·run·이벤트 전체가 롤백된다. 알 수 없는 thread의 첫 입력도 커밋 전에는 thread를 남기지 않는다. 빈 입력을 성공적으로 접수하면 기존 수신 규칙에 따라 빈 thread가 생길 수 있다. 이때 추가 run은 없다. |
| 커밋 성공 후 프로세스 종료, HTTP 연결 종료, 구독 열기 실패 | 예약과 입력은 유지된다. 다른 워커가 실행을 시작하거나 이어가고, 화면은 같은 메시지 ID로 다시 보내거나 마지막 적용 순번에서 구독한다. 저장을 성공했는지 알 수 없는 `STORE_FAILED`도 같은 ID로 재전송한다. 같은 ID로 재시도하면 이미 커밋된 일반 메시지에 새 응답을 예약하지 않는다. |
| DB 교착·잠금 시간 초과 | 기존 MySQL 재시도 정책인 1213·1205에 한해 입력과 예약 전체를 재시도한다. 후보 ID와 준비한 입력을 재사용한다. 트랜잭션 안의 이벤트 생성은 재실행 가능해야 하고 롤백한 이벤트는 구독자에게 발행하지 않는다. 커밋 응답을 잃은 네트워크 오류는 성공 여부가 불명확한 경우로 다룬다. [재시도 정책](../../crates/stonetread-store/src/mysql/mod.rs) |
| 종료·보관·삭제와 경합 | 종료가 끝난 Engine은 쓰기 전에 `SHUT_DOWN`이다. 정상 종료 중에는 기존처럼 요청을 저장·예약할 수 있고, 이 프로세스에서 시작하거나 구독을 열지 못하면 다른 워커가 맡는다. 보관·삭제가 먼저 thread 잠금을 잡으면 각각 `THREAD_ARCHIVED`, `THREAD_DELETED`로 전체를 거부한다. 요청이 먼저 커밋되면 이후 보관·삭제의 기존 처리 규칙을 따른다. |
| agent 구성 또는 실행 실패 | 형식이 잘못된 키는 쓰기 전 `INVALID_ID`다. 형식이 맞지만 등록되지 않은 agent는 예약 후 run에서 `AGENT_NOT_FOUND`로 끝난다. resolver·모델·도구 실패는 기존 run 상태와 이벤트로 전달한다. |

[접수 테스트](../../crates/stonetread/tests/respond.rs)에는 롤백, 커밋 응답 유실, 중복 전송, 동시 요청을 포함한다.
