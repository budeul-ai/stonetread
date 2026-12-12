# Runtime과 실행 수명주기

같은 사용자 입력도 접수 방법에 따라 재시작 후 복구할 수 있는 범위가 달라진다. 아래는 현재 Rust·Python SDK 기준이다. [실행 예제](../components/runtime.mdx) · [스케줄링](scheduling.md) · [멀티 Agent 실행 계획](multi-agent.md)

## 요청 경로 선택

| 상황 | 현재 호출 | 한 번의 커밋에 들어가는 작업 |
| --- | --- | --- |
| 앱이 Agent 한 명에게 작업을 맡김 | `run`에 메시지를 함께 전달 | 새 메시지, 이벤트, 실행 예약 또는 기존 대기 Run에 합치기 |
| 화면 요청에 Agent 한 명이 응답 | `respond` | 입력 전체, 이어가기, 새 일반 메시지에 대한 응답 예약. 커밋 뒤 구독을 연다. |
| 외부 채널에서 고정 키로 한 건 접수 | `accept_message` | 메시지, 예약, 외부 키와 접수 순번의 연결. |
| 메시지별 Agent와 순서를 미리 결정 | `dispatch` 또는 `dispatch_agui` | 접수와 전체 순서, 첫 대기 Run. 성공한 단계가 끝날 때 다음 단계의 Run이 생긴다. |
| 앱이 새 메시지를 보고 여러 Agent를 선택 | `receive` 후 각 `run` | `receive`는 입력과 필요한 이어가기를 함께 처리한다. 새 일반 메시지에 대한 각 `run`은 별도 커밋이다. |
| 대화에 기록만 추가 | `append` | 메시지를 저장한다. 일반 입력에 대한 실행은 예약하지 않는다. |
| 대화 없이 독립 실행 | Rust `RunRequest::threadless`, Python `threadless=True` | 루트 Run ID별 실행 범위에 요청을 기록한다. 일반 대기열 병합을 적용하지 않는다. |

새 메시지의 응답자를 앱이 직접 고르는 경우, `receive`가 성공한 직후 프로세스가 멈추면 아직 호출하지 않은 `run`을 Store가 복구할 수 없다. **`dispatch`**는 이 지점에서 입력과 전체 실행 순서를 함께 기록한다. 현재 단일 Agent API는 유지한다.

## 실행과 결과 조회 {#run-lifecycle-누가-언제-도는가}

| 시점 | 기록과 관찰 방법 |
| --- | --- |
| 접수 | `run`은 핸들을 반환한다. `status`는 반환 당시의 값이고 `current_status()`가 저장된 상태를 새로 읽는다. |
| 시작 | 워커가 담당 기한과 `attempt`를 갱신하고 대화 Run이면 `RUN_STARTED`도 같은 트랜잭션에 기록한다. 준비를 마치면 AgentSnapshot과 입력 경계를 저장한다. |
| 실행 | 모델 호출과 도구 결과를 기록한다. Store는 `attempt`와 `write_seq`를 검사한다. 워커가 바뀌어도 같은 쓰기 순번을 중복 적용하지 않는다. |
| 종료 | 종료 상태, 이벤트, 요약, 질문, 완료 알림 행을 함께 기록한다. 다음 Run의 시작과 알림 전달은 별도다. |
| 재조회 | `run_handle`로 다시 연다. `wait()`는 병합 대상을 따라가지만 질문으로 끝난 뒤 생긴 후속 Run이나 Observer 전달 완료까지 기다리지는 않는다. |

`run`을 요청한 사람이 명시되지 않으면 첫 사용자 메시지의 작성자를 사용한다. 메시지 없이 시작하고 요청자도 지정하지 않으면 요청자는 없다. 이어가는 Run은 원래 요청의 표시 이름을 물려받는다. [RunHandle](../../crates/stonetread-engine/src/handle.rs) · [이어가기 예제](../examples/multi-agent.md)

### 실행 밖의 이벤트

