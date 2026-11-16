# 저장부

MySQL 스키마의 테이블 10개, 컬럼과 JSON을 나누는 규칙, 저장소가 지키는 트랜잭션과 규칙, 초안마다 바뀐 것, 그리고 스키마를 실제 MySQL에서 확인한 것.

스키마는 `crates/stonetread-store/migrations/0001_init.sql`에 주석과 함께 있다. 지금은 6차 초안이다.
2026-11-15에 합의된 결정(E~M)을 반영했다: [이름 검토](naming.md)의 이름,
[기다리지 않는 질문과 단계마다 읽는 입력](mid-run-input.md), 다른 run 뒤에 시작하는 run. 같은 날 합의된
[권한](permissions.md)(결정 Q1~Q8)도 반영했다: tool call이 어떻게 허용됐고 어느 계정으로 했는지, 그리고
기억한 승인(`st_grants`). 구현 전 마지막 [설계 검토](review.md)의 고침도 반영했다: thread 행이 도는 run과
가장 오래된 이벤트의 시각을 말하고, tool call이 한 번의 다시 실행을 세고, 질문이 tool call을 실행시키는지와
"다시 실행할까"라는 종류를 갖고, 기억한 승인이 "누가 시키든"을 따로 된 컬럼으로 말한다. 이 문서는 그 파일을
따른다.

| 테이블 | 담는 것 | 키 |
| --- | --- | --- |
| `st_threads` | 대화, 메시지와 이벤트의 마지막 순번, 지운 이벤트의 위치와 남은 가장 오래된 이벤트의 시각, 지금 도는 run, 끝난 run이 남긴 공유 상태, 보관과 삭제 표시 | `thread_key` |
| `st_runs` | run의 상태, 요청, 시작할 때의 agent 스냅숏, 읽는 범위, run 요약, 이벤트 범위, 담당과 쓰기 번호, 사용량, 이어 가는 run과 합쳐진 run과 기다리는 run의 관계 | `(thread_id, run_key)` |
| `st_messages` | 대화 내역. 메시지 하나가 한 행이고, 숨은 메시지와 쓰다 만 메시지도 여기 있다 | `(thread_id, seq)` |
| `st_tool_calls` | tool call의 인자, 실행하는 곳(서버, 클라이언트, toolset), 상태, 어떻게 허용됐는지, 어느 계정으로 하는지, 결과를 몰라 다시 실행했는지 | `(thread_id, message_seq, ordinal)` |
| `st_questions` | 밖에 청한 것: 사람의 승인, 사람의 답, 클라이언트 도구의 결과, 결과를 모르는 호출을 다시 실행할지. 기다리는 것과 기다리지 않는 것이 함께 있다 | `(thread_id, question_key)` |
| `st_grants` | 기억한 승인. 사람이 "이 thread에서 계속"이나 "항상"으로 답한 것. 거둔 것도 남는다 | `id` |
| `st_events` | 내보낸 AG-UI 이벤트. 한 행이 이벤트 하나 | `(thread_id, seq)` |
| `st_compactions` | agent 하나가 읽는 thread의 앞부분을 대신하는 압축 요약과 그 범위 | `(thread_id, agent_key, through_seq)` |
| `st_model_calls` | 모델 요청마다의 사용량, 그리고 그 요청이 읽은 범위 | `id` |
| `st_observer_outbox` | 끝났지만 앱의 observer에 아직 알리지 않은 run. run과 observer마다 한 행 | `(run_id, observer)` |

## 이름의 규칙

- **id와 key.** API의 `X_id`는 SQL의 `X_key`이고 wire의 `XId`다. SQL의 `X_id`는 DB 안에서만 쓰는
  `BIGINT` 번호다. 손으로 `WHERE thread_id = 't-1'`이라고 쓰면 MySQL은 경고만 내고 돈다.
- **저장소는 공개 id로 부른다.** 저장소의 메서드는 thread를 `ThreadId`로, run을 thread와 run id의 짝으로(run id는
  thread 안에서만 하나다), tool call과 질문을 thread와 그 id로 가리킨다. `BIGINT` 번호는 저장소 밖으로 나가지
  않는다. thread 행은 지우지 않으므로 `MysqlStore`는 thread의 번호를 기억해 둘 수 있다.
- **순번.** 행 자신의 순번은 `seq`다. `st_messages.seq`는 메시지 순번이고 `st_events.seq`는 이벤트
  순번이다. 다른 행을 가리키거나 범위를 말하는 `*_seq`는 메시지 순번이고, 이벤트 순번이면 이름에
  `event`가 붙는다. `last_`로 시작하는 이름은 그 순번까지 포함한다. API도 같다. `Frame.seq`와
  `Subscribe::after(seq)`의 순번은 이벤트 순번이다.
- **열린 것.** 문서의 "열린 질문"은 상태가 `pending`인 행이다.
- **문자 집합과 정렬.** 테이블과 글 컬럼은 모두 자기 문자 집합과 정렬을 말한다(`utf8mb4`, `utf8mb4_0900_bin`).
  데이터베이스의 기본값을 받는 것이 없어서 `latin1` 데이터베이스에서도 마이그레이션이 된다. `account` 컬럼은
  `utf8mb4_0900_bin`이라 NO PAD다: `"acme "`와 `"acme"`는 다른 계정이고, 바이트로 견준다는 것은 끝의 공백도 견준다는
  뜻이다. 키와 id 컬럼은 `ascii_bin`(끝의 공백을 무시한다)이다. 저장소가 공백이 든 id를 어떤 문장보다 먼저
  `INVALID_ID`로 받지 않으므로 그 차이가 무엇을 정하는 일은 없다.

## 컬럼과 JSON

규칙은 하나다. **바뀌는 상태와, 제약이나 색인이 필요한 것은 컬럼이다. 한 번 쓰고 통째로 다시 읽는
내용은 JSON이다.** 커지는 문서를 담는 행은 없다.

| 테이블 | 컬럼 | JSON |
| --- | --- | --- |
| `st_threads` | `last_message_seq`, `last_event_seq`, `last_pruned_event_seq`, `oldest_event_at`, `running_run_id`, `archived_at`, `deleted_at` | `state`, `metadata` |
| `st_runs` | `run_key`, `agent_key`, `continues_run_id`, `starts_after_run_id`, `status`, `merged_into_run_id`, `requested_by`, `model`, `input_through_seq`, `first_event_seq`, `last_event_seq`, `error_code`, `lease_owner`, `attempt`, `failed_attempts`(`max_attempts`에 드는 실패한 시도), `lease_handed_over`(종료할 때 담당을 넘긴 run이라 다음 인계를 실패로 세지 않는다), `lease_until`, `write_seq`, `cancel_requested_at`, 시각들 | `request`(시킨 사람의 표시 이름 `requested_by_name`도 든다. id는 컬럼 `requested_by`), `agent_snapshot`, `summary`, `token_usage`, `metadata` |
| `st_messages` | `seq`, `message_key`, `run_id`, `role`, `author`, `in_context`, `visible`, `for_agent_key` | `body`: 말한 사람의 이름, 글(첫 구현에서 내용은 글뿐이다), 그 메시지가 만든 tool call의 id, tool 메시지가 답하는 호출, activity의 종류와 내용, metadata(답이면 어느 질문의 답인지), 쓰다 만 것인지 |
| `st_tool_calls` | `tool_call_key`, `run_id`, `name`, `runs_on`, `account`, `status`, `retries`, `allowed_by`, `grant_id`, `result_seq`, 시각들 | 없다. `arguments`는 모델이 낸 그대로의 글이다. 대개 JSON이지만 모델이 틀릴 수 있고, 모델에게 바뀌지 않은 채 돌아가야 한다 |
| `st_questions` | `question_key`, `run_id`, `agent_key`, `kind`, `blocking`, `gates_call`, `tool_call_key`, `status`, `answered_by`, `answered_at`, `answer_message_seq`, `read_by_run_id`, `expires_at` | `body`(화면에 보내는 것. 승인이면 계정의 주인과, 기억하게 내놓은 것(키, 누가 시키든인지)도 든다), `answer` |
| `st_grants` | 모두 컬럼이다: `agent_key`, `grant_key`, `account`, `requested_by`, `any_requester`, `thread_id`, `granted_by`, `question_id`, `expires_at`, `revoked_at`, `revoked_by`, 그리고 가상 컬럼 `thread_scope`와 `live` | 없다 |
| `st_events` | `seq`, `run_id`, `event_type` | `payload`: 보내는 이벤트 그대로 |
| `st_compactions` | `agent_key`, `through_seq`, `run_id` | `detail`. 압축 요약의 글(`summary`)은 글 컬럼이다 |
| `st_model_calls` | `attempt`, `step`, `purpose`, `input_through_seq`, `provider`, `model`, `input_tokens`, `output_tokens`, `usage_estimated` | `token_usage`(제공자가 알려 준 전부), `detail` |
| `st_observer_outbox` | 모두 컬럼이다: `observer`, `next_attempt_at`, `attempt`, `last_error`, `abandoned_at` | 없다 |

메시지의 행은 다시 쓰지 않는다. 예외는 run이 끝날 때 activity의 내용을 고치는 것 하나다. 이어 가는 run이나 답을
읽는 run은 물은 run의 요청을 물려받으므로 시킨 사람의 표시 이름도 물려받는다.

### 값의 한계

한계는 한 벌이다(core의 `stonetread_core::limits`). 두 저장소와 만드는 쪽(builder)이 같은 것을 본다. 넘으면
`INVALID_ARGUMENT`이고 id면 `INVALID_ID`다. `STORE_FAILED`가 아니다. ASCII 컬럼은 바이트를, `utf8mb4` 컬럼은 글자를
센다.

