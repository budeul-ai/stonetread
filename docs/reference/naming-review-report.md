# 이름 검토 보고서 (원문)

설계를 쓰지 않은 검토자가 2026-11-15에 쓴 원문이고, 고치지 않고 그대로 둔다. 문서는 이 폴더의 뿌리에서 본
경로로, 확장자 없이 가리킨다(`design/api`는 `design/api.md`, `index`는 `README.md`). 지적을 하나씩 판단한
결과는 [이름 검토](../design/naming.md)에 있다.

2026-11-15. 구현 전에 이름만 본 검토다. 동작, 트랜잭션, 프로토콜 선택은 보지 않았다.

읽은 것: `0001_init.sql` 전체, `design/api`, `design/overview`, `design/runtime`, `design/output`,
`design/storage`, `design/memory`, `design/mid-run-input`(제안), `index`, 예제 8개 전부, `@ag-ui/core`
1.0.2의 타입 정의(`version-*.d.ts`), `@ag-ui/encoder`와 `@ag-ui/client`의 선언.

문서는 문서 폴더의 뿌리에서 본 경로로, 확장자 없이 가리킨다(`design/api`, `examples/server`). 문서가
`docs/src/content/docs/`에서 `docs/`로 옮겨 가도 그대로 맞는다.

표시는 둘이다. **[확인]** 은 그 이름이 쓰이는 자리(스키마, API 표, 예제의 호출부)를 읽고 내린
판단이다. **[인상]** 은 사용 예가 없거나 한 곳뿐이어서 이름만 보고 내린 판단이다.

다른 프레임워크와 시스템(ADK, LangGraph, OpenAI Agents SDK, CopilotKit, LangSmith, tokio, Kafka,
Mesos)의 낱말은 기억에 기대어 적었고 이번에 다시 찾아보지 않았다. AG-UI의 낱말은 타입 정의에서 직접
읽었다.

문서가 검토 중에도 고쳐지고 있어서 줄 번호 대신 파일과 절 이름으로 가리킨다. "문서 N곳"은
`design/`, `examples/`, `index`에서 센 수다.

---

## 고쳐야 하는 이름

나쁜 순서다. 1~9는 나중에 바꾸기 비싼 것(SQL, 공개 API, wire, 저장되는 값)이고 읽는 사람이 틀린
결론에 닿는다. 10~17은 고치는 편이 낫지만 급하지 않다. 18은 제안 문서(`design/mid-run-input`)의
이름이고, 19와 20은 묶음이다.

### 1. `st_runs.parent_run_id`, 산문의 "부모" **[확인]**

