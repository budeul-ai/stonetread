# Store

`Store`는 메시지와 이벤트의 순서, run의 담당 워커, 질문·승인·완료 알림의 상태를 함께 기록한다. MemoryStore와 MysqlStore는 같은 트랜잭션 처리 규칙을 따른다. 앱에서 Store를 선택하거나 기록을 조회하는 방법은 [Store](../components/store.mdx)에 있다.

## 저장 권한을 전달하는 단위

| 소비자 | 전달하는 계약 | 보존하는 경계 |
| --- | --- | --- |
| 실행 본문, 완료 결과·사용량·도구 근거 조회 | 엔진 내부 `StoreReads` | 저장된 원문과 승인 근거, 대화 삭제 여부를 읽는다. 실행 본문의 기록은 `RunPort`를 거친다. |
| 실행 접수와 인계, Writer | `Store` | 원 요청의 동일성, 담당 워커·시도·쓰기 순번, 도구 결과와 이벤트의 동시 기록을 지킨다. 응답을 잃은 뒤 복구 함수에는 조회만 허용한다. |
| 승인·동의와 요청 키 | `Store`의 질문·Grant 작업 | `record_answer_once`는 응답의 원래 순서와 접수 키를 한 트랜잭션에 기록한다. 동일한 재전송은 한 번 접수한다. 지원하지 않는 저장소에서는 거절한다. |
| 완료 통지와 유지보수 | `Store`의 관찰자·정리 작업 | 통지의 처리권과 성공 또는 실패를 기록하고 보존 기한을 검사한다. 통지의 재배달에 대비해 수신자가 결과를 한 번만 반영한다. |
| 협업 스케줄러 | 선택적 `TeamStore` | 담당자와 Task의 판본·접수 및 해당 Run의 실행 범위를 대조한다. |
| 배포·편집, 실행 시 정의 조회 | 발행자는 `AgentStore`, 실행 소스는 `AgentSource` | 앱이 노출할 판본을 결정한다. 원래 인가한 판본과 자료를 다시 확인한다. |
| 백그라운드 작업 | `JobBackend` | 처리권과 만료, 완료 및 후속 Job 등록을 함께 처리한다. |

애플리케이션은 저장소를 만들 때 필요한 핸들을 보관한다. 엔진에서 원본 저장소를 다시 꺼내지 않는다.
실행에 사용한 [Agent 스냅샷](../../crates/stonetread-core/src/agent/snapshot.rs)과 [정의 발행 계약](../../crates/stonetread-core/src/definition/store.rs)은 각각 독립적으로 검토한다.
구조 변경 후에도 기존 스냅샷과 판본의 직렬화 형식, 승인자·연결·대상 대조 방식은 같다.

## 어떤 기록을 어디에 두는가

아래 키는 업무상 한 기록을 찾는 값이다. 실제 기본 키와 보조 색인, 컬럼 타입은 [초기 스키마](../../crates/stonetread-store/migrations/0001_init.sql)와 [실행 범위 마이그레이션](../../crates/stonetread-store/migrations/0002_execution_scopes.sql)에 정의되어 있다.

| 테이블 | 담는 것 | 키 |
| --- | --- | --- |
| `st_threads` | 이름이 있는 대화와 그 실행 범위 | `thread_key` |
| `st_execution_scopes` | 메시지와 이벤트의 마지막 순번, 지운 이벤트의 위치와 남은 가장 오래된 이벤트의 시각, 지금 도는 run, 끝난 run이 남긴 공유 상태, 보관과 삭제 표시 | `scope_key` |
| `st_dispatches` | [순차 실행 계획](multi-agent.md), 입력 비교 값, 단계별 최초·현재 Run과 상태. 마이그레이션 7에서 추가 | `(scope_id, message_key)` |
| `st_runs` | run의 상태, 요청, 시작할 때의 AgentSnapshot, 읽는 범위, run 요약, 이벤트 범위, 담당과 쓰기 번호, 사용량, 이어 가는 run과 합쳐진 run과 기다리는 run의 관계 | `(scope_id, run_key)` |
| `st_messages` | 대화 내역. 메시지 하나가 한 행이고, 숨은 메시지와 쓰다 만 메시지도 여기 있다 | `(scope_id, seq)` |
| `st_tool_calls` | tool call의 인자, 실행하는 곳(서버, 클라이언트, Toolset), 상태, 어떻게 허용됐는지, 어느 계정으로 하는지, 결과를 몰라 다시 실행했는지 | `(scope_id, message_seq, ordinal)` |
| `st_questions` | 밖에 청한 것: 사람의 승인, 사람의 답, Client Tool의 결과, 결과를 모르는 호출을 다시 실행할지. 기다리는 것과 기다리지 않는 것이 함께 있다 | `(scope_id, question_key)` |
| `st_grants` | 기억한 승인. 사람이 "이 thread에서 계속"이나 "항상"으로 답한 것. 거둔 것도 남는다 | `id` |
| `st_events` | 내보낸 AG-UI 이벤트. 한 행이 이벤트 하나 | `(scope_id, seq)` |
| `st_compactions` | Agent 하나가 읽는 thread의 앞부분을 대신하는 압축 요약과 그 범위 | `(scope_id, agent_key, through_seq)` |
| `st_model_calls` | 모델 요청마다의 사용량과 읽은 범위, 필요한 경우 제공자별 도구 호출 이력 | `id` |
| `st_observer_outbox` | 끝났지만 앱의 RunObserver에 아직 알리지 않은 run. run과 RunObserver마다 한 행 | `(run_id, observer)` |

### 대화 밖의 실행

대화를 지정하지 않은 run은 최초 run id로 식별되는 실행 범위를 갖는다. 실행 요청, 메시지, 질문, 호출, 이벤트는 이 범위의 행 번호를 참조한다. 다른 worker도 같은 범위에서 담당을 인계받거나 질문에 답할 수 있다. 실행 범위의 잠금과 쓰기 번호는 대화 안에서 쓰는 것과 같다.

대화를 처음 만들면 한 트랜잭션에서 `st_execution_scopes`와 `st_threads`에 한 행씩 쓴다. 독립 실행은 `st_execution_scopes`에 전용 범위를 등록하고 그 범위에 run과 메시지를 저장한다. 이 작업으로 대화 행이 생기지는 않는다. 대화 id와 독립 실행의 run id가 같아도 범위 키가 다르다. 대화 키에는 공백이 허용되지 않고, 독립 실행의 내부 저장 키는 최초 run id 앞에 공백 한 바이트를 붙인다. 대화 목록과 대화의 run 요약은 `st_threads`에 있는 대화만 읽는다.

프레임워크가 화면에 먼저 알리는 새 메시지에는 `st-msg-`, 질문 카드에는 `card-` ID 영역을 사용한다. 공개 사용자 메시지의 새 키로 이 영역을 지정하면 입력 전체가 거절된다. 업그레이드 전에 실제 사용자 입력으로 저장한 키의 에코와 동일 역할·소유자의 재전송은 처음 보관한 값을 유지한다. 다른 역할이나 다른 서버 실행의 메시지 키를 재사용하는 쓰기는 `INVALID_ARGUMENT`로 롤백된다.

대기 실행이 다른 요청을 흡수할 때 새 실행 순서는 같은 범위의 트랜잭션에서 확인한다. 기존 직접 자기 참조 무시 규칙은 유지한다. 다른 대기 실행을 거쳐 자신을 기다리게 되는 입력은 메시지·예약·순번을 함께 롤백한다.

독립 실행에 명시한 run id를 다시 쓰면 최초 요청의 SHA-256 지문(`standalone_admission`)을 확인한다. 입력 메시지의 전달 id만 달라진 재요청은 같은 run에 붙고, 메시지 내용·순서나 Agent·시킨 사람·실행 옵션이 달라지면 `INVALID_ARGUMENT`로 끝난다. 최초 요청을 만드는 일과 지문을 저장하는 일은 한 트랜잭션이다.

새 데이터베이스는 `MysqlStore::migrate()`로 초기화한다. 모든 `Store`는 대화와 독립 실행을 지원하며, `scope_state()`는 두 범위의 마지막 공유 상태를 읽는다.

## 이름의 규칙

- **id와 key.** API의 `X_id`는 SQL의 `X_key`이고 wire의 `XId`다. SQL의 `X_id`는 DB 안에서만 쓰는
  `BIGINT` 번호다. 손으로 `WHERE scope_id = 't-1'`이라고 쓰면 MySQL은 경고만 내고 돈다.
- **Store는 공개 id로 부른다.** Store 메서드는 실행 범위 `ExecutionScope`와 공개 ID를 받는다. `RunRef`는 실행 범위와 run ID의 쌍이다. 도구 호출과 질문도 각 실행 범위 안에서 고유하다. SQL JOIN에 쓰는 `BIGINT`는 Store 내부에서만 사용한다.
- **순번.** 행 자신의 순번은 `seq`다. `st_messages.seq`는 메시지 순번이고 `st_events.seq`는 이벤트
  순번이다. 다른 행을 가리키거나 범위를 말하는 `*_seq`는 메시지 순번이고, 이벤트 순번이면 이름에
  `event`가 붙는다. `last_`로 시작하는 이름은 그 순번까지 포함한다. API도 같다. `Frame.seq`와
  `Subscribe::after(seq)`의 순번은 이벤트 순번이다.
- **열린 것.** 문서의 "열린 질문"은 상태가 `pending`인 행이다.
- **문자 집합과 정렬.** 테이블과 글 컬럼은 모두 자기 문자 집합과 정렬을 말한다(`utf8mb4`, `utf8mb4_0900_bin`).
  데이터베이스의 기본값을 받는 것이 없어서 `latin1` 데이터베이스에서도 마이그레이션이 된다. `account` 컬럼은
  `utf8mb4_0900_bin`이라 NO PAD다: `"acme "`와 `"acme"`는 다른 계정이고, 바이트로 견준다는 것은 끝의 공백도 견준다는
  뜻이다. 키와 id 컬럼은 `ascii_bin`(끝의 공백을 무시한다)이다. Store가 공백이 든 id를 어떤 문장보다 먼저
  `INVALID_ID`로 받지 않으므로 그 차이가 무엇을 정하는 일은 없다.

## 컬럼과 JSON