| 값 | 한계 |
| --- | --- |
| id(`*_key`) | 공백 없는 인쇄할 수 있는 ASCII 1~128바이트 |
| 기억의 키 | id와 같다 |
| observer의 이름 | 공백 없는 인쇄할 수 있는 ASCII 1~64바이트 |
| 모델 제공자의 이름 | 64자 |
| 모델의 이름 | 128자 |
| 모델에 내놓는 도구의 이름(`toolset__tool` 포함) | 1~64자의 `A-Z`, `a-z`, `0-9`, `_`, `-`, 첫 글자는 영문자나 `_` |
| 저장하는 호출의 이름(모델이 쓴 그대로) | 128자 |
| toolset의 이름 | 61자, 같은 글자, `__` 없이, `_`로 끝나지 않게 |
| toolset 도구의 입력 schema와 설명 | object schema, 32단계, JSON으로 64 KiB. 설명은 16 KiB. 엔진이 목록을 읽을 때 본다 |
| 이벤트의 종류 | 인쇄할 수 있는 ASCII 1~48바이트 |
| 계정의 이름표 | 255자 |
| 담당하는 쪽(`worker_name`) | 128자 |
| 오류의 글 | 65,535바이트. 실행부는 더 긴 것을 잘라 맞춘다 |
| 글 payload(메시지의 내용, 인자, 결과, 요약) | 16 MiB − 1바이트 |
| JSON payload(이벤트, 상태, activity, 스냅숏, 질문, 요청) | 직렬화해 16 MiB − 1바이트, 100단계까지 |
| 저장소의 시계에 더하는 시간 | 1,000년 |

- 데이터가 결코 맞지 않는다는 MySQL의 오류(1406, 1366, 1264, 3140, 3157 같은 것)는 `INVALID_ARGUMENT`다.
- 쓰기 주기의 script는 16 MiB씩 나눈다. 보통의 쓰기 주기는 왕복 한 번이고, 그보다 큰 것만 여러 번이다.

## 트랜잭션과 규칙

저장소의 구현(MySQL과 메모리)이 지켜야 하는 계약이다.

### 쓰기 확인

**run을 위해 쓰는 트랜잭션은 모두 run 행을 고치는 것으로 시작한다.** run의 쓰기 번호(`write_seq`)를
1 올리는데, `attempt`와 `write_seq`가 그 pod가 기대한 값이고 run이 아직 돌고 있을 때만이다. 이 문장 하나가
확인이면서 잠금이다. `write_seq`는 통계가 아니다. 쓰는 쪽이 맞춰야 하는 번호이고 `attempt`와 짝이다.

- **쓰는 곳은 하나이고 차례대로 쓴다.** 한 pod에서 run을 위한 쓰기는 모두 `RunWriter` 하나를 차례로
  지난다: 쓰기 주기, 도구의 결과, 도구가 남기는 질문. 그래서 같은 `write_seq`를 기대하는 쓰기 둘이 함께
  가지 않는다.
- **고쳐진 행이 없으면 run 행을 한 번 읽어 가른다.** 가르는 것은 저장소가 같은 메서드 안에서 하고, 결과는 셋
  가운데 하나다. 이미 쓴 묶음(`AlreadyApplied`): run이 돌고 있고 `attempt`가 맞고 `write_seq`가 이 묶음이 올렸을
  값이다. 답만 잃은 것이라 계속한다. 잃었다(`Lost`): `attempt`나 상태가 바뀌었거나, thread가 지워져 run 행이 없다.
  멈춘다. 그 밖(`OutOfStep`): 멈춘다. 무엇을 할지는 `RunWriter`가 정한다. 그래서 두 저장소가 같은 계약을 갖는다.
  끝내는 쓰기는 예외가 하나 있다: run이 더는 돌지 않지만 `attempt`가 맞고 `write_seq`가 하나 올라 있으면 그 끝내기는
  이미 쓰였고 답만 잃은 것이다(`AlreadyApplied`). 확인을 거친 메서드마다, `AlreadyApplied` 뒤에 부르는 쪽이 무엇을
  다시 읽는지가 정해져 있다. 끝내기 뒤에는 run 행을 다시 읽는다.
- **다시 하기.** 확인을 거친 쓰기가 `STORE_FAILED`로 실패하면 부르는 쪽이 같은 쓰기 번호로 세 번까지 다시 한다.
  run 밖에서 오는 쓰기(요청, 답, 중지)는 저절로 다시 하지 않는다. 다시 한 답이 먼저 받아진 답을
  `QUESTION_NOT_PENDING`으로 알릴 수 있기 때문이다.
- **run 밖의 소식을 쓰는 쪽은 이 확인을 하지 않는다.** 그 run을 맡지 않은 쓰기는 run 행도 `write_seq`도
  건드리지 않는다(아래 표의 "run 밖의 소식").

### 한 트랜잭션에 드는 것