- **나오는 곳.** SQL 컬럼 `st_runs.parent_run_id`(주석: "The run whose interrupted step this one
  carries on"), 색인 `ix_runs_parent`, 외래 키 `fk_runs_parent`. 산문 "물은 run을 부모로 적는다":
  `design/runtime`(이어 가는 run이 물려받는 것), `examples/tools`, `examples/client-tools`,
  `design/mid-run-input`.
- **잘못 내리는 결론.** AG-UI 1.0.2의 `parentRunId`는 다른 뜻이다. 타입 정의의 주석은 "The run that
  spawned this one, when an agent invokes another agent as a separate run rather than as a subagent
  within one"이다. 곧 agent가 다른 agent를 부른 관계다. StoneTread의 `parent_run_id`는 승인이나 화면
  도구로 끊긴 단계를 이어 가는 관계다. 그래서 읽는 사람은 (1) 이 컬럼을 `RUN_STARTED.parentRunId`로
  그대로 내보내도 된다고 보고, (2) `Handoff` 관찰자가 시작한 run(AG-UI가 말하는 바로 그 경우)을
  `parent_run_id`로 찾으려 한다. 그 run에는 부모가 없다. LangSmith 같은 추적 도구에서도 parent run은
  호출 트리의 위쪽이다. `design/review`의 "하위 agent는 부모 run 안에서 돌아야 한다"는 이미 그 뜻으로
  "부모"를 쓰고 있어서, 문서 안에서도 두 뜻이다.
- **제안.** `continues_run_id`. 색인과 외래 키도 `ix_runs_continues`, `fk_runs_continues`. 산문은
  "물은 run을 부모로 적는다" 대신 "어느 run을 이어 가는지 적는다". `Accepted.continued`와 한국어
  "이어 가는 run"이 이미 같은 줄기다. "parent"는 AG-UI의 뜻으로 비워 둔다.
- **대안.** `resumes_run_id`. AG-UI의 "resume"과 맞지만, 화면 도구의 결과로 이어 가는 run은 AG-UI에서
  resume이 아니라 "ordinary new run"이라 절반만 맞는다.
- **범위.** SQL 3줄, 산문 4곳.

### 2. `Outcome`과 `RunStatus`의 낱말이 다르다 **[확인]**

- **나오는 곳.** `design/api`의 "메시지, run, 구독". `Outcome`은 `Success`, `Interrupt(..)`,
  `Cancelled`, `Failed(..)`. `RunStatus`와 `st_runs.status`는 `succeeded`, `interrupted`, `cancelled`,
  `failed`. Python은 둘 다 문자열이다. 예제에서 `result.outcome == "success"`,
  `run.outcome != "success"`, `waiting.status == "queued"`가 나란히 쓰인다(문서 5개 파일 14곳).
- **잘못 내리는 결론.** 끝난 상태를 가리키는 낱말이 한 벌이라고 보고 `result.outcome == "succeeded"`
  나 `ticket.status == "success"`라고 쓴다. Python에서는 문자열 비교라 오류 없이 언제나 거짓이다.
  `Handoff`의 `if run.outcome != "success": return`에 오타가 나면 넘기기가 조용히 한 번도 일어나지
  않는다.
- **제안.** `Outcome`을 상태의 낱말로 맞춘다: `Succeeded`, `Interrupted(interrupts)`, `Cancelled`,
  `Failed(error)`. Python도 `"succeeded"`, `"interrupted"`. wire의 `outcome.type`은 AG-UI의
  낱말(`success`, `interrupt`, `cancelled`) 그대로 두고, 바꾸는 일은 `EventEncoder`가 한다. `Failed`는
  원래 AG-UI의 outcome이 아니므로 `Outcome`은 이미 AG-UI의 집합이 아니다.
- **대안.** `Outcome`을 AG-UI의 낱말로 두되 그렇다고 적고, Python에서 문자열 대신 enum
  (`Outcome.SUCCESS`)을 쓴다. 오타가 조용히 지나가지 않는다.
- **범위.** `design/api` 한 절과 예제 5개. 프로토타입의 `Outcome`.

### 3. 오류 코드 넷: `MODEL`, `STORE`, `STEP_LIMIT`, `THREAD_ARCHIVED` **[확인]**

- **나오는 곳.** `design/api`의 오류 표, `examples/testing`("모델 오류(`MODEL`)"), `design/runtime`,
  `examples/operations`. 값은 `st_runs.error_code`에 저장되고 `RUN_ERROR`로 클라이언트에 나간다.
- **잘못 내리는 결론.**
  - `MODEL`, `STORE`. 문서의 규칙("Rust의 변형과 Python의 하위 클래스는 코드를 PascalCase로 쓴
    이름")을 그대로 따르면 Python 예외 클래스가 `Model`, `Store`가 된다. `except Store:`는 저장소
    (`Store` trait, `MysqlStore`)를 잡는 것처럼 읽힌다. 다른 코드는 모두 조건을 말하는데(`..._NOT_FOUND`,
    `..._NOT_PENDING`) 이 둘만 부품 이름이다.
  - `STEP_LIMIT`과 `TOO_MANY_ATTEMPTS`. 같은 종류(한도를 넘음)인데 꼴이 다르다. `max_steps`와
    `max_attempts`가 짝인 것처럼 코드도 짝이어야 한 쪽을 보고 다른 쪽을 짐작한다.
  - `THREAD_ARCHIVED`. 설명이 "보관했거나 지운 thread"다. 지운 thread에서 "ARCHIVED"를 받은 사람은
    보관을 풀면 된다고 본다.
- **제안.** `MODEL_FAILED`, `STORE_FAILED`, `TOO_MANY_STEPS`, 그리고 `THREAD_ARCHIVED`는 보관에만 쓰고
  `THREAD_DELETED`를 따로 둔다.
- **대안.** 보관과 삭제를 한 코드로 두려면 `THREAD_CLOSED`.
- **범위.** 문서 4개 파일 9곳. 저장되고 wire로 나가는 값이라 배포 뒤에는 바꾸기 어렵다.

### 4. `Runtime::accept`와 `Accepted` **[확인]**

- **나오는 곳.** 공개 메서드와 그 반환 타입. `design/api`, `design/overview`, `design/runtime`, `design/output`,
  예제 대부분(문서 11개 파일 65곳).
- **잘못 내리는 결론.** 승인이 중심에 있는 API에서 `accept`는 `reject`의 짝으로 읽힌다. 같은 API에
  `Answer::approve`, `Answer::reject`, 상태 `approved`, `rejected`가 있다. `runtime.accept(thread, input,
  by=me)`를 처음 본 사람은 "이 사람이 무언가를 승인한다"로 읽을 수 있다. 실제로는 AG-UI 요청을 통째로
  받아 새 메시지, 승인 답, 화면 도구 결과를 저장하고 아무것도 판단하지 않는 일이다.
- **제안.** `ingest` / `Ingested`. "받아서 저장하고, 누가 답할지는 정하지 않는다"가 낱말에 들어 있다.
- **대안.** `accept_input`(Python은 `accept_request`). 메서드 하나만 바뀌고 `Accepted`는 남는다.
- **범위.** 문서 11개 파일. 코드에는 아직 없다.

### 5. 받는 것을 말하지 않는 빌더 옵션 **[확인]**

같은 API 안에 `.tool(x)` / `.tools([..])`, `.observer(name, x)`처럼 "이름이 받는 것을 말하는" 옵션이
있어서, 아래 것들은 그 규칙으로 짐작하면 틀린다.

| 지금 | 실제로 받는 것 | 읽는 사람이 짐작하는 것 | 제안 | 범위 |
| --- | --- | --- | --- | --- |
| `.agents(resolver)`, `agents=Instances(db)` | `AgentResolver` 하나 | agent의 목록. `.tool`/`.tools`가 그렇기 때문이다 | `.agent_resolver(r)` / `agent_resolver=`. Python의 `agents=[..]`는 목록만 받는다 | 문서 6개 파일 12곳 |
| `.context(source)`, `context=[..]` | `ContextSource` | 앱이 넣는 context 객체. OpenAI Agents SDK와 LangGraph의 `context`가 그 뜻이다(여기서는 `.data()`). AG-UI의 `RunAgentInput.context`와도 겹친다 | `.context_source(s)` / `context_sources=[..]`. trait 이름과 같다 | `design/api`, `examples/memory` 7곳 |
| `.worker("pod-1")`, `worker=` | 이 프로세스의 이름 | worker를 하나 더한다, 또는 worker의 수 | `.worker_name(..)` / `worker_name=` | 문서 5개 파일 11곳 |
| `max_runs` | 이 프로세스가 **동시에** 돌리는 run의 수 | run의 총 한도, thread마다의 한도 | `max_concurrent_runs` | 문서 5개 파일 12곳 |
| `.summarizer("qwen3.6-flash")` | 모델의 이름 | 요약기 구현(`Compactor`, `Compaction::custom`이 따로 있다) | `.summary_model(..)` | 문서 3개 파일 5곳 |

`worker`는 SQL 컬럼이기도 하다. `st_runs`에서 `agent_key`, `initiator` 옆에 놓인 `worker`는 여러
agent를 다루는 프레임워크에서 "일하는 agent"로 읽힐 수 있다(orchestrator와 worker). 컬럼은
`lease_owner`를 제안한다. `lease_until`과 짝이 되고, 무엇의 주인인지가 이름에 있다. 대안은 컬럼을
`worker`로 두고 옵션만 `worker_name`으로 바꾸는 것이다. 산문은 "pod", SQL 주석은 "process", 이름은
"worker"라서 지금은 한 가지를 세 낱말로 부른다.

### 6. `after`가 세 가지를 가리킨다 **[확인]**

- **나오는 곳.** `RunRequest::after(run_id)`(이 run이 끝난 뒤에 시작), `Subscribe::after(seq)`(이
  이벤트 다음부터), HTTP의 `?after=`. Python은 겹쳐서 `after_run=`으로 따로 지었다. `design/api`,
  `design/runtime`, `examples/multi-agent`.
- **잘못 내리는 결론.** 서버 핸들러 하나에 `RunRequest::..after(&search.run_id)`와
  `Subscribe::after(seq)`가 함께 나온다. 그리고 `after_run`은 `ContextSource::before_run`의 짝처럼
  보인다. 하나는 "이 run이 시작하기 전에 불리는 hook"이고 하나는 "저 run이 끝난 뒤에 시작하라"는
  옵션이라 아무 관계가 없다. Rust와 Python의 이름이 다른 것도 문서의 규칙("Python의 키워드 인자는
  Rust 빌더의 메서드와 이름이 같다")을 깬다.
- **제안.** run 쪽을 `starts_after(run_id)` / `starts_after=`로 바꾼다. 두 언어에서 같고, `before_run`의
  짝으로 읽히지 않는다. 구독의 `after(seq)`는 그대로 둔다.
- **대안.** `wait_for(run_id)`. 다만 호출이 기다리는 것처럼 읽힌다.
- **범위.** 제안 단계의 기능이라 문서 3개 파일 7곳뿐이다.

### 7. `st_interrupts`, `Interrupts`, `INTERRUPT_NOT_PENDING`: interrupt가 아닌 것까지 가리킨다 **[확인]**

- **나오는 곳.** 테이블 `st_interrupts`와 컬럼 `interrupt_key`, `kind ENUM('approval', 'input',
  'client_tool')`, 색인 `ix_interrupts_open`. 컴포넌트 `Interrupts`(`design/overview`). 오류 코드
  `INTERRUPT_NOT_PENDING`과 `InterruptNotPending`(`design/api`, `examples/tools`, `examples/testing`).
  `design/mid-run-input`의 제안은 이 테이블에 `blocking`과 run을 멈추지 않는 질문을 더한다.
- **이 테이블이 담는 것.** 아래 넷이고, AG-UI의 interrupt는 위의 둘뿐이다.

  | 행 | 무엇을 멈추는가 | wire에서 | 답이 오는 길 |
  | --- | --- | --- | --- |
  | 승인(`approval`) | run이 interrupt로 끝난다 | AG-UI interrupt | 요청의 `resume` |
  | 기다리는 질문(`input`. `Gate::input`, `ask_user(wait=true)`) | run이 interrupt로 끝난다 | AG-UI interrupt | 요청의 `resume` |
  | 화면 도구 호출(`client_tool`) | run은 `succeeded`로 끝나고, 그 agent의 다음 run이 기다린다 | 결과 없는 tool call. AG-UI는 "frontend tool call", `pendingToolCallIds`라 부른다 | 다음 요청의 tool 메시지 |
  | 기다리지 않는 질문(제안) | 아무것도 멈추지 않는다 | activity 메시지 | 사람의 메시지(`metadata.answerTo`)나 `answer()` |

- **잘못 내리는 결론.** "pending인 `st_interrupts` 행이 있다 = run이 interrupt로 끝났다 = wire에
  interrupt가 나갔다"라고 본다. 아래 두 행에서는 틀린다. 공개 API는 "interrupt"를 AG-UI의 뜻 그대로
  쓴다(`Outcome`의 interrupt 변형, `result.interrupts`. 화면 도구 호출은 `result.client_calls`로 따로
  준다). 테이블, 컴포넌트, 오류 코드만 더 넓은 뜻이다. 제안이 들어오면 `blocking = 0`인 행은 "아무것도
  멈추지 않는 interrupt"가 되고, 기다리지 않는 질문에 두 번 답한 사람은 interrupt가 아닌 것을 두고
  `INTERRUPT_NOT_PENDING`을 받는다.
- **판단.** 제안(결정 G1)이 들어오면 셋 다 맞지 않는 이름이다. 들어오지 않아도 `client_tool` 행
  때문에 테이블과 컴포넌트의 이름은 반만 맞는다. 지금 이름이 그대로 맞는 경우는 하나뿐이다: 제안을
  넣지 않고, 화면 도구 호출도 AG-UI의 `reason: "tool_call"` interrupt로 내기로 정할 때다(확인 대기
  중인 결정).
- **제안.** 네 행에 공통인 것은 "밖에 묻고 답 하나를 받는다"이다. 문서가 이미 그것을 "질문"과 "답"
  이라 부른다: 용어집의 "run이 사람에게 남긴 질문", 오류 표의 "이미 답한 질문", 제안의 "기다리는
  질문"과 "기다리지 않는 질문", 타입 `Question`과 `Answer`. AG-UI도 frontend tool call을 "for the
  application to answer"라고 적는다. 그래서 넓은 뜻에는 **question**을 쓰고, **interrupt**는 wire에
  AG-UI interrupt로 나가는 것(사람에게 묻고 run을 멈춘 질문)에만 쓴다. 이 이름의 약한 곳은 화면 도구
  호출이다. 사람에게 묻는 것이 아니라서 "질문"이 조금 어색하다.

  | 지금 | 제안 |
  | --- | --- |
  | `st_interrupts` | `st_questions` |
  | `interrupt_key` | `question_key` |
  | `ix_interrupts_open`과 나머지 키, 색인, 외래 키 | `ix_questions_pending`과 `..._questions_...` |
  | 컴포넌트 `Interrupts` | `Questions` |
  | `INTERRUPT_NOT_PENDING`, `InterruptNotPending` | `QUESTION_NOT_PENDING`, `QuestionNotPending` |
  | 타입 `Interrupt`, `Outcome`의 interrupt 변형, `result.interrupts`, wire의 `outcome.type = "interrupt"` | 그대로 둔다 |

  테이블을 바꾼다면 컬럼도 한 벌로 맞출 수 있다: `ask`는 `body`, `response`는 `answer`,
  `resolved_by`와 `resolved_at`은 `answered_by`와 `answered_at`, 상태 `resolved`는 `answered`. 제안이 적은
  카드의 상태("열림, 답함, 만료, 취소")와 같은 낱말이 되고, API의 `Answer`와도 한 줄기가 된다. AG-UI의
  `ResumeEntry.status = "resolved"`는 주석이 스스로 "answered"라고 풀이한다.
- **대안.** `st_asks`. `ask_user`, `cx.ask`, 컬럼 `ask`와 줄기가 같고 화면 도구 호출에는 더 잘 맞는다.
  다만 명사로는 낯설고 한국어 "질문"과 한 낱말로 이어지지 않는다. 오류 코드의 대안은
  `QUESTION_CLOSED`다. 산문의 "질문은 닫힌다"와 맞지만 상태 값 `pending`에서는 멀어진다.
- **함께.** "열린"과 "pending"이 같은 것임을 용어집에 적는다(AG-UI 클라이언트도
  `pendingInterrupts`다). `design/storage`에 한 줄을 둔다: "AG-UI의 interrupt는 `st_questions`의 행
  가운데 사람에게 묻고 run을 멈춘 것이다."
- **범위.** SQL의 테이블 이름, 컬럼 `interrupt_key`, 키와 색인 4개, 외래 키 2개. `st_tool_calls`의
  주석. `design/storage`, `design/overview`, `design/api`의 오류 표, 예제 2개의
  `InterruptNotPending`. 컬럼까지 맞추면 컬럼 넷과 상태 값 하나가 더 든다.

### 8. `st_run_observers`와 `claimed_until` **[확인]**

- **나오는 곳.** 테이블과 그 컬럼. `design/storage`의 표와 "observer" 절.
- **잘못 내리는 결론.** `st_run_observers`는 "run에 등록된 observer의 목록"으로 읽힌다. 실제로는
  아직 알리지 못한 것의 목록이고, 알리면 행이 지워진다. 2차 초안의 이름 `st_run_outbox`가 성질을 더
  잘 말했다. `claimed_until`은 주석대로 두 뜻이다: 전달 중에는 맡은 기한, 실패한 뒤에는 다음 시도
  시각. 아무도 맡지 않은 행에 "claimed"가 적혀 있게 된다.
- **제안.** 테이블은 `st_observer_outbox`. 컬럼은 `next_attempt_at`. 두 경우 모두 "이 시각이 되면
  누구든 다시 시도해도 된다"로 참이다. 색인 이름은 이미 `ix_run_observers_due`라서 뜻이 맞는다.
- **대안.** 테이블 `st_observer_deliveries`, 컬럼 `due_at`.
- **범위.** SQL의 테이블 하나. `design/storage` 3곳.

### 9. wire에 나가는 이름: `CUSTOM`의 `message`, `metadata.author` / `seq` / `truncated` **[확인]**

- **나오는 곳.** `design/output`의 "run이 아닌 소식"과 표준 클라이언트 표, `examples/multi-agent`,
  `examples/operations`, `design/mid-run-input`(`metadata.answerTo`). 웹의 `src/lib/messages.ts`가 이미
  `metadata.author`를 읽는다.
- **잘못 내리는 결론.**
  - `CUSTOM` 이벤트의 이름이 `message`다. AG-UI에서 custom 이벤트의 이름은 앱과 다른 미들웨어가 함께
    쓰는 열린 자리라서, 가장 흔한 낱말 하나를 프레임워크가 차지하면 부딪친다.
  - `metadata`는 열쇠가 열린 주머니이고 앱도 쓴다. AG-UI는 자기 몫을 `ag-ui`라는 열쇠 하나 아래에
    두기로 했다(`Metadata` 타입의 주석: "The key ag-ui is reserved for the protocol's own use").
    StoneTread는 `author`, `seq`, `truncated`, 그리고 제안의 `answerTo`를 맨 위에 흩어 놓는다.
  - `metadata.seq`는 메시지 순번이다. 같은 웹 클래스가 `lastSeq`로 들고 `?after=`로 보내는 것은 이벤트
    순번이다. 둘 다 그냥 "seq"라서 웹 개발자가 메시지의 `metadata.seq`를 `after`로 보낼 수 있다.
  - `truncated`는 길이 때문에 잘린 것으로 읽힌다(`Digest::cut`이 실제로 길이로 자른다). 여기서는
    중지나 인계로 쓰다 만 것이고, 화면의 말은 "중단됨"이다.
- **제안.** 이벤트 이름은 `stonetread.message`. metadata는 `metadata.stonetread` 아래에 모으고 그
  안에서 `author`, `messageSeq`, `incomplete`로 한다. 제안 문서의 `answerTo`와 activity 종류
  `question`도 같은 자리의 이름이다(18번).
- **대안.** 맨 위에 두되 프레임워크가 쓰는 열쇠를 한 곳에 적어 예약하고, `seq`만 `messageSeq`로
  바꾼다.
- **범위.** `design/output`, 예제 2개, 웹의 `src/lib/messages.ts`. wire 계약이라 웹과 함께 바꿔야 한다.

### 10. 순번의 이름: `st_threads.message_seq` / `event_seq`, `event_floor`, `head()` **[확인, `head`는 인상]**

- **나오는 곳.** SQL 컬럼. `design/storage`, `design/output`, `examples/operations`. `head()`는 `design/api`의 표에만
  있다.
- **잘못 내리는 결론.**
  - `st_threads.message_seq`는 "마지막으로 내준 순번"이라는 카운터인데, `st_tool_calls.message_seq`는
    메시지 하나를 가리키는 참조다. 같은 이름이 두 구실을 한다. `st_runs`는 같은 종류의 값을
    `last_event_seq`라고 부른다.
  - `event_floor`. floor는 보통 "쓸 수 있는 가장 낮은 값"으로 읽힌다. 여기서는 "이 순번까지 지웠다"라서
    남아 있는 첫 이벤트는 floor + 1이다. 하나 차이로 틀리기 쉽다.
  - `head()`. 로그의 head는 사람마다 앞(`head` 명령)과 뒤(git의 HEAD)로 갈린다. 메시지 순번인지 이벤트
    순번인지도 이름에 없다.
- **제안.** `st_threads.last_message_seq`, `st_threads.last_event_seq`, `st_threads.last_pruned_event_seq`,
  `Runtime::last_event_seq(&thread)`. "last_"로 시작하면 모두 "그 순번까지 포함"이다.
- **대안.** `event_floor`는 이 스키마의 다른 경계(`input_through_seq`, `through_seq`)를 따라
  `pruned_through_event_seq`.
- **함께 적을 규칙.** 지금 스키마는 "꾸밈 없는 `*_seq`는 메시지 순번, 이벤트 순번은 언제나 `event`를
  붙인다"를 이미 지킨다(`input_through_seq`, `through_seq`, `result_seq` / `first_event_seq`,
  `last_event_seq`). 파일 머리의 규칙에 한 줄로 적으면 `input_through_seq`가 어느 순번인지 묻지 않게
  된다.
- **범위.** SQL 3개 컬럼과 주석, `design/storage`의 표, `design/output`, `examples/operations`.

### 11. `st_runs.writes` **[확인]**

- **나오는 곳.** SQL 컬럼과 파일 머리의 규칙. `design/storage`의 "쓰기 확인", `design/runtime`, `design/overview`
  (`RunWriter`).
- **잘못 내리는 결론.** 복수 명사 하나라서 통계(쓴 횟수)로 읽힌다. 통계는 무시하거나 초기화해도
  되는 값이다. 실제로는 쓰는 쪽이 기대한 값과 맞아야만 쓸 수 있는 확인용 번호이고, `attempt`와 짝이다.
- **제안.** `write_seq`. Kafka의 idempotent producer가 같은 짝을 epoch와 sequence라고 부른다.
  `attempt`가 epoch, 이것이 sequence다. 한국어는 "쓰기 횟수" 대신 "쓰기 번호".
- **대안.** `write_count`. 통계처럼 읽히는 것은 남지만 복수 명사보다는 낫다.
- **범위.** SQL 2곳, 산문 4개 파일.

### 12. `watch(threads) -> Activity`, Python의 `Moved` **[인상]**

- **나오는 곳.** `design/api`의 표 두 줄. 예제에는 없다.
- **잘못 내리는 결론.** `Activity`는 AG-UI의 낱말이다(`ActivityMessage`, `ACTIVITY_SNAPSHOT`,
  `st_messages.role = 'activity'`, 프로토타입 `stonetread-core`의 `Activity` 구조체). 같은 crate에서
  "thread가 움직였다는 알림의 스트림"을 또 `Activity`라고 부르게 된다. `Moved`는 thread가 다른 곳으로
  옮겨졌다는 뜻으로 읽힌다. Rust와 Python이 같은 것을 다른 낱말로 부르는 것도 규칙 밖이다.
- **제안.** 스트림은 `ThreadWatch`, 항목은 두 언어 모두 `ThreadAdvanced`.
- **대안.** 항목을 `ThreadChanged`.
- **범위.** `design/api` 두 줄.

### 13. 단위가 보이지 않는 인자 **[확인]**

호출부만 보고는 숫자가 무엇인지 알 수 없다. 예제에 주석이 붙어 있어야 읽힌다.

| 지금 | 숫자의 뜻 | 제안 |
| --- | --- | --- |
| `Pace::steady(40)`, `Pace.steady(40)` | 초당 글자 수. 프로토타입의 매개변수 이름은 `chars_per_second`다 | `Pace::chars_per_sec(40)`. `ModelSpec`에 붙으면 `pace`가 요청 한도처럼 읽히는 것도 함께 풀린다 |
| `Digest::cut(400, 800)` | 요청 400자, 답 800자 | `Digest::cut().request_chars(400).answer_chars(800)`, Python `Digest.cut(request_chars=400, answer_chars=800)` |
| `Compaction::auto().trigger(0.8)` | context window의 비율 | `.trigger_at(0.8)` 또는 `.trigger_ratio(0.8)` |
| `.lease(d)`, `.tick(d)` | 길이와 주기. 다른 옵션은 `client_tool_timeout`, `shutdown_grace`처럼 무엇의 시간인지 말한다 | `lease_duration`, `tick_interval` |

`Pace`와 `Pacer`라는 타입 이름은 괜찮다. 문제는 생성자다.

### 14. `Runtime`과 `stonetread-runtime` **[확인]**

- **나오는 곳.** `design/overview`의 그림과 crate 표. 타입 `Runtime`은 crate `stonetread`에 있고 "앱이
  들고 있는 유일한 것"이다. crate `stonetread-runtime`은 실행부(스케줄러와 agent loop)이고 "AG-UI와
  SQL을 모른다". 새 그림의 영어 상자 이름도 "runtime"이다.
- **잘못 내리는 결론.** `Runtime`이 `stonetread-runtime`에 있다고 본다. 그리고 "runtime은 AG-UI를
  모른다"와 "`Runtime::accept`가 AG-UI 요청을 받는다"가 함께 적혀 있게 된다.
- **제안.** crate를 `stonetread-engine`으로. 그림의 상자도 "engine". 앱이 쓰는 `Runtime`과 한국어
  "실행부"는 그대로 둔다. `design/api`의 "엔진은 Rust 하나이고 표면이 둘이다"는 "구현은 Rust 하나"로
  고친다.
- **대안.** `stonetread-scheduler`는 agent loop를 빠뜨리고, `stonetread-runner`는 ag-ui-rust의
  `Runner`(쓰지 않기로 한 것)와 겹친다.
- **범위.** crate 디렉터리 하나, `design/overview`, `status`. 앱은 `stonetread`만 의존하므로 밖으로
  새지 않는다.

### 15. `st_messages.audience` **[확인, 약한 주장]**

- **나오는 곳.** SQL 컬럼과 unique 키. `design/api`와 예제의 `StoredMessage.audience`(문서 4개 파일
  5곳).
- **잘못 내리는 결론.** audience는 보통 사람을 가리킨다. 바로 옆에 `visible`(사람이 보는가)이 있어서
  "어느 사람이 볼 수 있는가"로 읽기 쉽다. 실제로는 agent 키 하나이고 `''`가 "모두"다. 이 스키마에서
  agent 키를 담는 다른 컬럼은 모두 `agent_key`다.
- **제안.** `for_agent_key`, API에서는 `for_agent`.
- **대안.** 그대로 두고 주석과 API 문서의 타입에 "agent 키"를 적는다. JWT의 `aud`처럼 "누구를 위한
  것인가"라는 뜻은 맞다.
- **범위.** SQL 3곳, 문서 5곳.

### 16. `ClientResult`와 클라이언트 도구의 낱말들 **[확인]**

- **나오는 곳.** `design/api`, `examples/client-tools`. `client_tools`(정의), `client_calls`(호출),
  `ClientResult`(결과), `submit_tool_results`(제출).
- **잘못 내리는 결론.** Rust에서 `XxxResult`는 대개 `Result`의 별칭이다. 같은 API의
  `ToolResult<String>`과 `stonetread::Result<T>`가 실제로 그렇다. `ClientResult`는 별칭이 아니라 값
  이다. 그리고 네 이름의 줄기가 `client_tools` / `client_calls` / `Client..` / `..tool_results`로 조금씩
  다르다.
- **제안.** `ClientToolResult`, `client_tool_calls`. `submit_tool_results`는 그대로 둔다.
- **대안.** 결과 타입을 `ToolOutput`으로. `Result`라는 낱말을 피한다.
- **범위.** 문서 3개 파일 17곳.

### 17. 내부 컴포넌트 `ThreadView`, `Follower` **[확인: 산문과의 충돌, 나머지는 인상]**

- **`ThreadView`.** 이벤트 기록을 접어 "지금 무엇이 열려 있는가"를 계산하는 것이다. 그런데 문서는
  "agent가 본 thread"를 다른 뜻으로 여러 번 쓴다: `ContextBuilder`의 "agent 한 명의 눈으로 본",
  `st_compactions`의 주석 "that agent's view of the thread". 이름만 보면 `ThreadView`가 그것이다.
  제안은 `ThreadProjection`(이벤트 기록을 접은 것을 가리키는 흔한 말), 대안은 `OpenState`.
- **`Follower`.** 분산 시스템에서 follower는 leader를 따르는 복제본이다. "모든 pod가 같고 서로를
  모른다"는 설계에서 이 이름은 없는 역할을 암시한다. 제안은 `EventTailer`, 대안은 `LogReader`.
- **범위.** `design/overview`와 `design/output`뿐이다. 내부 이름이라 싸다.

### 18. 제안 문서 `design/mid-run-input`의 이름 **[확인: 문서 전체. 호출부의 예는 없다]**

기다리지 않는 질문과, 도는 run이 단계 사이에 새 입력을 읽는 제안이다. 그 문서가 이름을 이 검토에
넘겼다. 테이블과 컴포넌트와 오류 코드의 이름은 7번에 적었다.

| 이름 | 어디에 | 판단 | 제안 |
| --- | --- | --- | --- |
| `delivered_run_id` | `st_interrupts`의 새 컬럼. 답을 읽은 run | **고친다.** "전달된 run의 id"로 읽힌다. 이 스키마에서 deliver는 observer에게 알리는 일과 화면에 내보내는 일에 쓰인다. 문서의 동사는 처음부터 끝까지 "읽는다"이다 | `read_by_run_id`. 누가 답했는지를 적는 `resolved_by`(7번대로라면 `answered_by`)와 꼴이 같다. 대안은 같은 제안의 `merged_into_run_id`처럼 전치사를 넣은 `delivered_to_run_id` |
| `cx.ask(Question)`, `ctx.ask` | 도구 안에서 기다리지 않고 묻는 API | **고치는 편이 낫다. [인상]** `cx.ask(q).await`는 답을 돌려주는 것으로 읽힌다. 실제로는 바로 돌아오고 답은 나중에 사람의 메시지로 온다. 기다리는 쪽은 `Gate::input`이라서 `ask`라는 이름만으로는 어느 쪽인지 알 수 없다 | `cx.post_question(Question)`. 대안은 이름을 두고 돌려주는 값으로 말하는 것이다(질문의 id) |
| `metadata.answerTo` | 사람의 메시지에 싣는 질문의 id | **고치는 편이 낫다.** 값이 무엇의 id인지 이름에 없다. AG-UI는 답하는 쪽이 답하는 대상의 id를 싣는다: tool 메시지의 `toolCallId`, `ResumeEntry`의 `interruptId` | 9번의 자리에 `metadata.stonetread.questionId`. 대안은 `answerTo`를 두고 값의 종류를 문서에 적는 것이다 |
| activity 종류 `question` | 질문 카드의 activity 메시지 | **고치는 편이 낫다.** activity의 종류는 앱과 함께 쓰는 열린 자리다. 9번의 `CUSTOM` 이름과 같은 문제다 | `stonetread.question`. 카드의 상태 낱말은 SQL의 상태 값과 같게 한다 |
| `wait` | `ask_user`의 인자. 모델이 고른다 | **괜찮다.** `wait=false`는 "답을 기다리지 않는다"로 읽힌다. 무엇을 기다리는지까지 적으면 더 분명하다 | 그대로, 또는 `wait_for_answer` |
| `blocking` | `st_interrupts`의 새 컬럼 | **괜찮다.** 형용사 하나인 다른 boolean(`visible`, `estimated`)과 꼴이 같고, 승인과 화면 도구 호출에도 맞는 말이다. 다만 `wait`와 한 가지를 가리키는 두 낱말이므로 짝이라는 것을 한 줄로 적는다. 앱이 `ask_user`를 한쪽으로 고정하는 옵션에는 `blocking`을 쓰지 않는다. Rust에서 blocking은 스레드를 붙잡는다는 뜻이다(`spawn_blocking`) | 그대로 |
| `merged`, `RunStatus::Merged`, `merged_into_run_id` | run의 새 상태와 새 컬럼 | **괜찮다.** 다른 상태와 시제가 같고, 컬럼은 전치사까지 있어 읽는 대로 뜻이다. 줄에서 요청을 합치는 것을 문서가 이미 "합친다"라고 부른다 | 그대로 |
| `expires_in` | 질문의 만료까지 남은 시간 | **괜찮다.** 길이는 `_in`, 시각은 `_at`(`expires_at`)으로 갈린다 | 그대로 |

아직 이름이 없는 것도 셋 있다. 정할 때 이미 있는 낱말을 쓰면 된다.

- `st_model_calls`에 남기는 "호출마다의 경계"는 `st_runs`와 같은 `input_through_seq`.
- `accept`가 돌려주는 "읽어 낸 답"은 `answers`.
- run 결과의 "아직 열린 질문"은 `pending_questions`. "열린"의 영어를 `pending` 하나로 둔다.

### 19. 한국어 용어

| 개념 | 지금 쓰는 말 | 문제 | 제안 |
| --- | --- | --- | --- |
| digest와 압축이 만든 글 | 둘 다 "요약" | `design/runtime`의 "압축과 요약"에서 이어진 두 항목이 "요약"을 다른 뜻으로 쓴다. `design/storage`도 같다. 용어집은 "요약(digest)"이라 하고 바로 아래 줄에서 압축을 "요약으로 대신하는 것"이라 한다 **[확인]** | digest는 언제나 "run 요약", 압축이 만든 글은 "압축 요약". 꾸밈 없는 "요약"은 쓰지 않는다 |
| `RunTicket` | `design/api`와 `design/runtime`은 "ticket"(15곳), 예제는 "표"(5개 파일, 15곳쯤) | "표"는 문서에서 table의 뜻으로도 쓰인다. "표는 `accepted.continued`에 있다"는 그렇게 읽힌다 **[확인]** | "ticket" |
| `RunObserver` | 설계 문서는 "observer", 예제는 "관찰자"(7개 파일 44곳) | 같은 것인지 한 번 멈춰 생각해야 한다 **[확인]** | 하나로. thread, run, agent, interrupt를 옮기지 않으므로 "observer" |
| 클라이언트 도구 | "화면 도구" 44곳, "클라이언트 도구" 18곳, "브라우저가 실행하는 도구" | `design/runtime`의 "클라이언트 도구" 항목 안에서 두 말이 섞인다 **[확인]** | "클라이언트 도구". 코드의 `client_*`와 맞다. "화면"은 실행되는 곳을 말할 때만. 용어집에 "AG-UI와 CopilotKit에서는 frontend tool"이라고 적는다 |
| interrupt | "승인"이 종류 `approval`과 interrupt 전체를 모두 가리킨다. 그 밖에 "승인 질문", "질문", "열린 것", "열린 행" | "승인에 모두 답이 왔는데"에는 `input` 종류와 화면 도구가 들어가는지 알 수 없다 **[확인]** | 전체는 "질문"(용어집이 이미 "run이 사람에게 남긴 질문"이라 한다), "승인"은 `approval` 종류만. 7번의 `st_questions`와 같은 낱말이 된다. 제안 문서의 "기다리는 질문", "기다리지 않는 질문"은 그대로 좋다 |
| 열린, 닫힌 | "열린 승인", "열린 질문", "질문은 닫힌다". 코드는 `pending`, 제안의 카드 상태는 "열림, 답함, 만료, 취소" | 열린 것이 `pending`이고 닫힌 것이 나머지 셋이라는 것이 어디에도 적혀 있지 않다 **[확인]** | 용어집에 한 줄. 카드의 상태 낱말은 SQL의 상태 값과 같게 한다 |
| run이 읽는 끝 | `design/runtime`과 `design/storage`는 "읽는 범위(의 끝)", `design/mid-run-input`은 "경계" | 둘 다 `input_through_seq`다 **[확인]** | "경계"로. 짧고, 제안에서는 움직이는 값이다 |
| agent의 키 | `design/runtime`("agent의 이름을 받아")와 `design/api`의 오류 표("그 이름의 agent")는 키를 "이름"이라 한다 | `name`은 표시 이름이다 **[확인]** | 키는 "키", "이름"은 표시 이름만 |
| settled | "스스로 더 움직이지 않는다", "조용해지면"(`design/output` 끝, `design/mid-run-input`) | 두 말이 같은 조건인지 적혀 있지 않다 **[확인]** | "조용하다"를 용어집에 넣고 `until_settled`와 묶는다 |
| 작은 run | | `st_runs`에 없는데 run이라 부른다. "작은"은 크기로 읽힌다. wire에서만 run이다 **[확인]** | "감싸는 run". 용어집에 "기록에는 run으로 남지 않는다"와 함께 |
| 앞머리 | | 뜻은 `design/output`에 한 번 나온다. 코드 이름이 없다 **[확인]** | 말은 두고 용어집에 넣는다. 코드 이름은 `preamble`(Rust의 `prelude`와 겹치지 않게) |
| 스냅숏 | agent 스냅숏(`agent_snapshot`), `MESSAGES_SNAPSHOT`, `snapshot()` | `design/memory`의 "run의 스냅숏"과 `design/output`의 "스냅숏으로 맞춘다"가 다른 것이다 **[확인]** | 언제나 꾸밈말을 붙인다: "agent 스냅숏", "대화 스냅숏" |
| 인계 | "인계", "이어받기", "가져가기". 예제의 `Handoff`는 agent 사이의 넘기기다. SQL 주석 "Kept across hand-offs" | 영어로 옮기면 둘 다 handoff다 **[확인]** | pod 사이는 "인계(takeover)", agent 사이는 "넘기기(handoff)". SQL 주석을 고친다 |
| test | "테스트" 14곳, "시험" 30곳(`examples/testing`) | **[확인]** | 하나로 |
| 답 | 사람이 질문에 한 답(`Answer`)과 agent가 쓴 답(`digest.answer`, `text()`) | 방향이 반대인 둘이 한 낱말이다. 영어도 같다 **[확인]** | 급하지 않다. 고친다면 digest의 필드를 `request` / `response`로 하고, 7번대로 SQL의 `st_interrupts.response`를 `answer`로 바꾼다. "시키고 응답한다"와 "묻고 답한다"가 갈린다 |

용어집(`index`)에 없는 말: 앞머리, 작은 run, 숨은 메시지, 처음 시킨 사람, 줄 선 run, 열린,
조용하다, 순번, 인계, 클라이언트 도구, ticket.

### 20. 관례에서 벗어난 작은 것

| 이름 | 무엇이 벗어났나 | 제안 |
| --- | --- | --- |
| `Subscribe`(타입) | 타입 이름이 동사다. `Subscription`, `Subscriptions`, `subscribe`와 한 글자 차이다 | `SubscribeOptions` |
| `Subscribe::from_start()` | Rust에서 `from_*`는 무언가에서 만드는 변환 생성자다 | `Subscribe::beginning()` |
| `RunRequest::id()`, Python `run(.., id=..)` | 문서의 규칙은 "id는 `thread_id`, `run_id`로 부른다"이다. `ticket.run_id`와도 다르다 | `.run_id(..)` / `run_id=` |
| Python 인자 `input`, `id` | 내장 함수를 가린다(ruff A002) | `accept(thread, request, ..)`, `run_id=` |
| Python 예외 `InterruptNotPending`, `AgentNotFound` | PEP 8은 오류인 예외에 `Error` 접미사를 권한다. 기반 클래스는 `StoneTreadError`다 | `AgentNotFoundError`처럼. Rust의 `ErrorCode` 변형은 접미사 없이 둔다 |
| `ThreadId::new(..)?` | `new`가 실패한다 | `ThreadId::parse(..)` 또는 `FromStr` / `TryFrom` |
| `Author::name(..)`, `Message::by(..)`, `Message::id(..)` | 값을 바꾸는 메서드가 getter의 꼴이다 | `with_name` 같은 꼴. 급하지 않다 |
| `.instructions("..")`와 `.instruction(Instruction)` | 복수형 메서드가 하나를 받는다 | `.instruction(impl Into<Instruction>)` 하나 |
| `.by(author)`(Rust)와 `author=`(Python) | "키워드 인자는 빌더 메서드와 이름이 같다"를 깬다 | Rust도 `.author(..)`. `accept`와 `answer`의 `by`는 그대로 |
| `shutdown()`(Rust)와 `close()`(Python) | 같은 일의 이름이 다르다. 옵션은 두 언어 모두 `shutdown_grace`다 | Python도 `shutdown()` |
| `result.messages`(필드)와 `FinishedRun::messages()`(메서드) | 같은 것을 읽는 꼴이 다르다 | 한쪽으로 |
| `st_runs.usage`, `st_model_calls.usage` | `USAGE`는 MySQL의 예약어라 늘 backtick이 필요하다 | `token_usage`(AG-UI의 `TokenUsage`) |
| `st_run_observers.attempts`와 `st_runs.attempt` | 같은 종류의 수가 복수와 단수다 | `attempt` |
| `gave_up_at` | 다른 시각은 모두 과거분사에 `_at`이다 | `abandoned_at` |
| `uq_compactions` | 다른 unique 키에는 무엇에 대한 것인지 접미사가 있다 | `uq_compactions_through` |
| `st_model_calls.purpose = 'turn'` | 주석이 스스로 "a step of the agent loop"라 한다. 다른 곳은 모두 step이다(`step` 컬럼, `max_steps`, "단계"). 다른 프레임워크에서 turn은 사람과 주고받는 한 차례다 | `'step'` |
| `st_tool_calls.executor` | 값은 장소(`server`, `client`)인데 이름은 실행기다(`ToolExecutor`가 따로 있다) | `runs_on`. 급하지 않다 |
| `st_model_calls.estimated` | 무엇이 추정인지 이름에 없다 | `usage_estimated` |

문서의 규칙 "Python의 키워드 인자는 Rust 빌더의 메서드와 이름이 같다"는 글자 그대로는 참이 아니다.
`.tool` / `tools=`, `.observer` / `observers=`, `.model_provider` / `model_providers=`, `.message` /
`messages=`처럼 "여러 번 부르는 단수 메서드가 복수 키워드 인자가 된다"가 실제 규칙이다. 그렇게
적으면 위 표의 `.by` / `author=`, `shutdown` / `close`, 6번의 `after` / `after_run`만 진짜 예외로
남는다.

---

## 이미 정한 이름이 만드는 새 불일치

다시 따지지 않는다. 생기는 것만 적는다.

**`EventEncoder`.**

- AG-UI의 공식 SDK에 같은 이름의 클래스가 있고 하는 일이 다르다. TypeScript `@ag-ui/encoder`의
  `EventEncoder`는 `encode`, `encodeSSE`, `encodeProtobuf`를 갖고 AG-UI 이벤트를 바이트로 바꾼다.
  StoneTread의 `EventEncoder`는 내부 이벤트를 AG-UI 이벤트로 바꾼다. AG-UI를 아는 사람은 SSE로
  싣는 것이라고 읽는다. **[확인]**
- 문서가 "SSE 인코딩"(`design/overview`의 참고 표, `design/output`의 끝)이라는 말을 다른 단계에 쓴다.
  "인코딩"은 `EventEncoder`의 일에만 쓰고, SSE 쪽은 "SSE로 싣는다"로 맞추면 된다. ag-ui-rust는 그
  일을 `SseFormatter`라 부르므로 Rust 코드 안에서는 이름이 겹치지 않는다.

**`stonetread-model-provider`.**

- crate 이름이 trait 이름과 같아진다(`stonetread-store`와 `Store`처럼). 좋다.
- `ScriptedModel`이 남는다. 문서는 "모델 제공자다"라고 하고 `.model_provider(model.clone())`으로
  등록하는데 이름은 Model이다. `ScriptedProvider`가 맞다. **[확인]**
- `design/runtime`의 끝에 "모델 등록부"가 한 번 나온다. 컴포넌트 표에 없는 말이고, 같은 것을 다른 곳에서는
  제공자가 가진 `ModelSpec`이라 한다. **[확인]**
- 옛 이름이 남은 곳: 디렉터리 `crates/stonetread-model`, `Cargo.toml`, `status`,
  `.claude/skills/qwencloud-api/SKILL.md`.

---

## 하나로 맞춰야 하는 것

굵은 글씨가 어긋난 곳이다.

| 개념 | SQL | Rust | Python | wire (AG-UI) | 한국어 |
| --- | --- | --- | --- | --- | --- |
| thread의 바깥 id | `thread_key`. **`thread_id`는 BIGINT** | `ThreadId`, `thread_id()` | `thread_id` | `threadId` | "id"(`design/api`), **"키"(`design/storage`)** |
| run의 바깥 id | `run_key`. **`run_id`는 BIGINT** | `RunId`, `run_id`, **`RunRequest::id()`** | `run_id`, **`id=`** | `runId` | "id", **"키"** |
| agent의 키 | `agent_key` | `AgentKey`, `cx.agent()`, `start.agent()` | `ctx.agent`, `start.agent` | 없다 | "키", **"이름"(2곳)** |
| 메시지, tool call, 질문의 id | `message_key`, `tool_call_key`, `interrupt_key` | `Message::id()`, `cx.tool_call_id()`, `ask.id` | `id=`, `ctx.tool_call_id`, `ask.id` | `id`, `toolCallId`, `interruptId` | "id", **"키"(`design/storage`)** |
| 이벤트 순번 | `st_events.seq`, **`st_threads.event_seq`**, **`event_floor`**, `first_event_seq`, `last_event_seq` | `frame.seq`, `Subscribe::after(seq)`, **`head()`** | `frame.seq`, `after=` | SSE `id:`, `?after=` | "순번", "위치" |
| 메시지 순번 | `st_messages.seq`, **`st_threads.message_seq`**, `st_tool_calls.message_seq`, `input_through_seq`, `through_seq`, `result_seq` | `StoredMessage.seq` | `.seq` | **`metadata.seq`** | "순번" |
| run이 어떻게 끝났나 | `succeeded`, `interrupted`, `cancelled`, `failed` | `RunStatus::Succeeded` …, **`Outcome::Success`, `Interrupt`** | `"succeeded"` …, **`"success"`, `"interrupt"`** | `success`, `interrupt`, `cancelled`, `RUN_ERROR` | "성공", "승인으로 끝남", "중지", "실패" |
| 이어 가는 run | **`parent_run_id`** | `Accepted.continued`. 예제의 변수는 **`resumed`**, **`next`** | `continued` | `resume`(답을 싣는 필드). **`parentRunId`는 다른 뜻** | "이어 가는 run", **"부모"** |
| 밖에 묻는 것 전체 | **`st_interrupts`, `interrupt_key`**(`client_tool`과, 제안의 기다리지 않는 질문도 담는다) | 컴포넌트 **`Interrupts`**, **`INTERRUPT_NOT_PENDING`**, `Question`(제안) | **`InterruptNotPending`** | interrupt, 결과 없는 tool call, activity `question`(제안) | "질문", **"승인"(두 뜻)** |
| AG-UI interrupt | 위 테이블의 행 가운데 run을 멈춘 `approval`과 `input` | `Interrupt`, `Outcome::Interrupt`, `Gate::approval`, `Gate::input` | `result.interrupts` | `Interrupt`, `outcome.type = "interrupt"`, `reason` | "승인", "기다리는 질문" |
| 질문에 대한 답 | **`response`, `resolved_by`, `resolved_at`, 상태 `resolved`** | `Answer`, `answer()`, `Answer::reply` | 같다 | `resume[]`, `ResumeEntry.status = resolved`, `payload`, `responseSchema`. 제안: 사람의 메시지와 **`metadata.answerTo`** | "답" |
| 답을 기다리는 상태 | `pending`, **`ix_interrupts_open`** | `INTERRUPT_NOT_PENDING` | `InterruptNotPending` | `pendingInterrupts`(클라이언트). 제안의 카드 상태 "열림" | **"열린"**. 나머지 상태는 "닫힌" |
| 질문이 run을 기다리게 하는가(제안) | **`blocking`** | `ask_user`의 **`wait`** | 같다 | 없다 | "기다리는 질문", "기다리지 않는 질문" |
| run이 읽는 끝 | `st_runs.input_through_seq`. 제안은 `st_model_calls`에도 두는데 이름이 없다 | 없다 | 없다 | 없다 | **"읽는 범위", "경계"** |
| 클라이언트 도구 | `executor = 'client'`, `kind = 'client_tool'`, `awaiting_client` | `client_tools`, **`client_calls`**, **`ClientResult`**, `submit_tool_results`, `client_tool_timeout` | 같다 | `tools`, `pendingToolCallIds`, "frontend tool" | **"화면 도구", "클라이언트 도구"** |
| 누가 했나 | `author`, `initiator`, `resolved_by` | `Author`, **`.by()`**, `.initiator()`, 인자 `by` | **`author=`**, `initiator=`, `by=` | `metadata.author` | "글쓴이", "처음 시킨 사람", "시킨 사람" |
| 이 프로세스 | **`worker`** | `.worker()` | `worker=` | 없다 | **"pod"**. SQL 주석은 "process" |
| run 요약 | `st_runs.digest`, `purpose = 'digest'` | `Digest`, `RunDigest`, `digests()`, `Digester` | 같다 | 없다 | **"요약"** |
| 압축 | `st_compactions`, `summary`, `purpose = 'compaction'` | `Compaction`, `Compactor`, `.summarizer()` | 같다 | 없다 | "압축", **"요약"** |
| observer | **`st_run_observers`**, `observer` | `RunObserver`, `.observer()`, `run_finished` | `observers=` | 없다 | **"observer", "관찰자"** |
| ticket | 없다 | `RunTicket`. 예제의 변수는 `run`, `ticket`, `waiting` | `RunTicket` | 없다 | **"ticket", "표"** |
| 끝내기 | 없다 | `shutdown()`, `shutdown_grace` | **`close()`**, `shutdown_grace` | 없다 | "끝낸다", "내릴 때" |
| 다른 run을 기다림 | 없다 | **`RunRequest::after()`** | **`after_run=`** | 없다 | "다른 run을 기다리는 run" |
| 지침 | `agent_snapshot` 안 | `.instructions()`, `.instruction()`, `Instruction`, **`request.system()`** | `instructions=`, **`request.system`** | 없다 | "지침", "system prompt" |
| 단계 | `step`, **`purpose = 'turn'`** | `max_steps`, `STEP_LIMIT` | 같다 | `STEP_STARTED`(같은 것인지 확인 못 함) | "단계" |
| 쓰다 만 메시지 | 본문의 `"truncated"` | 없다 | 없다 | `metadata.truncated` | **"중단된 메시지", "쓰다 만 메시지", "중단됨"** |
| 조용해짐 | 없다 | `until_settled()`, **`testing::settle`(조건이 다르다)** | 같다 | 없다 | **"스스로 더 움직이지 않는다", "조용하다"** |
| 세 부분 | 없다 | **`Runtime`(전체)과 `stonetread-runtime`(실행부)**, `stonetread-stream`, `stonetread-store` | 없다 | 없다 | "실행부", "출력부", "저장부". 그림은 "runtime", "output", "storage" |

두 줄은 설명이 필요하다.

- **id와 key.** `design/review`가 "id는 두 언어에서 `thread_id`, `run_id`로 부른다"고 정했다. 그런데 SQL의
  `thread_id`, `run_id`는 BIGINT 대리 키라서 같은 낱말이 두 가지를 가리킨다. 손으로 SQL을 쓰는 사람이
  `WHERE thread_id = 't-1'`이라고 쓰면 MySQL은 문자열을 수로 바꿔 경고만 내고 돈다. 스키마는 흔한
  관례를 따른 것이라 바꾸자고 하지 않는다. `design/api`와 `design/storage`에 한 줄을 적으면 된다: "API의
  `X_id`는 SQL의 `X_key`이고 wire의 `XId`다. SQL의 `X_id`는 DB 안에서만 쓰는 번호다." 산문의 "키"와
  "id"도 이 줄에 맞춘다.
- **`testing::settle`.** `until_settled`는 실패한 observer 시도도 한 번으로 치고 끝난다. `settle`은
  "알릴 observer가 하나도 남지 않을 때까지" 기다린다. 같은 낱말에 조건이 둘이다. `settle`을
  `observers_delivered` 같은 이름으로 바꾸거나 조건을 맞춘다.

---

## 고민했지만 그대로 두자는 이름

- **`initiator`.** SQL, Rust, Python, 예제에서 한 가지 뜻으로만 쓰인다. AG-UI에 겹치는 낱말이 없다.
- **`lost`.** "실행 중에 프로세스가 멈춰 결과를 모른다"를 Mesos가 `TASK_LOST`라 부른다. 문서가 나올
  때마다 "결과를 알 수 없다"를 덧붙이고 있다.
- **`until_settled`.** JavaScript의 "settled"가 "성공이든 실패든 끝났다"이고, 실패한 observer를 한
  번으로 치는 규칙과 정확히 맞는다. `until_idle`은 "도는 run이 없다"만 말한다.
- **`input_through_seq`.** run이 thread를 어디까지 읽는지다. "input"은 thread가 run에게 준 것이고,
  "through"는 포함하는 끝이며 `st_compactions.through_seq`와 같은 꼴이다. `design/mid-run-input`의
  제안에서는 run 도중에 올라가지만 뜻은 그대로다. 10번의 규칙 한 줄만 있으면 된다.
- **`Pace`, `Pacer`.** 짧고 한 가지 뜻이다. 고칠 것은 생성자의 단위다(13번).
- **`digest`(영어).** hash로 읽힐 수 있지만 타입이 JSON이고 `RunDigest.request`를 보면 바로 풀린다.
  `summary`는 압축이 쓰고 있다. 고칠 것은 한국어다(19번). Rust에서 `Digest`를 prelude로 내보내면
  `sha2::Digest`를 함께 쓰는 앱에서 이름이 겹친다는 것만 알아 둔다.
- **`AgentKey`.** 다른 것은 모두 `..Id`인데 이것만 Key다. 그래도 둔다. thread, run, 메시지는 저장된
  행의 id이고, agent는 프레임워크가 저장하지 않으며 앱의 resolver가 풀어 주는 열쇠다. 웹에서
  CopilotKit의 `agentId`가 thread id로 쓰이고 있어서 `AgentId`로 바꾸면 그쪽과 겹친다.
- **`RunTicket`과 `finished()`.** `finished()`가 bool로 읽힐까 보았다. tokio가 같은 꼴을 쓴다
  (`token.cancelled().await`, `tx.closed().await`). "줄"이라는 비유와 ticket도 맞는다.
- **`Author`와 `name`.** AG-UI가 메시지의 `name`을 "An optional display name for the author"라고
  적는다. 같은 낱말이다. `Author`가 `initiator`와 `answer(.., by)`의 타입으로도 쓰이는 것은 어색하지만
  타입을 둘로 나눌 값은 없다. `Author::user("1")`은 예제 5곳에 나오는데 `design/api`에 없다.
- **`Gate`.** 다른 프레임워크의 `needs_approval`류와 구별되고 승인과 입력을 함께 담는다. 한국어
  "열린 승인"(답을 기다림)과 `Gate::Open`(승인이 필요 없음)이 반대 뜻이라는 것만 알아 둔다.
- **`Frame`.** 앞머리의 이벤트에는 순번이 없으므로 `StoredEvent` 같은 이름은 틀린다.
- **`snapshot()`과 `transcript()`.** "사람이 보는 것"과 "저장된 전부"로 잘 갈린다. `snapshot`은 AG-UI의
  snapshot과 같은 뜻이다.
- **`Store`.** LangGraph에서 `Store`는 thread를 넘는 장기 기억이라 그쪽에서 온 사람은 잠깐 헷갈린다.
  흔한 낱말이고 뜻이 넓어서 둔다.
- **`RunStart`.** 인계 때도 넘어오지만(`attempt`가 2) "시도 하나가 시작한다"로 읽으면 맞다.
- **`submit_tool_results`.** OpenAI의 `submit_tool_outputs`와 같은 자리다.
- **`cancel`, `cancelled`.** AG-UI의 철자(`cancelled`)와 같다. 엔드포인트 `/stop`은 앱의 것이다.
- **`in_context`, `visible`.** 주석 한 줄로 충분하다.
- **`kind`, `agent_snapshot`, `st_runs.request`, `st_messages.body`, `st_events.payload`.** 각자
  자리에서 뜻이 하나다.
- **상태 값의 시제.** `queued`, `running`, `interrupted`, `succeeded`, `failed`, `cancelled`와
  `pending`, `awaiting_*`, `approved`, `rejected`, `lost`, `resolved`, `expired`가 한 가지 꼴이다.
- **SQL의 꼴.** 접두사 `st_`, 복수형 테이블, `uq_` / `ix_` / `fk_`, 시각은 `_at`, 기한은 `_until`
  (`expires_at`만 AG-UI의 `expiresAt`을 따랐다).
- **`max_steps`, `max_attempts`, `shutdown_grace`, `client_tool_timeout`, `handle_signals`,
  `idempotent`, `data()`, `RecentRuns`, `RunEvent`, `RunWriter`, `ObserverDispatcher`.**
- **"출력부", "실행부", "저장부".** 출력부는 입력도 읽으니 틀린 이름이지만 문서가 이유를 적었고 요구사항
  번호(O, R, S)와 묶여 있다. "출력부는 아무것도 쓰지 않는다"만 "DB에 아무것도 쓰지 않는다"로 고치면
  된다.
- **"임대", "숨은 메시지", "처음 시킨 사람", "줄 선 run", "도는 run".** 한 가지 뜻으로 쓰이고 있다.
  용어집에 넣기만 하면 된다.

---

## 확인하지 못한 것

- **사용 예가 없는 API.** `head()`, `watch()`, `Activity`, `Moved`, `digests(DigestQuery)`,
  `append() -> u64`는 `design/api`의 표에만 있다. `append`가 돌려주는 수가 메시지 순번인지 이벤트
  순번인지 알 수 없다.
- **`Store` trait의 메서드 이름.** 문서에 없다. 프로토타입의 `store.rs`는 읽지 않았다.
- **작은 run의 wire 이름.** 어떤 `runId`로 나가는지, `continues_run_id`(지금의 `parent_run_id`)를
  wire의 `parentRunId`로 내보낼 생각인지 적힌 곳을 찾지 못했다. 내보낸다면 1번이 더 급하다.
- **`st_interrupts.kind`와 `ask` 안의 `reason`.** 같은 분류를 두 번 적는 것인지 다른 것인지 모른다.
- **StoneTread의 step과 AG-UI의 `STEP_STARTED`.** 같은 것인지 적힌 곳이 없다.
- **제안 문서에 적혀 있지 않은 것.** `cx.ask`가 무엇을 돌려주는지, 앱이 `ask_user`의 `wait`를 한쪽으로
  고정하는 옵션의 이름, `st_model_calls`에 생기는 컬럼의 이름, 합쳐진 run의 `Outcome`. 없는 질문의
  id로 답했을 때의 오류 코드도 `design/api`의 표에 없다. 18번의 `cx.ask` 판단은 그래서 인상이다.
- **읽지 않은 문서.** `design/decisions`, `design/review`, `status`, `reference/`는 이름을 찾으려고 검색만
  했다.
- **프로토타입 코드.** `crates/` 아래 1.7만 줄은 검토하지 않았다. `Author`, `AgentKey`, `Pace`, `Gate`,
  `RunEvent`, `Outcome`, `worker`, `audience`가 이미 코드에 있다는 것만 보았다.
- **Python 쪽.** 타입 스텁이 없어서 `StoredMessage`, `Frame`, `RunStart`의 속성 이름은 `design/api`의
  주석에서 읽은 것이다.
- **다른 프레임워크의 낱말.** 기억에 기댔다. 5번의 `context`, 1번의 LangSmith, 그대로 두자는 쪽의
  `Store`가 여기에 든다.
- **문서가 고쳐지는 중이었다.** `design/overview`는 읽는 사이에 그림이 바뀌었다. 세는 수는 2026-11-15
  검토 시점의 것이다.