상태 전이, 제약 검사, 색인 조회에 쓰는 값은 개별 컬럼에 둔다. 메시지 본문이나 이벤트처럼 통째로 읽고 쓰는 내용은 JSON에 저장한다. 대화가 길어지면 메시지 행이 늘어난다.

| 테이블 | 컬럼 | JSON |
| --- | --- | --- |
| `st_threads` | `id`, `thread_key` | 없다 |
| `st_execution_scopes` | `scope_key`, `standalone_admission`, `parent_scope_id`(서브에이전트의 범위가 이어진 부모의 범위), `last_message_seq`, `last_event_seq`, `last_pruned_event_seq`, `oldest_event_at`, `running_run_id`, `archived_at`, `deleted_at` | `state`, `metadata` |
| `st_runs` | `run_key`, `agent_key`, `continues_run_id`, `starts_after_run_id`, `status`, `merged_into_run_id`, `requested_by`, `model`, `input_through_seq`, `first_event_seq`, `last_event_seq`, `error_code`, `lease_owner`, `attempt`, `failed_attempts`(`worker.max_attempts`에 드는 실패한 시도), `lease_handed_over`(종료할 때 담당을 넘긴 run이라 다음 인계를 실패로 세지 않는다), `lease_until`, `write_seq`, `cancel_requested_at`, 시각들 | `request`(시킨 사람의 표시 이름 `requested_by_name`도 든다. id는 컬럼 `requested_by`), `agent_snapshot`, `summary`, `token_usage`, `metadata` |
| `st_messages` | `seq`, `message_key`, `run_id`, `role`, `author`, `in_context`, `visible`, `for_agent_key` | `body`: 말한 사람의 이름, 글, 그 메시지가 만든 tool call의 id, tool 메시지가 답하는 호출(실행한 호출의 결과면 그 호출이 어떻게 허용됐는지와 누가 승인했는지), activity의 종류와 내용, metadata(답이면 어느 질문의 답인지), 쓰다 만 것인지 |
| `st_tool_calls` | `tool_call_key`, `run_id`, `name`, `runs_on`, `account`, `account_owner`, `tool_target`, `status`, `retries`, `allowed_by`, `grant_id`, `result_seq`, 시각들 | 없다. `arguments`는 모델이 낸 그대로의 글이다. 대개 JSON이지만 모델이 틀릴 수 있고, 모델에게 바뀌지 않은 채 돌아가야 한다 |
| `st_questions` | `question_key`, `run_id`, `agent_key`, `kind`, `blocking`, `gates_call`, `tool_call_key`, `status`, `answered_by`, `answered_at`, `answer_message_seq`, `read_by_run_id`, `expires_at` | `body`(화면에 보내는 것. 승인이면 계정의 주인과, 기억하게 내놓은 것(키, 누가 시키든인지)도 든다), `answer` |
| `st_grants` | 모두 컬럼이다: `agent_key`, `grant_key`, `account`, `requested_by`, `any_requester`, `scope_id`, `granted_by`, `question_id`, `expires_at`, `revoked_at`, `revoked_by`, 그리고 가상 컬럼 `grant_scope`와 `live` | 없다 |
| `st_events` | `seq`, `run_id`, `event_type` | `payload`: 보내는 이벤트 그대로 |
| `st_compactions` | `agent_key`, `through_seq`, `run_id` | `detail`. 압축 요약의 글(`summary`)은 글 컬럼이다 |
| `st_model_calls` | `attempt`, `step`, `purpose`, `input_through_seq`, `provider`, `model`, `input_tokens`, `output_tokens`, `usage_estimated` | `token_usage`(ModelProvider가 알려 준 전부), `detail` |
| `st_observer_outbox` | 모두 컬럼이다: `observer`, `next_attempt_at`, `attempt`, `last_error`, `abandoned_at` | 없다 |

메시지의 행은 다시 쓰지 않는다. 예외는 run이 끝날 때 activity의 내용을 고치는 것 하나다. 이어 가는 run이나 답을
읽는 run은 물은 run의 요청을 물려받으므로 시킨 사람의 표시 이름도 물려받는다.

### 값의 한계

builder와 두 Store 구현은 `stonetread_core::limits`에 정의한 한도를 공유한다. 잘못된 ID는 `INVALID_ID`, 나머지 값의 한도 위반은 `INVALID_ARGUMENT`로 알린다. ASCII 키 길이는 바이트로 계산하고, 별도의 바이트 한도가 없는 `utf8mb4` 이름은 문자 수로 계산한다.

| 값 | 한계 |
| --- | --- |
| id(`*_key`) | 공백 없는 인쇄할 수 있는 ASCII 1~128바이트 |
| 기억의 키 | id와 같다 |
| RunObserver의 이름 | 공백 없는 인쇄할 수 있는 ASCII 1~64바이트 |
| ModelProvider의 이름 | 64자 |
| 모델의 이름 | 128자 |
| 모델에 내놓는 도구의 이름(`toolset__tool` 포함) | 1~64자의 `A-Z`, `a-z`, `0-9`, `_`, `-`, 첫 글자는 영문자나 `_` |
| 저장하는 호출의 이름(네임스페이스와 멤버명은 등록 공개명으로 변환) | 128자 |
| Toolset의 이름 | 61자, 같은 글자, `__` 없이, `_`로 끝나지 않게 |
| Toolset 도구의 입력 schema와 설명 | object schema, 32단계, JSON으로 64 KiB. 설명은 16 KiB. Engine이 목록을 읽을 때 본다 |
| 이벤트의 종류 | 인쇄할 수 있는 ASCII 1~48바이트 |
| 인증 연결 ID와 `ToolTarget` 키 각각 | 접두어를 포함해 255자 |
| 담당하는 쪽(`worker.name`) | 128자 |
| 오류의 글 | 65,535바이트. Engine은 더 긴 것을 잘라 맞춘다 |
| 글 payload(메시지의 내용, 인자, 결과, 요약) | 16 MiB − 1바이트 |
| JSON payload(이벤트, 상태, activity, 스냅숏, 질문, 요청) | 직렬화해 16 MiB − 1바이트, 100단계까지 |
| Store의 시계에 더하는 시간 | 1,000년 |

- 데이터가 결코 맞지 않는다는 MySQL의 오류(1406, 1366, 1264, 3140, 3157 같은 것)는 `INVALID_ARGUMENT`다.
- 쓰기 주기의 script는 16 MiB씩 나눈다. 보통의 쓰기 주기는 왕복 한 번이고, 그보다 큰 것만 여러 번이다.

## 트랜잭션과 규칙

MySQL과 MemoryStore가 공통으로 지켜야 하는 동작 규칙이다.

한 run의 writer는 쓰기를 직렬화하고 커밋 응답을 잃으면 같은 fence와 같은 내용을 재시도한다. `AlreadyApplied`는 순번으로 식별하므로 payload가 다른 쓰기에 이전 순번을 재사용할 수 없다. `EventPlan`은 scope 트랜잭션의 입력으로 전달된 현재 상태만 읽어 이벤트 초안을 만든다. 이 콜백에서 스토어에 재진입하거나 외부 효과를 일으키면 교착 또는 재시도에 따른 중복 실행이 생길 수 있다.

### 쓰기 확인

**워커가 run의 결과를 쓸 때는 실행 범위를 잠그고 run 행에서 쓰기 권한을 확인한다.** run이 실행 중이고, 저장된 `attempt`와 `write_seq`가 워커의 예상값과 일치할 때만 `write_seq`를 1 올린다. 이 조건부 쓰기가 성공해야 같은 트랜잭션에서 결과를 기록할 수 있다.

- **쓰는 곳은 하나이고 차례대로 쓴다.** 한 pod에서 run을 위한 쓰기는 모두 `RunWriter` 하나를 차례로
  지난다: 쓰기 주기, 도구의 결과, 도구가 남기는 질문. 그래서 같은 `write_seq`를 기대하는 쓰기 둘이 함께
  가지 않는다.
- **고쳐진 행이 없으면 run 행을 한 번 읽어 가른다.** 가르는 것은 Store가 같은 메서드 안에서 하고, 결과는 셋
  가운데 하나다. 이미 쓴 묶음(`AlreadyApplied`): run이 돌고 있고 `attempt`가 맞고 `write_seq`가 이 묶음이 올렸을
  값이다. 답만 잃은 것이라 계속한다. 잃었다(`Lost`): `attempt`나 상태가 바뀌었거나, thread가 지워져 run 행이 없다.
  멈춘다. 그 밖(`OutOfStep`): 멈춘다. 무엇을 할지는 `RunWriter`가 정한다. 두 Store 구현은 같은 상황에서 같은 결과를 반환한다.
  끝내는 쓰기는 예외가 하나 있다: run이 더는 돌지 않지만 `attempt`가 맞고 `write_seq`가 하나 올라 있으면 그 끝내기는
  이미 쓰였고 답만 잃은 것이다(`AlreadyApplied`). 확인을 거친 메서드마다, `AlreadyApplied` 뒤에 부르는 쪽이 무엇을
  다시 읽는지가 정해져 있다. 끝내기 뒤에는 run 행을 다시 읽는다.
- **다시 하기.** 확인을 거친 쓰기가 `STORE_FAILED`로 실패하면 기본 설정에서 같은 쓰기 번호와 같은 내용으로 50ms, 200ms, 800ms 뒤에 한 번씩 재시도한다. `worker.store_retry_for`를 설정하면 첫 일시 오류부터 지정한 시간 동안 같은 쓰기를 재시도한다. 세 번째부터는 800ms 간격을 유지하며, 호출을 시작할 때 남은 시간이 개별 쓰기 마감보다 짧으면 남은 시간을 적용한다. `Lost`나 `OutOfStep`이면 해당 워커의 쓰기를 중단한다. 마감에 걸린 커밋을 재시도 기간 안에 확인할 수 없으면 해당 워커는 신규 run을 받지 않고 다른 워커가 인계한다.
  run 밖에서 오는 쓰기(요청, 답, 중지)는 저절로 다시 하지 않는다. 다시 한 답이 먼저 받아진 답을
  `QUESTION_NOT_PENDING`으로 알릴 수 있기 때문이다.
- **run 밖의 소식을 쓰는 쪽은 이 확인을 하지 않는다.** 그 run을 맡지 않은 쓰기는 run 행도 `write_seq`도
  건드리지 않는다(아래 표의 "run 밖의 소식").