| 일 | 한 트랜잭션에 드는 것 |
| --- | --- |
| 요청 | 새 메시지와 run 행(줄 선 상태). 출력부는 요청의 사람 메시지를 모두 넘기고, 저장소는 그 thread에 이미 있는 id의 메시지를 다시 저장하지 않는다. 그래서 클라이언트가 목록 전체를 다시 보내도 새것만 저장된다. 메시지의 이벤트는 "run 밖의 소식"의 규칙으로 쓴다. 같은 thread, agent, 시킨 사람의 줄 선 run이 이미 있으면 새 run을 만들지 않고 그 run이 요청을 받는다([합쳐진 run](#합쳐진-run)). 그다음 시작을 시도한다 |
| 시작 | 줄 선 상태에서 도는 상태로(`lease_owner`, `attempt` + 1, 담당 기한, `failed_attempts`와 `lease_handed_over`는 0), `RUN_STARTED` 이벤트, `first_event_seq`, thread 행의 `running_run_id`. 누가 이기는지는 unique 인덱스가 정한다. run을 인계받은 pod는 그 run에 `RUN_STARTED`가 없을 때만 쓴다 |
| 인계와 내려놓기 | 인계는 `attempt`를 1 올리고, 담당을 넘긴 표시(`lease_handed_over`)가 없으면 `failed_attempts`도 1 올린다. 표시가 있으면 지운다. `release_run`은 넘기기(종료할 때)면 표시를 적고, 실패 뒤(본문이 panic했다)면 지운다. 그래서 실패만 `max_attempts`에 든다 |
| 시작 뒤의 준비 | 시작한 run이 agent를 조립한 뒤 쓰는 확인을 거친 쓰기다. agent 스냅숏과 모델, 숨은 메시지(보이지 않고 그 agent만 읽는다), 첫 읽는 범위(thread의 마지막 메시지 순번)를 쓴다. 그 agent에게 답은 왔는데 아무 run도 읽지 않은 기다리지 않는 질문 가운데, 물은 run을 시킨 사람이 이 run의 것과 같은 것에 이 run이 읽었다고 적는다. run은 시작할 때의 thread를 읽으므로 그 답도 이때 읽는다. agent는 run이 돌기 시작한 뒤에 조립하므로 "시작"의 트랜잭션에 이것을 넣을 수 없다 |
| 단계의 시작 | 단계마다 쓴다. 그 단계의 모델 호출 행(`st_model_calls`)을 쓰고, 읽는 범위는 자기에게 온 새 입력이 있을 때만 올린다. 입력이 있으면 읽는 범위(`input_through_seq`)를 thread의 마지막 메시지 순번으로 올리고, 읽은 답에 자기를 적고(`read_by_run_id`), 같은 agent와 같은 사람의 줄 선 run을 `merged`로 바꾸고, 그 run을 기다리던 run은 이 run을 기다리게 옮긴다. 그 줄 선 run에 `starts_after`나 고른 스킬이 있거나, 그 run이 멈춘 단계를 이어 가는 run(`continues_run_id`)이면 합치지 않는다. 모델 호출 행에 적는 읽는 범위는 이 쓰기가 끝난 뒤의 것이다 |
| 단계 | assistant 메시지, 그 tool call들, 그 이벤트들. tool call을 실행 중으로 표시하는 것은 도구가 시작하기 전의 따로 된 트랜잭션이다. `allowed_by = grant`로 표시할 때는 같은 문장에서 그 기억한 승인이 아직 살아 있는지 본다. 결과를 모르던 호출을 다시 실행할 때는 같은 문장에서 `retries`를 0에서 1로 올린다. 도구의 결과, 그 상태, 그 이벤트들이 한 트랜잭션이다. `ask_user(wait=false)`는 질문 행, "물었다"는 도구 결과, 질문 카드가 한 트랜잭션이다. 도구 안의 `cx.post_question`은 물을 때 질문 행과 카드가 한 트랜잭션이고, 도구의 결과는 도구가 돌아올 때 쓴다 |
| 쓰기 주기 | 지난 쓰기 주기 뒤에 생긴 이벤트들 |
| 끝 | 남은 이벤트, `RUN_FINISHED`, `last_event_seq`, 상태, run 요약, 새 질문, thread의 공유 상태, activity의 내용, observer의 행, thread 행의 `running_run_id`를 비우기. 그 agent에게 답은 왔는데 읽은 run이 없는 질문이 있으면 그 답을 읽을 run을 줄 세운다(아래 "답"의 규칙). run이 `succeeded`일 때만이다. `failed`, `cancelled`, `interrupted`로 끝나면 아무것도 줄 세우지 않는다(`interrupted` 뒤에는 이어 가는 run이, 다른 둘 뒤에는 그 agent의 다음 run이 읽는다) |
| 답 | `receive` 하나의 기다리는 질문의 답, 클라이언트 도구의 결과, 사람의 메시지(기다리지 않는 질문의 답을 포함한다)를 한 트랜잭션에 쓴다. 전부 쓰거나 하나도 쓰지 않는다. `answer()`, `submit_tool_results`, `Runtime::append`도 이 트랜잭션이다. 물은 run의 행을 잠그고, 질문에 답을 적는다. 적는 답은 받은 그대로 다시 읽히는 모양이다(답의 종류와 값). AG-UI `resume`의 값을 읽는 것은 받을 때 한 번뿐이다. 답마다 이 순서로 본다: 질문이 열려 있는가, 답해도 되는 사람인가(`may_answer`), 기억하게 내놓았는가. 안 되는 사람이거나 내놓지 않은 기억이면 아무것도 쓰지 않는다. 답은 상태만 바꾼다: 승인이면 그 호출을 `approved`로, 거절이면 `rejected`로, 다시 실행할지 묻는 질문의 거절이면 `unknown`으로 되돌리고, gate가 물은 입력과 기다리는 `ask_user`의 답이면 `approved`로 바꾼다. 도구의 결과(거절, 만료, 다시 실행하지 않음, 기다리는 `ask_user`의 답)는 이어 가는 run이 쓴다. 예외는 클라이언트 도구의 결과로, 질문을 `answered`로, 호출을 `awaiting_client`에서 `succeeded`로 바꾸고 결과를 tool 메시지로 바로 쓴다. 그 tool 메시지의 id는 결과가 준 것(AG-UI 요청에서 온 tool 메시지의 id)이고, 없으면 저장소가 만든다. 그 thread에 이미 있는 id면 다시 쓰지 않는다. 결과로 읽는 것은 그 thread에서 지금 결과를 기다리는(`awaiting_client`) 클라이언트 도구 호출을 가리키는 tool 메시지뿐이고, 출력부가 요청을 읽을 때 가른다. 더는 기다리지 않는 호출의 결과는 `ignored_tool_results`에 적고 아무것도 저장하지 않는다. tool 메시지의 id가 그 thread의 다른 메시지의 것이면 `INVALID_ARGUMENT`이고 아무것도 저장하지 않는다. 클라이언트 도구의 질문에는 답으로 `Answer::reply(id, null)`을 적는다. 결과 자체는 tool 메시지와 호출의 행에 있고, 클 수 있어서 질문에 옮겨 적지 않는다. 사람이 `receive`로 보낸 결과는 답처럼 `may_answer`를 지난다. `submit_tool_results`로 온 것은 지나지 않는다. thread에 없는 호출을 가리키면 `TOOL_CALL_NOT_FOUND`이고 아무것도 쓰지 않는다. 기억하라는 답이면 기억한 승인(`st_grants`)도 쓴다. 그 행의 시킨 사람은 물은 run을 시킨 사람이고, 묻는 코드가 "누가 시키든"을 내놓았으면 `any_requester = 1`과 `''`이다. 기다리지 않는 질문이면 답한 사람의 메시지와 카드의 바뀐 상태도 함께 쓴다. 그 질문에는 `Answer::reply(id, 메시지의 글)`을 적고, 답한 사람은 메시지의 글쓴이이고 없으면 요청의 `by`다. 종류마다 받는 답이 있다: 승인과 다시 실행할지 묻는 질문은 `approve`나 `reject`, 입력을 묻는 질문(gate가 물은 입력, 기다리는 `ask_user`)은 `reply`나 `reject`다. 그 밖은 `INVALID_ARGUMENT`이고 아무것도 저장하지 않는다. 바뀐 카드와 답은 "run 밖의 소식"의 규칙으로 이벤트를 쓴다. 이 답으로 thread의 마지막 열린 interrupt가 닫히면, 결과를 기다리는 클라이언트 도구 호출의 `expires_at`을 그때 적는다. 답을 읽을 run은 이렇게 정한다. 기다리는 질문이면 이어 가는 run은 그 agent의 줄 선 run 가운데 시킨 사람이 물은 run의 것과 같은 run이고, 없으면 하나를 만든다(`continues_run_id`를 적는다). 이어 가는 run은 아무것도 기다리지 않는다: 그 run의 `starts_after_run_id`를 비운다. 물은 run을 기다리던 run은 이어 가는 run을 기다리게 옮긴다. 기다리지 않는 질문이면 시킨 사람이 물은 run의 것과 같은 run만 읽는다: 물은 run이 아직 돌고 있으면 그 run, 아니면 그 agent의 도는 run이 그 사람의 것이면 그 run, 아니면 그 사람의 줄 선 run, 그것도 없으면 물은 run을 이어 가는 새 run이다. 다른 사람이 시킨 run은 읽지 않는다([결정 I](decisions.md)) |
| run 밖의 소식 | 사람의 메시지는 `RunQueue`가 요청의 트랜잭션에서, 질문의 답과 만료와 중지로 닫힌 질문은 `Questions`가 쓴다(`RunWriter`는 쓰지 않는다). 쓸 이벤트는 잠금 아래에서 읽은 것(도는 run, 아직 열린 interrupt)에 달려 있고, 저장소는 AG-UI를 모른다. 그래서 저장소는 그 트랜잭션 안에서 읽은 것을 부르는 쪽이 준 순수한 함수에 넘겨 이벤트를 받는다. 그 함수는 아무것도 기다리지 않고, 메서드가 보이는 것을 저장했을 때만 불린다. 교착이나 잠금 대기(1213, 1205) 뒤에 트랜잭션을 다시 하는 저장소는 시도마다 그 함수를 다시 부르고 결과 하나만 쓴다. 그래서 그 함수는 받은 순간의 순수한 함수여야 한다. 출력부의 함수가 그렇다. 감싸는 run의 새 UUID만 예외인데, 쓰이는 결과 하나만 기록되므로 해가 없다. 이렇게 자기 run 밖의 일을 이벤트로 쓰는 쪽은 thread 행을 잡고 그 잠금 아래에서 `running_run_id`를 읽는다. 도는 run이 있으면 그 run 안의 `CUSTOM` 이벤트를 쓰고, 없으면 자기의 감싸는 run(`RUN_STARTED`, `RUN_FINISHED`, `run_id`는 NULL)을 쓴다. 기다리는 질문에 답했을 때 감싸는 run의 `RUN_FINISHED`는 아직 열린 interrupt를 싣는다(남아 있으면 outcome `interrupt`, 없으면 성공). run 행과 `write_seq`는 건드리지 않는다 |
| 중지 | 도는 run과 줄 선 run을 멈추고, 열린 기다리는 질문을 `cancelled`로 닫고, `awaiting_approval`, `awaiting_client`, `approved`인 호출을 `cancelled`로 바꾼다. 승인된 호출은 중지 뒤에 실행되지 않는다. 질문으로 끝난 run(`interrupted`, 또는 클라이언트 도구 호출이 열린 채 `succeeded`)도 `cancel(run)`으로 이렇게 닫을 수 있고, 그 run의 상태는 그대로다. 열린 기다리지 않는 질문도 닫는다. 이 중지로 thread의 마지막 열린 interrupt가 닫히면 결과를 기다리는 클라이언트 도구 호출의 시계가 처음부터 다시 간다. 합쳐진 run을 멈추면 그 run을 합친 run을 멈춘다(`merged_into`를 끝까지 따라간다). 시작하기 전에 멈춘 줄 선 run에는 observer 행을 쓰지 않는다. 중지는 그 단계에 닿는다: 그 run, 그 run이 이어 가는 run, 그 run을 이어 가는 run 모두다. 닫는 기다리는 질문마다 그 호출을 `cancelled`로 둔다. 어느 run이 만든 호출이든 같다. 끝내기가 글을 기다리는 동안 온 중지는 `Interrupted`인 끝내기를 `Cancelled`로 바꾼다: 그 질문들은 만들지 않고, 기다렸을 호출은 `cancelled`가 된다. `Succeeded`나 `Failed`인 끝내기는 그대로다. 한 쓰기 주기 안에 다른 엔진에서 요청한 중지는 끝내기 뒤의 두 번째 `cancel`이 닫는다. 그 run은 `interrupted`로 남고 열린 것은 없다 |
| 만료 | 만료 시각이 지난 열린 질문을 `expired`로 바꾼다. 그 질문을 기다리던 호출(`awaiting_approval`, `awaiting_client`)만 `expired`가 된다. 기다리지 않는 질문의 호출은 그대로다. run을 줄 세우는 것은 답이 tool call을 실행시키는 질문(`gates_call`)일 때뿐이다. 클라이언트 도구 호출과 기다리는 `ask_user`가 만료되면 run을 줄 세우지 않고, 그 agent의 다음 run이 그것을 읽는다. 답이 tool call을 실행시키는 질문(승인, gate가 물은 입력, 다시 실행할지 묻는 질문)이면 모델에게 알리고(승인이면 승인이 만료되어 실행하지 않았다는 것, gate가 물은 입력이면 입력이 제때 오지 않아 실행하지 않았다는 것, 다시 실행할지 묻는 질문이면 결과를 알 수 없고 다시 실행할지 아무도 답하지 않아 다시 실행하지 않았다는 것), 그 agent의 run을 줄 세워 이어 가게 한다. 클라이언트 도구 호출이면 그 호출도 `expired`다. 이벤트는 "run 밖의 소식"의 규칙으로 쓴다 |

공유 상태와 activity의 내용은 끝내는 트랜잭션에서만 바뀐다. 도는 run의 바뀐 값은 이벤트로만 있다. 공유 상태는
run이 바꾸었을 때만 쓴다. 공유 상태의 이벤트는 앞의 값 전체도 싣는다. 그래서 상태를 기억하지 않는 번역기도 차이를
보낼 수 있다.

출력부가 쓰는 읽기다.

- **`conversation(thread)`** 는 한 순간에 읽는다(계약 RD8): thread 행, 그 보이는 메시지를 차례대로, 열려 있거나
  기다리지 않는 질문(카드. 상태는 무엇이든). 붙는 화면과 `snapshot()`이 이것을 쓰므로 대화, 카드, activity, 공유
  상태, 위치가 모두 맞는다. 없는 thread는 `THREAD_NOT_FOUND`, 지운 thread는 `THREAD_DELETED`다.
- **`thread_heads`** 는 thread마다 `deleted_at`도 준다. 행이 있는 한, 내용을 다 지운 뒤에도 그렇다(RD4). 출력부는 이것으로
  지운 thread의 구독을 끝낸다.
- **`messages`** 는 역할로 거를 수 있다(RD7).

### 질문

`st_questions`의 행은 다섯 가지다. `blocking`이 기다리는지를 말한다.

| 행 | `kind`, `blocking` | run | wire |
| --- | --- | --- | --- |
| 승인 | `approval`, 1 | interrupt로 끝난다 | AG-UI interrupt |
| 기다리는 질문 | `input`, 1 | interrupt로 끝난다 | AG-UI interrupt |
| 다시 실행할지 묻는 질문 | `retry`, 1 | interrupt로 끝난다 | AG-UI interrupt |
| 클라이언트 도구 호출 | `client_tool`, 1 | 성공으로 끝난다 | 결과 없는 tool call |
| 기다리지 않는 질문 | `input`, 0 | 계속한다 | activity 메시지 |

- agent에게 `blocking`이 1인 열린 행이 있으면 그 thread에서 그 agent의 run은 시작하지 않는다. 다른
  agent의 run은 나아간다([결정 H](decisions.md)).
- `blocking`이 0인 행은 아무것도 붙잡지 않는다. thread가 한가한지를 정하는 데도 들지 않는다.
- **`gates_call`은 답이 tool call을 실행시키는지를 말한다.** 승인, 다시 실행할지 묻는 질문, gate가 물은 입력은
  1이고, `ask_user`, 도구가 남긴 질문, 클라이언트 도구 호출은 0이다. 누가 답할 수 있는지의 기본 규칙은
  `kind`가 아니고 이것을 본다: 1이면 계정의 주인, 없으면 시킨 사람, 둘 다 없으면 아무도 답하지 못한다.
- **다시 실행할지 묻는 질문**(`retry`)은 결과를 모르는 호출 하나에 많아야 하나다. 키는 `<tool call 키>:retry`다.
  기억하게 내놓는 것이 없고, 기억한 승인이 답하지 않는다. 누가 답할 수 있는지는 승인과 같다.
- **클라이언트 도구 호출의 시계.** 그 thread에 열린 interrupt(기다리는 승인, 입력, 다시 실행할지 묻는 질문)가
  없을 때만 간다. 표준 클라이언트는 모든 interrupt에 답하기 전에는 아무것도 보내지 않기 때문이다. 그래서
  `expires_at`은 그동안 NULL이다. 질문을 만들 때 열린 interrupt가 없으면 그때 적고, 있으면 thread의 마지막 열린
  interrupt를 닫는 답이 적는다. 시계가 가는 중에 그 thread에 기다리는 interrupt가 새로 생기면, 그것을 만드는
  트랜잭션이 그 thread의 열린 클라이언트 도구 호출의 `expires_at`을 NULL로 되돌린다. 마지막 interrupt가 닫히면
  시계는 처음부터 다시 간다. 그래서 시계는 열린 interrupt가 없을 때만 간다.
- **만료 시각은 묻는 코드가 정한다**(`.expires_in(d)`, Runtime의 기본값 `question_timeout`, 기본은 없다).
  클라이언트 도구 호출은 `client_tool_timeout`이다. 만료(`expire_question`)가 호출을 `expired`로 두는 것은 질문이
  기다리는 것이고 호출이 그 종류를 기다리는 상태일 때뿐이다(클라이언트 도구면 `awaiting_client`, 그 밖은
  `awaiting_approval`).
- 답은 먼저 온 것만 받는다. `WHERE status = 'pending'`으로 갱신해서 두 번째 답은 고칠 행을 찾지 못한다.
- 질문 카드의 내용은 저장하지 않는다. 카드의 메시지 행은 어느 질문인지만 갖고, 질문과 선택지와 상태는
  이 테이블에서 읽어 만든다. 그래서 답이 오거나 만료되어 카드가 바뀌어도 메시지 행은 다시 쓰지 않는다.
- 기다리지 않는 질문의 답은 사람의 메시지다(`answer_message_seq`). 그 답을 읽은 run을 `read_by_run_id`에
  적는다. 답은 왔는데 읽은 run이 없는 행은 색인(`ix_questions_unread`)으로 찾는다.
- 한 tool call의 질문들(승인과 다시 실행할지 묻는 질문, 도구가 남긴 질문들)은 `ix_questions_tool_call`
  (`thread_id, tool_call_key`)로 찾는다.
- 승인 질문의 `body`에는 화면이 그릴 것이 든다: 도구, 저장된 인자, agent, 시킨 사람, toolset과 계정, 계정의
  주인, 기억하게 내놓은 것(키, 누가 시키든인지). 한 번 쓰고 통째로 읽는 내용이라 JSON이다.

### tool call이 어떻게 허용됐는가

- **메시지와 tool call.** assistant 메시지가 만든 tool call들은 저장소가 `st_tool_calls`의 행으로 나눠 쓰고, 읽을
  때 메시지에 다시 채운다.
- **사람을 기다리는 호출.** 승인을 기다리는 호출만이 아니고, 기다리는 `ask_user`의 호출과 gate가 `Gate::input`으로
  물은 호출도 `awaiting_approval`이다. 답이 오면 `approved`가 된다. 따로 된 `awaiting_input`은 없다.
- **상태.** `rejected`는 사람이 거절한 것이고, `denied`는 gate가 거절한 것이다. gate가 거절한 호출에는
  질문이 없다. 호출할 때 거절했든, 실행 직전에 다시 볼 때 거절했든 같다. 이유는 `error`에 있다.
  `cancelled`는 실행되기 전에 run이나 thread를 멈춘 것이고, 이미 승인된 호출도 그렇다. `expired`는 그 호출의
  질문(승인, gate가 물은 입력, 기다리는 `ask_user`, 다시 실행할지 묻는 질문, 클라이언트 도구 호출)에 제때 답이 없었던 것이다.
- **gate를 지난 클라이언트 도구 호출과 기다리는 `ask_user`** 는 그 단계의 쓰기에서 `allowed_by = gate`를 적는다.
- **`allowed_by`.** `gate`(gate가 열었다), `approval`(사람이 승인했다. 질문은 이 호출의 키를 가진
  `st_questions`의 행이다), `grant`(기억한 승인이 맞았다. 그 행은 `grant_id`). 아직 허용되지 않은 호출은
  NULL이다.
- **`grant_id`는 기록이고 외래 키가 아니다.** thread의 기억한 승인은 그 thread의 내용과 함께 지워지고, 그
  호출들도 함께 지워진다.
- **`account`.** toolset 호출이 쓰는 계정의 이름표다. 비밀이 아니다. gate를 지날 때 적으므로 gate가 연
  호출에도 있다. 질문에 보여 주고, 승인된 호출이 실행되기 직전에 toolset의 이름표와 견준다. 다르면 보내지
  않는다. 바이트로 비교한다.
- **`approved`에서 `running`으로는 질문 하나마다 한 번만 간다.** `WHERE status = 'approved'`로 갱신해서 두
  번째는 고칠 행을 찾지 못한다. 옮기는 것은 담당을 가진 pod 하나다. 한 호출에 질문은 승인과 다시 실행할지
  묻는 질문 둘까지라서, 한 호출은 많아야 두 번 `running`이 된다.
- **기억한 승인으로 실행할 때.** `running`과 `allowed_by = grant`를 적는 문장이 그 기억한 승인이 아직 살아
  있는지도 본다. 바로 앞에 커밋된 거두기가 그 호출을 멈춘다.

### 결과를 모르는 호출

- **다시 실행은 한 번이고 호출에 센다**(`retries`, 0이나 1). 다시 `running`으로 적는 쓰기가 `retries = 0`일
  때만 1로 올린다. 어느 pod가 찾든 두 번째는 고칠 행을 찾지 못한다.
- **`idempotent`로 선언한 도구**는 누가 허용했든 스스로 한 번 다시 실행한다.
- **그 밖에는 `allowed_by`가 정한다.** `approval`이나 `grant`면 사람에게 한 번 묻는다(`retry` 질문). `gate`면
  모델이 "결과를 알 수 없다"를 읽는다.
- **상태의 길.** `unknown` → `awaiting_approval` → `approved` → `running`(`retries` 1) → 결과. 거절하면 호출은
  `unknown`에 남고, 모델은 결과를 알 수 없고 다시 실행하지 않았다는 것을 읽는다. 제때 답이 없으면 `expired`이고, 모델은
  결과를 알 수 없고 다시 실행할지 아무도 답하지 않아 다시 실행하지 않았다는 것을 읽으며, 그 agent의 run이 줄을
  서서 이어 간다.
  다시 실행한 뒤에도 결과를 모르면 마지막 `unknown`이고, 모델에게 알리고, 두 번째로 묻지 않는다.

### 기억한 승인

`st_grants`의 행 하나가 기억한 승인 하나다. 사람이 "계속 허용한다"고 답한 것이고, 이 thread에서이거나 모든
thread에서다. 묻는 gate가 키를 줄 때만 생긴다. 키가 없으면 기억할 것이 없다.

| 맞추는 것 | 컬럼 | 값 |
| --- | --- | --- |
| agent | `agent_key` | 물은 agent |
| 키 | `grant_key` | 묻는 코드가 고른다. 같은 키를 주는 도구들이 동의 하나를 나눈다. 인자를 넣은 키(`github.push:acme/site`)는 덜 덮는다 |
| 계정 | `account` | 그 호출의 계정(`st_tool_calls.account`). 계정이 없는 호출은 `''` |
| 시킨 사람 | `requested_by`, `any_requester` | 물은 run을 시킨 사람. 묻는 코드가 "누가 시키든"을 내놓았으면 `any_requester = 1`이고 `requested_by`는 `''`다 |
| 어디서 | `thread_id` | 그 thread. NULL은 그 agent 키를 쓰는 모든 thread다 |

- **넓어지지 않는다.** 다른 agent, 다른 계정, 다른 키에는 맞지 않는다. 계정은 바이트로 비교한다.
- **키와 계정의 규칙.** 키는 id와 같은 규칙(공백 없는 인쇄할 수 있는 ASCII 1~128자)이고, 계정은 255자까지다.
  넣을 때 agent, 시킨 사람, 준 사람, thread의 id도 본다. 맞지 않으면 `INVALID_ARGUMENT`다.
- **`''`는 언제나 "누가 시키든"이다.** 검사 제약 `ck_grants_requester`가 `any_requester`와 `requested_by`를
  묶는다: `any_requester = 1`이면 `''`, 0이면 `''`가 아닌 사람이다. run의 `requested_by`에서 `''`는 "시킨
  사람이 없다"는 뜻이라, 시킨 사람이 없는 run에는 기억할 것을 내놓지 않고(gate가 무엇이라 했든 질문에 싣지
  않는다), 그 run은 "누가 시키든"인 행에만 맞는다.
- **앱이 넣는 행도 누구와 어디를 밝힌다.** 시킨 사람 하나 또는 누가 시키든, thread 하나 또는 모든 thread다.
  어느 쪽도 빠뜨리거나 둘 다 줄 수 없다(`INVALID_ARGUMENT`).
- **기억한 승인의 수명**은 묻는 gate가 정한다(`.remember(key).remember_expires_in(d)`, 기본은 없다). 앱이
  넣는 행은 수명을 준다(`NewGrant::expires_in(d)`). 저장소는 `expires_at = 지금 + expires_in`을 적는다.
- **gate가 먼저다.** gate를 모두 본 뒤에야 이 테이블을 읽는다. 거절한 gate를 넘지 못한다. "결과를 알 수
  없는데 다시 실행할까"에는 쓰지 않는다.
- **묻기 전에 하는 조회는 하나다.** 살아 있는 행을 찾고, 좁은 행(이 thread, 이 사람)이 넓은 행보다 먼저
  잡힌다.

```sql
SELECT id FROM st_grants
 WHERE agent_key = ? AND grant_key = ? AND account = ?
   AND requested_by IN (?, '') AND thread_scope IN (?, 0)
   AND live = 1 AND (expires_at IS NULL OR expires_at > UTC_TIMESTAMP(6))
 ORDER BY thread_scope DESC, requested_by DESC LIMIT 1;
```

- **같은 것에 살아 있는 행은 하나다.** `uq_grants_live`(`agent_key, grant_key, account, requested_by,
  thread_scope, live`)가 지킨다. `thread_scope`는 `thread_id`가 NULL이면 0인 가상 컬럼이라, "모든 thread"인
  행 둘도 unique 키에서 부딪친다(NULL끼리는 부딪치지 않는다). `live`는 거두지 않은 동안만 1인 가상
  컬럼이라, 거둔 행은 새 행을 막지 않는다.
- **다시 승인하면 그 행을 갱신한다**(`INSERT ... ON DUPLICATE KEY UPDATE`). 답과 한 트랜잭션이다.
- **거둔 행은 남는다.** `revoked_at`과 `revoked_by`가 누가 언제 거뒀는지를 말한다. 만료 시각
  (`expires_at`)이 지난 행은 맞지 않는다.
- **`question_id`** 는 그 기억한 승인을 만든 답의 질문이다. 앱이 설정 화면에서 넣었으면 NULL이고, 질문이
  thread의 내용과 함께 지워져도 NULL이 된다(`ON DELETE SET NULL`).
- **색인.** `ix_grants_granted_by`(`granted_by, revoked_at`)는 한 사람이 허용한 것, 곧 앱의 설정 화면이 쓴다.
  `ix_grants_thread`(`thread_id`)는 외래 키를 위한 것이다.

### 합쳐진 run

줄 선 run은 thread, agent, 시킨 사람마다 하나다([결정 I](decisions.md)).

- **줄 선 run이 요청을 받는다.** `run()`이 같은 thread, agent, 시킨 사람의 줄 선 run을 찾으면 새 run을
  만들지 않고 그 run이 요청을 받는다. 고른 스킬은 그 run에 더하고, 새 요청에 `starts_after`가 있으면 그것이 그
  run의 것을 대신한다. 새 요청에 없으면 줄 선 run의 것을 그대로 둔다. 다만 그 줄 선 run이 멈춘 단계를 이어 가는 run이면 새 요청의 `starts_after`는 버린다(아래 "다른 run
  뒤에 시작하는 run"). 고른 스킬은 그래도 더하고, `run_id`는 그래도 `merged` 행을 남긴다. 요청에 앱이 준 `run_id`가 있으면 그 키의 행을 `merged`로 남겨 그 줄 선 run을 가리키게 한다. 그래서
  그 키가 있고, 같은 키로 `run()`을 다시 부르면 같은 handle이 돌아온다.
- **도는 run이 합친다.** 그 agent의 run이 같은 사람의 일로 이미 돌고 있으면, 도는 run이 단계를 시작할 때 줄 선
  run을 `merged`로 바꾸고 자기를 적는다(`merged_into_run_id`). 다만 그 줄 선 run에 `starts_after`도 고른
  스킬도 없고, 그 run이 멈춘 단계를 이어 가는 run(`continues_run_id`)도 아닐 때만이다. 이어 가는 run은 승인된
  호출을 run의 처음에 실행해야 하므로 합치지 않는다. 그런 run은 줄에 남아 뒤에 돈다. 합쳐진 run은 시작하지 않는다. 줄 선 자리가 비므로 같은
  사람이 다시 줄을 설 수 있다. 다른 사람이 시킨 run은 그대로 줄에 남는다.
- **합쳐진 행.** `finished_at`을 얻는다. 합쳐진 run을 `cancel`하면 `merged_into`를 끝까지 따라가 합친 run에 적용한다.
  합쳐진 run을 가리키는 `starts_after`는 그 run을 합친 run으로 저장한다. 받아들인 요청의 `starts_after`가 받아들인
  run 자신을 가리키면 버린다. run은 자기를 기다리지 않는다.

### 다른 run 뒤에 시작하는 run

앱이 순서를 정한 run은 기다릴 run을 `starts_after_run_id`에 적는다. 그 run이 줄 서 있거나 돌고 있거나, 상태가
무엇이든 열린 기다리는 질문(승인, 입력, 클라이언트 도구 호출, 다시 실행할지 묻는 질문)이 있으면 시작하지
않는다. 질문으로 끝난 run은 그 질문이 열려 있는 동안 끝난 것이 아니다. 다른 run이 그 일을 이어 가거나 그
run이 합쳐지면, 같은 트랜잭션에서 `starts_after_run_id`를 그 run으로 옮긴다. 그래서 시작할 수 있는지는 언제나
행 하나와 그 run의 열린 질문을 보면 안다.

멈춘 단계를 이어 가도록 고른 run은 아무것도 기다리지 않고, 줄에 있는 동안 내내 그렇다. 답의 트랜잭션이 그 run의
`starts_after_run_id`를 비우고, 그 run이 뒤에 받는 요청의 `starts_after`는 버린다. 규칙은 하나다:
**`continues_run_id`가 있는 run에는 `starts_after_run_id`가 없다.** 그 한 경우에는 뒤에 온 요청의 순서가 지켜지지
않는다. 멈춘 단계를 이어 가는 것이 먼저다. 줄 선 run은 thread, agent, 시킨 사람마다 하나라서 그 요청을 따로 줄
세울 수도 없다. 그래서 두 run이 서로를 기다리는 일이 없다.

### 잠그는 순서와 다시 하기

잠그는 순서는 thread 행, 그다음 run 행이다. 어디서나 같다. 확인을 거친 쓰기는 thread 행을 잡고, 시계를 읽고, 그다음
쓰기 확인을 한다. `flush_events`는 묶음마다 thread 행을 thread의 행 id 차례로 잡는다. 교착(오류 1213)과 잠금 대기
초과(1205)는 "트랜잭션을 다시 한다"는 뜻이다. 담당을 잃었다거나 run이 실패했다는 뜻이 아니다.

- **격리 수준.** 쓰는 트랜잭션은 `READ COMMITTED`에서 돈다. 잠근 thread 행 아래의 행은 그냥 읽는다. thread 행이 잠금이기
  때문이다.
- **`conversation`** 은 한 순간에 읽는다: 자기의 `REPEATABLE READ` 일관된 스냅숏이고, 읽기만 하고 잠그지 않는다.
- **잠금 대기.** 모든 연결이 `innodb_lock_wait_timeout` = 2초다. 1213이나 1205 뒤의 다시 하기는 5번이나 6초 가운데 먼저
  닿는 데서 그치고, 그러면 그 부름은 `STORE_FAILED`다.
- **그래서** 한 thread의 쓰기는 다른 thread의 쓰기를 기다리지 않는다. 시험 전체를 돌려도 교착은 0번이다.

### 시각

트랜잭션은 thread 행을 잡은 바로 뒤에 저장소의 시각을 한 번 읽고, 그것을 문장마다 넘긴다. 그래서 한 메서드의 행들은
`now` 하나를 나눈다(run의 `started_at`과 그 담당의 시작 같은 것). 트랜잭션 밖의 문장(주기적인 찾기, `find_grant`,
`release_run`)만 식을 문장 안에 쓴다. 컬럼의 기본값도 `NOW()`도 쓰지 않는다. `NOW()`와 `CURRENT_TIMESTAMP`는 세션의
시간대를 따른다. "지났다"는 `시각 <= now`이고, "d보다 오래됐다"는 `시각 < now - d`다.

- **저장소의 시계.** 저장소가 쓰거나 견주는 시각은 모두 저장소의 시계다: 데이터베이스의 UTC 시각에 저장소의
  `ClockOffset`을 더한 것이다. `created_at`도 예외가 아니다. 그래서 `MysqlStore`는 시각을 그 식으로 얻고
  (`UTC_TIMESTAMP(6) + INTERVAL ? MICROSECOND`. 트랜잭션 안에서는 위의 대로 한 번), 컬럼의 기본값에 기대지 않는다. 길이(담당 기한의 길이,
  만료까지의 시간)는 부르는 쪽이 주고, 그 끝의 시각은 저장소가 계산한다.
- **`ClockOffset`.** 운영에서는 0이고 움직이지 않는다. 시험은 그것을 앞으로 움직여 담당 기한, 질문, 이벤트가
  지나게 한다. 같은 시간을 나눠야 하는 저장소 핸들(시험의 두 프로세스)에는 같은 값을 넘긴다. 짧은 실제 시간과
  잠을 쓰는 방법은 고르지 않았다. 인계의 시험이 느려지고 흔들린다.

### 주기적으로 찾는 것

모든 pod가 2초(`sweep_interval`)마다 찾는다. 맡는 것은 `RunQueue`다.

- 시작할 수 있는 줄 선 run
- 담당 기한이 지난 run
- 질문에 모두 답이 왔는데 줄 선 run이 없는 agent. 기다리지 않는 질문의 답을 읽은 run이 없는 경우도 든다.
  `expired`인 호출 때문에 이어 가는 run을 줄 세우는 것은 그 호출의 질문이 `gates_call`(승인, gate가 물은 입력,
  다시 실행할지 묻는 질문)일 때뿐이다.
  만료된 클라이언트 도구 호출과 만료된 기다리는 `ask_user`는 아무것도 줄 세우지 않고, 그 agent의 다음 run이 읽는다
- 때가 된 observer 행(`next_attempt_at`이 지난 것)
- 만료 시각이 지난 `st_questions`의 열린 행 모두(위 표의 "만료"). 클라이언트 도구 호출은 시계가 가기 시작한
  뒤 `client_tool_timeout`이 지나면 만료된다
- 지울 이벤트가 있는 thread(`oldest_event_at`이 24시간보다 오래된 것, `ix_threads_oldest_event`)

찾기에는 한도가 있다.

- 찾기의 후보 조회는 빚진 이어 가기의 조건을 모두 걸고 `LIMIT`이 있다. 아무것도 만들지 않는 찾기는 문장 하나로
  끝난다. 열린 호출이 있었던 thread마다 트랜잭션 하나가 들지 않는다.
- 지우기의 후보는 지울 것이 있는 thread뿐이다. 가장 오래된 이벤트가 모두 도는 run의 것인 thread는 후보가 아니다.
- 멈춘 단계는 그것을 이어 가는 run이 상태가 무엇이든 하나도 없을 때만 이어 가는 run을 빚진다. 그래서 멈추거나
  실패하거나 결과를 쓰지 않고 끝난 이어 가는 run을 새로 만들지 않는다. 그 호출들은 그 agent의 다음 run이 결과
  없는 호출을 대신하는 결과로 읽는다.
- 답은 왔는데 아무도 읽지 않은 기다리지 않는 질문은, 답이 온 뒤로 그 agent에게 그 시킨 사람의 run이 없을 때만 읽는
  run을 빚진다.
- `failed`, `cancelled`, `interrupted`로 끝난 run은 읽는 run을 줄 세우지 않는다. `succeeded`만 그렇다.

실행부를 거치면 이 찾기는 안전망이다. 이어 가는 run과 읽는 run은 모두 답의 트랜잭션이 만든다.

맡는 것은 `max_concurrent_runs`까지다. thread가 한가한지(도는 run이 없다, 지금 시작할 수 있는 줄 선 run이 없다,
끝난 run의 observer를 모두 한 번씩 불러 보았다)는 저장소가 한 번의 읽기로 답한다([출력부](output.md#끝나는-방법)). 남의 run은 자기 DB 호출이 담당 기한의 길이만큼 끊김 없이
성공한 뒤에만, 그리고 담당 기한이 여유 있게 지난 run만 인계받는다.

### 쓰기 주기

- 쓰기 주기마다의 쓰기는 커밋까지 포함한 왕복 한 번으로 보낸다. 그래서 DB가 pod를 기다리며 잠금을 쥐는 순간이 없다.
- 한 pod에서 쓰기 주기마다의 쓰기는 겹치지 않는다.
- 오류가 나면 트랜잭션 전체를 되돌리고 thread별로 다시 쓴다. thread나 run의 행이 없어진 run은
  버린다.
- 이 연결들은 잠금 대기를 짧게(2초) 둔다. 담당 기한은 다른 연결에서 뒤로 미룬다.
- 아직 쓰지 않은 이벤트를 담는 버퍼에는 한도가 있다(run마다 10,000개). DB가 느리면 run이 기다린다.
- 묶음의 이벤트는 여러 행을 한 번에 넣는다. script는 16 MiB까지이고 모두 한 트랜잭션이다.
- 묶음이 하나도 없는 `flush_events`는 왕복 없이 `Ok`다. 이벤트가 없는 묶음은 그 부름 전체가 `INVALID_ARGUMENT`이고
  아무것도 쓰지 않는다. 쓰는 쪽은 그런 묶음을 보내지 않는다.
- `flush_events`를 버려도 트랜잭션이 열린 채 남지 않는다. script는 연결을 가진 task에서 끝까지 돈다.
- 쓰기 주기의 쓰기가 실패하면 묶음마다 따로 다시 쓴다. 서로 기다리는 것은 run 하나의 쓰기들뿐이다. 쓰기를 다시
  하거나 느린 run은 비켜 두고 다른 run의 쓰기 주기는 계속되며, 그 run의 다시 하기는 그 옆에서 돈다.

### 키

- tool call의 키는 프레임워크가 만든다. 모델 제공자가 준 id는 쓰지 않는다. 같은 id를 되풀이하는
  제공자가 있다.
- run의 키는 thread 안에서만 하나다. 같은 키로 다시 요청하면 그 run에 붙는다.
- 질문의 키는 tool call의 키에서 온다. 승인, gate가 물은 입력, 클라이언트 도구 호출은 그 호출의 키다. 다시
  실행할지 묻는 질문은 `<tool call 키>:retry`다. 도구가 기다리지 않고 남긴 n번째 질문은 `<tool call 키>:q<n>`이고,
  기다리지 않는 `ask_user`의 질문은 `<tool call 키>:q1`이다. 셋은 `QuestionId::for_call`, `QuestionId::retry_of`,
  `QuestionId::posted`로 만든다. 다시 실행되는 도구는 n을 1부터 다시 세며 같은 차례로 물어야 하고, 그러면 키가
  되풀이되어 질문이 두 번 생기지 않는다.

### 모델 호출과 압축

- 모델 호출은 요청을 시작할 때 행을 쓴다. 압축의 모델 호출도 같다. 단계의 행은 단계를 시작하는 쓰기가 쓰고, 그 밖의
  행(압축)은 시작하는 쓰기와 끝내는 쓰기가 따로 있다(둘 다 확인을 거친다). 응답이 끝나지 않으면 사용량을 추정값으로
  채운다(`usage_estimated`). 압축의 행은 압축 요약과 같은 트랜잭션에서 끝나고, 실패하거나 멈추면 추정값으로 그 행만
  끝난다. 인계받은 pod는 앞의 시도에서 끝나지 않은 행을 추정값으로 끝낸다. 앱이 만든 압축은 모델 호출 행을 쓰지
  않는다.
- 단계의 모델 호출은 그 요청이 읽은 범위를 적는다(`input_through_seq`). run의 읽는 범위가 도중에
  올라가므로, 어느 호출이 어디까지 읽었는지는 여기서 안다.
- 압축은 thread와 agent마다 저장한다. 압축 요약은 그 agent가 읽는 thread에서 만든 것이라 그 agent의
  것이다.

### observer

- 끝난 run과 observer마다 한 행이다. 끝내는 트랜잭션에서 쓰이고, 끝낸 pod가 바로 알린다.
- `next_attempt_at`은 "이 시각이 되면 누구든 시도해도 된다"는 뜻이다. 집는 쪽은 때가 된 행만 집을 수 있고, 그 시각을
  30초 뒤로 옮긴다. 알리는 동안 그 시각을 더 늘리지 않는다. 그래서 30초가 지나도 끝나지 않으면 다른 프로세스가 한
  번 더 알릴 수 있다. observer가 돌아오면 행을 지운다.
- 실패하면 1, 2, 4, ... 초 뒤에(5분까지) 다시 한다. run이 끝난 때부터 `observer_retry_for`(기본 24시간)가 지나면 행을
  남겨 두고(`abandoned_at`) `ERROR` 줄 하나를 남긴다. 사람이 본다.
- 시작하기 전에 멈춘 줄 선 run에는 행을 쓰지 않는다.
- 다음 run은 observer를 기다리지 않는다. run 사이의 순서는 보장하지 않는다.
- observer에는 이름이 있다. 알리던 pod가 멈추면 다른 pod가 알리므로, 같은 run에 observer가 두 번 불릴
  수 있다.
- 합쳐진 run에는 행을 쓰지 않는다. 합친 run이 끝날 때 한 번 알린다.

### 보관과 삭제

thread는 지우지 않고 보관한다(S7). 보관은 thread에 표시하는 것이고, 보관한 thread는 run도, 메시지도, 답도 받지
않는다(`THREAD_ARCHIVED`). 보관은 아무것도 멈추지 않는다: 이미 도는 run은 끝까지 가고, 보관한 thread에 쓸 수 있다.
지우기는 멈춘다: run을 멈추고 구독을 끝낸다([API](api.md#runtime)). 지우기는 두 걸음이다. 먼저 표시하고 중지처럼
멈춘다(도는 run, 줄 선 run, 열린 질문). 그다음 내용을 작은
묶음으로 나눠서 지운다. 나눠 지우는 것은 `Runtime::delete_thread`를 부른 쪽이 끝까지 몰고 간다. 중간에 끊겼으면
지운 thread에 다시 부르면 아무것도 바꾸지 않고 성공하고, 남은 것을 마저 지운다. `Runtime::delete_thread`는 다 지운 뒤에 돌아온다. 한 번에 1,000행씩 지운다. thread 행은 남겨 그 키와 순번을
다시 쓰지 못하게 한다. 그 thread의 기억한 승인도 내용과 함께 지운다. 모든 thread에 걸친 기억한 승인
(`thread_id`가 NULL)은 남고, 지워진 질문을 더는 가리키지 않는다(`question_id`가 NULL이 된다).

- 지우는 차례는 이벤트, 호출, observer 행, 모델 호출, 압축, 질문, 메시지, run, 기억한 승인이다. 행마다 묶음에 센다.
- 그 thread의 행만 색인으로 작은 묶음씩 건드린다. 다른 thread의 행을 훑거나 잠그는 문장은 없다.
- 도는 run을 지우면 thread의 `running_run`을 비우고, `delete_thread`는 thread의 공유 상태를 비운다.
- 지우지 않은 thread에 `purge_thread`를 부르면 `INVALID_ARGUMENT`다. 없는 thread에는 "남은 것이 없다"(`false`)고 답한다.

### 이벤트 지우기

이벤트는 쓰인 지 24시간 뒤에 지운다. 도는 run의 이벤트는 지우지 않는다([결정 J](decisions.md)). 대화 내역은
메시지에 남는다.

- **thread로 찾는다.** 지우는 일은 `st_threads.oldest_event_at`(남은 가장 오래된 이벤트의 시각)으로 지울
  thread를 찾는다(`ix_threads_oldest_event`). run을 거치지 않으므로 감싸는 run의 이벤트도 다른 이벤트와 같이
  지워지고, `st_events`의 색인은 기본 키 하나로 남는다.
- 지우는 쪽은 thread 행을 먼저 잡고, `last_pruned_event_seq + 1`부터 24시간이 지난 이벤트를 지운다. 남은 가장
  오래된 이벤트가 도는 run의 것인 thread는 후보가 아니다. 없는 thread를 지우면 아무것도 지우지 않는다.
- 도는 run(`running_run_id`)의 이벤트는 지우지 않는다. 늦게 붙은 화면이 그 run에 붙는 길이고, 인계받은 pod가
  공유 상태를 되살리는 재료다.
- 작은 묶음으로 나눠 지운다: 한 번에 1,000행, thread 하나에 열 번, 점검 한 번에 thread 스무 개까지다.
- 어디까지 지웠는지는 `st_threads.last_pruned_event_seq`에 적는다(그 순번까지 포함). 지운 뒤에 `oldest_event_at`을
  남은 가장 오래된 이벤트의 시각으로 옮기고, 남은 것이 없으면 NULL로 둔다. NULL이면 다음에 쓰는 이벤트가 그것을
  적는다. 다음 이벤트가 그 순번 이하인 구독자, 그리고 위치가 `RUN_STARTED`가 지워진 run 안에 있는 구독자는 대화
  스냅숏으로 다시 맞춘다(`join`).

## 스킬과 toolset이 저장하는 것

새 테이블은 없다([스킬과 toolset](skills-and-toolsets.md), 결정 N, O, R).

- 스킬을 읽은 것은 보통의 도구 호출과 도구 결과로 `st_tool_calls`와 `st_messages`에 남는다. 결과에 읽은 판의
  지문이 있다. "켜져 있다"는 상태는 저장하지 않는다.
- run의 `agent_snapshot`에 스킬의 이름, 설명, 지문과 toolset의 이름, 그 도구들의 이름과 schema, 서버와 맺은
  MCP 판이 든다. 스킬의 본문은 미리 싣는 것만 들고, toolset의 인증 정보와 이전 판의 서버가 준 세션 id는
  어디에도 저장하지 않는다.
- toolset 도구의 호출은 `st_tool_calls.runs_on`이 `toolset`이다. 응답을 받지 못한 호출은 다른 도구와 같이
  `unknown`이 된다.

## 5차 초안에서 바뀐 것

6차 초안은 구현 전 마지막 [설계 검토](review.md)의 고침을 반영했다. 결정의 수는 바뀌지 않는다.

- **`st_threads`.** `running_run_id`(도는 run. 시작과 끝의 트랜잭션이 적고 비운다)와 `oldest_event_at`(남은 가장
  오래된 이벤트의 시각)과 그 색인 `ix_threads_oldest_event`가 생겼다.
- **`st_tool_calls`.** `retries`(결과를 몰라 다시 실행한 횟수, 0이나 1)가 생겼고, 상태에 `expired`가 생겼다.
- **`st_questions`.** 종류에 `retry`가, 컬럼 `gates_call`이, 색인 `ix_questions_tool_call`이 생겼다. 질문의 키가
  tool call의 키에서 오는 규칙이 정해졌다(`:retry`, `:q<n>`).
- **`st_grants`.** `any_requester`와 검사 제약 `ck_grants_requester`가 생겼다. `''`는 언제나 "누가 시키든"이다.
- **트랜잭션.** "run 밖의 소식", "중지", "만료"의 줄이 생겼고, 시작과 끝이 `running_run_id`를 다룬다. 답은 이어
  가는 run의 기다림을 비우고, 기다리지 않는 질문의 답은 시킨 사람이 같은 run만 읽는다.
- **이벤트 지우기.** run이 끝난 때가 아니고 이벤트가 쓰인 때로부터 24시간이고, thread로 찾는다.

## 4차 초안에서 바뀐 것

5차 초안은 합의된 결정 Q1~Q8([권한](permissions.md))을 반영했다.

- **테이블이 하나 늘었다.** `st_grants`(기억한 승인). 테이블은 10개다.
- **`st_tool_calls`.** `account`(계정의 이름표), `allowed_by`(`gate`, `approval`, `grant`), `grant_id`가
  생겼고, 상태에 `denied`(gate가 거절했다)가 생겼다.
- **"답" 트랜잭션.** 기억하라는 답이면 기억한 승인을 함께 쓴다.
- **지우기.** thread의 기억한 승인이 thread의 내용과 함께 지워진다.
- 감사 테이블은 두지 않았다. 있는 행에 컬럼 셋을 더했다(Q7).

## 3차 초안에서 바뀐 것

4차 초안은 합의된 결정 E~M을 반영했다.

- **이름.** [이름 검토](naming.md)의 표대로다.
  - `st_interrupts`가 `st_questions`가 됐다. `interrupt_key`, `ask`, `response`, `resolved_by`,
    `resolved_at`, 상태 `resolved`는 `question_key`, `body`, `answer`, `answered_by`, `answered_at`,
    `answered`다.
  - `st_run_observers`가 `st_observer_outbox`가 됐다. `claimed_until`, `attempts`, `gave_up_at`은
    `next_attempt_at`, `attempt`, `abandoned_at`이다.
  - `st_runs`: `parent_run_id`는 `continues_run_id`, `writes`는 `write_seq`, `worker`는 `lease_owner`,
    `usage`는 `token_usage`다. run 요약의 필드는 `request`와 `response`다.
  - `st_threads`: `message_seq`, `event_seq`, `event_floor`는 `last_message_seq`, `last_event_seq`,
    `last_pruned_event_seq`다.
  - 그 밖에: `st_messages.audience`는 `for_agent_key`, `st_tool_calls.executor`는 `runs_on`,
    `st_model_calls`의 `usage`와 `estimated`는 `token_usage`와 `usage_estimated`, `purpose`의 `turn`은
    `step`, `uq_compactions`는 `uq_compactions_through`다.
- **기다리지 않는 질문.** `st_questions`에 `blocking`, `answer_message_seq`, `read_by_run_id`, 그리고 읽히지
  않은 답을 찾는 색인이 생겼다.
- **단계마다 읽는 입력.** `st_runs.input_through_seq`가 run 도중에 올라간다. `st_runs.status`에
  `merged`가, 그리고 `merged_into_run_id`가 생겼다. `st_model_calls`가 호출마다의 읽는 범위를 적는다.
- **다른 run 뒤에 시작하는 run.** `st_runs.starts_after_run_id`가 생겼다.
- **정해진 것.** 줄 선 run을 시킨 사람마다 따로 세우는 것(I), 열린 질문이 그 agent의 run만 붙잡는
  것(H), 끝난 run의 이벤트를 24시간 뒤에 지우는 것(J)이 제안에서 결정이 됐다.

## 2차 초안에서 바뀐 것

3차 초안이 설계 검토를 반영해 바꾼 것이다. 이름은 지금 것으로 적었다.

- `st_run_outbox`가 run 하나가 아니라 run과 observer마다 한 행이 됐고, 다음에 시도할 시각과 다시 한
  횟수를 갖는다.
- `st_runs`
  - 쓰기 번호(`write_seq`)가 생겼다. 쓰기 확인에 쓴다.
  - run의 키는 모든 thread에 걸쳐서가 아니라 thread 안에서만 하나다.
  - 줄 선 run은 thread와 agent마다 하나였는데, thread, agent, 시킨 사람마다 하나가 됐다.
  - 시작할 때의 agent 스냅숏(`agent_snapshot`), 읽는 범위의 끝(`input_through_seq`), 이벤트의 범위
    (`first_event_seq`, `last_event_seq`)를 적는다.
- `st_messages`
  - 숨은 메시지를 agent마다 따로 센다. 메시지 키의 unique 키에 `for_agent_key`가 들어 있다.
  - 쓰다 만 메시지는 화면에 나간 데까지 저장하고 본문에 그 표시를 둔다.
- `st_tool_calls`
  - 호출의 키(`tool_call_key`)는 프레임워크가 만든다.
  - 상태 `approved`는 답이 왔고 아직 실행하지 않은 호출이다. 그 agent의 다음 run이 이것부터
    실행한다.
- `st_questions`의 행은 agent에 속한다(`agent_key`).
- `st_events`의 `payload`는 JSON 컬럼이다. 보낸 글을 그대로 담는 컬럼이 아니다.
- `st_compactions`가 thread마다가 아니라 thread와 agent마다다.
- `st_model_calls`는 요청을 시작할 때 쓰고, 끝나지 않은 응답의 사용량은 추정값이다.
- `st_threads`에 보관과 삭제의 시각이 생겼다. 공유 상태는 끝내는 트랜잭션에서만 바뀐다.
- 모든 시각이 `UTC_TIMESTAMP(6)`이다.

## 설계에서 고른 것

- **대리 키와 `(thread, seq)`.** thread와 run은 `BIGINT` 키와 밖에서 쓰는 문자열 키를 함께 갖는다.
  문자열 키는 공백 없는 인쇄할 수 있는 ASCII(1~128자)이고 바이트로 비교한다. 공백을 받지 않는 것은 `ascii_bin`의
  비교가 끝의 공백을 무시해 `t-1`과 `t-1 `이 unique 키에서 부딪치기 때문이다. 메시지와 이벤트는 `(thread_id, seq)`가 기본
  키라서 한 thread의 행이 디스크에 모여 있고 범위 조회 한 번으로 순서대로 읽힌다.
- **순번은 트랜잭션 안에서 DB가 준다.** thread 행의 카운터를 올리고, 그 행의 잠금을 커밋까지
  쥔다. 그래서 순번 순서와 커밋 순서가 같고, 읽는 쪽이 구멍을 보지 않는다.
- **동시 실행 제한과 담당을 DB가 지킨다.** 어느 pod가 시작하든 한 thread에서 run 둘이 함께 돌지
  못한다. 담당을 잃은 pod의 쓰기는 쓰기 확인에서 걸려 아무것도 바꾸지 못한다.
- **질문은 한 번만 답한다.** `WHERE status = 'pending'`으로 갱신해서, 먼저 온 답만 행을 바꾼다.
- **권한은 행과 코드로 정한다.** 판단에 쓰는 것은 행(질문, 기억한 승인, tool call)이거나 코드(gate,
  `may_answer`)다. 메모리에 든 정책이 없어서, run이 pod를 옮겨 다녀도 판단이 같다. 감사 테이블은 따로 두지
  않고 tool call에 `allowed_by`, `grant_id`, `account`를 둔다.
- **읽기는 정렬하지 않는다.** 큰 컬럼을 돌려주는 읽기는 모두 색인의 차례로 읽는다. run과 질문은
  `ix_runs_thread`(`thread_id, id`)와 `ix_questions_thread`(`thread_id, id`)로, 메시지와 이벤트와 tool call은 기본
  키(`FORCE INDEX (PRIMARY)`)로 읽는다. 4 MiB짜리 행을 정렬하다가 정렬 메모리가 모자랐다(1038).
- **`st_events`에는 기본 키 말고 아무것도 없다.** 가장 자주 쓰는 테이블이라 보조 색인도, `st_runs`를
  가리키는 외래 키(색인이 필요하다)도 두지 않는다. run의 이벤트는 그 thread에서
  `first_event_seq`부터 `last_event_seq`까지의 범위로 읽는다.
- **앱의 테이블과 한 데이터베이스에 둘 수 있다.** 접두사 `st_`를 쓰고, 마이그레이션 기록도 자체
  테이블에 둔다.

아직 없는 것: 메시지 검색(한글에는 ngram 전문 색인이 필요하다), Artifact, 누가 thread를 보고 있는지를
적는 자리([결정 L](decisions.md), 첫 구현에는 넣지 않는다).

## 확인한 것

`crates/stonetread-store/tests/schema_checks.sql`이 스키마를 확인한다. 마이그레이션을 빈 데이터베이스
`st_check`에 적용하고 이 파일을 `mysql --force`로 돌린다. "EXPECT ERROR"라고 알린 문장은 실패해야
하고, 나머지 줄은 무엇이 나와야 하는지 적혀 있다. 6차 초안은 MySQL 9.7.4에서 스물아홉 묶음을 모두 통과한다.
실패해야 하는 문장 열 개(1062 아홉, 3819 하나)가 모두 실패한다. 17번부터 23번까지가 권한의 묶음이고, 24번부터
28번까지가 마지막 설계 검토의 묶음이다. 29번은 구현에서 더한 담당 넘기기의 묶음이다.

1. **시각은 UTC다.** 세션의 시간대가 `+09:00`이어도 `created_at`은 UTC로 들어간다.
2. **thread에 도는 run은 하나다.** 두 번째 도는 run은 거부된다.
3. **줄 선 run은 thread, agent, 시킨 사람마다 하나다.** 같은 사람의 두 번째는 거부되고, 다른
   사람은 따로 선다. 시킨 사람이 없는 run도 두 번 서지 못한다.
4. **run의 키는 thread 안에서만 하나다.** 다른 thread에서는 같은 키를 쓸 수 있다.
5. **쓰기 확인.** 맞는 `attempt`와 `write_seq`로 쓰면 행이 바뀌고, 같은 묶음을 다시 쓰면 바뀌지 않는다.
   다른 pod가 담당 기한이 지난 run을 인계받으면, 앞의 pod가 옛 `attempt`로 쓰는 것은 아무것도 바꾸지 못하고
   새 pod는 쓸 수 있다.
6. **숨은 메시지는 agent마다 센다.** 같은 키를 두 agent가 각각 받고, 같은 agent에게 다시 넣으면
   아무것도 바뀌지 않고 처음 본문이 남는다.
7. **열린 질문과 한 번만 답하기.** agent에게 열린 것을 찾고, 먼저 온 답만 행을 바꾼다.
8. **run을 끝내는 트랜잭션.** 쓰기 확인, 남은 이벤트와 `RUN_FINISHED`, 상태, run 요약, 사용량, observer
   행 둘이 함께 저장된다.
9. **다음 run의 시작.** 상태, 담당, `RUN_STARTED`가 한 트랜잭션이고, 그 agent에게 기다리는 열린 질문이
   없을 때만 시작한다. 기록의 순번은 1, 2, 3 순서다.
10. **압축은 agent마다다.** 두 agent가 같은 범위를 요약할 수 있고, 한 agent가 같은 범위를 두 번
    요약하지는 못한다.
11. **때가 된 observer 행.** `next_attempt_at`이 지난 행을 찾는다.
12. **기다리지 않는 질문.** 키는 tool call의 키에서 온다(`tc-9:q1`). 그 agent의 run을 붙잡지 않는다. 답은 한 번만 받는다. 읽은 run이 없는 답을
    색인으로 찾는다(`EXPLAIN`이 `ix_questions_unread`를 쓴다). 도는 run이 쓰기 확인, 읽는 범위 올리기,
    읽었다는 표시를 한 트랜잭션으로 하면 읽히지 않은 답이 없어진다.
13. **합쳐진 run.** 같은 agent와 같은 사람의 줄 선 run이 `merged`가 되고, 다른 사람의 run은 줄에 남는다.
    같은 사람이 다시 줄을 설 수 있다.
14. **다른 run 뒤에 시작하는 run.** 기다릴 run이 돌고 있으면 시작하지 못하고, 그 run이 열린 질문으로
    끝나 있어도 시작하지 못하고, 그 질문이 닫히고 이어 가는 run이 없으면 시작할 수 있다. 기다릴 run이
    클라이언트 도구 호출을 연 채 성공으로 끝났어도 시작하지 못하고, 그 호출에 답이 오면 시작할 수 있다.
15. **모델 호출이 읽은 범위.** 기본 `purpose`가 `step`이고 `input_through_seq`가 저장된다.
16. **지운 thread.** 내용은 없어지고 행은 남아, 그 키를 다시 쓰지 못한다.
17. **gate가 거절한 호출.** 상태는 `denied`이고, 그 호출에는 질문이 없다.
18. **답, 기억한 승인, 호출의 새 상태가 한 트랜잭션이다.** 답은 한 번 적히고, 기억한 승인이 함께 생기고,
    호출은 `approved`가 된다. 승인된 호출은 `running`으로 한 번만 가고, `allowed_by = approval`과 계정이
    남는다.
19. **기억한 승인이 맞추는 것.** 같은 agent, 키, 계정, 사람, thread면 맞는다. thread, 사람, 계정, agent, 키
    가운데 하나만 달라도 맞지 않고, 계정은 대소문자까지 견준다.
20. **같은 것에 살아 있는 행은 하나다.** 같은 것을 두 번 넣으면 막히고(1062), `ON DUPLICATE KEY UPDATE`로
    넣으면 그 행이 갱신된다.
21. **모든 thread, 누가 시키든.** 그런 행은 다른 thread의 다른 사람에게도 맞고, 좁은 행이 있으면 좁은 행이
    먼저 잡힌다. "모든 thread"인 행도 두 번 넣으면 막힌다. 거둔 행은 맞지 않고 새로 넣는 것을 막지도
    않는다. 만료된 행은 맞지 않는다.
22. **기억한 승인으로 허용된 호출.** `allowed_by = grant`와 그 행(`grant_id`)을 적고, 두 번째 질문은 없다.
    조회는 `uq_grants_live`를 쓴다(`EXPLAIN`).
23. **thread의 기억한 승인은 내용과 함께 지워진다.** 모든 thread에 걸친 것은 남고, 지워진 질문을 더는
    가리키지 않는다.
24. **thread 행이 도는 run을 말한다.** 자기 run 밖의 일을 쓰는 쪽은 thread 행을 잡고 `running_run_id`를 읽는다.
    도는 run이 있으면 그 run 안의 `CUSTOM`을 쓰고 그 run의 `write_seq`는 그대로다. run이 끝난 뒤에는 감싸는
    run을 쓴다. 기록의 차례는 `RUN_STARTED`, `CUSTOM`, `RUN_FINISHED`, `RUN_STARTED`, `RUN_FINISHED`다.
25. **"누가 시키든"은 따로 된 컬럼이다.** 누가 시키든이 아닌데 시킨 사람이 `''`인 행은 거부된다(3819).
    시킨 사람이 없는 run은 user:minsu의 기억한 승인에 맞지 않고, user:minsu의 run은 맞는다. 누가 시키든인
    행에는 시킨 사람이 없는 run도 맞는다.
26. **결과를 모르는 호출.** `idempotent`인 호출은 한 번 다시 시작되고, 어느 pod가 찾든 두 번째는 없다
    (`retries` 1). 승인된 호출은 승인 옆에 다시 실행할지 묻는 질문을 얻고(질문 둘, `awaiting_approval`), 같은
    호출에 그런 질문을 하나 더 만들 수 없다(1062). 제때 답이 없으면 호출은 `expired`다. 한 호출의 질문을
    찾는 조회는 `ix_questions_tool_call`을 쓴다(`EXPLAIN`).
27. **이어 가도록 고른 run은 아무것도 기다리지 않는다.** 답이 오면 이어 가는 run은 시작할 수 있고, 물은
    run을 기다리던 run은 그 run을 기다린다. 두 run이 서로를 기다리지 않는다.
28. **이벤트 지우기는 thread의 가장 오래된 이벤트로 찾는다.** 지울 thread를 찾는 조회는
    `ix_threads_oldest_event`를 쓴다(`EXPLAIN`). 오래된 이벤트 셋이 지워지고 둘이 남고, 표시가 옮겨진다.
    run이 필요 없어서 감싸는 run의 이벤트도 지워진다.
29. **넘긴 담당은 실패로 세지 않는다.** 넘긴 run을 인계받으면 `attempt` 2, `failed_attempts` 0, 표시 0이다. 그 담당
    기한이 지나 다시 인계받으면 `attempt` 3, `failed_attempts` 1, 표시 0이다.
