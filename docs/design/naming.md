# 이름 검토

구현 전에 테이블, 컬럼, 타입, 함수, 오류 코드, 용어의 이름을 검토했다. 무엇을 바꿨는지와 무엇을 그대로 두었는지.

**상태: 합의됨(2026-11-15, [결정 M](decisions.md#e부터-m까지)).** 스키마 4차 초안, 설계 문서, 예제,
crate 폴더에 반영했다. 표의 "바꾸기 전" 칸은 왜 바꿨는지를 남기려고 둔다.

## 어떻게 검토했나

설계를 쓴 쪽은 어느 이름이 틀리게 읽히는지 알기 어렵다. 그래서 설계의 결론을 모르는 검토자가 스키마 초안,
API 문서, 설계 문서, 예제 8개, 그리고 AG-UI 1.0.2의 타입 정의를 읽고 이름만 보았다. 동작은 보지 않았다.
원문은 [이름 검토 보고서](../reference/naming-review-report.md)에 있다. 여기에는 그 지적을 하나씩 판단한
결과를 적었다. 대부분 받아들였고, 받아들이지 않은 것은 [그대로 두는 이름](#그대로-두는-이름)에 이유를
적었다. 따로 적지 않은 제안은 검토자의 것이고, "설계한 쪽"이라고 적은 것은 덧붙인 것이다.

## 틀린 결론에 닿게 하는 이름

나중에 바꾸기 비싼 것들이다. SQL, 공개 API, wire에 나가는 이름, DB에 저장되는 값이다.

| | 바꾸기 전 | 정한 이름 | 왜 |
| --- | --- | --- | --- |
| 1 | `st_runs.parent_run_id`, 산문의 "부모" | `continues_run_id`, "이어 가는 run" | AG-UI의 `parentRunId`는 agent가 다른 agent를 부른 관계다. 여기서는 끊긴 단계를 이어 가는 관계라서 뜻이 다르다. 그대로 두면 이 값을 wire의 `parentRunId`로 내보내도 된다고 읽힌다 |
| 2 | `Outcome::Success`, `Interrupt`. Python `"success"`, `"interrupt"` | `Succeeded`, `Interrupted`. Python `"succeeded"`, `"interrupted"` | `RunStatus`와 SQL은 `succeeded`, `interrupted`다. Python에서는 둘 다 문자열이라 `run.outcome != "succeeded"`가 오류 없이 언제나 참이 된다. wire의 `outcome.type`은 AG-UI의 낱말 그대로 둔다 |
| 3 | 오류 코드 `MODEL`, `STORE`, `STEP_LIMIT`. 지운 thread에도 `THREAD_ARCHIVED` | `MODEL_FAILED`, `STORE_FAILED`, `TOO_MANY_STEPS`. 지운 thread는 `THREAD_DELETED` | 규칙대로 하면 Python 예외가 `Model`, `Store`가 되어 `except Store:`가 저장소를 잡는 것처럼 읽힌다. `TOO_MANY_ATTEMPTS`와 꼴을 맞춘다. 지운 thread에서 "ARCHIVED"를 받으면 보관을 풀면 된다고 읽힌다. `error_code`에 저장되고 `RUN_ERROR`로 나가는 값이다 |
| 4 | `Runtime::accept`, `Accepted` | `receive`, `Received` | 승인이 중심인 API에서 `accept`는 `reject`의 짝으로 읽힌다. 실제로는 요청을 받아 저장하고 아무것도 판단하지 않는다. 검토자의 제안은 `ingest`였고 그렇게 정했다가, 데이터 파이프라인의 말이라 바로 읽히지 않아 `receive`로 다시 바꿨다. 문서의 설명도 "AG-UI 요청을 받는다"이다 |
| 5 | `st_interrupts`, `interrupt_key`, 컬럼 `ask`, `response`, `resolved_by`, `resolved_at`, 상태 `resolved`, 색인 `ix_interrupts_open`, 컴포넌트 `Interrupts`, 오류 `INTERRUPT_NOT_PENDING` | `st_questions`, `question_key`, `body`, `answer`, `answered_by`, `answered_at`, 상태 `answered`, `ix_questions_pending`, `Questions`, `QUESTION_NOT_PENDING` | 이 테이블은 AG-UI의 interrupt가 아닌 것도 담는다: 클라이언트 도구 호출, 그리고 [기다리지 않는 질문](mid-run-input.md). 문서가 전체를 이미 "질문"과 "답"으로 부르고 API에 `Question`과 `Answer`가 있다. "interrupt"는 wire에 AG-UI interrupt로 나가는 것에만 쓴다(타입 `Interrupt`, `Outcome::Interrupted`, `result.interrupts`). 클라이언트 도구 호출을 질문이라 부르는 것은 조금 어색하다. 그쪽에 더 맞는 대안은 `st_asks`인데 명사로 낯설고 "질문"과 이어지지 않는다 |
| 6 | `st_run_observers`, `claimed_until`, `attempts`, `gave_up_at` | `st_observer_outbox`, `next_attempt_at`, `attempt`, `abandoned_at` | 등록된 observer의 목록으로 읽히는데, 아직 알리지 못한 것의 목록이고 알리면 행이 지워진다. `claimed_until`은 "맡은 기한"과 "다음 시도 시각" 두 뜻으로 쓰인다 |
| 7 | `st_runs.writes` | `write_seq`, "쓰기 번호" | 복수 명사라 통계로 읽힌다. 실제로는 기대한 값과 맞아야만 쓸 수 있는 확인용 번호다. `attempt`와 짝이다 |
| 8 | `st_runs.worker`, `.worker("pod-1")` | `lease_owner`, `.worker_name(..)` | agent를 다루는 프레임워크에서 `agent_key` 옆의 `worker`는 "일하는 agent"로 읽힌다. `lease_until`과 짝이 된다 |
| 9 | `st_threads.message_seq`, `event_seq`, `event_floor`, `Runtime::head()` | `last_message_seq`, `last_event_seq`, `last_pruned_event_seq`, `Runtime::last_event_seq()` | `message_seq`가 `st_threads`에서는 카운터이고 `st_tool_calls`에서는 메시지 하나를 가리킨다. floor는 "남아 있는 가장 낮은 값"으로 읽히는데 여기서는 "여기까지 지웠다"라서 하나 차이로 틀린다. head는 앞인지 뒤인지 갈린다 |
| 10 | `CUSTOM` 이벤트의 이름 `message`. `metadata.author`, `seq`, `truncated`. 제안의 `metadata.answerTo`와 activity 종류 `question` | `stonetread.message`. `metadata.stonetread` 아래의 `author`, `messageSeq`, `incomplete`, `questionId`. activity 종류 `stonetread.question` | custom 이벤트의 이름, activity의 종류, `metadata`는 앱도 쓰는 열린 자리다. AG-UI도 자기 몫을 `ag-ui` 열쇠 하나 아래에 둔다. `seq`는 메시지 순번인데 웹이 `?after=`로 보내는 것은 이벤트 순번이라 섞이기 쉽다. `truncated`는 길이로 자른 것으로 읽힌다. `answerTo`는 무엇의 id인지 말하지 않는다. AG-UI는 답하는 쪽에 답하는 대상의 id를 그 이름으로 싣는다(`toolCallId`, `interruptId`) |
| 11 | `RunRequest::after(run)`, Python `after_run=` | 두 언어 모두 `starts_after` | `after`가 `Subscribe::after(seq)`, `?after=`와 겹치고, `after_run`은 `before_run` hook의 짝처럼 보인다. 두 언어의 이름이 다른 것도 규칙 밖이다 |
| 12 | run 요약의 `{"request", "answer"}`, `Digest::cut(400, 800)` | `{"request", "response"}`, `SummaryPolicy::cut().request_chars(400).response_chars(800)` | "답(answer)"이 사람이 질문에 한 답과 agent가 쓴 답 두 방향에 쓰인다. "묻고 답한다"는 ask와 answer, "시키고 응답한다"는 request와 response로 가른다 |

10번에는 조건이 하나 붙는다. 표준 클라이언트는 `metadata`를 열쇠 하나씩 얕게 합친다. 그래서
`metadata.stonetread`는 보낼 때마다 통째로 보내야 한다. 일부만 보내면 앞에 보낸 것이 지워진다.

## 받는 것이나 단위를 말하지 않는 이름

호출부만 보고 짐작하면 틀리는 것들이다.

| 바꾸기 전 | 정한 이름 | 왜 |
| --- | --- | --- |
| `.agents(resolver)`, Python `agents=Instances(db)` | `.agent_resolver(r)`, `agent_resolver=` | `.tool`과 `.tools`처럼 agent의 목록으로 읽힌다 |
| `.context(source)`, `context=[..]` | `.context_source(s)`, `context_sources=[..]` | 다른 프레임워크의 `context`는 앱이 넣는 객체다(여기서는 `.data()`). AG-UI의 `RunAgentInput.context`와도 겹친다 |
| `max_runs` | `max_concurrent_runs` | 총 한도나 thread마다의 한도로 읽힌다 |
| `.summarizer("qwen3.6-flash")` | `.summary_model(..)` | 받는 것은 모델의 이름인데 요약기 구현으로 읽힌다 |
| `Pace::steady(40)` | `OutputSpeed::chars_per_sec(40)` | 숫자가 초당 글자 수라는 것이 이름에 없다. `Pace` 자체는 아래 P4에서 바꿨다 |
| `Compaction::auto().trigger(0.8)` | `.trigger_at(0.8)` | context window의 비율이다 |
| `.lease(d)`, `.tick(d)` | `lease_duration`, `flush_interval` | 다른 옵션(`client_tool_timeout`, `shutdown_timeout`)은 무엇의 시간인지 말한다. `tick`이 무엇의 주기인지는 아래 P8 |
| `RunRequest::id()`, Python `id=` | `.run_id(..)`, `run_id=` | "id는 `thread_id`, `run_id`로 부른다"는 정한 규칙과 다르다. Python의 `id`는 내장 함수를 가린다 |
| Python `accept(thread, input, ..)` | `receive(thread, request, ..)` | `input`도 내장 함수를 가린다 |
| `ThreadId::new(..)?` | `ThreadId::parse(..)` | `new`가 실패한다 |
| `Subscribe::from_start()` | `Subscribe::beginning()` | Rust의 `from_*`는 무언가에서 만드는 변환이다 |
| Rust `Message::by(author)`, Python `author=` | Rust도 `.author(..)` | 두 언어의 이름이 다르다. `receive`와 `answer`의 `by` 인자는 그대로 둔다 |
| Python `close()` | `shutdown()` | Rust는 `shutdown()`이고 옵션은 두 언어 모두 `shutdown_timeout`이다 |
| `ClientResult`, `client_calls` | `ClientToolResult`, `client_tool_calls` | Rust에서 `XxxResult`는 대개 `Result`의 별칭이다. `client_tools`와 줄기를 맞춘다 |
| `watch() -> Activity`, Python `Moved` | `ThreadWatch`, 항목은 두 언어 모두 `ThreadUpdated` | `Activity`는 AG-UI의 낱말(`ACTIVITY_SNAPSHOT`)이다. `Moved`는 옮겨졌다는 뜻으로 읽힌다 |
| `st_messages.audience`, `StoredMessage.audience` | `for_agent_key`, `for_agent` | audience는 보통 사람이다. 실제로는 agent 키 하나다 |
| 모델 요청의 `request.system()` | `request.instructions()` | 다른 곳은 모두 "지침(instructions)"이다 |
| `testing::settle` | `testing::observers_delivered` | thread가 한가해지기를 기다리는 것(`until_idle`)과 조건이 다른데 낱말이 겹쳤다 |
| `ScriptedModel` | `ScriptedProvider` | 모델 제공자로 등록하는 것인데 이름이 Model이다 |
| Python 예외 `InterruptNotPending`, `AgentNotFound` | `QuestionNotPendingError`, `AgentNotFoundError` | PEP 8은 오류인 예외에 `Error` 접미사를 권한다. Rust의 `ErrorCode` 변형은 접미사 없이 둔다 |
| `st_runs.usage`, `st_model_calls.usage` | `token_usage` | `USAGE`는 MySQL의 예약어라 늘 backtick이 필요하다 |
| `st_model_calls.purpose = 'turn'` | `'step'` | 다른 곳은 모두 step이다. 다른 프레임워크에서 turn은 사람과 주고받는 한 차례다 |
| `st_tool_calls.executor` | `runs_on` | 값은 장소(`server`, `client`)인데 이름은 실행기다. `ToolExecutor`가 따로 있다 |
| `st_model_calls.estimated` | `usage_estimated` | 무엇이 추정인지 이름에 없다 |
| `uq_compactions` | `uq_compactions_through` | 다른 unique 키에는 무엇에 대한 것인지 접미사가 있다 |
| 스킬을 읽는 도구 `activate_skill` | `read_skill` | "켜져 있다"는 상태를 두지 않으므로 하는 일 그대로 "읽는다"로 부른다 |

## crate와 컴포넌트

| 바꾸기 전 | 정한 이름 | 왜 |
| --- | --- | --- |
| `stonetread-model` | `stonetread-model-provider` | 정해졌고 반영했다. trait `ModelProvider`와 같은 이름이 된다 |
| `stonetread-runtime` | `stonetread-engine` | 앱이 쓰는 타입 `Runtime`은 crate `stonetread`에 있다. "runtime은 AG-UI를 모른다"와 "`Runtime`이 AG-UI 요청을 받는다"가 함께 적히게 된다. 한국어 "실행부"와 타입 `Runtime`은 그대로 둔다 |
| `stonetread-stream` | `stonetread-agui` | 설계한 쪽의 제안이다. 이 crate는 AG-UI를 아는 유일한 곳이고 입력도 읽는다. 안의 모듈이 이미 `agui`이고 앱은 `stonetread::agui`로 쓴다 |
| trait `EventEncoder` | `EventTranslator` | AG-UI의 SDK에 같은 이름의 클래스가 있고 하는 일이 다르다. 그쪽은 AG-UI 이벤트를 SSE 바이트로 바꾼다. 여기서는 내부 이벤트를 AG-UI 이벤트로 바꾼다. 설계한 쪽이 지은 이름이라 다시 짓는다 |
| `ThreadView` | `ThreadProjection` | 문서가 "agent의 눈으로 본 thread"를 다른 뜻으로 쓴다. 이벤트 기록을 접은 것은 projection이 흔한 말이다 |
| `Follower` | `EventTailer` | follower는 leader를 따르는 복제본이다. 모든 pod가 같은 설계에서 없는 역할을 암시한다 |
| 산문의 "모델 등록부" | 제공자가 가진 `ModelSpec` | 컴포넌트 표에 없는 말이다 |
| 실행부의 한 절반 "스케줄러(scheduler)" | "run lifecycle". 한국어 글에서도 "agent loop"처럼 영어로 쓴다 | scheduler는 정해진 시각에 일을 돌리는 것(cron)으로 읽히는데, 이 절반은 담당, 쓰기, 알리기까지 맡고 그 가운데 줄만 스케줄링이다 |
| 컴포넌트 `Scheduler` | `RunQueue` | 위와 같은 까닭이다. 이 컴포넌트가 하는 일은 줄이다 |
| 컴포넌트 `Pacer`, 산문의 "pacer" | `OutputThrottle` | pacer는 무엇의 속도를 맞추는지 말하지 않는다. `OutputThrottle`은 설정 `OutputSpeed`와 짝이 된다 |

## 기다리지 않는 질문의 이름

[기다리지 않는 질문 문서](mid-run-input.md)가 넘긴 것이다.

| 이름 | 판단 |
| --- | --- |
| `delivered_run_id` | `read_by_run_id`로 고친다. "전달된 run"으로 읽히고, 제안 문서의 말은 처음부터 끝까지 "읽는다"이다 |
| 도구 인자 `wait`와 컬럼 `blocking` | 둘 다 둔다. 모델이 고르는 인자로는 `wait`가 읽기 쉽고 컬럼으로는 `blocking`이 낫다. 짝이라는 것을 한 줄로 적는다 |
| `merged`, `RunStatus::Merged`, `merged_into_run_id` | 그대로 둔다. 합쳐진 run의 결과는 합친 run의 결과라고 적는다 |
| `cx.ask(Question)` | `cx.post_question(Question)`으로 고친다. `cx.ask(q).await`는 답을 기다려 받는 것으로 읽히는데, 바로 돌아오는 것이 이 기능의 요점이다. 돌려받는 것의 `id`가 질문의 id다 |
| `metadata.answerTo`, activity 종류 `question` | 위 표의 10번대로 `metadata.stonetread.questionId`, `stonetread.question` |
| 이름이 없던 것 셋 | 모델 호출마다의 경계는 `st_model_calls.input_through_seq`, `receive`가 돌려주는 답은 `answers`, 아직 답이 없는 질문은 `pending_questions`(run 결과와 대화 스냅숏) |

## 권한의 이름

[권한](permissions.md)이 더한 이름이다. 2026-11-15에 결정 Q와 함께 정해졌다.

| 이름 | 뜻 |
| --- | --- |
| `ToolCall`, `PendingQuestion` | 앱의 gate가 받는 도구 호출과 `may_answer`가 받는 열린 질문. 두 언어 모두 필드로 읽는다. 필드는 [API](api.md#권한)에 있다 |
| `Gate::deny(reason)`, Python `Gate.deny(reason)` | 거절하는 gate. 실행하지 않고 묻지 않는다. `Gate::Open`, `Gate::approval`, `Gate::input`과 나란하다 |
| `Runtime`의 `.gate(f)`, Python `gate=` | 앱의 gate. 도구의 `#[tool(gate = f)]`, toolset의 `.gate(f)`와 같은 낱말이고, 붙는 곳으로 가른다 |
| `.may_answer(f)`, Python `may_answer=` | 이 사람이 이 질문에 답해도 되는가. 함수는 질문, 답, 답한 사람을 받는다 |
| `.remember(key)`, `.any_requester()`, Python `remember=`, `any_requester=True` | 묻는 코드가 기억을 내놓는다. 키는 묻는 코드가 고른다 |
| `Remember::Thread`, `Remember::Always`, Python `"thread"`, `"always"` | 답한 사람이 고르는 기억의 범위. 아무것도 붙이지 않은 승인이 "한 번"이다 |
| `.account_owner(author)`, Python `account_owner=` | toolset 계정의 주인. `.account(label)`과 짝이다 |
| `cx.approved_by()`, Python `ctx.approved_by` | 실행되는 호출을 승인한 사람. `cx.requested_by()`와 같은 꼴이다 |
| `grants`, `grant`, `revoke_grant`, 타입 `Grant`, `GrantQuery`, `NewGrant` | 기억한 승인을 읽고, 넣고, 거둔다 |
| `st_grants`와 그 컬럼 `grant_key`, `granted_by`, `question_id`, `expires_at`, `revoked_at`, `revoked_by`, `thread_scope`, `live`, 키 `uq_grants_live` | 기억한 승인의 행. `grant_key`는 묻는 코드가 고른 키(API의 `Grant.key`)다. [id와 key의 규칙](#적어-둘-규칙)에 든다 |
| `st_tool_calls.allowed_by`(`gate`, `approval`, `grant`), `grant_id`, `account` | 호출이 어떻게 허용됐는지, 어느 기억한 승인인지, 어느 계정인지 |
| tool call의 상태 `denied` | gate가 거절했다. 사람이 거절한 것은 `rejected`다 |
| `ANSWER_NOT_ALLOWED`, `REMEMBER_NOT_OFFERED`, `TOOLSET_ACCOUNT_CHANGED` | 새 오류 코드. Python은 `AnswerNotAllowedError`, `RememberNotOfferedError`, `ToolsetAccountChangedError` |

## toolset의 이름

2026-11-15에 결정 R1과 함께 바꿨다. 프레임워크가 다루는 것은 서버에서 오는 도구 묶음이고, "커넥터"(connector)는 앱이
쓰는 더 넓은 개념(연결한 계정과 그 연결 화면, OAuth, 토큰)이다. `McpToolset`은 ADK를 쓰는 사람이 아는
이름이다.

| 바꾸기 전 | 정한 이름 |
| --- | --- |
| trait `Connector` | trait `Toolset` |
| `McpConnector`, `McpConnector::http(name, url)` | `McpToolset`, `McpToolset::http(name, url)` |
| `.connector(..)`, `.connectors([..])`, Python `connectors=[..]` | `.toolset(..)`, `.toolsets([..])`, `toolsets=[..]` |
| `ScriptedConnector` | `ScriptedToolset` |
| 질문과 `ToolCall`의 필드 `connector` | `toolset` |
| `runs_on`의 값 `connector`(API와 `st_tool_calls.runs_on`) | `toolset` |
| `CONNECTOR_UNAUTHORIZED`, `CONNECTOR_UNAVAILABLE`, `CONNECTOR_TOOL_CHANGED`, `CONNECTOR_ACCOUNT_CHANGED` | `TOOLSET_UNAUTHORIZED`, `TOOLSET_UNAVAILABLE`, `TOOLSET_TOOL_CHANGED`, `TOOLSET_ACCOUNT_CHANGED`. Rust는 `ToolsetUnauthorized` 같은 꼴, Python은 `ToolsetUnauthorizedError` 같은 꼴 |
| 도구 이름의 꼴 `커넥터이름__도구이름` | `toolset이름__도구이름`. 꼴은 같다(`notion__search`) |
| 커넥터의 gate | toolset의 gate |
| 한국어 "커넥터"(프레임워크의 것) | "toolset". "agent loop"처럼 영어로 쓴다 |
| 문서 `skills-and-connectors.md`(설계, 예제) | `skills-and-toolsets.md` |

그대로 두는 것: crate `stonetread-mcp`, 기능 `mcp`, 모듈 `stonetread::mcp`, `.account(..)`, `.account_owner(..)`,
`.credentials(..)`, `.tools([..])`, `.gate(..)`, `.idempotent([..])`, `.timeout(..)`. 계정의 이름표와 주인은 권한의
규칙이 쓰므로 toolset에 둔다. 새로 생긴 이름은 `.header(name, value)`(Python `headers={..}`)와
`.tool_list_ttl(d)`(Python `tool_list_ttl=`)다.

## 마지막 검토에서 생긴 이름

구현 전의 마지막 검토([설계 검토](review.md#4-구현-전의-마지막-검토))를 반영하며 생긴 이름이다. 2026-11-15.

| 이름 | 뜻 |
| --- | --- |
| `st_threads.running_run_id` | 지금 도는 run. run을 시작하는 트랜잭션이 적고 끝내는 트랜잭션이 비운다. run 밖의 소식을 쓰는 프로세스가 thread 행을 잡고 읽는다 |
| `st_threads.oldest_event_at` | 그 thread에 남은 가장 오래된 이벤트의 시각. 이벤트 지우기가 이것으로 thread를 찾는다(색인) |
| `st_tool_calls.retries` | 결과를 모른 뒤 다시 실행한 횟수. 0 또는 1 |
| tool call의 상태 `expired` | 질문(승인, 클라이언트 도구 호출)에 제때 답이 없었다. 질문의 `expired`와 같은 낱말이다 |
| 질문의 종류 `retry` | 결과를 모르는 호출을 다시 실행할까. 키는 `<tool call 키>:retry` |
| `QuestionKind`(`Approval`, `Input`, `ClientTool`, `Retry`), Python `"approval"`, `"input"`, `"client_tool"`, `"retry"` | `PendingQuestion.kind`의 타입 |
| `st_questions.gates_call`, `PendingQuestion.gates_call` | 답하면 도구 호출이 실행되는 질문인가. 답할 수 있는 사람의 기본 규칙이 이것으로 가른다 |
| `st_grants.any_requester`, `Grant.any_requester` | 기억한 승인이 누가 시킨 일에든 맞는가. 기억한 승인의 빈 `requested_by`는 언제나 이것과 함께 간다 |
| `Received.skipped_answers` | `receive`가 건너뛴 `resume`의 항목. 더는 열려 있지 않은 질문을 가리켰다 |
| `TOOL_NAME_CONFLICT`, Rust `ToolNameConflict`, Python `ToolNameConflictError` | toolset 도구의 전체 이름이 서버 도구나 클라이언트 도구와 같다 |
| `.expires_in(d)`, Python `expires_in=` | 질문의 만료. `Gate::approval(..)`, `Gate::input(..)`, `Question::new(..)`가 받는다 |
| `.remember_expires_in(d)`, Python `remember_expires_in=` | 기억한 승인의 수명. `.remember(key)` 뒤에 붙인다 |
| `Runtime`의 설정 `question_timeout` | 묻는 코드가 만료를 주지 않았을 때의 만료. 기본은 없다 |
| `NewGrant`의 `.requested_by(author)`, `.any_requester()`, `.thread(&thread)`, `.every_thread()`, `.expires_at(t)` | 질문 없이 넣는 기억한 승인이 누구의 일에, 어디서, 언제까지 맞는지. 앞의 둘 가운데 하나와 그다음 둘 가운데 하나는 반드시 준다 |

## 한국어 용어

한 가지를 한 낱말로 부른다.

| 개념 | 바꾸기 전 | 정한 말 |
| --- | --- | --- |
| digest와 압축이 만든 글 | 둘 다 "요약" | digest는 "run 요약", 압축이 만든 글은 "압축 요약". 꾸밈 없는 "요약"은 쓰지 않는다 |
| `RunHandle` | "ticket"과 "표" | "handle". "표"는 table의 뜻으로도 쓰인다 |
| `RunObserver` | "observer"와 "관찰자" | "observer" |
| 클라이언트 도구 | "화면 도구" 44곳, "클라이언트 도구" 18곳 | "클라이언트 도구". 코드의 `client_*`와 맞다. "화면"은 실행되는 곳을 말할 때만 쓴다 |
| 밖에 청한 것 전체 | "승인"이 종류 `approval`과 전체를 모두 가리킨다 | 전체는 "질문", "승인"은 `approval` 종류만 |
| agent의 키 | "이름"이라고 적은 곳이 둘 | 키는 "키", "이름"은 표시 이름만 |
| idle | "스스로 더 움직이지 않는다", "조용해지면" | "한가하다". 용어집에 넣고 `until_idle`과 묶는다 |
| 작은 run | | "감싸는 run". wire에서만 run이고 `st_runs`에는 없다고 용어집에 적는다 |
| run 중간에 붙은 화면이 먼저 받는 이벤트 | 코드 이름이 없다 | "따라잡기 이벤트". 코드 이름은 `catch_up`이다 |
| 스냅숏 | agent 스냅숏, `MESSAGES_SNAPSHOT`, `snapshot()` | 언제나 꾸밈말을 붙인다: "agent 스냅숏", "대화 스냅숏" |
| pod 사이와 agent 사이의 넘김 | "인계", "이어받기", "가져가기", `Handoff` | pod 사이는 "인계(takeover)", agent 사이는 "넘기기(handoff)" |
| test | "테스트"와 "시험" | "테스트" |
| 쓰다 만 메시지 | "중단된 메시지", "쓰다 만 메시지" | "쓰다 만 메시지". wire의 `incomplete`와 맞춘다 |
| 도구 서버에서 오는 도구 묶음(`Toolset`) | "커넥터" | "toolset". 영어로 쓴다. "커넥터"는 Agent Navigator의 개념(인스턴스에 연결한 외부 계정)에만 쓴다 |
| 기억해 둔 승인(`st_grants`, `Grant`) | 다른 프레임워크의 grant, 허락 | "기억한 승인". 묻지 않고 허용한 것은 "gate가 열었다", 사람이 한 것은 "승인"이다 |

용어집에 없는 말을 넣는다: 따라잡기 이벤트, 감싸는 run, 숨은 메시지, 시킨 사람, 줄 선 run, 열린, 한가하다,
순번, 담당, 인계, 클라이언트 도구, handle, 기억한 승인, toolset.

## 적어 둘 규칙

이름을 바꾸지 않고 한 줄로 푸는 것들이다.

- **id와 key.** SQL의 `*_key` 컬럼은 밖에서 주는 문자열이다. 대개는 API가 `*_id`라 부르고 wire가 `*Id`라 부르는
  id다(`thread_key`는 API의 `thread_id`, AG-UI의 `threadId`). `grant_key`는 묻는 코드가 고르는 키이고, API는 그것을
  `Grant.key`라 부른다. SQL의 `*_id` 컬럼은 DB 안에서만 쓰는 BIGINT다. 손으로 `WHERE thread_id = 't-1'`이라고 쓰면
  MySQL은 경고만 내고 돈다.
- **순번.** 그것 자신의 순번은 `seq`다(`st_messages.seq`와 `StoredMessage.seq`는 메시지 순번,
  `st_events.seq`와 `Frame.seq`는 이벤트 순번). 다른 것을 가리키는 `*_seq`는 메시지 순번이고, 이벤트
  순번이면 이름에 `event`가 붙는다. `last_`로 시작하면 그 순번까지 포함이다.
- **열린 것.** 문서의 "열린"은 상태 `pending`이다.
- **거절 둘.** gate가 거절한 것은 `denied`, 사람이 거절한 것은 `rejected`다. 한국어로는 둘 다 "거절"이고, 누가
  거절했는지를 붙여 쓴다.
- **Python의 키워드 인자.** "Rust 빌더의 메서드와 이름이 같다"는 글자 그대로는 참이 아니다. 여러 번
  부르는 단수 메서드가 복수 키워드 인자가 된다(`.tool`과 `tools=`). 그렇게 적는다.
- **출력부.** "아무것도 쓰지 않는다"는 "DB에 아무것도 쓰지 않는다"로 적는다.
- **인코딩.** 문서가 "인코딩"을 두 단계에 쓴다. 내부 이벤트를 AG-UI 이벤트로 바꾸는 일은 "바꾼다",
  AG-UI 이벤트를 SSE에 싣는 일은 "SSE로 싣는다"로 적고, "인코딩"은 쓰지 않는다.

## 그대로 두는 이름

| 이름 | 이유 |
| --- | --- |
| `input_through_seq` | thread가 run에게 준 것의 끝이고, 포함하는 끝이다. `st_compactions.through_seq`와 같은 꼴이다 |
| `AgentKey`, `Author`, `Gate`, `Frame`, `snapshot()`, `Store` | 각자 한 가지 뜻으로 쓰인다. 검토자가 이유를 보고서에 적었다 |
| 타입 `Subscribe` | 검토자는 `SubscribeOptions`를 제안했다. 받아들이지 않는다. `Subscribe::join().until_idle()`이 호출부에서 문장처럼 읽힌다 |
| `.instructions("..")` | 검토자는 `.instruction(..)` 하나로 줄이자고 했다. 받아들이지 않는다. 지침은 복수형으로 쓰는 것이 흔하고 Python도 `instructions=`다 |
| `Message::id(..)`, `Author::name(..)` 같은 빌더 메서드 | 검토자는 `with_` 꼴을 제안했다. 받아들이지 않는다. Rust의 빌더는 접두사 없이 쓰는 것이 관례다 |
| SQL의 꼴 | 접두사 `st_`, 복수형 테이블, `uq_`와 `ix_`와 `fk_`, 시각은 `_at`, 기한은 `_until`. 상태 값의 시제도 한 가지다 |
| "출력부", "실행부", "저장부" | 출력부는 입력도 읽지만 요구사항 번호(O, R, S)와 묶여 있고 문서가 이유를 적었다 |
| crate `stonetread-agui`와 "출력부" | transport로 바꾸지 않는다(2026-11-15에 정했다). transport는 메시지를 싣는 통로(SSE, WebSocket, stdio)만 가리키는데, 이 crate는 AG-UI 요청을 읽고 이벤트를 바꾸고 구독을 맡는, AG-UI를 아는 유일한 곳이다 |
| "숨은 메시지", "줄 선 run", "도는 run" | 한 가지 뜻으로 쓰이고 있다. 용어집에 넣는다 |
| "agent loop", `OutputSpeed` | agent loop는 모델 호출과 도구를 되풀이하는 고리를 부르는 흔한 말이다. "Runner"(후보였던 agentRunner)는 다른 프레임워크와 ag-ui-rust에서 진입점의 이름인데, 여기서 진입점은 `Runtime`이다. `OutputSpeed`는 값 하나라서 설정 타입(후보였던 StreamingConfig)으로 묶을 것이 아직 없다 |

## 정해진 것: 결정 M

표 전체를 제안대로 바꾸기로 했다. 따로 확인을 구했던 셋도 제안대로다.

- **wire의 이름(표의 10번).** `metadata.stonetread` 아래의 `author`, `messageSeq`, `incomplete`,
  `questionId`, 이벤트 이름 `stonetread.message`, activity 종류 `stonetread.question`. 웹이 지금
  `metadata.author`를 읽고 있어서(`nodeul-web/src/lib/messages.ts`), 서버가 새 이름을 내보내기 시작할 때
  웹을 함께 바꾼다. 아직 바꾸지 않았다.
- **crate 이름 둘.** `stonetread-engine`과 `stonetread-agui`. 폴더와 `Cargo.toml`을 바꿨다.
- **`ingest`.** 그 뒤에 `receive`로 다시 바꿨다(표의 4번).

시험 삼아 쓴 코드(`crates/` 아래) 안의 이름은 crate 이름 말고는 바꾸지 않았다. 그 코드는 대부분 다시
쓰기로 했고([지금 어디까지 왔나](../status.md)), 새로 쓸 때 이 표의 이름을 쓴다.

## 직관성 검토

**상태: 합의됨(2026-11-15).** `ingest`를 `receive`로 바꾼 뒤, 같은 눈으로 한 번 더 훑었다. 기준은 하나다.
문서를 읽지 않은 사람이 호출부만 보고 무슨 일인지 짐작할 수 있는가. 앞의 검토는 "틀리게 읽히는 이름"을
찾았고, 이번에는 "읽히지 않는 이름"을 찾았다. 후보 열여섯 가운데 열하나와 한국어 용어 셋을 바꾸기로 했고,
스키마와 문서에 반영했다.

### 바꾼 것

| | 바꾸기 전 | 정한 이름 | 왜 |
| --- | --- | --- | --- |
| P1 | `RunTicket`, `ticket.finished()` | `RunHandle`, `handle.wait()` | ticket은 "번호표"의 비유라 설명을 들어야 안다. 돌고 있는 일을 가리키는 것은 handle이 흔한 말이다. `finished()`는 "끝났는가"를 묻는 것처럼 읽히는데 실제로는 끝나기를 기다려 결과를 준다 |
| P2 | `until_settled()` | `until_idle()` | settled는 낯선 낱말이다. "thread가 한가해지면 닫는다"는 idle이 바로 읽힌다. 무엇을 한가하다고 보는지(도는 run, 시작할 수 있는 run, observer)는 문서가 정한다 |
| P3 | `Digest`, `RunDigest`, `digests()`, `st_runs.digest`, `purpose`의 `digest` | `SummaryPolicy`, `RunSummary`, `run_summaries()`, `st_runs.summary`, `run_summary` | digest는 해시의 뜻으로 먼저 읽히고, 한국어 문서는 이미 "run 요약"이라 부른다. 압축 쪽은 "압축 요약"이라 꾸밈말로 갈린다. `ContextPolicy`의 필드는 `run_summary`다 |
| P4 | `Pace`, `.pace(..)`, `Pace::Immediate` | `OutputSpeed`, `.output_speed(..)`, `OutputSpeed::Unlimited` | pace는 무엇의 속도인지 말하지 않는다. 글자가 화면에 나가는 속도다. 내부 컴포넌트의 이름은 [위의 표](#crate와-컴포넌트)대로 `OutputThrottle`이다 |
| P5 | `initiator`, `.initiator(..)`, `cx.initiator()` | `requested_by`, `.requested_by(..)`, `cx.requested_by()` | initiator는 딱딱한 말이고, 문서의 말은 "시킨 사람"이다. `answered_by`와 같은 꼴이 된다. 한국어도 "처음 시킨 사람"을 "시킨 사람"으로 줄였다 |
| P6 | `merge_while_running(true)` | `read_messages_while_running(true)` | merge는 프레임워크 안에서 일어나는 일(줄 선 run을 합친다)이다. 앱이 고르는 것은 "일하는 중에 온 메시지를 바로 읽는가"다. 상태 `merged`는 그대로 둔다 |
| P7 | tool call의 상태 `lost` | `unknown` | 다른 상태(`running`, `succeeded`, `failed`) 옆에서 lost는 무엇을 잃었는지 말하지 않는다. 뜻은 "결과를 알 수 없다"이고 문서도 늘 그렇게 풀어 쓴다 |
| P8 | `tick_interval`, 문서의 "tick" | `flush_interval`, "쓰기 주기" | tick은 무엇이 째깍거리는지 말하지 않는다. 모아 둔 이벤트를 DB에 쓰는 주기다 |
| P10 | `shutdown_grace` | `shutdown_timeout` | grace는 관용 표현이다. 끝낼 때 기다리는 시간의 한도라는 것은 timeout이 바로 말한다 |
| P11 | `transcript()` | `stored_messages()` | `snapshot()`과 무엇이 다른지 이름에 없다. 숨은 메시지까지 저장된 전부를 준다 |
| P12 | `ThreadAdvanced` | `ThreadUpdated` | thread가 "나아갔다"보다 "바뀌었다"가 흔한 말이다 |

### 바꾼 한국어 용어

| 바꾸기 전 | 정한 말 | 왜 |
| --- | --- | --- |
| "임대", "임대를 늘린다" | "담당"과 "담당 기한". "기한을 뒤로 미룬다" | lease를 그대로 옮긴 말이라 처음 읽으면 뜻이 오지 않는다. 문서는 이미 "run을 맡는다", "맡은 pod"라고 쓴다. 코드의 `lease_owner`, `lease_until`, `lease_duration`은 분산 시스템의 흔한 말이라 그대로 둔다 |
| "앞머리" | "따라잡기 이벤트" | 지은 말이었다. 도는 run의 중간에 붙은 화면이 지금 상태를 따라잡도록 먼저 받는 이벤트다. 코드 이름은 `catch_up`이다 |
| "조용하다" | "한가하다" | `until_idle`에 맞춘다 |

### 후보였지만 바꾸지 않은 것

| | 이름 | 후보였던 것 | 남긴 이유 |
| --- | --- | --- | --- |
| P9 | `Gate::Open`, Python `Gate.open()` | `Gate::Allow` | 지금 이름으로 둔다 |
| P13 | `.data(app_state)`, `cx.data::<T>()` | `.app_data(..)` | 지금 이름으로 둔다 |
| P14 | 타입 `Author`를 시킨 사람과 답한 사람에도 쓴다 | `Participant` | 지금 이름으로 둔다 |
| P15 | `Received.continued` | `Received.resumed_run` | 지금 이름으로 둔다 |
| P16 | `#[tool(idempotent)]` | `#[tool(safe_to_retry)]` | idempotent는 백엔드 개발자에게 익숙하다 |

### 살펴보고 남긴 것

| 이름 | 이유 |
| --- | --- |
| `Subscribe::join()`, `after(seq)`, `beginning()` | 대화에 "들어간다"는 join이 자연스럽다. 셋이 나란히 있으면 뜻이 갈린다 |
| `AgentResolver`, `ContextSource`, `RunObserver` | 각자 하는 일을 말한다. `ContextSource`의 `before_run`과 `RunObserver`의 `run_finished`가 언제 불리는지를 말한다 |
| `append()`, `snapshot()`, `submit_tool_results()` | 흔한 말이다. `snapshot`은 AG-UI의 말과 같다 |
| `post_question`, `read_skill`, `starts_after`, `client_tool_timeout`, `max_concurrent_runs`, `max_steps` | 이미 풀어 쓴 이름이다 |
| SQL의 `write_seq`, `lease_owner`, `continues_run_id`, `read_by_run_id`, `st_observer_outbox` | 앱 개발자가 보지 않는 이름이고, 스키마의 주석이 뜻을 적는다 |
| 내부 컴포넌트 `ThreadProjection`, `EventTailer`, `EventTranslator` | 내부 이름이다. `Digester`는 `RunSummarizer`로 따라 바꿨다 |

## 검토자가 확인하지 못한 것

- 사용 예가 없는 API(지금의 `last_event_seq()`, `watch()`, `run_summaries(RunSummaryQuery)`, `append()`)는 이름만 보고 판단했다.
  `append()`가 돌려주는 수가 어느 순번인지 문서에 없다.
- `Store` trait의 메서드 이름은 문서에 없어서 보지 않았다.
- 시험 삼아 쓴 코드(`crates/` 아래)는 검토하지 않았다.
- StoneTread의 step과 AG-UI의 `STEP_STARTED`가 같은 것인지 적힌 곳이 없다.
- 다른 프레임워크의 낱말은 기억에 기댔다.