사용자 메시지, 질문의 답과 만료를 기록할 때는 실행 범위 잠금 안에서 `running_run_id`를 확인한다. 실행 중이면 해당 Run의 `CUSTOM` 이벤트로 기록한다. 실행 중인 Run이 없으면 별도 이벤트 묶음을 만든다. 이 경로는 담당 워커의 쓰기 순번을 바꾸지 않는다. [실행 밖의 소식](output.md#run이-아닌-소식)

## 단일 Agent의 입력과 예약 {#respond의-입력-접수와-run-예약}

`respond`는 한 요청 안에서 처음 저장한 일반 사용자 메시지가 하나 이상일 때 응답을 한 번 예약한다. 새 메시지가 셋이어도 한 번이다. 중복 메시지, 이미 열린 질문에 대한 답, Client Tool 결과만 있으면 새 일반 응답을 예약하지 않는다. 기존 작업을 이어가는 실행은 별도로 생길 수 있다.

| 구독 | 선택 조건 | 재전송과 복구 |
| --- | --- | --- |
| 요청별 응답 | `protocolVersion`이 `1.0`이고 `after`가 없음. Rust는 `respond_run`으로 명시할 수도 있다. | 본문과 경로의 대화 ID가 일치해야 한다. 요청의 `runId`로 시작·종료를 표시하며 실제 처리 Run들과의 관계를 기록한다. 같은 요청 ID의 새 입력이나 달라진 답·도구 결과는 거절한다. |
| 대화 전체 | `respond_thread`, 커서가 있거나 버전 선언이 없는 `respond`, 별도 `subscribe` | 대화의 실제 이벤트 순번을 사용한다. 마지막 적용 순번 다음부터 다시 읽는다. 요청별 응답은 이 커서를 발급하지 않는다. |

요청별 응답에 둘 이상의 실제 실행이 연결되면 각 실행의 차단 항목을 모은다. 따라가는 실행이 서브에이전트만 기다리며 끝나면 응답은 닫히지 않고 그 실행을 잇는 실행까지 따라가므로, 위임의 결과와 답이 같은 응답에 담긴다([Subagent](subagents.md#ag-ui)). 이벤트 보존 기간이 지나면 제출한 이력과 해당 실행이 남긴 메시지로 복원한다. [요청 분기](../../crates/stonetread/src/runtime.rs) · [출력과 구독](output.md)

### Skill을 선택해 접수하기

화면에서 Skill을 고르고 기존 구독을 계속 쓸 때는 `accept_agui_with`를 호출한다. 사용자 메시지, 승인 답변, Client Tool 결과, 응답 예약과 접수 기록이 한 트랜잭션에 들어간다. 예약에 실패하면 입력과 이벤트도 함께 롤백된다.

```rust
let options = AguiRunOptions::new()
    .skills(["brief", "formal"])
    .output_speed(OutputSpeed::Unlimited);
let runs = runtime
    .accept_agui_with(&thread, "lead", &request, &author, options)
    .await?;
```

- 새 일반 메시지가 있으면 선택한 Skill을 순서대로 한 번씩 적용한다. 기존 대기 Run이 요청을 흡수하면 Skill은 합치고 출력 속도는 기존 값을 유지한다. `starts_after(run_id)`도 [대기 Run의 순서 규칙](scheduling.md)을 따른다.
- 승인 답변이나 도구 결과만 보내면 기존 실행이 이어진다. 반환값은 실제 실행을 맡은 Run ID 목록이다. 새로 예약할 일도 기존 접수 기록도 없으면 빈 목록일 수 있다.
- 경로의 대화 ID와 본문의 `threadId`를 일치시킨다. 새 요청마다 고유한 `runId`를 주고 재전송 때는 입력 ID와 실행 옵션을 그대로 유지한다. 같은 요청에 새 메시지나 다른 옵션을 실으면 `INVALID_ARGUMENT`가 반환된다.
- 구독도 함께 열 때는 `respond_with(&thread, "lead", &request, &author, after, options)`를 쓴다. 구독 방식은 `respond`와 같고 대화 커서를 사용하는 경우에도 요청 ID와 실행 옵션을 확인한다.

### 저장 순서

1. [Engine](../../crates/stonetread-engine/src/engine.rs)이 메시지와 결과를 준비한다. 앱 콜백과 외부 조회는 실행 범위 잠금 밖에서 끝낸다. 요청별 응답에는 검증한 요청 ID를 사용하고 대화 응답에는 후보 Run ID를 한 번 만든다.
2. `Store::record_response`가 입력과 응답 예약을 한 트랜잭션에서 처리한다. [MemoryStore](../../crates/stonetread-store/src/memory/mod.rs)는 `World::transact`를 사용하고 [MySQL](../../crates/stonetread-store/src/mysql/mod.rs)은 실행 범위 행을 먼저 잠근다.
3. 입력을 중복 제거하고 열린 질문과 도구 상태를 다시 확인한다. 이미 닫힌 명시적 답은 `Received.skipped_answers`로 구분한다. `resume`의 `cancelled`는 질문을 열린 채 둔다. 일반 메시지로 온 닫힌 질문의 답은 일반 글로 처리한다.
4. 새 일반 메시지가 있으면 지정한 Agent와 요청자로 대기 Run을 만들거나 기존 대기 Run에 합친다. 이어가기와 일반 요청의 Agent·요청자가 같으면 같은 대기 Run을 쓸 수 있다. 도구 목록은 비어 있는 경우도 명시적으로 전달한다. [대기 Run 규칙](scheduling.md)
5. 요청별 응답은 접수 기록까지 함께 저장한다. [Waking](../../crates/stonetread-agui/src/waking.rs)은 커밋 뒤 대화 구독자를 깨운다. Engine은 중복된 실행 참조를 제거하고 워커에 시작을 요청한다.

### 충돌과 복구

| 상황 | 현재 처리 |
| --- | --- |
| 일반 대화 이력 `[u1, u2]`와 `[u2, u3]` | 같은 범위의 같은 메시지 ID는 처음 커밋한 내용이 남는다. 두 번째 요청은 새 글 `u3`가 있으면 한 번 예약한다. |
| 일반 대화에 같은 메시지 ID를 다른 Agent로 재전송 | 먼저 접수한 쪽이 응답을 맡는다. 재전송으로 응답자를 추가할 수 없다. |
| 외부 채널 키 재사용 | `accept_message`는 같은 원본 키의 작성자·Agent·본문이 다르면 거부한다. 일치하면 최초 메시지 순번과 현재 담당 Run 핸들을 반환한다. |
| 커밋 전 실패 | 입력·예약·이벤트를 함께 롤백한다. MySQL은 1205·1213에 한해 같은 준비 데이터로 전체 트랜잭션을 재시도한다. |
| 커밋 응답 유실, 구독 열기 실패 | 같은 ID로 재전송한다. 새 키로 재시도하면 중복 실행될 수 있다. 영속 Store를 공유하는 다른 워커가 커밋된 대기 Run을 회수할 수 있다. |
| 등록되지 않은 Agent | 유효한 형식의 키는 접수될 수 있다. 실행은 `AGENT_NOT_FOUND`로 끝난다. |

일반 사용자 메시지의 중복 제거와 요청별 접수 기록은 서로 다른 규칙이다. [접수 테스트](../../crates/stonetread/tests/respond.rs) · [요청 기록](../../crates/stonetread-store/src/receipt.rs) · [저장 순서](storage.md#한-트랜잭션에-드는-것)

## 공개 출력과 최종 답변

Rust와 Python의 `read_output_page`는 대화에서 커밋된 공개 assistant 본문을 메시지 순번으로 읽는다. 한 페이지는 최대 100개 순번을 확인한다. 도구 호출에 붙은 “조회 중”도 들어갈 수 있다. `has_more() == false`는 이 조회 범위의 마지막이라는 뜻이다. [공개 출력 구현](../../crates/stonetread/src/output.rs)

실행 중 추가 입력을 합친 예에서 두 번째 입력의 최초 순번은 2로 유지됐다. 재전송으로 받은 핸들은 첫 Run을 가리켰다. 순번 3의 “조회 중”을 읽었을 때 Run은 실행 중이었고, 순번 5에 최종 답변이 저장됐다.

- **대화 전체 전달** · `(thread_id, seq)`로 중복을 관리하고 처리한 페이지의 커서를 저장한다.
- **작업별 답변 한 건** · 실행 결과, 남은 차단 항목과 후속 실행을 확인한다. `RunResult.text`는 마지막 완전한 assistant 본문이므로 단독으로 완료 판정에 쓰지 않는다. [계획별 최종 메시지](multi-agent.md#호출-방법)

## 취소와 워커 종료

- **중지.** 중지 요청은 어느 pod가 받든 run 행에 표시한다. run을 돌리는 pod가 다음 쓰기 주기에 본다. run을 돌리는
  pod가 받은 중지는 바로 알린다. 글을 받고 있던 중이면 아직 나가지 않은 글을 바로 내보내고 그 메시지를
  `incomplete`로 저장한다. 실행 중인 도구에는 2초를 준 뒤, 그때까지 끝나지 않은 호출을 `unknown`으로 적는다. 그
  2초는 run의 도구 모두에 하나인 기한이고 중지를 본 때부터 센다. 도구마다 2초가 아니다. 시작하기
  전에 멈춘 줄 선 run은 RunObserver에게 알리지 않는다. 합쳐진 run을 멈추면 그 run을 합친 run이 멈춘다.
  그래서 저장된 글은 화면에 나간 글과 같다(아래 [담당과 인계](#담당과-인계)). 실행 중인 도구는 멈춤을
  `cx.is_cancelled()`와 `cx.cancelled()`로 보고, 멈췄으면 `ToolError::stopped(..)`로 알린다. 멈출 수 없는
  도구는, 도구가 멈췄다고 알리지 않으면 `unknown`으로 적는다. `cancel(run)`과 `cancel_thread`는 열린 기다리는
  질문을 `cancelled`로 닫고, `awaiting_approval`, `awaiting_client`, `approved`인 호출을 `cancelled`로 바꾼다.
  승인된 호출은 중지 뒤에 실행되지 않는다. 열린 기다리지 않는 질문도 닫힌다. 질문으로 끝난 run(`interrupted`,
  또는 Client Tool 호출이 열린 채 `succeeded`)도 `cancel(run)`으로 이렇게 닫을 수 있고, 그 run의 상태는
  그대로다. 알려진 한계가 하나 있다: `cancel_thread` 직전에 성공한 run은 그 RunObserver가 중지 뒤에
  새 run을 시작할 수 있다.
  - **중지는 그 단계에 닿는다.** `cancel(run)`은 그 run과, 그 run이 이어 가는 run(`continues`)과, 그 run을 이어
    가는 run에 한 단계씩 적용된다. 이어 가는 run을 멈추면 물은 run의 승인된 호출이 `cancelled`가 되고 다른 열린
    질문도 닫힌다. 물은 run을 멈추면 그것을 이어 가는 run도 멈춘다. 합쳐진 run은 Store가 합친 run까지 따라간다.
  - **끝내는 중의 중지.** 끝내기가 글이 다 나가기를 기다리는 동안 중지가 오면, `Interrupted`로 끝내려던 run은
    `Cancelled`로 끝난다. 그 질문은 만들지 않고, 기다렸을 호출은 `cancelled`가 된다. `Succeeded`나 `Failed`로 끝내는
    것은 그대로다. 승인으로 끝나는 답의 마지막 글이 아직 속도에 맞춰 나가는 동안 온 중지도 그렇다: run은
    `cancelled`로 끝나고, 스트림은 멈춘 run의 것으로 끝나며 닫힌 질문을 가리키는 interrupt는 없다. 다른 Engine이 한 쓰기
    주기 안에 받은 중지는 끝낸 뒤의 두 번째 `cancel`이 닫고, run은 열린 것 없이 `interrupted`로 남는다.
  - **시작하지 않은 호출.** 멈추면 그 run의 아직 `pending`인 호출은 `cancelled`가 된다.
  - **중지 뒤의 질문.** 중지 뒤에 도구가 남기려는 질문은 받지 않고("the run was stopped, so no question can be
    asked"), 유예 동안 끼어든 질문은 끝내기가 닫는다.
  - **글.** 기다리던 글은 본문이 끝날 때가 아니라 중지를 본 즉시 서둘러 내보낸다.
  - **멈춘 run이 `unknown`으로 남긴 호출은 그대로 끝이다.** 다시 실행하지도, 다시 실행할지 묻지도 않고, 결과는
    "결과를 모른다"로 적힌다. 아래 "결과를 모르는 도구 호출"의 규칙은 run이 멈추지 않은 호출에만 적용한다.
  - **중지 뒤에는 run을 줄 세우지 않는다.** 멈춘 단계를 이어 가는 run을 새로 만들지 않는다. 그 호출들은 그 Agent의
    다음 run이 결과 없는 호출을 대신하는 결과로 읽는다([Store](storage.md#주기적으로-찾는-것)).
  - **끝나지 않는 hook은 중지를 붙잡지 못한다.** run 안에서 Engine이 기다리는 앱의 hook은 모두 run의 중지, 그리고
    끝내기의 기한과 겨룬다: 조립할 때의 AgentResolver, `ContextSource`, Skill을 가져오는 함수, Toolset의 `list_tools`, 앱의
    `gate` 콜백(실행 직전 재검사 포함), 앱의 압축, 앱의 run 요약이다. Toolset의 인증 정보는 `list_tools`와 도구 호출 안에서 불리므로
    함께 든다. 중지가 오면 기다림이 끝나고 run은 `cancelled`로 끝난다. 끊긴 앱의 압축은 그 단계를 압축하지 않는다.
    앱의 run 요약은 끝내는 자리에서 돌므로, 끊기면 run은 끝난 대로(`succeeded`) run 요약 없이 남는다. hook에 따로
    기한을 두지는 않는다.
- **종료 중인 워커.** 종료를 시작하면 이 워커에서는 새 run을 시작하지 않는다. 종료 절차를 진행하는 동안 접수한 요청은 Store에 남아 다른 워커가 처리할 수 있다. `shutdown()`이 끝난 뒤에는 Engine을 사용하는 호출이 `SHUT_DOWN`으로 끝난다. [종료 API](api.md#끝내기)
- **실행 중인 작업을 정리하는 순서.** 모든 run, 팀 상태를 확인 중인 작업, 전달 중인 RunObserver가 하나의 `shutdown_timeout`(기본 20초)을 공유한다. 모델 응답 또는 도구 결과가 다음 저장 경계에 도달하면 그 지점에서 인계한다. 결과가 마지막 답·승인 질문·Client Tool 호출이라면 현재 워커가 run 종료까지 기록한다. 기한을 넘기면 대기 중인 출력을 먼저 기록하고 도구에 중지 신호를 보낸다. run 본문에 최대 500ms를 더 주고, 중지를 확인한 도구는 `cancelled`로 기록한다. 이후 남은 본문과 도구를 중단하고 마지막 쓰기를 시도한 뒤 담당을 넘긴다. Store 호출까지 지연되는 경우를 위해 정리에도 2초의 추가 기한이 있다. 정상 인계는 실패 횟수에 포함하지 않는다.
- **재개 시점.** 다른 워커는 정상 인계 표시와 1초의 유예 기간을 확인한 뒤 첫 점검에서 run을 맡을 수 있다. 이미 AgentSnapshot이 있으면 AgentResolver에서 실행 코드를 다시 얻어 저장된 설정으로 재개한다. 최초 준비 전에 인계된 경우에는 새 워커가 context 소스 호출 등 남은 준비를 수행한다.
- **스키마 적용.** 배포 단계나 첫 실행 전에 앱이 `MysqlStore`의 `migrate()`를 호출한다. 여러 워커가 동시에 호출하면 잠금을 획득한 워커가 마이그레이션을 적용하고 나머지는 대기한다. [Store 초기화](../components/store.mdx)

### 담당과 인계

담당권(lease)은 워커가 특정 기한까지 해당 run을 실행할 수 있는 권한이다. Store는 담당 워커, 기한, 실행 시도 번호를 같은 run 행에 기록한다.

| 컬럼 | 뜻 |
| --- | --- |
| `lease_owner` | 돌리고 있는 pod의 이름. `worker_name`으로 정한다 |
| `lease_until` | 담당 기한. 이 시각까지는 그 pod가 맡는다 |
| `attempt` | 이 run을 맡은 것이 몇 번째인지. 맡을 때마다 1씩 오른다 |
| `failed_attempts` | 맡은 쪽이 실패한 뒤에 인계받은 횟수. 실패는 담당 기한이 지난 것과 본문이 panic한 것이다. `max_attempts`와 견준다 |
| `lease_handed_over` | 맡은 쪽이 일부러 넘겼다는 표시. 다음 인계는 실패로 세지 않고 이 표시를 지운다 |

pod-1이 run을 돌리다 죽고 pod-2가 인계받는 과정이다. 담당 기한의 길이(`lease_duration`)는 기본 15초이고,
기한은 5초마다 뒤로 미룬다.

| 시각 | 일어나는 일 | run 행 |
| --- | --- | --- |
| 0초 | pod-1이 run을 시작한다 | `lease_owner = pod-1`, `lease_until = 15초`, `attempt = 1` |
| 5초 | pod-1이 담당 기한을 뒤로 미룬다. `lease_until`을 "지금 + 15초"로 고쳐 쓴다 | `lease_until = 20초` |
| 10초 | 다시 미룬다 | `lease_until = 25초` |
| 12초 | pod-1이 죽는다. 더는 미루지 못한다 | 그대로 |
| 25초 | `lease_until`이 지난다 | 그대로 |
| 26초쯤 | pod-2가 "담당 기한이 지난 run"을 찾아 인계받는다 | `lease_owner = pod-2`, `lease_until = 41초`, `attempt = 2` |
| 그 뒤 | pod-2가 저장된 것에서 이어 간다 | |

- **담당권 갱신.** 워커는 주기적으로 `lease_until`을 Store의 현재 시각에 `lease_duration`을 더한 값으로 갱신한다.
- **인계받는 것은 한 pod만 성공한다.** "`lease_until`이 지났을 때만" 고쳐 쓰는 갱신이라, 둘이 동시에
  시도해도 먼저 한 쪽만 행을 바꾼다.
- **이전 워커의 뒤늦은 쓰기.** pod-2가 인계받은 뒤 pod-1이 재개되면 pod-1의 `attempt=1`과 Store의 `attempt=2`가 일치하지 않는다. `RunWriter`는 각 워커에서 도구 결과, 질문, 출력 묶음을 차례로 쓰고, 매 트랜잭션에서 예상 `attempt`와 `write_seq`를 검사한다. 조건부 갱신에 실패하면 run 행을 다시 읽는다. 담당권을 잃었으면 실행을 중지하고, 같은 묶음이 이미 커밋됐고 응답만 유실됐으면 다음 쓰기로 진행한다. [쓰기 확인](storage.md#쓰기-확인)
- **담당 기한이 지났는지는 DB의 시계로만 잰다.** pod마다 시계가 조금씩 달라도 판단이 어긋나지 않는다.
- **run을 맡은 쪽도 자기 기한을 본다.** pod는 마지막으로 담당 기한을 뒤로 미룬 시각을 자기 시계로
  기억하고, 무엇을 시작하기 전마다 기한이 남았는지 본다: 도구를 시작할 때마다, 단계의 모델 요청, 압축의 모델
  요청이다. 중지도 같은 자리에서 본다. 남은 것이 5초(기한을 미루는 간격)보다 적으면
  아무것도 쓰지 않고 그 run을 이 프로세스에서 멈춘다. 담당이 끝나면 다른 pod가 인계받는다. 자기 시계는 프로세스의
  단조 시계에 Store의 `ClockOffset`을 더한 것이라, 시험이 Store의 시계를 움직이면 함께 움직인다.
- **기한이 지난 run을 인계받는 조건.** 워커는 담당 기한의 길이(기본 15초) 동안 Store에 정상적으로 연결된 뒤에 다른 워커의 만료된 run을 인계받는다. 이때 `lease_until`이 지난 뒤에도 1초의 여유를 둔다. 일시적인 DB 연결 장애가 담당권 이전으로 번지는 일을 줄이기 위한 조건이다. 정상적으로 반납된 run에는 이 15초 대기를 적용하지 않는다. 자신의 프로세스에서 아직 실행 중인 run은 인계 대상에서 제외한다.
- **주기적으로 찾는다.** 모든 pod의 `RunQueue`가 몇 초마다 시작할 수 있는 줄 선 run, 담당 기한이 지난 run, 맡은 시간이
  지난 RunObserver 행, 만료 시각이 지난 열린 질문(승인, 입력, Client Tool 호출, 다시 실행할지 묻는 질문,
  기다리지 않는 질문. 닫는다), 지울 이벤트가 있는 thread(가장 오래된 이벤트가 24시간보다 오래된 것. 지운다,
  [Store](storage.md#이벤트-지우기))를 찾는다. 맡는 것은 `max_concurrent_runs`까지다. 그 간격(`sweep_interval`,
  2초)은 Engine의 설정이고 `Runtime`의 설정이 아니다. 이어 가는 run을 만드는 찾기는 없다. 이어 가는 run은 답이나 만료의 트랜잭션이 고르거나 만들고, 읽히지 않은 답을 남기고 끝나는 run이 그 답을 읽을 run을 줄 세운다. 아무도 시작하지 않은 줄 선 이어 가는 run은 시작할 수 있는 run을 찾는 데서 찾는다.
  멈추거나 실패하거나 결과를 쓰지 않고 끝난 이어 가는 run 대신 새로 만드는 것은 없고, 그 호출들은 그 Agent의 다음
  run이 결과 없는 호출을 대신하는 결과로 읽는다([Store](storage.md#주기적으로-찾는-것)).
- **점검할 때 각 조회에는 기한이 있다.** 시작 대상, 기한이 지난 run과 질문, 팀 작업, 삭제할 이벤트, 전달할 RunObserver를 찾는 각 조회에 `store_write_timeout`(기본 15초)을 적용한다. 조회 기한을 넘기면 그 항목은 다음 주기에 다시 확인하고 나머지 점검은 계속한다. 기한 초과는 Store 연결 실패로 처리하므로 만료된 run을 인계받기 위한 정상 연결 시간도 다시 센다. 같은 워커가 한 팀을 점검하는 동안 받은 알림은 모아서 현재 점검이 끝난 직후 한 번 더 확인한다.
- **맡은 쪽이 실패하는 횟수에는 한도가 있다.** 세는 것은 실패한 담당뿐이다(`failed_attempts`): 담당 기한이 지난
  것과, run의 본문이 panic해서 내려놓은 것이다. 일부러 넘긴 담당(`shutdown`, run을 돌려주는 본문)은 세지 않는다.
  `attempt`는 그래도 맡는 쪽이 바뀔 때마다 오른다. 인계받은 run의 `failed_attempts`가 `max_attempts`(기본 5)에 닿으면
  run은 `TOO_MANY_ATTEMPTS`로 실패하고 `RUN_ERROR`를 낸다. 글은 "the run's owner failed {n} times (its lease lapsed,
  or its body panicked), which reaches the limit of {max}"다. pod를 죽이는 run이 pod를 차례로 죽이지 않는다. 인계받을
  때 그렇게 정하고, 아래의 고치기와 함께 확인을 거친 끝내기 하나로 쓴다. 실행 중이던 호출은 `unknown`이 된다. 그
  사이에 죽으면 다음에 인계받는 쪽이 같은 일을 되풀이할 뿐이다.
- **run을 돌리던 코드가 panic하면** 그 run의 담당을 바로 내려놓는다. 실패한 뒤에 내려놓는 것(`Release::AfterFailure`)이라
  다음 인계가 실패를 하나 센다. 그래서 되풀이되는 panic은 `TOO_MANY_ATTEMPTS`로 끝난다.
- **Store를 읽는 것이 계속 실패하면** 다시 해 본 뒤 그 run을 이 프로세스에서 멈춘다(실패로 끝내지 않는다). 담당이
  끝나면 Store에 접근할 수 있는 워커가 인계받는다. 담당을 잃은 run의 handle은 Store를 보며 계속 기다린다.
- **담당을 내려놓을 때는 `lease_until`을 지금으로 당겨 놓는다.** 배포할 때 pod는 도는 run마다 다음 단계가
  저장되기를 `shutdown_timeout`만큼 기다린 뒤 이렇게 한다. 다른 pod는 담당 기한을 기다리지 않고, 다음 주기적인
  점검에서 인계의 여유(1초)가 지나면 인계받는다. 배포할 때 내려놓는 것은 넘기는 것(`Release::HandOver`)이라 행에
  `lease_handed_over`를 적고, 다음 인계는 실패로 세지 않는다.

pod가 죽었을 때 잃는 것과 잃지 않는 것이다. "진행 중이던 일의 일부는 잃어도 된다"를 이렇게 정했다.

| | |
| --- | --- |
| 잃지 않는다 | 끝난 단계의 메시지와 도구 결과, 질문과 그 답, 끝난 run과 그 run 요약, 화면에 나간 글 |
| 잃는다 | 죽는 순간 받고 있던 모델 응답 하나(다시 요청한다), 실행 중이던 도구의 결과(`unknown`으로 적는다. [결정 D](decisions.md)), 마지막 쓰기 주기에 아직 쓰지 않은 출력 |
| 사용자가 보는 것 | 쓰다 만 답은 화면에 그대로 남고 쓰다 만 것으로 표시된다. 인계될 때까지 담당 기한의 길이만큼 멈췄다가, 인계받은 pod가 저장된 것에서 계산한 자리부터 이어 간다 |

인계받은 pod는 쓰다 만 메시지를 화면에 나간 데까지 저장하고 `metadata.stonetread.incomplete`로 표시한다.
기록의 이벤트는 저장된 뒤에 나간 것이라, 나간 데까지가 곧 기록에 있는 데까지다. 열려 있던 메시지와
tool call을 닫는 이벤트도 인계받은 pod가 쓴다. `MESSAGES_SNAPSHOT`은 보내지 않는다. 그다음 어디까지
왔는지를 저장된 것에서 계산해 이어 간다.

- **고치는 것은 run lifecycle의 일이다.** Agent loop가 시작하기 전에 한다. 그 run의 이벤트를 기록에서 읽어,
  stonetread-agui의 `EventTranslator`가 그것을 내부 이벤트로 되읽는다(`read_back`). 이벤트는 wire의 모양이고 AG-UI wire 형식은 stonetread-agui가 처리한다. 공유 상태도 이렇게 되살린다.
- **`read_back`은 run의 차이가 적용될 바탕을 받는다**(`ReadBackBase`): 마지막으로 끝난 run이 남긴 thread의 공유
  상태와, thread의 activity 메시지에 저장된 내용이다. run의 첫 상태 변화는 thread의 상태에 대한 차이(`STATE_DELTA`)로
  나가고, activity의 patch는 앞의 run이 만든 activity를 고칠 수 있어서, 바탕 없이는 접을 수 없다. 인계의 고치기는
  `read_back`을 부르기 전에 그 둘을 읽는다.
- **닫는 차례는 안쪽부터다.** ag-ui-rust가 이어 받은 run을 닫는 차례와 같다: 메시지, tool call, 생각 메시지, 생각
  블록, step.
- **저장되지 않은 단계.** assistant 메시지는 그 글이 모두 화면에 나간 뒤에야 저장된다(아래 "이벤트 쓰기와 속도").
  그래서 저장되지 않은 단계의 tool call은 저장하지도 실행하지도 않는다. wire에 열려 있던 그 호출은 닫기만 한다.
  다 나간 글인데 그 단계가 저장되지 않았으면 그 글을 `incomplete`로 저장한다.
- **끝나지 않은 모델 호출 행.** 앞의 시도에서 시작하고 끝내지 못한 모델 호출 행(단계의 것과 압축의 것, 둘까지)을
  추정한 사용량으로 하나씩 끝낸다. 그다음 고치기의 쓰기를 한다. 화면에서 어떻게 보이는지는
[stonetread-agui](output.md#pod가-run을-인계받았을-때)에 있다.

### 이벤트 쓰기와 속도

- **assistant 메시지는 그 글이 모두 나간 뒤에 쓴다.** 메시지, tool call, 결과처럼 구조가 바뀌는 쓰기마다 그 앞의
  글이 모두 나가기를 기다린다. 그래야 "저장된 메시지는 그 글이 모두 기록에 있다"가 지켜지고, 인계의 고치기가 그것에
  기댄다. 느린 `OutputSpeed`에서는 답이 다 보인 뒤에 도구가 시작한다(tool call은 답 뒤에 나간다는 규칙과 같다).
- **다시 하기.** 확인을 거친 쓰기가 `STORE_FAILED`로 실패하면 같은 쓰기 번호로 세 번까지 다시 한다. 이미 쓴 묶음은
  `AlreadyApplied`로 알아본다. 쓰기 주기의 쓰기는 실패하면 묶음마다 따로 다시 쓴다. 서로 기다리는 것은 run 하나의
  쓰기들뿐이다: 쓰기를 다시 하거나 느린 run은 비켜 두고, 다른 run의 쓰기 주기는 계속된다. run 밖에서 오는 쓰기(요청, 답,
  중지)는 저절로 다시 하지 않는다. 다시 한 답이 먼저 받아진 답을 `QUESTION_NOT_PENDING`으로 알릴 수 있기 때문이다.
- **아직 쓰지 않은 이벤트의 한도.** run마다 10,000개다. 넘으면 run이 기다린다. 도구가 보내는 진행(`cx.emit`)은
  기다리지 않는다: 한도가 찼으면 그 이벤트를 버린다(세고, run마다 한 번 기록을 남긴다). thread의 공유 상태와
  activity의 내용은 끝낼 때 그래도 맞으므로, 다시 붙는 화면은 맞는 것을 본다. 이어 붙이는 중인 조각은 throttle이
  내보낸 뒤로 이벤트 하나로 센다. 한도와 한도에서 일어나는 일은 그대로다.
- **이벤트는 Engine이 쓰기 주기마다 묶어 쓴다(`RunWriter`).** pod는 쓰기 주기(`flush_interval`, 기본 100ms)마다 자기가
  돌리는 run들의 이벤트를 한 트랜잭션으로 `st_events`에 쓰고, 그 안에서 thread별 이벤트 순번을 받는다.
  대화 run의 시작 상태는 `RUN_STARTED`와 함께 저장한다. 종료 상태는 `RUN_FINISHED` 또는 실패 시 `RUN_ERROR`와 함께 저장한다. 쓰기 주기마다의 쓰기를 어떻게 보내고
  실패하면 어떻게 다시 쓰는지는 [Store](storage.md#쓰기-주기)에 있다.
- **모델의 조각은 이어 붙여서 쓴다.** throttle이 내보낸 내용 조각(글, 생각, 도구 인자)이 같은 것(같은 종류에 같은
  메시지, 도구 인자는 같은 호출)으로 잇달아 나오면 이벤트 하나로 이어 붙인다. 다른 이벤트가 그 사이에 오거나,
  구조가 바뀌는 쓰기나 글쓴이가 바뀌면, 또는 쓰기 주기가 그 run의 묶음을 가져가면 이어 붙이기가 끝난다. 이은 글은
  64 KiB까지이고, 넘기게 될 조각은 새 이벤트로 시작한다. 조각 하나는 자르지 않는다(64 KiB보다 긴 조각도 이벤트
  하나다). 순서를 바꾸거나 버리는 것은 없고, 순번은 이은 뒤에 받으므로 빈틈이 없다. 언제나 켜져 있고 설정은 없다.
- **속도.** `OutputThrottle`이 쓰기 주기마다 내보낼 글자 수를 정한다. 초당 40자에 쓰기 주기가 100ms면 4자씩이다. 속도는
  이 run, Agent, 모델, `Runtime`의 기본값 순으로 찾는다. 모델이 더 빨리 쓰면 `max_lag` 안에
  따라잡도록 올린다. 순서는 바뀌지 않는다: 답 뒤에 온 tool call은 답이 다 나온 뒤에 나간다. 속도는 하나이고
  생각(reasoning)도 같은 속도로 나간다. tool call의 인자는 속도를 맞추지 않는다. 도구가 보내는 이벤트도 run의
  이벤트와 함께 속도를 맞추고, 도구 결과의 이벤트는 그 결과의 행과 함께 나간다. 속도를 정하지 않았으면 한 쓰기
  주기 안에 온 것이 메시지마다 내용 이벤트 하나로 나간다. 속도를 맞추는 길은 이어 붙이기로 바뀌지 않는다.

### 끝난 run 알리기

- **끝낸 프로세스가 따로 된 task에서 알린다.** 종료를 커밋한 뒤 알림을 전달한다. 다음 대기 run은 RunObserver의 반환을 기다리지 않고 시작할 수 있다.
- **전달 기한과 재시도.** 끝낸 프로세스가 먼저 알릴 수 있게 그 행을 30초 동안 쥔다. 알리는 동안 그 시간을 늘리지 않는다. 30초가
  지나도 끝나지 않으면 다른 프로세스가 한 번 더 알릴 수 있다(같은 run에 RunObserver가 두 번 불릴 수 있다). 실패하면
  1, 2, 4, ... 초 뒤에(5분까지) 다시 하고, run이 끝난 때부터 `observer_retry_for`(기본 24시간)가 지나면 그만두고
  RunObserver, run, 시도한 횟수, 마지막 오류를 대는 `ERROR` 줄 하나와 함께 그 행을 남겨 둔다(`abandoned_at`). Engine마다 한
  번에 한 행씩 알린다. 30초 안에 돌아오지 않은 알림은 거기서 버리고 실패로 센다. 그래서 멈춰 버린 RunObserver에도 다시
  하기의 간격과 기간이 적용된다. `shutdown`은 알리고 있던 것을 끝낸다.
- 자기에게 없는 이름의 RunObserver 행은 집지 않는다. RunObserver의 이름은 공백 없는 인쇄할 수 있는 ASCII 1~64자이고 겹치지 않는다.

## RunLoop의 실행 단계 {#agent-loop-run-하나가-무엇을-하는가}

`RunLoop`, `ContextBuilder`, `Compactor`와 `RunSummarizer`, `ToolExecutor`, `Questions`가 맡는다.

- **Agent는 run마다 조립한다(R2).** 앱이 주는 `AgentResolver`가 Agent의 키를 받아 지침, 모델,
  도구를 돌려준다. Agent를 고친 것이 다음 run부터 반영되고, 줄 서 있던 run을 어느 pod가 시작해도
  같은 정의를 얻는다. 고정된 Agent를 등록해 두는 것은 이 AgentResolver의 가장 단순한 경우다. 고정된 Agent를 AgentResolver보다
  먼저 찾고, 둘 다 없으면 `AGENT_NOT_FOUND`다.
- **조립하지 못하면 run이 실패한다.** AgentResolver가 "찾지 못했다"고 하면 `AGENT_NOT_FOUND`다. 그 밖의 이유로 실패하거나
  `ContextSource`가 실패하면 `AGENT_SETUP_FAILED`이고, 글이 그 까닭(그 source와 그 오류)을 말한다. 지침이 빠진 채
  시작하지 않는다. 사람이 고른 Skill이 `.loader(..)`로 만든 것이고 그 본문을 가져오지 못하면 `SKILL_NOT_FOUND`다. Client Tool이나 Toolset
  도구가 `read_skill`, `read_skill_file`이라는 이름이면 그 Agent에 Skill이 있든 없든 run이 실패한다.
- **첫 모델 호출 전 저장.** run을 시작한 뒤 Agent를 조립하므로, AgentSnapshot과 숨은 메시지, 최초 입력 경계는 시작 트랜잭션 다음에 함께 저장한다. 같은 Agent·요청자의 비차단 질문에 아직 아무 run도 읽지 않은 답이 있으면, 이 run이 읽었다고 기록한다. 그래야 종료할 때 같은 답을 처리할 run을 다시 예약하지 않는다. [트랜잭션 경계](storage.md#한-트랜잭션에-드는-것)
- **모델 이름으로 ModelProvider를 찾는다.** `provider:model`이고 앞부분이 등록한 ModelProvider의 이름이면 그 ModelProvider, 이름이
  ModelProvider의 이름 자체이면 그 ModelProvider, 그 밖에는 처음 등록한 ModelProvider다([API](api.md#model-provider)).
- **인계는 저장된 것에서 시작한다.** 그래서 run에는 시작할 때의 요청(Client Tool 목록,
  실행 설정)이 저장되어 있다. 인계받은 pod는 run에 남은 AgentSnapshot의 지침, 모델, 정책을 쓴다.
  Agent를 다시 조립하는 것은 도구의 코드를 얻기 위해서뿐이고, `ContextSource`는 다시 부르지 않는다. AgentSnapshot에
  등록되어 있지만 다시 조립한 Agent에 없는 도구나 Toolset은 사용할 수 없다. 로컬 도구의 실행 대상이나 그룹 멤버 정보가 다르거나, 대상 또는 그룹을 지정한 도구의 입력 스키마가 달라져도 해당 도구를 제외한다. 아직 승인 절차에 들어가지 않은 호출도 다른 대상으로 넘기지 않는다.
  어디까지 왔는지는 저장된 것에서 계산한다: run이 마지막으로 저장한 메시지가 도구 호출 없는 답이면
  끝내고, 아직 실행 중으로 표시하지 않은 도구 호출이 있으면 도구를 실행하고, 그 밖에는 모델에 묻는다.
  실행 중으로 표시된 호출은 아래의 결과를 모르는 도구 호출이다.
- **단계별 입력.** 매 모델 호출 직전에 추가 입력을 확인한다. 같은 요청자의 일반 대기 Run 병합 여부와 비차단 질문의 답변을 읽는 순서는 [스케줄링과 실행 중 입력](scheduling.md)에 정리했다. `max_steps`(기본 20)에 도달한 뒤의 새 메시지는 다음 Run이 처리한다.
- **병합된 run의 결과.** `merged` 상태의 run은 직접 실행되지 않는다. 해당 handle의 `wait()`는 실제 실행을 맡은 run의 결과를 반환한다. RunObserver 전달 행은 실행을 마친 run에만 생성되며, 전달은 재시도될 수 있다.
- **context.** thread는 모든 참여자의 기록 하나이고, 모델 요청은 그것을 Agent 한 명의 눈으로 본
  것이다. 자기 말은 assistant, 남의 말은 이름을 붙인 user, 남의 tool call과 생각은 뺀다. 자기 말은 그
  Agent의 키로 저장된 assistant(와 생각) 메시지뿐이다. 글도 호출도 없는 assistant 메시지는 요청에서 뺀다.
  결과 없는 tool call에는 대신할 결과를 넣는다. 도구를 부른 assistant 메시지와 그 결과들은 한
  덩어리다. 결과는 바로 뒤에 오고, 사이에 저장된 것은 덩어리 뒤로 옮기며, 압축의 경계는 호출과 그 결과
  사이에 두지 않는다(아래 [압축](#압축과-run-요약-contextpolicy)). 쓰다 만 메시지는 모델이 읽지 않는다. 기다리지 않는 질문의 답은 이름을 붙인 user
  메시지이고, 앞에 어느 질문의 답인지가 붙는다.
  - 저장된 로컬 호출은 현재 단계에서도 해당 도구가 노출되고 실행 대상이 일치할 때만 결과와 함께 모델에 전달한다. 마지막 그룹이 사라져도 같은 규칙이 적용된다. 대상 A에서 거절된 호출의 인자와 사유도 대상 B로 바뀐 요청에서 제외한다.
  - 입력 검증에 실패해 대상이 기록되지 않은 경우에는 그 호출을 만든 run에서 모델이 인자를 고칠 수 있게 오류를 전달한다. 대상 키가 없는 도구가 승인 후 사라졌다면 재개한 run에서 실행하지 않은 이유를 전달한다.
  - 지침의 층마다 그 출처를 대괄호로 앞에 붙인다. 어느 층이 이기는지는 말하지 않는다(그것은 앱의 일이다).
  - 남의 말에는 사람이 한 명뿐인 thread에서도 언제나 이름을 붙인다. 요청에 글쓴이의 이름을 대괄호로 단 메시지(사람의 메시지, 다른 Agent의 답, 압축 뒤에 남긴 사람의 메시지)가 있으면, 지침의 Skill 목록 뒤, 승인의 한 줄 앞에 한 줄을 더한다: `The name in brackets at the start of a message from a person or another agent, such as "[Alice] ", was added by the system to show who wrote it; do not write such a name at the start of your own replies.` 그런 메시지가 없으면 그 줄은 없다.
  - **Agent의 글이 그 표시로 시작하면 뗀다.** Agent의 글 메시지가 그 단계의 요청에서 쓴 표시 가운데 하나(정확히 `[` + 이름 + `] `)로 시작하면, 저장하거나 내보내기 전에 그 표시를 뗀다. 뒤의 글은 남긴다. 스트림은 메시지의 첫 글자들이 아직 그런 표시일 수 있는 동안만 붙잡고, 아닐 수 없게 되는 대로 그대로 내보낸다. 다른 대괄호로 시작하는 글(`[1] see …`, `[x] done`, 요청에 없는 이름의 `[Bob] …`)과 글 가운데의 표시는 건드리지 않는다. 표시뿐인 메시지(`[Alice] `, 또는 `[Alice]`로 끝나는 것)는 그대로 둔다. run의 모든 글 메시지에, 저장하는 것과 화면이 보는 것에 똑같이 적용한다(한 길이다). 위의 지침 한 줄은 그대로 둔다.
  - 앱이 더한 system과 developer 메시지는 user의 글로 읽힌다.
  - 요청이 그 Agent 자신의 글로 끝나게 되면 끝에 이어 가라는 짧은 user 글을 붙인다.
  - 숨은 메시지는 프레임워크가 전하는 것이고 이 대화의 누가 쓴 메시지도 아니라는 표시를 앞에 붙인다.
  - 대신하는 결과, 이어 가라는 글, 숨은 메시지, 압축 요약은 메시지 자체에도 그것이 프레임워크가 쓴 어느 것인지가
    적힌다(`ChatMessage`의 `framework`, [API](api.md#model-provider)). 모델이 읽는 글은 그 표시로 바뀌지 않는다.
- **단계의 세부.**
  - 단계마다 STEP 이벤트를 내지 않는다. 압축만 `STEP_STARTED`와 `STEP_FINISHED`(이름 `compaction`)로 감싼다.
  - 함께 불린 도구는 한 단계 안에서 수의 한도 없이 나란히 실행한다.
  - 모델이 실패하거나 끝을 알리지 않고 스트림이 끝나면, 나간 것을 `incomplete`로 저장하고 run은 `MODEL_FAILED`로
    실패한다. ModelProvider는 스트림이 시작하기 전에 429와 5xx를 이미 다시 해 본다.
  - 빈 답도 저장하고 run은 성공으로 끝난다.
  - 도구가 만든 activity 메시지는 run 도중에 저장하지 않는다. 끝내는 트랜잭션이 patch를 모두 적용한 마지막 내용으로
    저장한다.
  - 인자가 JSON으로 읽히지 않는 호출은 `gate` 콜백을 실행하기 전에 실패한다. 아무것도 실행되지 않았고 아무것도 허용되지
    않았다. 붙어 있지 않은 도구의 호출은 `denied`가 아니고 `failed`다. 도구를 찾는 단계에서 실패했기 때문이다.
  - 단계의 수(`max_steps`)에는 인계 뒤에 다시 물은 단계도 든다(그 run의 단계 모델 호출로 센다).
  - run이 바꾼 공유 상태는 thread에 저장된 것(인계받았으면 앞의 시도가 바꾼 것)에서 시작해 따라가고, 바뀔 때마다
    앞의 값을 함께 싣는다(`RunEvent::State`의 `previous`). 끝내는 트랜잭션은 run이 바꾸었을 때만 쓴다.
- **기다리는 질문이면 run이 끝난다.** `gate`가 승인이나 입력을 요구하고 맞는 기억한 승인이 없거나,
  `ask_user`가 기다리기로 하거나, 결과를 모르는 호출을 다시 실행할지 물어야 하면 run은 interrupt로 끝나고, 필요한 것은 모두 저장되어 있다. 답이 오면 그
  Agent의 다음 run이 이어 간다(R4). 열지, 물을지, 거절할지는 `gate` 콜백의 반환값이 정하고, 모델과 지침은 바꾸지
  못한다(R3). 아래 [호출 정책과 승인](#permission-check)에 있다.
- **기다리지 않는 질문이면 run은 계속한다.** `ask_user(wait=false)`나 도구 안의 `cx.post_question(..)`은
  질문을 남기고 바로 돌아온다. 모양은 둘이다. `ask_user(wait=false)`는 "물었다"로 성공하고, 질문, 그 도구 결과,
  질문 카드를 한 트랜잭션으로 쓴다. 도구 안의 `cx.post_question`은 물을 때 질문과 카드를 한 트랜잭션으로 쓰고,
  도구의 결과는 도구가 돌아올 때 쓴다. 그 사이에 프로세스가 죽으면 질문은 열린 채 남고 호출은 보통의 규칙대로
  `unknown`이 된다. 질문의 키는 그 도구 호출의 키에서 온다: 도구가 남긴 n번째 질문은 `<tool call 키>:q<n>`이다.
  다시 실행되는 도구는 같은 차례로 물어야 하고, 그러면 질문이 두 번 생기지 않는다. 답은 물은 run과 시킨
  사람이 같은 run만 읽는다: 물은 run이 아직 돌고 있으면 그 run의 다음 단계가, 아니면 그 Agent의 도는 run이
  그 사람의 것이면 그 run이, 아니면 그 사람의 줄 선 run이, 그것도 없으면 물은 run을 이어 가는 새 run이
  읽는다. 새 run은 물은 run을 이어 가는 run으로 적고(`continues_run_id`) 그 요청(Client Tool, 시킨 사람)을
  물려받는다. 다른 사람이 시킨 run은 그 답을 읽지 않는다. 질문은 답이 왔을 때,
  만료됐을 때(`expires_in`), 그 run이나 thread를 중지했을 때 닫힌다. 열린 기다리지 않는 질문은 그
  Agent의 다음 run을 붙잡지 않고, thread가 한가한지를 정하는 데도 들지 않는다. 기다리지 않는 승인은
  없다.
- **이어 가기는 따로 된 run이 아니다.** 기다리는 질문의 답은 질문에 적힌다. 답은 상태만 바꾸고, 도구의 결과는
  이어 가는 run이 쓴다(거절, 만료된 승인, 다시 실행하지 않은 것, 기다리는 `ask_user`의 답, 만료된 Client Tool
  호출의 "화면이 제때 결과를 보내지 않았다", 만료된 기다리는 `ask_user`의 "아무도 답하지 않았다"). 뒤의 둘은 run을 줄 세우지 않으므로
  그 Agent의 다음 run이 쓴다. 예외는 Client Tool의 결과로, 답과 함께 바로 저장된다. 기다리는 `ask_user`의 답은
  다시 보지 않고 결과가 된다. 아무것도 실행하지 않기 때문이다.
- **승인된 호출의 결과 모양.** 모델에 전달하는 로컬 도구 결과에는 승인자와 실행 대상 키를 덧붙이지 않는다.
  화면은 누가 열었는지를 그 결과의 `metadata.stonetread`(`allowedBy`, `approvedBy`)에서 읽는다. Agent의 run은 시작할 때 그 Agent의 도구 호출 가운데 답이 왔고 아직 결과가 없는 것의 결과부터
  쓴다(거절, 만료, 기다리는 `ask_user`의 답). 승인된 호출을 실행하는 것은 물은 run을 이어 가는 run(`continues`)뿐이다.
  그 Agent의 다른 run은 그 호출을 `approved`로 두고, 모델은 "승인됐지만 실행하지 않았다"를 읽는다. 승인은 그것을
  준 단계를 위한 것이다. 이어 가는 run이 그 호출을 시작하기 전에 실패하고(`AGENT_SETUP_FAILED` 같은 것) 다른 이어
  가는 run이 오지 않으면, 그 호출은 실행하지 않은 것으로 닫는다: 호출은 `failed`이고, 모델은 "Not run: this call was
  approved, but the run that was to carry it out failed before it started ({code}). Ask again if it is still wanted."를
  읽고, 화면의 카드도 그 글을 보이며, 질문은 답한 채로 남는다. 상관없는 나중 run이 그 호출을 실행하지 않는다(사람의
  다음 메시지가 "그거 취소해"일 수 있다). 답이 온 기다리는 `ask_user`는 그 답이 결과가 된다. 그다음에 새 메시지를 읽는다.
  `answer()`는 이어 갈 run의 handle을 돌려준다: 그 Agent의 줄 선 run 가운데 물은 run과 시킨 사람이
  같은 것이고, 없으면 만든다. 승인된 호출은 실행 직전에 다시 보고, 다시 묻지는 않는다(아래
  [실행 직전에 다시 본다](#실행-직전에-다시-본다)).
- **이어 가는 run이 물려받는 것.** 답이 와서 만든 run은 물은 run의 요청(Client Tool, 시킨
  사람)을 물려받고, 물은 run을 이어 가는 run으로 적는다(`continues_run_id`). 이미 줄 서 있던 run은 자기 요청을
  그대로 둔다. Client Tool은 이렇게 정한다. 물은 run의 단계를 이어 가는 run은 좁히기만 한다: 물은 run의 Client Tool 가운데 요청이 아직 이름을 대는 것만
  물은 run의 정의 그대로 남기고(빈 목록이면 하나도 없다), 물은 run이 내놓지 않은 도구는 받지 않는다. `receive`(`resume`이
  든 `/runs` 요청)로 오든, 그 run에 합쳐진 `run()`으로 오든 같다. 물은 run이 `[a, b]`를 내놓았고 요청이 `[b, c]`를
  대면 이어 가는 run은 `b`를 내놓는다. 목록을 받지 않은 이어 가는 run(`answer()`, `append`, `submit_tool_results`,
  만료가 만든 것)은 물은 run의 것을 모두 둔다. 이미 도는 run은 바뀌지 않는다. 답이 온 도구 호출은 그
  호출을 만든 run의 시킨 사람으로 실행한다. 한 단계가 승인을 요청하면서 Client Tool도
  불렀으면, 그 단계는 run 하나가 이어 간다.
- **Client Tool.** run은 `run()`에 넘긴 Client Tool만 받는다. 앱은 화면의 요청에서 온 것
  (`received.client_tools`)을 필요한 대로 걸러 넘기고, 이어 가는 run은 그것을 물려받는다. run의 Client Tool은
  시작할 때 정해진다. 아무것도 이어 가지 않는 run은 받은 목록(빈 목록도)을 그대로 쓰고, 받지 않았으면 클라이언트
  도구가 없다. 물은 run의 단계를 이어 가는 run은 위의 대로 물은 run의 것에서 좁히기만 한다. 클라이언트
  도구와 서버의 Tool의 이름이 같으면 서버의 Tool을 쓴다. Client Tool 호출은 답 없는 호출로 남기고
  run을 끝낸다. 결과를 기다리는 동안 그 Agent의 run은 기다리고, 다른 Agent의
  run은 나아간다. 승인과 같은 규칙이다. thread는 화면을
  `client_tool_timeout`(기본 60초)만큼 기다린다. 이 시계는 그 thread에 열린 interrupt(기다리는 승인, 입력,
  다시 실행할지 묻는 질문)가 없을 때만 간다. 표준 클라이언트는 모든 interrupt에 답하기 전에는 아무것도
  보내지 않기 때문이다. 그래서 질문을 만들 때 열린 interrupt가 없으면 그때부터, 있으면 마지막 interrupt가
  닫힐 때부터 잰다. 재는 중에 기다리는 interrupt가 새로 생기면 시계는 멈추고(같은 트랜잭션에서 `expires_at`을
  NULL로), 마지막 interrupt가 답으로든 중지로든 닫히면 처음부터 다시 간다. 시간이 지나면 호출은 `expired`가 된다.
  만료가 run을 새로 줄 세우지는 않는다. 그 Agent의 다음 run이 그 호출의 결과로 "화면이 제때 결과를 보내지 않아
  실행했는지 모른다"를 적고 읽는다.
  같은 호출의 결과는 먼저 온 것만 받고, 늦게 온 것은 무시한다.
- **결과를 모르는 도구 호출.** 도구가 실행되는 동안 pod가 멈추면 그 호출은 `unknown`으로 적는다.
  일이 일어났는지 알 수 없는 도구가 `ToolError::unknown(..)`을 돌려줘도 그렇다. 도구가 `ToolError::unknown(reason)`으로 까닭을 주면, 서버의 Tool의 결과를 모른다는 글(모델이 읽는 결과와 대신하는 결과, `retry` 질문의 글) 끝에 " The tool said: {reason}"이 붙고 그 까닭은 호출의 `error`에도 저장된다. 까닭이 없거나 공백뿐이면 붙지 않고, Toolset 호출에는 붙지 않는다(그 "답이 없다"는 전송이 하는 말이기 때문이다). 다시 실행은 한 번이고 호출에 센다(`st_tool_calls.retries`, 0이나 1). 다시
  `running`으로 적는 쓰기가 0일 때만 1로 올리므로, 어느 pod가 찾든 두 번은 없다.
  - `idempotent`로 선언한 도구는 누가 허용했든 스스로 한 번 다시 실행한다.
  - 그 밖에는 그 호출이 어떻게 허용됐는지(`allowed_by`)가 정한다. `approval`이나 `grant`면 사람에게 한 번
    묻는다: 결과를 알 수 없는데 다시 실행할까. `gate`(호출 정책이 바로 허용한 호출)면 모델이 "결과를 알 수 없다"를 읽고
    어떻게 할지 정한다.
  - 이 물음은 따로 된 종류(`retry`)의 기다리는 질문이고, wire에서는 interrupt다. 키는 `<tool call 키>:retry`이고
    한 호출에 하나뿐이다. 기억하게 내놓는 것이 없고 기억한 승인이 답하지 않는다. 누가 답할 수 있는지는 승인과
    같다. 물어보는 코드가 따로 없으므로 `question_timeout`이 지나면 만료된다. 다시 실행된 호출의 `cx.approved_by()`는
    이 질문에 답한 사람이다.
  - 결과도 `retry` 질문도 없는 `unknown` 호출을 찾은 쪽이 이 규칙을 적용한다: 인계받은 pod든, 그 Agent의 나중 run이든.
    `retries`가 다시 실행을 한 번으로 묶는다. 이 규칙은 run이 멈추지 않은 호출에만 적용한다. 멈춘 run에서
    `unknown`이 된 호출은 그대로 끝이다: 다시 실행하지도, 다시 실행할지 묻지도 않고, 결과는 "결과를 모른다"로 적힌다.
  - 다시 실행하기 전에는 승인된 호출처럼 넷을 다시 본다(`idempotent`인 것도. 아래
    [실행 직전에 다시 본다](#실행-직전에-다시-본다)). 다시 보기는 다시 실행할지 묻기 전에 한다: 다시 실행할 수 없는
    호출은 묻지 않는다. 앞의 시도를 보냈는데 다시 보기가 막은 호출은 `unknown`에 남는다. "보내지 않았다"고 하지 않는다. 앞의 시도는
    보냈기 때문이다. 모델이 읽는 글은 까닭마다 이렇다. 앞은 모두 "The result of this call is unknown: an earlier attempt
    was sent, but no result came back."이고(서버의 Tool, `ask_user`, `read_skill`이면 "sent" 대신 "started"), 그 뒤는:

    | 호출 | 까닭 | 뒤의 글 |
    | --- | --- | --- |
    | Toolset 도구 | 도구가 목록에 없거나 schema가 바뀌었다 | It was not sent again because the tool server no longer offers this tool as it was. |
    | Toolset 도구 | 이 run이 그 Toolset의 목록을 읽지 못했다 | It was not sent again because the tool server could not be reached. |
    | Toolset 도구 | 계정이 바뀌었다 | It was not sent again because the account changed since then. |
    | Toolset 도구 | 현재 호출 정책이 거절한다 | It was not sent again because a rule refuses it now: {PermissionDecision의 이유}. |
    | 서버의 Tool | 도구가 없다 | It was not run again because the tool is no longer available. |
    | 서버의 Tool | 입력 스키마, 실행 대상 또는 그룹 멤버 정보가 달라졌다 | It was not run again because the tool changed since then. |
    | 서버의 Tool | 현재 호출 정책이 거절한다 | It was not run again because a rule refuses it now: {PermissionDecision의 이유}. |

    호출 정책이 바로 허용한 호출을 다시 실행하려는데 현재 호출 정책이 새로 승인을 요구하면 따로 된 글이 없다: 다시 실행할지 묻지도 다시
    실행하지도 않고, 모델은 보통의 "The result of this call is unknown: it was started, but no result came back. It may
    or may not have taken effect."를 읽는다.
  - 프레임워크의 도구(`ask_user`, `read_skill`, `read_skill_file`)는 `idempotent`로 친다. 다시 실행해도 같은 질문의 키를
    남기거나 같은 것을 읽는다.
  - 상태의 길: `unknown` → `awaiting_approval` → `approved` → `running`(`retries` 1) → 결과. 거절하면 호출은
    `unknown`에 남고 모델은 결과를 알 수 없고 다시 실행하지 않았다는 것을 읽는다. 다시 실행하지 않기로 한 까닭이 있으면 모델은 그것을 읽는다: "The result of this call is unknown: it was started, but no result came back. A person chose not to run it again: {reason}." 까닭이 없거나 공백뿐이면 전과 같다("… A person chose not to run it again, so it was not run again."). 대신하는 결과도 같은 함수를 쓰고, 도구가 까닭을 줬으면 D31의 " The tool said: …"가 그 뒤에 붙는다. 제때 답이 없으면 `expired`이고,
    모델은 결과를 알 수 없고 다시 실행할지 아무도 답하지 않아 다시 실행하지 않았다는 것을 읽으며, 그 Agent의 run이
    줄을 서서 이어 간다.
    다시 실행한 뒤에도 결과를 모르면 마지막 `unknown`이고, 모델에게 알리고, 두 번째로 묻지 않는다.
- **Skill.** Agent에 Skill이 있으면 `ContextBuilder`가 그 목록(이름과 설명)을 지침의 끝에 이름순으로
  붙이고(미리 싣는 Skill은 본문이 이미 지침에 있으므로 목록에서 뺀다), 모델은 본문과 딸린 파일을 도구 둘(`read_skill`, `read_skill_file`)로 읽는다. "쓰는 중"이라는
  상태는 없다. 읽은 도구 결과가 thread에 저장되고 그것이 기록이다. AgentSnapshot에는 Skill의 이름과 지문을
  적고, 본문은 적지 않는다(미리 싣는 Skill의 본문은 지침의 일부로 남는다). 읽은 판의 지문이 run이 시작할
  때의 것과 다르면 도구 결과에 "시작한 뒤에 바뀌었다"를 붙여 지금 본문을 준다. 압축 요약에는 읽어 둔
  Skill의 이름을 남기고, 모델이 필요하면 다시 읽는다. Skill은 권한을 주지 않는다.
  [Skill과 Toolset](skills-and-toolsets.md#스킬)
- **로컬 도구 그룹.** `#[toolset]`으로 묶은 메서드는 `.tool_group(service.into_group())`으로 등록한다. 각 멤버는 서버에서 실행하는 Tool이다. Agent와 Skill은 `issues__close` 같은 등록 공개명으로 도구를 찾는다. 모델에는 현재 단계에 허용된 멤버만 제시한다. [그룹 등록 예제](../components/tools.mdx#local-toolset)
- **Toolset.** Agent를 조립할 때 Toolset마다 도구 서버의 도구 목록을 읽어 Agent의 도구에 더하고, 그 이름과 schema,
  그리고 서버와 맺은 MCP 판을 AgentSnapshot에 고정한다. run 도중에 서버의 도구가 바뀌어도 그 run은 고정한 것을
  쓴다. 인계받은 워커는 자체 클라이언트로 MCP 요청을 보낸다. [MCP에서 쓰는 것](skills-and-toolsets.md#mcp에서-쓰는-것)
  Engine은 호출 정책 평가, 자격 증명 조회, 도구 호출 순서로 실행한다. Toolset 도구는 기본적으로 승인을 요청한다.
  즉시 실행하려면 Toolset의 `gate`가 허용을 반환하고 Runtime의 정책도 허용해야 한다. 승인 질문에는 Toolset의
  계정(`.account`)과 계정의 주인(`.account_owner`)이 실리고, 실행 직전에 도구의 schema와 계정이 같은지 본다.
  비공개 도구 목록은 서버 주소, 고정 헤더, 계정과 인증 정보의 지문을 키로 사용한다. 지문은 메모리에만 둔다. Toolset의
  이름에는 `__`를 쓸 수 없고, Toolset 도구의 전체 이름이 서버의 Tool이나 Client Tool의 이름과 같으면 그 run은
  시작할 때 `TOOL_NAME_CONFLICT`로 실패한다. Engine은 목록을 읽을 때 모델에 내놓을 수 없는 도구를 빼고 경고 하나를
  남긴다: 전체 이름이 모델이 받는 도구 이름의 규칙(1~64자의 `A-Z`, `a-z`, `0-9`, `_`, `-`, 첫 글자는 영문자나 `_`)에
  맞지 않을 때, 입력 schema가 object schema가 아니거나, 32단계보다 깊거나, JSON으로 64 KiB보다 클 때다. 16 KiB보다 긴
  설명은 자른다([Skill과 Toolset](skills-and-toolsets.md#규칙)).
  인증 정보는 호출할 때마다 앱에게 묻고 저장하지 않는다. 연결이 안 되어 호출을 아예 보내지 못했으면 그
  호출은 일어나지 않았다. 결과는 오류 `TOOLSET_UNAVAILABLE`이고, 모델이 그것을 보고 run은 계속된다. 보냈는데
  `.timeout(d)` 안에 답이 없거나 보낸 뒤에 연결이 끊기면 결과를 모르는 호출이고, 위의 규칙을 그대로 따른다:
  `idempotent`로 표시한 도구는 한 번 다시 부르고, 사람이 허용한 호출(`allowed_by`가 `approval`이나 `grant`)은
  다시 실행할지 사람에게 묻고, 호출 정책이 바로 허용한 호출이면 모델이 "결과를 알 수 없다"를 받는다. 서버가 목록에 답하지 않으면
  그 인증 정보로 마지막으로 읽은 목록을 쓰고, 그것도 없거나 서버가 인증 정보를 거절했으면 그 Toolset 없이 run을
  시작한다. "마지막으로 읽은 목록"은 pod 하나의
  메모리라서, 서버가 죽어 있을 때 run이 그 Toolset을 얻는지는 어느 pod가 시작하느냐에 달릴 수 있다. 그렇게
  두기로 했다. 인계받은 pod는 고정된 도구를 쓰고, Toolset을 다시 조립해 인증 정보를
  다시 묻는다. [Skill과 Toolset](skills-and-toolsets.md#toolset)

### 호출 정책과 승인 {#permission-check}

도구 호출은 다음 과정을 거친다. 요청자·승인자·계정 관계의 예는 [Permission](permissions.md)에 있다.

1. **Agent에 붙은 도구인가.** 아니면 모델에게 "없는 도구다"를 준다. Agent에 붙은 도구와 Toolset이 그 Agent가
   할 수 있는 일의 한계다.
2. **입력을 확인한다.** Rust `#[tool]`은 인자 타입과 제약을 검사하고 생략된 기본값을 채운다. 잘못된 입력은 모델에 오류로 돌려주며 앱의 권한 검사를 실행하거나 승인을 요청하지 않는다. [도구 인자와 기본값](../components/tools.mdx#tool-arguments)
3. **호출 정책을 평가한다.** Tool 또는 Toolset의 `gate`를 확인한 뒤 Runtime의 `gate`를 적용한다. 각 콜백은 `PermissionDecision`을 반환한다. 어느 한쪽이라도 거절하면 호출을 차단한다.
4. **묻기로 했으면 기억한 승인을 찾는다.** 맞는 것이 있으면 묻지 않고 실행한다.
5. **없으면 질문을 연다.** run은 interrupt로 끝난다.
6. **답이 오면 답해도 되는 사람인지 본다**(`may_answer`). 거절이면 모델에게 "사람이 거절했다"를 준다.
7. **승인이면 그 Agent의 다음 run이 실행 직전에 다시 본다.**
8. **저장된 인자를 검증해 실행하고, 어떻게 허용됐는지를 tool call에 적는다**(`allowed_by`: `gate`, `approval`,
   `grant`).

#### 호출 정책을 등록하는 위치 {#gate는-셋이다}

| 정책 등록 위치 | 누가 쓰는가 | 무엇을 보는가 | 할 수 있는 것 |
| --- | --- | --- | --- |
| 서버 Tool의 `gate` | 도구 작성자 | 검증된 인자와 ToolContext | 연다, 묻는다, 거절한다 |
| Toolset의 `gate` | Toolset을 등록하는 앱 | 도구 이름, 서버 힌트와 ToolContext | 연다(기본은 묻기다), 묻는다, 거절한다 |
| Runtime의 `gate` | 앱 | 호출 이름, 모델이 보낸 인자 원문, 실행 위치, Toolset과 계정, thread, Agent, 요청자 | **조이기만 한다**: 묻게 하거나 거절한다 |

```
   도구(또는 toolset)의 gate       앱의 gate           결과
   -------------------------       ---------           -------------------------------
   연다                            연다                실행한다
   연다                            묻는다              앱의 질문으로 묻는다
   묻는다                          연다                도구의 질문으로 묻는다
   묻는다                          묻는다              두 정책의 문구를 함께 보여 주고 한 번 묻는다
   어느 한쪽이 거절                                    거절한다. 다른 쪽은 보지 않아도 된다
```

- **정책 함수의 반환형은 `PermissionDecision`이다.** Rust에서 즉시 허용은 `PermissionDecision::Open`, 승인 요청은 `PermissionDecision::approval(..)`, 입력 요청은 `PermissionDecision::input(..)`, 거절은 `PermissionDecision::deny(reason)`으로 나타낸다.
  거절된 호출은 실행되지 않고 사람에게 묻지도 않는다. 이유가 그 호출의 결과로 모델에게 가고, run은 계속된다.
  tool call의 상태는 `denied`다. 사람이 거절한 것은 `rejected`다.
- **Runtime의 정책은 실행 조건을 추가할 수 있다.** Tool이나 Toolset이 승인을 요구하면 Runtime의 `gate`가 허용을 반환해도 원래 질문이 유지된다. Runtime이 거절을 반환하면 실행을 차단한다.
- **Runtime에 앱 공통 `gate` 콜백을 등록할 수 있다**(`.gate(f)`, Python `Runtime(gate=...)`). Tool, Toolset, Client Tool, 내장 도구의 호출에 적용한다. 도구 자체가 이미 거절했으면 그 결정으로 끝난다. 앱은 비동기 콜백에서 DB를 조회해 요청자의 참여 여부나 Agent 사용 권한을 확인할 수 있다. Tool의 `gate`는 도구 인자와 ToolContext를 받는 동기 함수다.
- 두 정책이 묻는 문구가 다르면 같은 질문에 둘을 함께 표시한다. 두 정책이 같은 기억 조건을 내놓았을 때만 해당 범위와 수명에 맞는 승인을 재사용한다. 입력을 요구한 정책이 있으면 입력도 받아야 하며, 두 입력 스키마가 다르면 충돌로 거절한다.
- **Client Tool과 프레임워크의 도구에는 거절만 한다.** 앱의 `gate`는 Client Tool 호출과 프레임워크의
  도구(`ask_user`, `read_skill`, `read_skill_file`)를 거절할 수만 있다. 이것들에 "묻는다"고 하면 그 호출은
  "이 도구에는 승인을 물을 수 없다"로 거절된다.
- **정책 평가에 실패하면 호출을 거절한다.** 앱의 `gate` 콜백이 실패하면 그 호출은 "권한을 확인하지 못했다"로 거절되고
  run은 계속된다. 예외로 run을 끝내지 않는다. 그 이유의 글은 공개된 상수다(`stonetread::sentences::PERMISSION_NOT_CHECKED`.
  Engine의 `sentences`를 facade가 다시 내놓는다). Python에서 작성한 `gate` 콜백이 실패해도 같은 글을 준다. 정책이 제안한 기억 키가 id의 규칙에 맞지 않는 경우에도 정책 평가가 실패한다:
  Tool과 앱 중 어느 쪽에서 제안했든, 그 질문이 실제로 물을 것이든 아니든, 처음 볼 때든 다시 볼 때든
  같은 거절이다.
- **도구의 `approval()`과 `gate(f)`를 함께 쓰면** 더 엄한 쪽이다(거절, 입력, 승인, 연다의 차례). 부른 차례는 상관없다.
- **기다리는 `ask_user`가 묻는 것은 호출 정책의 판단이 아니다.** 앱의 `gate`는 그 호출을 거절할 수만 있다. gate 검사를 통과한
  Client Tool 호출과 기다리는 `ask_user`는 그 단계의 쓰기에서 `allowed_by = gate`를 적는다.
- **입력을 받는 질문은 승인을 겸한다.** Tool의 `gate`가 `PermissionDecision::input(..)`을 반환하고 앱의 정책도 응답을 요구하면 질문은
  도구의 것 하나다. 사람이 그 호출에 답했다는 것이 동의다. 답이 오면 그 도구가 실행되고, 사람의 답은 도구가
  `cx.input()`으로 읽는다. 답을 기다리는 동안 그 호출은 `awaiting_approval`이다(기다리는 `ask_user`도 같다).
- **질문은 그 답이 tool call을 실행시키는지를 적는다**(`st_questions.gates_call`). 승인, 다시 실행할지 묻는
  질문, 호출 정책이 요청한 입력은 1이고, `ask_user`, 도구가 남긴 질문, Client Tool 호출은 0이다. 누가 답할 수
  있는지의 기본 규칙은 이것을 본다(아래).
- **만료는 묻는 코드가 정한다.** `PermissionDecision::approval(..).expires_in(d)`, `PermissionDecision::input(..).expires_in(d)`,
  `Question::new(..).expires_in(d)`(Python `expires_in=`)이고, 주지 않으면 Runtime의 기본값
  `question_timeout`이다(기본은 없다). Client Tool 호출이나 기다리는 `ask_user`가 만료되면 그 호출은 `expired`가
  되고 run은 줄 세우지 않는다. 그 Agent의 다음 run이 그것을 읽는다. 답이 tool call을 실행시키는 질문(승인, 호출 정책이 요청한 입력, 다시 실행할지 묻는 질문)이
  제때 답을 받지 못하면 질문도 호출도 `expired`가 되고, 모델에게 알리고(승인이면 승인이 만료되어 실행하지 않았다는 것,
  호출 정책이 요청한 입력이면 입력이 제때 오지 않아 실행하지 않았다는 것, 다시 실행할지 묻는 질문이면 결과를 알 수 없고 다시
  실행할지 아무도 답하지 않아 다시 실행하지 않았다는 것), 그 Agent의 run이 줄을 서서 이어 간다.
- **실행 대상.** `st_tool_calls.account`에는 로컬 `ToolTarget` 키 또는 외부 Toolset의 계정 이름표를 기록한다. 정책이 바로 허용한 호출에도 대상이 있으면 기록한다.
- **승인 질문은 무엇을 승인하는지를 보여 준다.** 도구의 이름, 저장된 인자, Agent, 시킨 사람, 실행 대상, 외부 Toolset 이름,
  계정의 주인, 그리고 기억하게 내놓았는지가 실린다. 화면은 그것을 그린다. wire에서의 모양은
  [stonetread-agui](output.md#승인-질문이-싣는-것)에 있다.

#### 기억한 승인

- **묻기 전에 찾는다.** 호출 정책이 기억 가능한 승인을 요구하면 질문을 열기 전에 맞는 기억한 승인이 있는지 본다. 있으면 묻지 않고
  실행하고, tool call에 `allowed_by = grant`와 그 행(`grant_id`)을 적는다. `running`으로 적는 그 문장이 그
  기억한 승인이 아직 살아 있는지도 보므로, 바로 앞에 커밋된 거두기가 그 호출을 멈춘다.
- **답은 넷이다: 거절, 한 번, 이 thread에서 계속, 항상.** 뒤의 둘은 묻는 코드가 내놓았을 때만 고를 수
  있다(`PermissionDecision::approval(..).remember(key)`). 내놓지 않은 질문에 "계속"이나 "항상"으로 답하면 받지
  않는다(`REMEMBER_NOT_OFFERED`). 시킨 사람이 없는 run에는 호출 정책이 기억을 제안해도 기억할 것을 내놓지 않고, 그
  run은 "누가 시키든"인 기억한 승인에만 맞는다. 기억한 승인의 수명은 승인을 요청하는 `gate` 콜백이 정한다
  (`.remember(key).remember_expires_in(d)`, Python `remember_expires_in=`, 기본은 없다).
- **맞추는 것은 다섯이다.** Agent(언제나 맞춘다), 키(묻는 코드가 고른다), 실행 대상(로컬 대상 키나 외부 계정, 없으면 빈 값),
  시킨 사람(기본은 물은 run을 시킨 사람이고, 묻는 코드가 `.any_requester()`로 "누가 시키든"으로 넓힌다),
  어디서(이 thread 또는 모든 thread. 답한 사람이 고른다). "모든 thread"는 그 Agent 키를 쓰는 모든 thread다.
  다른 Agent, 다른 대상, 다른 키에는 맞지 않는다. 새 대상에도 승인이 필요하면 다시 묻는다.
- **키는 코드가 고른다.** 다른 조건이 같으면 여러 도구가 같은 키로 한 번의 동의를 공유할 수 있다. 인자를 키에
  넣으면(`github.push:acme/site`) 범위가 좁아진다. Agent의 지침에는 묶지 않는다. 프롬프트를 고쳐도 기억한
  승인은 남는다.
- **거절을 넘지 못한다.** 호출 정책이 거절하면 기억한 승인을 찾아보지도 않는다. 순서는 언제나 호출 정책을 먼저 평가한다.
  거절은 기억하지 않는다. 늘 거절할 것은 앱의 호출 정책이 거절한다.
- **결과를 모르는 호출에는 쓰지 않는다.** "결과를 알 수 없는데 다시 실행할까"는 언제나 사람에게 묻는다.
- **답과 한 트랜잭션에 쓴다.** 같은 것을 두 번 승인해도 살아 있는 행은 하나다. 두 번째는 그 행을 갱신한다.
- **열려 있던 다른 질문은 그대로다.** 기억한 승인이 생겨도 이미 열린 질문을 대신 닫지 않는다. 사람이 보지
  않은 호출이 실행되지 않게 한다.
- **끝이 있다.** 만료 시각을 줄 수 있고(`expires_at`), 거둘 수 있다(`revoke_grant`). thread의 것은 thread의
  내용과 함께 지워진다. 거둔 행은 남아서 누가 언제 거뒀는지를 말한다. 앱은 기억한 승인을 읽고(`grants`),
  질문 없이 미리 넣을 수 있다(`grant`). 미리 넣을 때는 누구의 일인지(`.requested_by(author)`나
  `.any_requester()`)와 어디서인지(`.thread(&thread)`나 `.every_thread()`)를 밝혀야 하고, 빠뜨리면 오류다.
  수명은 `.expires_in(d)`로 준다. 저장은 [Store](storage.md#기억한-승인)에 있다.

#### 실행 직전에 다시 본다

실행하는 것은 저장된 호출이다. 답이 오면 `st_tool_calls`의 인자를 그대로 실행하고, 모델이 다시 만들지
않는다. 답은 먼저 온 하나만 받고, `approved`에서 `running`으로 가는 것은 질문 하나마다 한 번뿐이다. 한 호출의
질문은 승인과 다시 실행할지 묻는 질문 둘까지라서, 한 호출은 많아야 두 번 `running`이 된다. 그것을 옮기는 것은
담당을 가진 pod 하나다. 호출의 첫 시작이 아닌 시작마다 실행하기 전에 넷을 이 차례로 다시 본다: 승인된 호출을 이어
가는 run이 실행할 때, 그리고 결과를 모르는 호출을 다시 실행할 때마다다(`idempotent`인 것도, 인계 뒤의 같은 run에서든
나중 run에서든). 싸고 로컬인 것이 먼저이고, I/O를 수행할 수 있는 앱의 `gate` 콜백을 마지막에 호출한다.

| 차례 | 다시 보는 것 | 아니면 |
| --- | --- | --- |
| 1 | 도구가 지금도 그 Agent에 붙어 있는가 | 서버의 Tool이면 거절("이 도구는 더 없다"). Toolset 도구면 `TOOLSET_TOOL_CHANGED`로 거절한다. 그 run이 그 Toolset의 목록을 읽지 못했으면 아무것도 보낼 수 없으므로 `TOOLSET_UNAVAILABLE`이고 호출은 `failed`다 |
| 2 | 입력 스키마와 Skill 연결이 유지되는가. 로컬 도구라면 실행 대상과 해당 멤버 정보도 같은가 | 로컬 도구는 변경을 이유로 거절한다. 외부 도구는 `TOOLSET_TOOL_CHANGED`로 거절한다 |
| 3 | Toolset의 계정과 소유자 ID가 승인 질문에 기록된 값과 같은가 | 거절: `TOOLSET_ACCOUNT_CHANGED`. 아무것도 보내지 않는다 |
| 4 | 저장된 인자로 Tool 또는 Toolset의 정책과 앱 정책을 다시 적용할 때 거절되는가 | 거절 시 해당 정책이 반환한 사유 |

다시 볼 때의 거절은 `denied`이고 이유는 `error`에 있다. `TOOLSET_UNAVAILABLE`만 `failed`다.

- **재검사 결과를 이전 승인과 대조한다.** 승인 조건이 유효하면 같은 질문을 다시 열지 않는다. Rust와 Python 모두 [승인 조건](permissions.md)이 달라지면 실행을 차단한다. Python의 `@tool`은 검증된 인자도 대조한다. 호출 정책이 바로 허용한 호출은 사람이 승인한 적이 없으므로,
  다시 실행하려는데 현재 호출 정책이 새로 승인을 요구하면 다시 실행하지 않고 모델은 "결과를 모른다"를 읽는다.
- 앱의 `gate`는 이때 누가 승인했는지를 볼 수 있다(`cx.approved_by()`). 승인한 사람이 그사이에 권한을 잃었으면
  거절할 수 있다.
- 도구도 실행될 때 누가 승인했는지를 읽는다(`cx.approved_by()`). 승인으로 왔으면 답한 사람이고, 기억한
  승인으로 왔으면 그 승인을 준 사람이고, 호출 정책이 바로 허용했으면 없다.
- 로컬 도구는 호출 당시 `AgentSnapshot.tool_targets`의 값, 호출에 저장한 `account`, 현재 실행 대상 키가 모두 일치해야 한다. 키 추가·제거도 변경으로 본다.
- `AgentSnapshot.tool_members`에서 **해당 호출의 멤버**를 찾아 그룹명·그룹 설명·멤버명·지연 로딩 후보 여부를 모두 대조한다. 예를 들어 `issues__close`의 승인 대기 중 `.defer(["close"])?`를 추가하면 공개명과 스키마가 같아도 이전 호출을 실행하지 않는다. 새 요청의 기억 승인 조회에는 [별도의 일치 조건](permissions.md)을 적용한다.
- `TOOLSET_TOOL_CHANGED`가 나는 때는 둘이다: 호출 도중에 서버가 그 도구가 없다고 할 때, 그리고 이 다시 보기에서
  schema가 바뀌었을 때다.

#### 누가 답할 수 있는가

답은 두 길로 오고, 두 길이 같은 확인을 지난다.

```
   thread 화면의 승인 카드 ---- POST /runs (resume) ----> receive() --+
                                                                      |--> may_answer(질문, 답, 답한 사람)
   피드, 설정 화면, 알림 ------ 앱의 엔드포인트 --------> answer() ---+        |
                                                                              +-- 된다 --> 답을 적는다
                                                                              +-- 안 된다 --> ANSWER_NOT_ALLOWED
                                                                                   아무것도 저장하지 않는다
```

앱이 규칙을 주지 않으면 이렇게 한다.

규칙은 질문의 종류가 아니고, 답이 tool call을 실행시키는지(`gates_call`)를 본다.

| 질문 | 답할 수 있는 사람 |
| --- | --- |
| 답이 호출을 실행시킨다(승인, 다시 실행할지 묻는 질문, 호출 정책이 요청한 입력). 그 호출이 쓰는 계정에 주인이 적혀 있다 | 계정의 주인 |
| 답이 호출을 실행시킨다. 그 밖 | 물은 run을 시킨 사람 |
| 답이 호출을 실행시킨다. 계정의 주인도 시킨 사람도 없다 | 아무도 없다. 앱이 규칙을 줘야 한다 |
| 그 밖의 질문(`ask_user`, 도구가 남긴 질문. 기다리는 것과 기다리지 않는 것) | 앱이 들여보낸 사람 누구나 |

- **기본이 닫혀 있다.** 승인은 누군가의 권한을 쓰는 일이다. 주인이 정해지지 않은 승인을 thread에 들어온
  아무나 누를 수 있게 두지 않는다.
- **앱이 바꾼다.** Runtime에 `may_answer(질문, 답, 답한 사람)`을 주면(`.may_answer(f)`, Python
  `Runtime(may_answer=...)`) 그 함수가 정한다. 이것도 trait이 아닌 함수다. 답도 받으므로 "한 번은 시킨
  사람도 되지만 '항상'은 주인만" 같은 규칙을 쓸 수 있다. 함수가 실패하거나 panic하면 안 된다로 본다.
- **안 되면 아무것도 저장하지 않는다.** `answer()`와 `receive` 모두 `ANSWER_NOT_ALLOWED`를 돌려준다.
  `receive`는 안 되는 답이 든 요청을 통째로 받지 않고 그 요청의 메시지도 저장하지 않는다. 절반만 저장된
  요청이 생기지 않는다. 답마다 보는 차례는 질문이 열려 있는가, 답해도 되는 사람인가, 기억하게 내놓았는가다.
  이미 닫힌 질문의 `resume`은 건너뛴다(`Received.skipped_answers`).
- **답할 사람이 답하지 않으면** 질문은 만료(`.expires_in(d)`, `question_timeout`)로 닫히거나, run이나 thread를
  중지할 때 닫힌다.
  답할 수 있는 사람이 좁으므로 승인에는 만료를 주는 것이 좋다.
- **입력을 묻는 질문의 답은 `reply`나 `reject`다.** 기다리는 `ask_user`와 호출 정책이 요청한 입력에 `approve`로 답하면
  `INVALID_ARGUMENT`다. 승인과 다시 실행할지 묻는 질문의 답은 `approve`나 `reject`다.
- **Client Tool의 결과는 기본으로 막지 않는다.** 결과는 화면에서 일어난 일을 알리는 글이고 누구의 권한도
  쓰지 않으므로, 앱이 들여보낸 사람이면 누구나 보낼 수 있다. 앱이 `may_answer`를 주었으면 `receive`가 사람과 함께
  가져온 결과도 답처럼 본다: `may_answer`는 Client Tool의 질문과 `Answer::reply(question_id, 결과의 글)`을 받고,
  안 된다고 하면 요청이 `ANSWER_NOT_ALLOWED`로 실패하고 아무것도 저장하지 않는다. 사람이 없는
  앱이 직접 호출하는 `submit_tool_results`는 보지 않는다. 더는 기다리지 않는 호출의 결과는 보지 않고 버린다. 같은 호출의
  결과는 먼저 온 것만 받는다.

#### 모델이 듣는 말

- **호출 정책이 거절했을 때.** "허용되지 않았다"와 이유. 사람이 정한 것이 아니고 규칙이 막았다는 것, 같은 일을
  다른 방법으로 하려 하지 말라는 것.
- **사람이 거절했을 때.** 사람이 거절했다는 것과 이유. 사람이 다시 말하기 전에는 같은 뜻의 일을 다시
  시도하지 말라는 것. 두 경우는 다른 문장이다.
- **묻는 것은 시스템이다.** 승인을 거칠 수 있는 도구가 있는 Agent의 지침 끝에 한 줄을 붙인다: 승인이 필요한
  일은 도구를 그냥 부르면 되고, 사람에게는 시스템이 묻는다. 말로 먼저 허락을 구하면 사람이 두 번 답하게
  된다. "승인을 거칠 수 있는 도구가 있다"는 서버의 Tool 중 `gate`나 `approval()`을 설정한 것이 있거나, Toolset 도구가
  하나라도 붙어 있거나, 앱의 `gate` 콜백을 등록했다는 뜻이다.

모델에게 가는 글은 Engine의 영어 상수다. 프레임워크가 더하는 지침이 영어이기 때문이다. 앱은 자기 지침과 질문을 자기
말로 쓴다. 이 문서는 무엇을 알리는지만 정하고, 글은 Engine에 있다. 모든 글이 지키는 것은 하나다: Engine이 알 수 없는
것은 말하지 않는다. 그래서 화면이 결과를 보내지 않은 호출은 "실행했는지 모른다"고 하고, 시작한 호출은 "끝났는지
모른다"고 한다. 거절, 만료, 다시 실행하지 않기로 한 호출의 대신하는 결과는 그 호출의 결과를 쓰는 함수가 만든다. 그래서 대신하는 결과가 저장된 결과와 다를 수 없다.

| 글 | 모델에게 알리는 것 |
| --- | --- |
| 호출 정책의 거절 | 허용되지 않았다, 그 이유, 사람이 아니고 규칙이 막았다, 다른 길로 같은 일을 하지 말라 |
| 사람의 거절 | 사람이 거절했다, 그 이유(있으면), 그 사람이 다시 말하기 전에는 같은 일을 하지 말라 |
| 승인의 만료 | 아무도 답하기 전에 승인이 만료되어 실행하지 않았다 |
| 호출 정책이 요청한 입력의 만료 | 입력이 제때 오지 않아 실행하지 않았다 |
| 결과를 모름 | 시작했지만 결과가 오지 않았다. 그리고 그 뒤: 일어났을 수도 아닐 수도 있다 / 앞의 시도를 보냈고, 다시 보기가 막아(계정이 바뀌었다 같은 까닭) 다시 보내지 않았다 / 사람이 다시 실행하지 않기로 했다(까닭을 줬으면 그 까닭과 함께) / 다시 실행할지 아무도 답하지 않았다 / 한 번 시작했고, 그것을 연 기억한 승인이 더는 맞지 않아 다시 시작하지 않았다 / 두 번 시작했지만 두 번 다 결과가 없었다 |
| 지침 끝의 한 줄 | 위의 "묻는 것은 시스템이다" |
| 이름 표시의 설명 | 대괄호의 이름은 시스템이 글쓴이를 보이려고 붙인 것이니 자기 답 앞에 그런 이름을 쓰지 말라. 그런 메시지가 요청에 있을 때만, Skill 목록 뒤, 승인의 한 줄 앞 |
| 프레임워크가 쓰는 결과 | 승인됐지만 그것을 실행할 run이 시작하기 전에 실패했다({code}). 아직 바라면 다시 부탁하라, 권한을 확인하지 못했다, 이 도구에는 승인을 물을 수 없다, 그런 이름의 도구가 없다, 인자가 JSON이 아니니 다시 불러라, 도구의 오류, 도구가 뜻밖에 실패했고 영향이 있었는지 모른다, 멈췄다(멈췄다고 알린 도구의 글을 붙인다), 이 도구는 더 없다, 승인한 뒤에 도구가 바뀌었다, Toolset의 실패(코드를 앞에 붙인다), 물었다(사람이 답하면 답은 나중에 메시지로 온다, 그동안 할 수 있는 일을 하라), 사람이 답하지 않기로 했다, 아무도 답하지 않았다, 화면이 제때 결과를 보내지 않아 실행했는지 모른다, run이 멈춰서 질문을 할 수 없다(멈춘 뒤에 도구가 물을 때) |
| 결과 없는 호출을 대신하는 결과 | 종류, 시작했는가, 상태의 차례로 고른다. Client Tool 호출: 기다리는 중이면 화면이 아직 결과를 보내지 않았다 / 멈췄으면 화면이 결과를 보내기 전에 멈춰서 실행했는지 모른다 / 그 밖에는 화면이 제때 결과를 보내지 않아 실행했는지 모른다. 시작한 호출: 시작했고 끝났는지 모른다(`unknown`이면 위의 "결과를 모름"). 시작하지 않은 호출: 멈췄으면 실행하기 전에 멈췄다 / 거절됐으면 사람의 거절과 그 이유(기다리는 `ask_user`면 사람이 답하지 않기로 했다와 그 이유) / 만료됐으면 만료된 질문마다의 글(승인이 만료됐다, 호출 정책이 요청한 입력이 오지 않았다, 아무도 답하지 않았다, 화면이 제때 결과를 보내지 않았다. 질문을 찾지 못하면 승인의 글) / 승인됐으면 승인됐지만 실행하지 않았다 / 그 밖에는 실행하지 않았다 |
| 압축 | 압축을 요청하는 글(물은 것, 정한 것, 사실, 도구로 한 일과 결과, 남은 일을 대화의 말로 남겨라), 압축 요약 앞의 머리, 읽어 둔 Skill의 이름과 다시 읽으라는 말 |
| Skill | 목록의 머리, 지침에 넣는 규칙 넷, 없는 Skill이나 파일, 두 번째로 못 찾았을 때 그만 찾고 사람에게 알리라는 말 |
| 전하는 것 | 숨은 메시지의 표시(프레임워크가 전하는 것이고 이 대화의 누구의 메시지도 아니다), `RecentRuns`가 전하는 다른 thread의 끝난 일, 기다리지 않는 질문의 답 앞의 "어느 질문의 답", 이어 가라는 짧은 글 |
| 사람에게 보이는 것 | `retry` 질문의 글: 시작했지만 결과가 오지 않아 효과가 있었을 수도 없었을 수도 있다, 다시 실행할까(서버의 Tool이 까닭을 줬으면 그 뒤에 "The tool said: {reason}") |

프레임워크가 요청에 스스로 넣는 메시지(숨은 메시지, 압축 요약, 압축 요청의 대화, 대신하는 결과, 이어 가라는 글)에는
글과 함께 그 종류가 적힌다([`FrameworkMessage`](api.md#model-provider)). 그래서 ModelProvider나 기록하는 코드는 머리 글을 맞춰
보지 않고 그것을 안다.

### 압축과 run 요약: `ContextPolicy`

Runtime의 기본 정책을 Agent별로 바꿀 수 있다. 기본 정책은 context window의 80%에서 압축을 시도하고 최근 메시지 20개를 보존한다. 요약에는 Agent의 모델을 사용한다. 완료 요약은 요청 400자와 응답 800자까지, 도구 결과는 128 KiB까지 보존한다. [정책을 바꿔 실행하는 Rust·Python 예제](../components/context.mdx)

- **도구 결과의 한도(`tool_result_limit`)** 는 도구 결과 하나에서 모델이 읽는 양이다. 기본 128 KiB, 1 KiB에서
  1 MiB까지다. 더 긴 결과는 글자의 경계에서 자르고 "[Cut: the result was {n} bytes; only the first {kept} bytes are
  kept.]"를 붙인다. 자르기 전의 결과는 어디에도 남지 않는다. Client Tool의 결과는 그 호출을 만든 run의 한도를
  쓴다. 인계받은 pod도 AgentSnapshot의 정책으로 같은 데서 자른다. 한 결과가 그 thread의 뒤의 요청마다 실리므로,
  모델의 context window에 맞춰 정한다.
- **압축(compaction)** 은 thread 하나의 긴 대화에서 앞부분을 압축 요약으로 대신하는 것이다. 메시지는
  지우지 않고, 압축 요약이 어디까지를 대신하는지(`through_seq`)를 따로 저장한다(R7, S2). 압축 요약은
  그 Agent가 본 thread에서 만들므로 thread와 Agent마다 저장한다.
  - 매 단계의 모델 요청 직전에 압축 여부를 판단한다. 요약 생성이 실패하면 실패를 기록하고 압축 없이 진행한다.
  - `Compaction::auto()`는 [모델별 토크나이저](../components/context.mdx)를 사용한다. 미등록 모델은 각 메시지·호출·도구 스키마의 UTF-8 바이트 수를 3으로 나누고 올림한다. 두 방식 모두 요청마다 3, 메시지마다 4, 호출마다 3을 추가한다. 직전 단계에 제공자가 보고한 입력 토큰 수가 더 크면 압축 판단에 그 값을 쓴다.
  - 대화 이력은 Store에서 해당 Agent가 읽을 수 있는 메시지로 제한한다. 같은 실행 시도 안에서는 처음 읽지 못한 메시지 이전까지의 기록만 재사용하고, 도구 호출 상태와 질문은 매 단계 새로 조회한다. 압축된 구간은 제외하며 인계받은 워커는 저장된 경계를 시작점으로 이력을 다시 구성한다.
  - 압축의 경계는 도구 호출과 그 결과 사이에 오지 않는다. run 자신의 단계 안에도 올 수 있고, 그때는 호출이 모두
    결과를 가진 덩어리의 끝이다. run이 답하는 가장 새 사람 메시지는 언제나 쓴 그대로 보낸다: 경계가 그것을 덮으면
    압축 요약 바로 뒤에 온다. 그래서 `keep_recent(0)`도 맞는 값이다.
  - 요약용 모델 호출은 본 호출과 별도로 기록한다. 저장소가 요약을 거절하면 [두 호출의 사용량](storage.md#모델-호출과-압축)을 정산하고 run을 실패로 종료한다.
- **완료된 run의 요약.** `SummaryPolicy::cut()`은 성공한 run을 종료하는 트랜잭션에 요청과 마지막 답을 기록한다. 요청에는 이번 작업에서 읽은 사람 메시지를 담고 길면 끝부분을 남긴다. 응답이 길면 앞부분을 남긴다. 별도 모델 호출은 없다. 승인에 답한 후속 run까지 포함해 어느 메시지를 요약하는지는 [ContextSource와 프로젝트 메모리](memory.md)에 있다.
- **정책을 적용하는 위치.** Engine은 단계마다 모델 요청을 만들 때 압축 경계를 정하고, run을 종료할 때 완료 요약을 저장한다. 정책은 직렬화 가능한 값으로 AgentSnapshot에 남긴다. Python도 Runtime이나 Agent의 `context_policy`를 통해 내장 정책을 선택한다. Rust는 `Compaction::custom(name, code)`과 `SummaryPolicy::custom(name, code)`로 앱의 구현을 등록할 수도 있다.
- **앱이 만드는 압축과 run 요약.** 정책 값은 방식과 이름만 AgentSnapshot에 남기고, 코드는 도구의 코드처럼 Agent에서
  온다. 인계받을 때는 다시 조립한 Agent가 받을 정책(그 Agent의 것, 없으면 Runtime의 것)에서 같은 종류와 같은
  이름을 찾아 그 코드를 쓴다. 없으면 경고를 남기고, 압축은 그 run의 나머지 동안 이 프로세스에서 하지 않고, run
  요약은 `SummaryPolicy::cut()`의 기본값(400, 800)으로 만든다.
  - **앱의 압축**(`CustomCompaction`)은 `auto()`가 보는 자리에서 단계마다 불린다. `trigger_at`과 `keep_recent`는
    쓰지 않고 코드가 정한다. 받는 것: 마지막 압축 뒤부터 읽는 범위까지 그 Agent의 모델 요청이 읽는 메시지(사람의
    메시지, 이 Agent의 메시지와 tool 메시지, 다른 Agent의 호출 없는 assistant 메시지. 다른 Agent의 호출, 결과, 생각은
    받지 않는다), 마지막 압축 요약과
    그 범위, 이번 요청의 토큰 수, 모델의 context window. 돌려준 것은 쓰기 전에 본다: 범위의 끝이 받은 메시지
    가운데 하나이고, 앞의 범위보다 뒤이고, 도구 호출과 그 결과의 덩어리 안이 아니고, 요약이 비지 않았는가. 맞지
    않거나, 오류이거나, panic이면 기록을 남기고 그 단계는 압축 없이 간다. 맞으면 `auto()`와 같이 쓴다(읽어 둔
    Skill의 줄도 더한다). 그 코드가 부른 모델은 그 코드의 것이라 모델 호출 행을 쓰지 않고, run의 사용량에도 들지 않는다. 앱의 run 요약도
    같다. 모델 호출을 적는 것은 단계와 들어 있는 압축뿐이다.
  - **앱의 run 요약**(`CustomSummary`)은 `cut()`이 도는 자리, 성공한 run의 끝에서 동기로 불린다. Engine은 그것을
    blocking thread에서 돌리고 다른 hook처럼 중지와 겨룬다(위의 "끝나지 않는 hook"). 자르지 않은 요청과
    응답을 받고, 돌려준 두 글을 그대로 저장한다. `None`이면 run 요약이 없다. panic하면 잡아서 기록을 남기고 run
    요약 없이 끝낸다. 성공한 run을 끝내지 않는다.

## ModelProvider {#모델-제공자}

모델이 `length` 또는 `content_filter`로 스트림을 끝내면 답은 불완전하게 기록되고 run은 `MODEL_FAILED`가 된다. 이 응답에 포함된 도구 호출은 실행하지 않는다. 전달된 토큰 사용량과 종료 사유는 모델 호출 기록에 남으며 완료 요약은 생성되지 않는다. OpenAI 호환 서버가 응답을 시작하기 전에 일시 오류를 돌려주면 정해진 횟수만큼 재시도한다. 이미 전달한 텍스트나 도구 호출 조각은 다시 전송하지 않는다.

`OpenAiCompatible`의 기본 API는 Chat Completions다. `openai-responses` 기능을 켜고 `.responses()`로 전환하거나 `openai_responses()?`를 등록하면 Responses API를 사용한다. `qwen_cloud`는 같은 구현을 Qwen에 연결하는 설정이며 `QWEN_API_KEY`를 읽고, `QWEN_BASE_URL`이 있으면 기본 주소를 바꾼다. 네트워크 없이 실행 흐름을 검증할 때는 `ScriptedProvider`가 준비한 모델 응답을 사용한다. [Agent & AgentResolver](../components/agents.mdx)

### 로컬 도구 그룹의 요청과 복원

1. 기본 로딩 정책은 `Eager`다. Chat Completions와 지원 여부가 불확실한 서버에는 `issues__close` 같은 평면 이름을 보낸다. 지원을 선언한 Responses에서는 `issues` 그룹의 `close`로 표현할 수 있다. 응답은 해당 요청의 이름 대응표에서 같은 로컬 Tool로 복원한다.
2. 서버 검색을 켜고 지연할 멤버를 지정하면 최상위 도구 목록에 `tool_search`를 한 번 넣고 해당 함수에 `defer_loading: true`를 붙인다. 검색 결과는 도구 실행이나 승인을 대신하지 않는다. 검색 항목을 받은 뒤에는 연결이 끊겨도 요청을 자동으로 다시 보내지 않는다.
3. 호출과 결과를 이어 줄 때는 내부 호출 ID와 제공자 `call_id`를 구분한다. 응답의 항목 순서를 보존하고, 같은 호출이 스트림과 최종 응답에 반복돼도 한 번만 처리한다. 압축으로 문맥에서 빠진 호출은 복원하지 않는다.
4. 승인 재개나 인계 뒤에는 Agent, 요청자, 로컬 실행 대상과 그룹 정보, 제공자, 엔드포인트, 모델, 노출 도구 목록을 대조한다. 이 조건이 달라지거나 호출 이름·인자가 맞지 않으면 이전 검색 이력과 암호화된 추론 항목을 재사용하지 않는다. 현재 허용된 대화와 호출·결과만 다시 구성한다.

[모델별 설정 예제](../components/model-provider.mdx#tool-groups) · [모델 호출과 압축](storage.md#모델-호출과-압축)

### 모델별 실행 설정

ModelProvider가 등록한 `ModelSpec`에는 모델 창 크기, thinking 지원 방식, 출력 속도 등의 정보가 들어간다. 등록한 모델 사양이 없으면 자동 압축은 32,000토큰 창을 가정한다. 실제 모델 창 크기를 반영하려면 앱이 ModelProvider에 모델별 값을 등록한다. OpenAiCompatible는 기본 모델 파라미터를 요청별 설정으로 덮어쓴다. thinking이 항상 켜지거나 항상 꺼지는 모델에는 전환 필드를 보내지 않는다. [모델별 설정 예제](../examples/operations.md#설정)