### 한 트랜잭션에 드는 것

| 동작 | 함께 커밋하는 기록 |
| --- | --- |
| 요청 | 새 메시지, 해당 이벤트, 대기 run의 생성 또는 기존 대기 run에 요청 합치기. 이미 저장한 메시지 ID는 중복으로 쓰지 않는다. `respond`로 접수할 때는 새로운 일반 메시지가 있는 경우에만 응답 run을 예약한다. [요청 접수](runtime.md#respond의-입력-접수와-run-예약) |
| 시작 | `queued → running`, 담당 워커와 기한, 증가한 `attempt`, 초기화한 실패·인계 표시, 대화 run의 시작 이벤트(`RUN_STARTED`)와 위치, 범위의 `running_run_id`. 실행 중인 run은 범위당 하나다. 인계받은 워커는 시작 이벤트가 이미 있는지 확인한다. |
| 인계 | `attempt`를 올린다. 정상 종료 때 남긴 `lease_handed_over`는 지우고, 넘긴 표시가 없으면 `failed_attempts`를 올린다. 본문 panic 뒤의 `release_run`은 정상 인계 표시를 지운다. |
| 실행 준비 | 워커가 Agent를 조립한 뒤 AgentSnapshot·모델, 숨은 메시지, 최초 입력 경계를 기록한다. 현재 Agent와 요청자에게 배정된 비차단 질문의 미열람 답도 읽은 것으로 표시한다. |
| 단계 시작 | `st_model_calls`에 이번 단계의 입력 경계를 기록한다. 새 입력이 있으면 `input_through_seq`를 올리고, 답에 `read_by_run_id`를 적고, 병합할 수 있는 대기 run과 그 run을 기다리던 관계를 실제 실행 중인 run에 연결한다. [병합 조건](#합쳐진-run) |
| 도구 호출 전후 | assistant 메시지, 호출 정의, 관련 이벤트를 먼저 저장한다. 실제 실행 전에는 별도 트랜잭션에서 시작 상태를 기록한다. 기억한 승인으로 허용할 때는 그 승인이 아직 유효한지 같은 문장에서 검사한다. 결과가 불명확했던 호출의 재시도는 같은 문장에서 `retries`를 0에서 1로 올린다. 반환한 결과와 상태, 이벤트도 함께 커밋한다. |
| 비차단 질문 게시 | `ask_user(wait=false)`는 질문·카드·도구 결과를 함께 저장한다. 실행 중인 도구의 `post_question`은 질문·카드를 먼저 저장하고 도구 결과는 도구가 반환한 뒤에 저장한다. |
| 출력 쓰기 | 마지막 쓰기 이후 모인 이벤트를 기록한다. [쓰기 주기](#쓰기-주기) |
| 종료 | 남은 이벤트, 대화 run의 종료 이벤트(실패 시 `RUN_ERROR`, 그 밖에는 `RUN_FINISHED`)와 위치, run 상태, 요약, 새 질문, 공유 상태, activity, RunObserver 행을 기록하고 `running_run_id`를 비운다. 성공할 때만 비차단 질문의 미열람 답을 처리할 run을 예약한다. 중단된 run의 답은 후속 run이, 실패·취소된 run의 답은 그 Agent의 다음 run이 읽을 수 있다. |

**입력과 답.** `receive`는 화면이 보낸 사람 메시지, 질문 답변, Client Tool 결과를 한 번에 접수한다. `answer`, `submit_tool_results`, `append`도 같은 저장 계약을 사용한다. 질문을 낸 run의 행을 잠그고 답의 종류와 값을 기록하므로 후속 run은 저장된 값을 그대로 읽는다.

- **권한과 값 검증.** 열린 질문인지 확인하고, 답할 수 있는 사람인지와 승인을 기억할 수 있는지 검사한다. 거절에 기억을 붙이면 `REMEMBER_NOT_OFFERED`다. 승인·재시도 질문은 `approve` 또는 `reject`, 입력을 기다리는 질문은 `reply` 또는 `reject`를 받는다. 허용하지 않는 종류는 `INVALID_ARGUMENT`이며 요청 전체가 롤백된다. 기억한 승인에는 질문을 낸 run의 요청자를 기록한다. 요청자 전체에 적용하기로 한 경우 `any_requester = 1`과 빈 요청자를 저장한다.
- **서버의 Tool.** 승인이면 호출을 `approved`로, 거절이면 `rejected`로 바꾼다. 다시 실행할지를 물은 호출을 거절하면 `unknown`으로 두며, 입력을 기다리던 호출이 답을 받으면 `approved`로 바꾼다. 거절, 만료, 재시도 생략, 기다리던 `ask_user`의 결과 메시지는 후속 run이 쓴다.
- **Client Tool.** 결과를 받으면 질문을 `answered`, 호출을 `succeeded`로 바꾸고 tool 메시지를 바로 기록한다. 질문에는 `Answer::reply(id, null)`만 적어 큰 결과를 중복 저장하지 않는다. 전달된 메시지 ID를 유지하고 생략하면 Store가 생성한다. 이미 결과가 있거나 대기가 끝난 호출은 Store 결과의 `ignored_tool_results`에 남기며, 다른 메시지가 점유한 ID로 아직 대기 중인 호출에 결과를 넣으면 `INVALID_ARGUMENT`다. `receive`가 받은 결과는 앱이 설정한 `may_answer`를 거친다. 앱이 직접 호출한 `submit_tool_results`는 권한 확인을 마친 입력을 받으며, 알 수 없는 호출을 지정하면 `TOOL_CALL_NOT_FOUND`다. 마지막 열린 interrupt가 닫히면 대기 중인 클라이언트 호출의 `expires_at`을 정한다.
- **기다리는 질문.** 같은 Agent와 요청자의 대기 run이 있으면 그 run이 중단된 단계를 이어간다. 없으면 `continues_run_id`를 가진 run을 만든다. 후속 run의 `starts_after_run_id`는 비우고, 원래 run을 기다리던 run은 후속 run을 기다리도록 연결한다.
- **비차단 질문.** 사람 메시지, 답(`reply`), 변경된 카드를 함께 저장한다. 답한 사람은 메시지의 글쓴이이며, 생략하면 요청의 `by`다. 같은 요청자·Agent가 처리할 run을 찾는 순서는 질문을 낸 실행 중 run, 현재 실행 중 run, 대기 run, 새 후속 run이다. [단계에서 답을 읽는 방법](scheduling.md)

**run 밖의 소식.** 메시지를 접수하거나 질문 상태가 바뀌면 실행 범위 행을 잠그고 `running_run_id`와 열린 interrupt를 확인한다. 실행 중인 run이 있으면 그 안에 `CUSTOM`을 기록한다. 없으면 시작·종료 이벤트로 소식을 감싸고 Store 이벤트의 내부 run 번호는 NULL로 둔다. 감싸는 run이 끝날 때 아직 열린 interrupt를 다시 싣는다. 이 쓰기는 실행 중인 run의 `write_seq`를 변경하지 않는다. Store가 사용하는 이벤트 생성 함수는 잠금 아래 읽은 데이터만으로 결과를 만들고 대기하지 않는다. 교착 뒤 재시도하면 이 함수도 다시 호출할 수 있으며 성공한 트랜잭션의 이벤트만 남는다. 감싸는 run에 발급한 새 UUID도 같은 규칙을 따른다.

**중지.** 실행 중이거나 대기 중인 run, 그 단계와 연결된 선행·후속 run의 열린 질문과 대기 호출을 닫는다. `awaiting_approval`, `awaiting_client`, `awaiting_subagent`, `approved` 상태의 호출은 `cancelled`로 바꾼다. 병합한 run은 `merged_into`를 따라 실제 실행까지 찾는다. 이미 끝난 run의 상태는 보존하며, 시작 전에 취소한 대기 run에는 RunObserver 행을 만들지 않는다. 마지막 interrupt가 닫히면 나머지 클라이언트 호출의 대기 기한을 다시 계산한다. 종료 출력을 기다리는 사이에 받은 중지는 예정된 `Interrupted`를 `Cancelled`로 바꿔 질문 생성을 막는다. 예정된 `Succeeded`와 `Failed`는 보존한다. 다른 워커의 중지 요청보다 interrupt 커밋이 먼저 끝났다면 후속 중지 처리가 남은 질문을 닫고 run 자체는 `interrupted`로 남는다.

**만료.** 기한이 지난 열린 질문을 `expired`로 표시하고, 그 답을 기다리던 호출(`awaiting_approval`, `awaiting_client`, `awaiting_subagent`)도 만료시킨다. 비차단 질문을 게시한 호출의 성공 결과는 유지한다. 답이 도구 실행을 결정하는 질문(`gates_call`)이었거나 그 run이 기다리던 마지막 [서브에이전트](subagents.md)의 질문이었으면 후속 run을 예약한다. 모델은 승인·입력 만료 또는 결과가 불명확한 호출의 재시도에 답이 없었다는 경위를 읽는다. Client Tool과 대기형 `ask_user`는 Agent의 다음 run이 만료 결과를 읽는다. 질문 상태 변경은 위의 “run 밖의 소식” 규칙으로 전한다.

**승인 질문 철회.** [앱의 정책 변경](permissions.md#withdraw-approval)은 응답과 같은 잠금에서 원래 질문·대상·호출·상위 실행의 대기 상태를 대조한다. 미전송 호출의 승인 질문만 `cancelled`, 그 호출만 `denied`로 바꾸고 종료 시각과 후속 run 예약, Client Tool 시계, 질문 종료 소식을 한꺼번에 저장한다. 사용자 답변과 승인자 필드는 비워 둔다. Task는 해당 조합을 개별 정책 변경으로 읽는다. 후속 run이 결과 메시지를 쓸 때도 원래 철회 시각을 보존한다.

공유 상태와 activity의 내용은 끝내는 트랜잭션에서만 바뀐다. 도는 run의 바뀐 값은 이벤트로만 있다. 공유 상태는
run이 바꾸었을 때만 쓴다. 공유 상태의 이벤트는 앞의 값 전체도 싣는다. 그래서 상태를 기억하지 않는 EventTranslator도 차이를
보낼 수 있다.

stonetread-agui가 쓰는 읽기다.

- **`conversation(scope)`** 는 이름 있는 대화의 일관된 상태를 읽는다. 실행 범위 행, 순서대로 정렬한 보이는 메시지, 열린 질문과 모든 비차단 질문을 같은 시점에서 조회한다. 연결하는 화면과 `snapshot()`은 이 결과로 대화·카드·공유 상태와 위치를 맞춘다. 없는 thread는 `THREAD_NOT_FOUND`, 지운 thread는 `THREAD_DELETED`다.
- **`thread_heads`** 는 같은 실행 범위를 여러 번 지정해도 한 번만 반환한다. 대화와 독립 실행은 같은 이름을 써도 구분한다. 내용을 모두 지운 후에도 `deleted_at`을 유지한다(RD4).
- **`run_summaries`** 는 삭제 표시가 있는 대화를 제외하고 최신순으로 개수를 제한한다. 보관한 대화는 포함한다. [회의록 예제](../../examples/handbook/src/bin/store-summaries.rs)
- **`runs`** 의 정렬 조건과 결과 본문은 같은 시점의 기록이다. MySQL에서는 개수 제한이 있으면 정렬에 필요한 ID를 먼저 고른 뒤 한 SQL 문 안에서 본문을 읽는다.
- **`messages`** 는 역할로 거를 수 있다(RD7).

### 질문

`st_questions`의 행은 여섯 가지다. `blocking`이 기다리는지를 말한다.

| 행 | `kind`, `blocking` | run | wire |
| --- | --- | --- | --- |
| 승인 | `approval`, 1 | interrupt로 끝난다 | AG-UI interrupt |
| 기다리는 질문 | `input`, 1 | interrupt로 끝난다 | AG-UI interrupt |
| 다시 실행할지 묻는 질문 | `retry`, 1 | interrupt로 끝난다 | AG-UI interrupt |
| Client Tool 호출 | `client_tool`, 1 | 성공으로 끝난다 | 결과 없는 tool call |
| 서브에이전트에게 맡긴 `delegate_task` 호출 | `subagent`, 1 | 성공으로 끝난다 | `SUBAGENT_STARTED`, `SUBAGENT_FINISHED(suspended)` ([Subagent](subagents.md)) |
| 기다리지 않는 질문 | `input`, 0 | 계속한다 | activity 메시지 |

- Agent에게 `blocking`이 1인 열린 행이 있으면 그 thread에서 그 Agent의 run은 시작하지 않는다. 다른
  Agent의 run은 나아간다.
- `blocking`이 0인 행은 아무것도 붙잡지 않는다. thread가 한가한지를 정하는 데도 들지 않는다.
- **`gates_call`은 답이 tool call을 실행시키는지를 말한다.** 승인, 다시 실행할지 묻는 질문, 호출 정책이 요청한 입력은
  1이고, `ask_user`, 도구가 남긴 질문, Client Tool 호출은 0이다. 누가 답할 수 있는지의 기본 규칙은
  `kind`가 아니고 이것을 본다: 1이면 계정의 주인, 없으면 시킨 사람, 둘 다 없으면 아무도 답하지 못한다.
- **다시 실행할지 묻는 질문**(`retry`)은 결과를 모르는 호출 하나에 많아야 하나다. 키는 `<tool call 키>:retry`다.
  기억하게 내놓는 것이 없고, 기억한 승인이 답하지 않는다. 누가 답할 수 있는지는 승인과 같다.
- **Client Tool 호출의 시계.** 그 thread에 열린 interrupt(기다리는 승인, 입력, 다시 실행할지 묻는 질문)가
  없을 때만 간다. 표준 클라이언트는 모든 interrupt에 답하기 전에는 아무것도 보내지 않기 때문이다. 그래서
  `expires_at`은 그동안 NULL이다. 질문을 만들 때 열린 interrupt가 없으면 그때 적고, 있으면 thread의 마지막 열린
  interrupt를 닫는 답이 적는다. 시계가 가는 중에 그 thread에 기다리는 interrupt가 새로 생기면, 그것을 만드는
  트랜잭션이 그 thread의 열린 Client Tool 호출의 `expires_at`을 NULL로 되돌린다. 마지막 interrupt가 닫히면
  시계는 처음부터 다시 간다. 그래서 시계는 열린 interrupt가 없을 때만 간다.
- **만료 시각**은 `.expires_in(d)`, Runtime의 `limits.question_timeout` 순서로 결정한다. 일반 대화에서는 기본 만료가 없으며 위임 질문에는 [별도 상한](delegated-approvals.md#clock)을 적용한다.
  Client Tool 호출은 `limits.client_tool_timeout`이다. 만료(`expire_question`)가 호출을 `expired`로 두는 것은 질문이
  기다리는 것이고 호출이 그 종류를 기다리는 상태일 때뿐이다(Client Tool이면 `awaiting_client`, 그 밖은
  `awaiting_approval`).
- 답은 먼저 온 것만 받는다. `WHERE status = 'pending'`으로 갱신해서 두 번째 답은 고칠 행을 찾지 못한다.
- 질문 카드의 내용은 저장하지 않는다. 카드의 메시지 행은 어느 질문인지만 갖고, 질문과 선택지와 상태는
  이 테이블에서 읽어 만든다. 그래서 답이 오거나 만료되어 카드가 바뀌어도 메시지 행은 다시 쓰지 않는다.
- 기다리지 않는 질문의 답은 사람의 메시지다(`answer_message_seq`). 그 답을 읽은 run을 `read_by_run_id`에
  적는다. 답은 왔는데 읽은 run이 없는 행을 보는 것은 run을 끝내는 트랜잭션과 단계의 시작이고, 둘 다 그 thread의
  질문을 읽으므로 따로 된 색인을 두지 않는다.
- 한 tool call의 질문들(승인과 다시 실행할지 묻는 질문, 도구가 남긴 질문들)은 `ix_questions_tool_call`
  (`scope_id, tool_call_key`)로 찾는다.
- 승인 질문의 `body`에는 화면이 그릴 것이 든다: 도구, 저장된 인자, Agent, 시킨 사람, Toolset과 계정, 계정의
  주인, 기억하게 내놓은 것(키, 누가 시키든인지). 한 번 쓰고 통째로 읽는 내용이라 JSON이다.

위임 질문은 해당 Task나 하위 Agent의 실행 범위에 저장한다. 질문의 `origin`으로 원래 대화를 확인한다. 대화의 승인 목록을 읽을 때는 대화에 연결된 질문만 확인하고 열람 정책을 적용한다. 위임 질문에 답할 때는 같은 실행 범위와 질문 Run의 답을 한 트랜잭션으로 처리한다. [위임 질문의 저장과 인계](delegated-approvals.md#storage)

### tool call이 어떻게 허용됐는가

- **메시지와 tool call.** assistant 메시지가 만든 tool call들은 Store가 `st_tool_calls`의 행으로 나눠 쓰고, 읽을
  때 메시지에 다시 채운다.
- **사람을 기다리는 호출.** 승인을 기다리는 호출만이 아니고, 기다리는 `ask_user`의 호출과 `gate` 콜백이 `PermissionDecision::input(..)`을 반환해
  물은 호출도 `awaiting_approval`이다. 답이 오면 `approved`가 된다. 따로 된 `awaiting_input`은 없다.
- **상태.** 사용자가 질문에 거절로 답하면 `rejected`, 호출 정책이 실행을 거절하면 `denied`다. 첫 검사에서 거절하면 승인 질문을 만들지 않는다. 사용자가 승인한 뒤 실행 직전 재검사에서 거절되면 기존 질문과 답은 기록에 남고 호출은 실행되지 않는다. 거절 사유는 `error`에 있다.
  `cancelled`는 실행되기 전에 run이나 thread를 멈춘 것이고, 이미 승인된 호출도 그렇다. `expired`는 그 호출의
  질문(승인, 호출 정책이 요청한 입력, 기다리는 `ask_user`, 다시 실행할지 묻는 질문, Client Tool 호출)에 제때 답이 없었던 것이다.
- **gate 검사를 통과한 Client Tool 호출과 기다리는 `ask_user`** 는 그 단계의 쓰기에서 `allowed_by = gate`를 적는다.
- **`allowed_by`.** `gate`(gate 검사에서 허용했다), `approval`(사람이 승인했다. 질문은 이 호출의 키를 가진
  `st_questions`의 행이다), `grant`(기억한 승인이 맞았다. 그 행은 `grant_id`). 아직 허용되지 않은 호출은
  NULL이다.
- **`grant_id`는 기록이고 외래 키가 아니다.** thread의 기억한 승인은 그 thread의 내용과 함께 지워지고, 그
  호출들도 함께 지워진다.
- **인증 연결과 대상.** `account`와 `account_owner`는 검증한 연결 ID와 소유자다. `tool_target`은 등록 시점에 고정한 대상이다. 승인 대기와 실제 전송 직전에 모두 대조한다. 토큰과 비밀번호를 저장하지 않는다.
- **`approved`에서 `running`으로는 질문 하나마다 한 번만 간다.** `WHERE status = 'approved'`로 갱신해서 두
  번째는 고칠 행을 찾지 못한다. 옮기는 것은 담당을 가진 pod 하나다. 한 호출에 질문은 승인과 다시 실행할지
  묻는 질문 둘까지라서, 한 호출은 많아야 두 번 `running`이 된다.
- **기억한 승인으로 실행할 때.** `running`과 `allowed_by = grant`를 적는 문장이 그 기억한 승인이 아직 살아
  있는지도 본다. 바로 앞에 커밋된 거두기가 그 호출을 멈춘다.

### 결과를 모르는 호출

- **다시 실행은 한 번이고 호출에 센다**(`retries`, 0이나 1). 다시 `running`으로 적는 쓰기가 `retries = 0`일
  때만 1로 올린다. 어느 pod가 찾든 두 번째는 고칠 행을 찾지 못한다.
- **`idempotent`로 선언한 도구**는 한 번 자동 재실행할 수 있다. [자원 승인](permissions.md#resource-grants)이 필요했던 호출은 재실행 전에 새로 묻는다.
- **그 밖에는 `allowed_by`가 정한다.** `approval`이나 `grant`면 사람에게 한 번 묻는다(`retry` 질문). `gate`면
  모델이 "결과를 알 수 없다"를 읽는다.
- **상태의 길.** `unknown` → `awaiting_approval` → `approved` → `running`(`retries` 1) → 결과. 거절하면 호출은
  `unknown`에 남고, 모델은 결과를 알 수 없고 다시 실행하지 않았다는 것을 읽는다. 제때 답이 없으면 `expired`이고, 모델은
  결과를 알 수 없고 다시 실행할지 아무도 답하지 않아 다시 실행하지 않았다는 것을 읽으며, 그 Agent의 run이 줄을
  서서 이어 간다.
  다시 실행한 뒤에도 결과를 모르면 마지막 `unknown`이고, 모델에게 알리고, 두 번째로 묻지 않는다.

### 재시도 질문과 별도 관찰

`Store::reconcile_retry`는 [원본 조회](delegated-approvals.md#retry-observation)를 마친 호스트만 사용한다. 원 승인·호출을 만든 실행, 실제 시도와 재시도 질문이 속한 후속 실행을 대조한다. 같은 범위에서 질문 답변과 동일한 잠금으로 취소, 만료, 기존 결과, 원래 승인자와 판본을 확인한다. 최초 호출의 승인 기록을 변경하지 않는다.

요청자와 승인자가 다르면 원 Task에 저장한 두 도구 목록 모두에 같은 계정 소유자·연결 ID·멤버가 있어야 한다. 승인자의 ID는 단회 승인 기록에서 확인한다. 관찰이 확정돼도 작업과 후속 실행의 요청자는 처음 요청한 사람이다.

Memory와 MySQL은 재시도 질문의 `cancelled`, 원 호출의 `unknown`, 비공개 도구 메시지와 그 순번, 후속 실행 예약을 한 번에 저장한다. `answered_by`와 `answer`는 비어 있다. 질문이 닫힌 사실만 공지한다. 일치하는 재접수는 기존 메시지의 내용·판본·순번과 기록 시각까지 확인하며 두 번째 실행을 만들지 않는다. 원 호출은 일반적인 `unknown` 안내 문장을 남길 수도 있어 상태와 결과 순번만으로 관찰이 있는지 판단할 수 없다.

사용자 정의 저장소의 기본 구현은 미지원 오류를 반환한다. 스키마 변경은 없다. 모든 워커를 교체하고 앱에서 원본 조회를 켠다.

### 도구 실행 범위 이전 {#tool-destinations}

[0012](../../crates/stonetread-store/migrations/0012_tool_destinations.sql)는 호출과 승인에 인증 연결과 실행 대상 컬럼을 분리한다.
기존 데이터 백업 후 모든 워커를 멈추고 마이그레이션을 적용한다. 새·구 버전의 쓰기 워커를 동시에 실행하지 않는다.

- 로컬 `local:v1:` 대상은 호출과 승인에서 같은 키를 `tool_target`에 옮긴다. 질문 JSON에서는 `target`을 사용한다. 저장된 호스트 호출은 읽을 때 같은 형태로 복원한다.
- 이전 외부 호출의 승인자와 소유자는 다를 수 있다. 이전 질문으로 검증된 연결 소유자가 있는 호출만 해당 소유자로 복원한다.
- 기존 Grant 중 원 승인 질문과 호출에서 연결과 대상의 범위를 확인한 행을 보존한다. 기존 수동 승인이나 원 질문이 없어 범위를 확정할 수 없는 행은 이력에 남기고 `system:destination-upgrade`가 철회한 것으로 기록한다. 필요하면 새 권한을 받아 다시 등록한다.
- 파기된 연결, 고정 대상 추가·삭제 또는 다른 소유자에 대한 기존 승인은 재사용할 수 없다. 이미 처리한 작업의 결과가 불명확하면 독립적으로 서비스 원본을 확인한다.

### 기억한 승인

`st_grants`의 행 하나가 기억한 승인 하나다. 사람이 "계속 허용한다"고 답한 것이고, 이 thread에서이거나 모든
thread에서다. 승인 선언이나 `gate`가 기억 키를 제안한 질문에 동의하거나 앱이 사전 승인할 때 생긴다. 답을 저장하기 전 질문의 `remember.upto`(생략 시 `thread`)를 확인하고 초과하면 요청 전체를 `REMEMBER_NOT_OFFERED`로 거절한다. 키가 없으면 기억할 것이 없다.

| 맞추는 것 | 컬럼 | 값 |
| --- | --- | --- |
| Agent | `agent_key` | 물은 Agent |
| 담당자 | `agent_instance` | 실행할 때 지정한 담당자. 빈 문자열은 담당자 미지정 실행에만 맞는다. |
| 키 | `grant_key` | 묻는 코드가 고른다. 같은 키를 주는 도구들이 동의 하나를 나눈다. 인자를 넣은 키(`github.push:acme/site`)는 덜 덮는다 |
| 인증 연결 | `account`, `account_owner` | 인증 연결 ID와 소유자 ID. 없는 값은 `''` |
| 실행 대상 | `tool_target` | 고정 실행 대상 키. 없는 값은 `''` |
| 시킨 사람 | `requested_by`, `any_requester` | 물은 run을 시킨 사람. 묻는 코드가 "누가 시키든"을 내놓았으면 `any_requester = 1`이고 `requested_by`는 `''`다 |
| 어디서 | `scope_id` | 그 thread. NULL은 그 Agent 키를 쓰는 모든 thread다 |

- **넓어지지 않는다.** 다른 Agent, 다른 계정, 다른 키에는 맞지 않는다. 계정은 바이트로 비교한다.
- **키와 계정의 규칙.** 앱이 지정하는 키는 공백 없는 ASCII 1~128자이고 계정은 255자까지다.
  넣을 때 Agent, 시킨 사람, 준 사람, thread의 id도 본다. 맞지 않으면 `INVALID_ARGUMENT`다.
- [자원 승인](permissions.md#resource-grants)도 같은 행과 답변 트랜잭션을 사용한다. SDK가 만드는 키는 공백을 포함한 버전 접두어로 일반 앱 키와 구별한다. 원래 대화와 요청자 한 명, 응답 질문, 유한한 만료 시각이 필요하며 `NewGrant`로 발급할 수 없다.
- **`''`는 언제나 "누가 시키든"이다.** 검사 제약 `ck_grants_requester`가 `any_requester`와 `requested_by`를
  묶는다: `any_requester = 1`이면 `''`, 0이면 `''`가 아닌 사람이다. run의 `requested_by`에서 `''`는 "시킨
  사람이 없다"는 뜻이라, 시킨 사람이 없는 run에는 기억할 것을 내놓지 않고(호출 정책이 기억을 제안해도 질문에 싣지
  않는다), 그 run은 "누가 시키든"인 행에만 맞는다.
- **앱이 넣는 행도 누구와 어디를 밝힌다.** 시킨 사람 하나 또는 누가 시키든, thread 하나 또는 모든 thread다.
  어느 쪽도 빠뜨리거나 둘 다 줄 수 없다(`INVALID_ARGUMENT`).
- **기억한 승인의 수명**은 승인 선언 또는 `gate` 콜백이 정한다(`.remember(key).remember_expires_in(d)`, 기본은 없다). 앱이
  넣는 행은 수명을 준다(`NewGrant::expires_in(d)`). Store는 `expires_at = 지금 + expires_in`을 적는다.
- **호출 정책을 먼저 평가한다.** Tool과 앱의 호출 정책을 평가한 다음 이 테이블을 읽는다. 정책이 거절하면 기존 승인으로도 실행할 수 없다. "결과를 알 수
  없는데 다시 실행할까"에는 쓰지 않는다.
- **묻기 전에 하는 조회는 하나다.** 살아 있는 행을 찾고, 좁은 행(이 thread, 이 사람)이 넓은 행보다 먼저
  잡힌다.

```sql
SELECT id FROM st_grants
 WHERE agent_key = ? AND agent_instance = ? AND grant_key = ? AND account = ?
   AND account_owner = ? AND tool_target = ?
   AND requested_by IN (?, '') AND grant_scope IN (?, 0)
   AND live = 1 AND (expires_at IS NULL OR expires_at > UTC_TIMESTAMP(6))
 ORDER BY grant_scope DESC, requested_by DESC LIMIT 1;
```

- **같은 것에 살아 있는 행은 하나다.** `uq_grants_live`(`agent_key, agent_instance, grant_key, account, account_owner, tool_target, requested_by,
  grant_scope, live`)가 지킨다. `grant_scope`는 `scope_id`가 NULL이면 0인 가상 컬럼이라, "모든 thread"인
  행 둘도 unique 키에서 부딪친다(NULL끼리는 부딪치지 않는다). `live`는 거두지 않은 동안만 1인 가상
  컬럼이라, 거둔 행은 새 행을 막지 않는다.
- **다시 승인하면 그 행을 갱신한다**(`INSERT ... ON DUPLICATE KEY UPDATE`). 답과 한 트랜잭션이다.
- **거둔 행은 남는다.** `revoked_at`과 `revoked_by`가 누가 언제 거뒀는지를 말한다. 만료 시각
  (`expires_at`)이 지난 행은 맞지 않는다.
- **`question_id`** 는 그 기억한 승인을 만든 답의 질문이다. 앱이 설정 화면에서 넣었으면 NULL이고, 질문이
  thread의 내용과 함께 지워져도 NULL이 된다(`ON DELETE SET NULL`).
- **색인.** `ix_grants_granted_by`(`granted_by, revoked_at`)는 한 사람이 허용한 것, 곧 앱의 설정 화면이 쓴다.
  `ix_grants_scope`(`scope_id`)는 외래 키를 위한 것이다.

### 합쳐진 run

한 대화에서 같은 Agent와 요청자의 대기 run은 최대 하나다. 새 요청이 대기 run에 합쳐지는 경우와, 실행 중인 run이 다음 단계에서 대기 run의 입력을 읽는 경우를 구분한다.

- **기존 대기 run으로 접수.** 지정한 Skill을 추가하고 새 요청에 `starts_after`가 있으면 시작 조건을 갱신한다. 값이 없으면 기존 조건을 유지한다. 단, 중단된 단계를 이어 갈 run은 새 시작 조건을 무시한다. 앱이 새 `run_id`를 지정했다면 해당 키로 `merged` 행을 남겨 기존 대기 run을 가리킨다. 이 키로 재요청해도 새 작업이 생기지 않는다.
- **실행 중 다음 단계로 병합.** 같은 Agent와 요청자의 실행 중 run은 허용된 경우 대기 run을 `merged`로 바꾸고 `merged_into_run_id`에 자신의 ID를 기록한다. 시작 조건·요청자가 선택한 Skill·승인 등의 후속 실행 조건(`continues_run_id`)이 있는 run은 자신의 차례까지 대기한다. 병합한 run이 비운 대기열 자리는 이후 요청이 사용할 수 있다.
- **종료와 취소.** 병합한 행에는 `finished_at`을 기록한다. 그 run을 취소하면 `merged_into_run_id`를 끝까지 따라 실제 실행을 취소한다. 다른 run의 `starts_after`가 병합된 run을 가리키면 실제 실행으로 옮긴다. 대기 조건이 자기 자신을 가리키게 되는 경우에는 그 조건을 제거한다.

### 다른 run 뒤에 시작하는 run

앱이 순서를 정한 run은 기다릴 run을 `starts_after_run_id`에 적는다. 그 run이 줄 서 있거나 돌고 있거나, 상태가
무엇이든 열린 기다리는 질문(승인, 입력, Client Tool 호출, 다시 실행할지 묻는 질문)이 있으면 시작하지
않는다. 질문으로 끝난 run은 그 질문이 열려 있는 동안 끝난 것이 아니다. 다른 run이 그 일을 이어 가거나 그
run이 합쳐지면, 같은 트랜잭션에서 `starts_after_run_id`를 그 run으로 옮긴다. 그래서 시작할 수 있는지는 언제나
행 하나와 그 run의 열린 질문을 보면 안다.

멈춘 단계를 이어 가도록 고른 run은 아무것도 기다리지 않고, 줄에 있는 동안 내내 그렇다. 답의 트랜잭션이 그 run의
`starts_after_run_id`를 비우고, 그 run이 뒤에 받는 요청의 `starts_after`는 버린다. 규칙은 하나다:
**`continues_run_id`가 있는 run에는 `starts_after_run_id`가 없다.** 그 한 경우에는 뒤에 온 요청의 순서가 지켜지지
않는다. 멈춘 단계를 이어 가는 것이 먼저다. 줄 선 run은 thread, Agent, 시킨 사람마다 하나라서 그 요청을 따로 줄
세울 수도 없다. 그래서 두 run이 서로를 기다리는 일이 없다.

### 잠그는 순서와 다시 하기

실행 결과를 쓰는 트랜잭션은 실행 범위 행을 잠그고 시계를 읽은 다음 run 행에서 쓰기 권한을 확인한다. `flush_events`는 묶음에 들어 있는 범위 행을 공개 키 순서로 잠근다. 담당 기한만 다루는 `take_over`, `renew_leases`, `release_run`은 run 행만 잠근다. MySQL이 교착(1213)이나 잠금 대기 초과(1205)를 보고하면 트랜잭션을 다시 시도한다.

- **격리 수준.** 쓰는 트랜잭션은 `READ COMMITTED`에서 돈다. 실행 범위 행을 잠근 뒤에는 해당 범위의 다른 기록을 같은 잠금 아래 읽을 수 있다.
- **`conversation`** 은 한 순간에 읽는다: 자기의 `REPEATABLE READ` 일관된 스냅숏이고, 읽기만 하고 잠그지 않는다.
- **잠금 대기.** 모든 연결이 `innodb_lock_wait_timeout` = 2초다. 1213이나 1205 뒤의 다시 하기는 5번이나 6초 가운데 먼저
  도달하면 재시도를 멈추고 `STORE_FAILED`를 반환한다.
- 독립된 실행 범위의 쓰기는 각자 자기 범위 행을 잠근다. 서로 다른 행을 삽입하는 트랜잭션 사이에서도 인덱스 잠금으로 교착이 생길 수 있어 재시도 경로를 유지한다.

### 시각

실행 범위 행을 잠그는 트랜잭션은 잠금을 얻은 바로 뒤에 Store의 시각을 한 번 읽고, 그것을 문장마다 넘긴다. 그래서 한 메서드의 행들은
`now` 하나를 나눈다(run의 `started_at`과 그 담당의 시작 같은 것). 트랜잭션 밖의 문장(주기적인 찾기, `find_grant`,
`release_run`)만 식을 문장 안에 쓴다. 컬럼의 기본값도 `NOW()`도 쓰지 않는다. `NOW()`와 `CURRENT_TIMESTAMP`는 세션의
시간대를 따른다. "지났다"는 `시각 <= now`이고, "d보다 오래됐다"는 `시각 < now - d`다.

- **Store의 시계.** Store가 쓰거나 견주는 시각은 모두 Store의 시계다: 데이터베이스의 UTC 시각에 Store의
  `ClockOffset`을 더한 것이다. `created_at`도 예외가 아니다. 그래서 `MysqlStore`는 시각을 그 식으로 얻고
  (`UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND`. 트랜잭션 안에서는 위의 대로 한 번), 컬럼의 기본값에 기대지 않는다. 길이(담당 기한의 길이,
  만료까지의 시간)는 부르는 쪽이 주고, 그 끝의 시각은 Store가 계산한다.
- **`ClockOffset`.** 운영에서는 0이고 움직이지 않는다. 시험은 그것을 앞으로 움직여 담당 기한, 질문, 이벤트가
  지나게 한다. 같은 시간을 나눠야 하는 Store 핸들(시험의 두 프로세스)에는 같은 값을 넘긴다. 짧은 실제 시간과
  잠을 쓰는 방법은 고르지 않았다. 인계의 시험이 느려지고 흔들린다.

Memory와 MySQL은 기한을 계산할 때 기간에서 1마이크로초 미만의 부분을 버린다. 반면 조회와 정리의 기준 시각은 호출자가 지정한 시각보다 **엄격하게 이른지** 비교한다. 예를 들어 저장 시각이 기준과 같으면 남기고, 기준보다 1나노초라도 이르면 대상에 포함한다. MySQL은 이 비교를 유지하기 위해 `DATETIME(6)`에 바인딩할 상한을 마이크로초 단위로 올린다.

### 주기적으로 찾는 것

모든 pod가 2초(`sweep_interval`)마다 찾는다. 맡는 것은 `RunQueue`다.

- 시작할 수 있는 줄 선 run
- 담당 기한이 지난 run
- 때가 된 RunObserver 행(`next_attempt_at`이 지난 것)
- 만료 시각이 지난 `st_questions`의 열린 행 모두(위 표의 "만료"). Client Tool 호출은 시계가 가기 시작한
  뒤 `limits.client_tool_timeout`이 지나면 만료된다
- 지울 이벤트가 있는 thread(`oldest_event_at`이 24시간보다 오래된 것, `ix_scopes_oldest_event`)

지우기의 후보는 지울 것이 있는 thread뿐이다. 가장 오래된 이벤트가 모두 도는 run의 것인 thread는 후보가 아니다.

이어 가는 run을 만드는 찾기는 없다. 이어 가는 run은 답이나 만료의 트랜잭션이 고르거나 만들고, 읽히지 않은 답을 남기고 끝나는 run이 그 답을 읽을 run을 줄 세운다. 아무도 시작하지 않은 줄 선 이어 가는 run은 시작할 수 있는 run을 찾는 데서 찾는다. 멈추거나 실패하거나 결과를 쓰지 않고 끝난 이어 가는 run 대신
새로 만드는 것은 없다. 그 호출들은 그 Agent의 다음 run이 결과 없는 호출을 대신하는 결과로 읽는다.

맡는 것은 `worker.max_concurrent_runs`까지다. thread가 한가한지(도는 run이 없다, 지금 시작할 수 있는 줄 선 run이 없다,
끝난 run의 RunObserver를 모두 한 번씩 불러 보았다)는 Store가 한 번의 읽기로 답한다([stonetread-agui](output.md#끝나는-방법)). 남의 run은 자기 DB 호출이 담당 기한의 길이만큼 끊김 없이
성공한 뒤에만, 그리고 담당 기한이 여유 있게 지난 run만 인계받는다.

### 쓰기 주기

- 쓰기 주기마다의 쓰기는 커밋까지 포함한 왕복 한 번으로 보낸다. 그래서 DB가 pod를 기다리며 잠금을 쥐는 순간이 없다.
- 한 pod에서 쓰기 주기마다의 쓰기는 겹치지 않는다.
- 오류가 나면 트랜잭션 전체를 되돌리고 thread별로 다시 쓴다. thread나 run의 행이 없어진 run은
  버린다.
- 이 연결들은 잠금 대기를 짧게(2초) 둔다. 담당 기한은 다른 연결에서 뒤로 미룬다.
- 아직 쓰지 않은 이벤트를 담는 버퍼에는 한도가 있다(run마다 10,000개). DB가 느리면 run이 기다린다.
- 묶음의 이벤트는 여러 행을 한 번에 넣는다. script는 16 MiB까지이고 모두 한 트랜잭션이다.
- 묶음이 하나도 없는 `flush_events`는 왕복 없이 `Ok`다. 이벤트가 없는 묶음은 호출 전체가 `INVALID_ARGUMENT`로 실패하고
  아무것도 쓰지 않는다. 쓰는 쪽은 그런 묶음을 보내지 않는다.
- `flush_events`를 버려도 트랜잭션이 열린 채 남지 않는다. script는 연결을 가진 task에서 끝까지 돈다.
- 쓰기 주기의 쓰기가 실패하면 묶음마다 따로 다시 쓴다. 서로 기다리는 것은 run 하나의 쓰기들뿐이다. 쓰기를 다시
  하거나 느린 run은 비켜 두고 다른 run의 쓰기 주기는 계속되며, 그 run의 다시 하기는 그 옆에서 돈다.

### 키

- tool call의 키는 프레임워크가 만든다. ModelProvider가 준 id는 쓰지 않는다. 같은 id를 되풀이하는
  ModelProvider가 있다.
- run의 키는 thread 안에서만 하나다. 같은 키로 다시 요청하면 그 run에 붙는다.
- 질문의 키는 tool call의 키에서 온다. 승인, 호출 정책이 요청한 입력, Client Tool 호출은 그 호출의 키다. 다시
  실행할지 묻는 질문은 `<tool call 키>:retry`다. 도구가 기다리지 않고 남긴 n번째 질문은 `<tool call 키>:q<n>`이고,
  기다리지 않는 `ask_user`의 질문은 `<tool call 키>:q1`이다. 셋은 `QuestionId::for_call`, `QuestionId::retry_of`,
  `QuestionId::posted`로 만든다. 다시 실행되는 도구는 n을 1부터 다시 세며 같은 차례로 물어야 하고, 그러면 키가
  되풀이되어 질문이 두 번 생기지 않는다.

### 모델 호출과 압축

- 단계가 시작되면 본 모델 호출을 예약한다. 자동 압축이 필요하면 요약용 호출을 따로 예약하고 요약을 저장하는 트랜잭션에서 그 호출을 종료한다. 앱이 직접 구현한 압축은 모델 호출 행을 만들지 않는다.
- 모델이 보고한 사용량을 우선한다. 발송 후 보고값을 받지 못하면 사용량을 추정하고 `usage_estimated`를 표시한다. 발송 전에 취소된 호출은 사용량이 0이다.
- 저장소가 이벤트나 압축 결과를 거절해도 워커가 여전히 담당하고 있다면 거절된 내용을 다시 쓰지 않고 사용량을 기록한다. 압축 호출이 열려 있으면 먼저 정산하고, run을 실패로 종료할 때 예약한 본 호출을 정산한다. 담당권을 잃으면 다음 워커가 열린 호출을 추정값으로 마감한다.
- 단계의 모델 호출은 그 요청이 읽은 범위를 적는다(`input_through_seq`). run의 읽는 범위가 도중에
  올라가므로, 어느 호출이 어디까지 읽었는지는 여기서 안다.
- Responses에서 네임스페이스를 사용한 함수 호출이 있으면 `st_model_calls.detail.tool_history_v1`에 첫 내부 호출 ID, 실행 범위의 지문, 제공자별 출력 항목과 호출 순서를 기록한다. assistant 메시지와 도구 호출을 저장하는 단계에서 함께 커밋한다.
- 이력에는 검색 결과, 함수 인자와 암호화된 추론 항목이 포함될 수 있다. 대화와 같은 접근 제어를 적용하고 공개 로그나 AG-UI 메시지에 복사하지 않는다. 모델 호출 기록을 정리하면 해당 검색 이력은 복원되지 않는다. [모델 이력 복원](runtime.md#모델-제공자)
- 압축은 thread와 Agent마다 저장한다. 압축 요약은 그 Agent가 읽는 thread에서 만든 것이라 그 Agent의
  것이다.

### RunObserver {#observer}

run 종료를 커밋할 때 등록된 RunObserver마다 전달할 행을 만든다. 워커가 처음부터 실행하지 않은 대기 취소나 병합된 run에는 별도의 전달 행을 만들지 않는다.

1. 종료를 기록한 워커가 먼저 전달을 시도한다. 다른 워커는 해당 RunObserver 이름을 등록하고 `next_attempt_at`에 도달한 행만 받을 수 있다.
2. 워커가 행을 받으면 `next_attempt_at`을 30초 뒤로 옮긴다. 이 기한은 연장하지 않는다. 호출을 완료하면 행을 삭제하지만, 워커가 중단되거나 호출이 기한을 넘기면 다른 워커가 같은 run을 전달할 수 있다. 앱의 갱신은 재전달을 감안해야 한다.
3. 실패 시 1초, 2초, 4초로 재시도 간격을 늘리고 최대 간격을 5분으로 제한한다. run 종료 시각을 기준으로 `worker.observer_retry_for`(기본 24시간)를 지난 뒤에도 실패하면 `abandoned_at`을 기록하고 마지막 오류를 `ERROR` 수준으로 남긴다.

대기열의 다음 run은 RunObserver의 완료를 기다리지 않으므로 여러 run의 전달 순서는 보장되지 않는다. [완료 알림을 받는 앱 예제](../examples/memory.md#끝난-run을-피드에-쓰기)

### 보관과 삭제

보관하면 새 run·메시지·답을 받을 때 `THREAD_ARCHIVED`를 반환한다. 이미 실행 중인 run은 완료할 수 있으며 결과도 기록된다. 서브에이전트를 기다리는 `delegate_task` 호출은 보관하는 쓰기에서 함께 닫고, 엔진이 그 자식을 멈춘다([Subagent](subagents.md)).
삭제는 실행 중인 run과 대기 run을 취소하고 열린 질문과 구독을 닫는다. 먼저 대화를 삭제 상태로 표시하고, 이어서 내용을 최대 1,000행씩 지운다. `Runtime::delete_thread`는 정리가 끝나면 반환한다. 정리 도중 프로세스가 중단된 경우 같은 ID로 다시 호출하면 남은 행을 정리한다.

삭제 표시와 실제 정리 사이에 남은 행이 있을 수 있다. 엔진과 SDK는 Task 목록·스냅숏, Run 상태·결과, 대화와 하위 실행의 메시지를 반환하기 전에 소유 대화의 삭제 표시를 확인한다. 삭제된 대화의 남은 기록을 조회하면 `THREAD_DELETED`를 반환한다. 정리가 끝나 해당 행 자체가 없으면 기존의 조회 실패 규칙을 따른다. 보관한 대화의 기록은 읽을 수 있다. 독립 실행은 저장된 연결로 소유 대화를 확인하므로 같은 문자열을 ID로 쓰는 다른 대화의 삭제에 영향을 받지 않는다.

대화 행과 실행 범위 행은 남아 삭제한 ID와 순번을 재사용하지 않는다. 해당 대화 안에서만 유효한 승인도 삭제한다. 모든 범위에 적용하는 승인(`scope_id IS NULL`)은 유지하고 삭제한 질문을 가리키던 `question_id`만 NULL로 바꾼다.

- 지우는 차례는 이벤트, 호출, RunObserver 행, 모델 호출, 압축, 질문, 메시지, run, 기억한 승인이다. 행마다 묶음에 센다.
- 그 thread의 행만 색인으로 작은 묶음씩 건드린다. 다른 thread의 행을 훑거나 잠그는 문장은 없다.
- 이벤트를 묶음으로 지울 때마다 `last_pruned_event_seq`와 `oldest_event_at`을 함께 갱신한다. 모두 지우면 가장 오래된 이벤트의 시각은 NULL이 되고 마지막 발급 순번은 유지된다.
- 도는 run을 지우면 실행 범위 행의 `running_run_id`를 비우고, `delete_thread`는 thread의 공유 상태를 비운다.
- 지우지 않은 thread에 `purge_thread`를 부르면 `INVALID_ARGUMENT`다. 없는 thread에는 "남은 것이 없다"(`false`)고 답한다.
- 서브에이전트의 범위(`parent_scope_id`가 이 범위인 것)를 먼저 닫고(지운 독립 작업으로 표시하고 run을 멈춘다) 같은 묶음 안에서 비운다. 빈 자식은 이음을 끊는다. 자식이 남은 동안은 `true`를 돌려주고 부모의 행을 지우지 않으므로, 도중에 죽어도 다음 호출이 자식부터 이어서 비운다. 부모가 지워진 뒤에는 자식이 접수되지 않는다.

### 독립 실행 기록의 보존

앱은 완료된 독립 작업을 보존할 기한을 정해 Rust의 `Runtime::purge_standalone(root, finished_before, max_rows)`에 전달할 수 있다. 같은 root의 모든 run이 기한 전에 종료됐고 열린 질문·완료되지 않은 호출·전달 대기 observer가 없을 때만 정리한다. 그 작업의 서브에이전트 범위도 같은 조건을 채워야 하고, 정리할 때는 `purge_thread`처럼 자식의 범위를 먼저 비운다. 한 번에 최소 1행을 요청한다. 결과가 `true`이면 같은 root로 다시 부른다. `false`는 아직 대상이 아니거나, 이미 정리가 끝났거나, 없는 작업이다. 작업 본문과 공유 상태가 사라져도 root는 계속 예약되므로 오래된 입력을 재전송해 새 외부 작업이 시작되지 않는다. 같은 공개 이름의 대화는 독립적인 범위를 유지한다.

### 만료된 승인과 종료된 모델 호출

운영 앱이 `Runtime::prune_history(inactive_grants_before, completed_model_calls_before, max_rows)`를 호출하면 선택한 종류별 보존 기한을 적용한다. 생략한 종류는 그대로 두고 한 번에 삭제한 행 수를 돌려준다. 두 종류를 함께 정리하면 먼저 승인 기록을 지우고, 남은 행 수만큼 전체 실행 범위에서 종료 시각이 오래된 모델 호출을 지운다. 종료 시각이 같으면 호출 ID가 작은 순서로 지운다. 살아 있는 승인, 질문이나 도구 실행 감사 기록에 연결된 승인, 진행 중인 실행·열린 질문·미처리 도구·미전달 observer가 있는 범위의 모델 기록은 정리 대상에서 제외한다. 활성 팀의 Run도 보호한다. 마지막 Run이 끝났어도 이벤트를 기다리는 Task가 재개되면 압축을 포함한 모델 호출 수를 복원해야 한다. run·사용량 합계·이벤트 순번은 계속 보존한다. 삭제된 scope의 tombstone은 ID와 순번을 영구 예약하는 계약이므로 이 API는 tombstone을 삭제하지 않는다.

### 이벤트 지우기

이벤트는 쓰인 지 24시간 뒤에 지운다. 도는 run의 이벤트는 지우지 않는다. 대화 내역은
메시지에 남는다.

- **thread로 찾는다.** 지우는 일은 `st_execution_scopes.oldest_event_at`(남은 가장 오래된 이벤트의 시각)으로 지울
  thread를 찾는다(`ix_scopes_oldest_event`). run을 거치지 않으므로 감싸는 run의 이벤트도 다른 이벤트와 같이
  지워지고, `st_events`의 색인은 기본 키 하나로 남는다.
- 지우는 쪽은 실행 범위 행을 먼저 잡고, `last_pruned_event_seq + 1`부터 24시간이 지난 이벤트를 지운다. 남은 가장
  오래된 이벤트가 도는 run의 것인 thread는 후보가 아니다. 없는 thread를 지우면 아무것도 지우지 않는다.
- 도는 run(`running_run_id`)의 이벤트는 지우지 않는다. 늦게 붙은 화면이 그 run에 붙는 길이고, 인계받은 pod가
  공유 상태를 되살리는 재료다.
- 작은 묶음으로 나눠 지운다: 한 번에 1,000행, thread 하나에 열 번, 점검 한 번에 thread 스무 개까지다.
- 어디까지 지웠는지는 `st_execution_scopes.last_pruned_event_seq`에 적는다(그 순번까지 포함). 지운 뒤에 `oldest_event_at`을
  남은 가장 오래된 이벤트의 시각으로 옮기고, 남은 것이 없으면 NULL로 둔다. NULL이면 다음에 쓰는 이벤트가 그것을
  적는다. 다음 이벤트가 그 순번 이하인 구독자, 그리고 위치가 `RUN_STARTED`가 지워진 run 안에 있는 구독자는 대화
  스냅숏으로 다시 맞춘다(`join`).

## Skill과 Toolset이 저장하는 것 {#스킬과-toolset이-저장하는-것}

로컬 도구 그룹, Skill, 외부 Toolset 정의는 AgentSnapshot에 보관한다. [Skill과 Toolset](skills-and-toolsets.md)

- 로컬 그룹은 `runs_on = server`로 실행한다. `agent_snapshot.tool_members`는 공개명별로 그룹 이름·설명, 멤버명과 지연 로딩 후보 여부를 담는다. `tool_targets`는 대상을 지정한 로컬 도구의 공개명과 대상 키를 연결한다. 두 맵은 비어 있으면 생략하며, 필드가 없는 이전 JSON은 빈 맵으로 읽는다. 새 DDL은 필요 없다. [저장소 구현 시 주의점](../components/store.mdx)
- Skill을 읽은 것은 보통의 도구 호출과 도구 결과로 `st_tool_calls`와 `st_messages`에 남는다. 결과에 읽은 판의
  지문이 있다. "켜져 있다"는 상태는 저장하지 않는다.
- run의 `agent_snapshot`에 Skill의 이름, 설명, 지문과 Toolset의 이름, 그 도구들의 이름과 schema, 서버와 맺은
  MCP 판이 든다. 미리 싣는 Skill만 본문이 들어 있다. Toolset의 자격 증명은 호출할 때 앱에서 다시 받는다.
- Toolset 도구의 호출은 `st_tool_calls.runs_on`이 `toolset`이다. 응답을 받지 못한 호출은 다른 도구와 같이
  `unknown`이 된다.

## 조회와 저장의 규칙

- **대리 키와 `(scope_id, seq)`.** thread와 run은 `BIGINT` 키와 밖에서 쓰는 문자열 키를 함께 갖는다.
  문자열 키는 공백 없는 인쇄할 수 있는 ASCII(1~128자)이고 바이트로 비교한다. 공백을 받지 않는 것은 `ascii_bin`의
  비교가 끝의 공백을 무시해 `t-1`과 `t-1 `이 unique 키에서 부딪치기 때문이다. 메시지와 이벤트는 `(scope_id, seq)`가 기본
  키라서 한 thread의 행이 디스크에 모여 있고 범위 조회 한 번으로 순서대로 읽힌다.
- **순번은 트랜잭션 안에서 DB가 준다.** 실행 범위 행의 카운터를 올리고, 그 행의 잠금을 커밋까지
  쥔다. 그래서 순번 순서와 커밋 순서가 같고, 읽는 쪽이 구멍을 보지 않는다.
- **동시 실행 제한과 담당을 DB가 지킨다.** 어느 pod가 시작하든 한 thread에서 run 둘이 함께 돌지
  못한다. 담당을 잃은 pod의 쓰기는 쓰기 확인에서 걸려 아무것도 바꾸지 못한다.
- **질문은 한 번만 답한다.** `WHERE status = 'pending'`으로 갱신해서, 먼저 온 답만 행을 바꾼다.
- **권한은 행과 코드로 정한다.** 판단에 쓰는 것은 행(질문, 기억한 승인, tool call)이거나 코드(`gate` 콜백,
  `may_answer`)다. 메모리에 든 정책이 없어서, run이 pod를 옮겨 다녀도 판단이 같다. 감사 테이블은 따로 두지
  않고 tool call에 `allowed_by`, `grant_id`, `account`를 둔다.
- **읽기는 정렬하지 않는다.** 큰 컬럼을 돌려주는 읽기는 모두 색인의 차례로 읽는다. run과 질문은
  `ix_runs_scope`(`scope_id, id`)와 `ix_questions_scope`(`scope_id, id`)로, 메시지와 이벤트와 tool call은 기본
  키(`FORCE INDEX (PRIMARY)`)로 읽는다. 4 MiB짜리 행을 정렬하다가 정렬 메모리가 모자랐다(1038).
- **`st_events`에는 기본 키 말고 아무것도 없다.** 가장 자주 쓰는 테이블이라 보조 색인도, `st_runs`를
  가리키는 외래 키(색인이 필요하다)도 두지 않는다. run의 이벤트는 그 thread에서
  `first_event_seq`부터 `last_event_seq`까지의 범위로 읽는다.
- **앱의 테이블과 한 데이터베이스에 둘 수 있다.** 접두사 `st_`를 쓰고, 마이그레이션 기록도 자체
  테이블에 둔다.

메시지 검색, Artifact, 대화에 접속한 사용자 기록은 앱이 관리한다.

### 요청자별 실행 상태와 토큰 사용량

앱은 대화 접근 권한을 확인한 뒤 인증한 요청자를 `Runtime::thread_usage(&thread, &by)`에 넘긴다.
같은 요청자의 대화 run, `delegate_task`로 실행한 자식, 비동기 팀의 각 turn을 한 시점에서 읽는다.
요청자가 없는 run과 다른 사람의 실행은 제외한다. 지시문, 메시지, 결과, 오류 본문은 조회에 포함하지 않는다.
자식이나 팀 작업이 남아 있으면 `active`가 참일 수 있다. 기존 구독의 종료 조건은 그대로다.

- `usage`는 보존 중인 각 실행 범위의 `st_runs.token_usage`를 한 번씩 합산한다. 종료 전이거나 시작하지 않은 run의 미확정 값은 `None`이다.
- `task.usage(&by)`는 해당 비동기 작업의 직접 사용량과 하위 작업을 포함한 `subtree_usage`를 구분한다. 같은 인스턴스를 재사용한 후속 작업도 작업 ID가 다르면 별도로 센다.
- 캐시 토큰은 입력에, 추론 토큰은 출력에 이미 포함된다. 대화 총량에 작업별 집계나 하위 합계를 다시 더하지 않는다.

## 스키마 검증

프로젝트 루트에서 `scripts/schema-checks.sh`를 실행하면 임시 MySQL 데이터베이스에 초기 스키마를 적용하고 SQL 검사를 실행한다. 검사는 범위와 키의 제약, 종료와 인계, 승인과 실행의 상태, 메시지와 이벤트 순번을 확인한다. [스키마 검사](../../crates/stonetread-store/tests/schema_checks.sql)

### 기존 MySQL 데이터베이스 업그레이드

기존 워커를 드레인하고 쓰기를 중지한 뒤 데이터베이스 백업과 복원 가능한 복제본을 준비한다. 복제본에서 `MysqlStore::migrate()`를 실행해 저장된 이벤트 순번, 실행 상태, 미결 질문과 라이브 승인, 현재 스키마 버전을 검증한다. 실행 범위로 변경하는 동안 구버전 워커의 쓰기는 허용되지 않는다. 검증 후 운영 DB에도 같은 버전을 적용하고 새 워커를 시작한다. 구버전으로 돌아가야 하면 배포 전에 확보한 백업과 호환되는 바이너리를 함께 사용한다.

마이그레이션 2는 기존 thread의 숫자 ID와 로그를 유지하고 named thread와 execution scope의 관계를 추가한다. 과거 개발 빌드가 다른 `0001`을 적용한 경우 알려진 체크섬, 실제 스키마와 scope 매핑이 맞는 DB만 채택한다. 중단된 2·4·5·6번은 확인된 같은 버전으로 재진입한다. 다른 dirty 버전이나 미확인 체크섬은 관리자에게 원래 이력과 백업을 확인할 오류를 반환한다. 기존 기록의 체크섬을 수동 변경하면 안 된다.

4번은 과거 agent의 입력 범위를 입증하기 어려운 완료 요약이나 압축을 후속 조회에서 제외한다. 기존 메시지와 원 요약은 DB에 남는다. 제외된 완료 요약을 복사한 숨은 `RecentRuns` 메시지는 모델 입력에서 빠지고, 같은 경계에서 안전하게 다시 압축하면 새 요약이 사용된다. 이미 전송된 모델 요청·앱 외부로 내보낸 요약은 별도 보존 기록이다.

### 명시적 중단 통지

`RunObserver::observe_stops`로 참여한 관찰자는 대기열에서 취소되거나 중단된 실행의 차단 질문을 닫을 때 추가로 `Outcome::Cancelled`를 받는다. 자식 작업을 기다리며 자기 차례를 `succeeded`로 마친 부모도 차단 질문이 중단으로 닫히면 이 통지를 받는다. 실행 중 중단은 기존 종료 통지로 전달한다. 실행을 시작하지 않은 경우에도 요청자와 실행 범위를 유지하며 취소 통지에는 메시지를 담지 않는다.

저장소는 기존 실행과 질문을 변경하는 트랜잭션에서 `stonetread.stop.`을 붙인 별도 outbox 행을 생성한다. 이름은 접두사까지 64바이트 이내여야 한다. 기존 질문 대기 통지의 완료 처리가 취소 행을 지우지 않는다. 먼저 발생한 질문 대기 통지가 더 늦게 도착할 수 있다. 앱은 실행과 결과를 기준으로 중복 처리하고 되돌아온 대기 통지에 앞서 현재 상태를 확인한다. 재시도 기간은 취소 행을 만든 시점부터 계산한다.

직접 만든 저장소는 참여하려면 `cancel_observed`와 `due_observer_times`를 구현하고 `supports_stop_observers`로 지원을 선언해야 한다. 중단을 받는 모든 워커에 같은 이름과 설정을 사용한다. 설정을 끄기 전에 미전달 행을 처리하거나 관찰자 이름을 교체하고 기존 이름을 `retire_observer`로 종료한다. 일반 관찰자의 기존 동작은 유지된다. [실행 예제](../../examples/handbook/src/bin/app-finished-feed.rs)에서 큐에 있던 요청을 중단하고 추가 모델 호출 없이 통지받는다.
