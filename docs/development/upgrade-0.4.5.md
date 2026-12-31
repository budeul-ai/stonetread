# StoneTread 0.4.5 전환

**0.4.5는 패치 번호로 배포하는 공개 API 호환 중단 버전이다.** Cargo에서 `stonetread = "0.4"` 또는 `"0.4.4"`를 사용하면 새로 의존성을 풀거나 잠금 파일을 갱신할 때 0.4.5가 선택될 수 있다. 기존 호출을 유지할 때는 Cargo에서 `stonetread = "=0.4.4"`, Python에서 `stonetread==0.4.4`로 정확히 고정한다.

0.4.4에서 사용하는 Rust import와 Python 호출을 함께 바꾼다. 구 이름을 허용하는 별칭은 없다. 먼저 저장된 실행의 승인·복구 시험을 통과시킨 뒤 워커를 교체한다. 기존 MySQL 스키마, 실행 ID, 승인 지문, Grant 범위는 유지한다.

## 정의를 검사하는 앱

1. `AgentSpec`에 기본 도구만 선언한다. Skill이 추가하는 도구는 `tool_refs`에서 참조한다. 구현은 `tool`, `tool_group`, `toolset` 또는 `toolset_provider`에 한 번 등록한다. 기존 `skill_tool`과 `skill_toolset_source`로 감추던 구현은 등록 시 `skill_only`에 이름을 지정한다. 기본 도구로 직접 선택하는 초안을 거절하는 조건이다.
2. `AgentUses`를 `AgentResources`로, `spec.uses()`를 `spec.declared_resources()`로, `checked.uses()`를 `checked.resources()`로 바꾼다. 기존 `runtime.check_agent(spec)`를 Rust에서는 `runtime.validator()?.check(spec).await?`로 교체한다. 워커 없이 검사할 때는 `builder.build_validator().await?`로 같은 검증기를 만든다. 모든 `CheckedAgent`가 도구 출처를 가지므로 `checked.tool_requirements()`에서 바로 `defaults`와 `by_skill`을 읽는다. 정의를 쓸 권한이 필요한 코드에는 `AgentStore`를 직접 주입한다.
3. 자원 요약을 따로 직렬화한 앱은 다시 계산한다. `members`의 누락은 도구 묶음 미선택, `{"kind":"all"}`은 묶음 전체, `{"kind":"selected","members":[]}`는 빈 선택이다. 일부 선택에는 이름을 나열한다. `toolsets()`는 `members`에서 파생한다. `selectors`는 요청한 이름이고 `connections`에는 호스트가 확인한 연결 ID만 들어간다. 모델이 필요 없는 호출에서는 `model`이 비어 있을 수 있다.
4. `agent_layer`는 정의 소스에 한정된 `source_layer`로 바꾼다. `agent_policy`가 고정 Agent와 사용자 지정 resolver에도 적용되므로, 이전에 정의 소스가 넘긴 부가 정보에 의존했다면 누락 시의 처리를 정한다. SDK 관리 연결은 연결 전에 검사하며 자원이 바뀌면 다시 검사한다. 사용자 지정 resolver가 자체적으로 수행하는 입출력은 호출 전에 앱이 검사한다. 연결 허용과 각 도구의 전송·승인·회수 검사를 각각 유지한다.

### 도구와 Skill 등록

| 이전 호출 | 0.4.5 호출 |
|---|---|
| Rust `.skill_tool(code)` | `.tool(code).skill_only("code")` |
| Rust `.skill_toolset_source(calendar)` | `.toolset(calendar).skill_only("calendar")` |
| Rust `.skill_toolset(binding)` 또는 `.skill_toolsets(bindings)` | `.skill(binding)` 또는 `.skills(bindings)` |
| Python `skill_tools=[code, calendar]` | `tools=[code], toolsets=[calendar], skill_only=["code", "calendar"]` |
| Python `Skill(..., tools=["code"])`과 `skill.tools` | `Skill(..., tool_refs=["code"])`과 `skill.tool_refs` |
| Python `Agent(..., toolsets=[binding])` | `Agent(..., skills=[binding])` |
| Rust `catalog.inventory()["tools"][0]["name"]` | `catalog.inventory().tools[0].name` |

Rust의 `AgentCatalog::inventory()`는 카탈로그에서 선언을 빌린 `CatalogInventory<'_>`를 반환한다. 기존 직렬화 필드는 유지한다. Python에서는 `stonetread.definition.CatalogInventory`로 같은 사전을 검사한다. 편집기에서 이름을 추리는 방법은 [등록 항목 조회](../design/agent-definitions.md#catalog)에서 확인한다.

`skill_only`에는 구현을 등록한 이름을 적는다. 이름이 없거나 도구와 Toolset 양쪽에 해당하면 등록을 거절한다. 선언형 Agent의 기본 도구와 Skill 전용 멤버를 함께 관리하는 방법은 [편집국 예제](../../examples/handbook/src/bin/press-desk.rs)에서 확인한다.

[발행 검사](../../examples/handbook/src/bin/print-catalog.rs) · [허용 목록](../../examples/handbook/src/bin/library-counter.rs) · [조립 중에만 유지되는 자료](../../examples/handbook/src/bin/assembly-labels.rs)

## Rust

일반 실행에는 `stonetread::prelude::*`를 쓴다. 정의 저장소는 `stonetread::definition::AgentStore`, MySQL은 `stonetread::store::MysqlStore`, 작업 큐는 `stonetread::jobs::Jobs`, 전달 상태는 `stonetread::dispatch::DispatchHandle`에서 가져온다. 선택 설정에는 `RuntimeBuilder::worker(WorkerSettings { .. })`와 `limits(ExecutionLimits { .. })`를 사용한다. 기본값은 `..Default::default()`로 유지한다. 시간은 `Duration`이다.

| 0.4.4 | 0.4.5 |
|---|---|
| `start_task`, `start_task_with` | `runtime.start_task(TaskRequest::new(&thread, agent, &by, key, text))` |
| `start_task_for_message` | `runtime.start_task(TaskRequest::for_message(&thread, agent, &by, message))` |
| `runtime.run_handle(&run_ref).await?` | `runtime.run_handle(&run_ref)`. 즉시 상태를 읽을 때만 `.current_status().await?`를 이어 쓴다. |
| `answer_run`, `answer_run_once` | `run.answer(answers, &by)`, `run.answer_once(key, answers, &by)` |
| `cancel`, `run_messages`, `dispatch_for_run` | `run.cancel()`, `run.messages()`, `run.dispatch()` |
| `run_progress`, `withdraw_approval` | `run.progress(&by)`, `run.withdraw_approval(&question)` |
| `task_usage` | `task.usage(&by)` |

Rust에서 본문만 보내면 `RunRequest::new(&thread, agent).message(text)`를 사용한다. ID, 작성자나 메타데이터를 지정하려면 같은 메서드에 `Message`를 전달한다. 독립 Run은 `RunRequest::threadless(agent)`로 시작한다.

기존 `TaskOptions`의 선택 항목은 `TaskRequest`에 직접 지정한다. 아래 요청은 공개 메시지를 접수하고 선택한 Skill을 사용한다. 읽을 문맥과 자동 공개 여부는 각각 명시하며 기본값은 둘 다 꺼짐이다.

```rust
let request = TaskRequest::for_message(&thread, agent, &by, message)
    .skill("lookup")
    .inherit_context(true)
    .publish_result(true);
let task = runtime.start_task(request).await?;
```

연결을 끊은 뒤 Run은 `runtime.run_handle(&run_ref)`로, Task는 `runtime.task_handle(&thread, task_id).await?`로 다시 연다. Run 핸들 생성은 동기 호출이며 저장소를 읽지 않는다. `RunHandle.status`는 `Option<RunStatus>`다. 접수와 진행 조회 때는 `Some`에 당시 상태가 담기고, 식별자로 다시 열면 `None`이다. 정확한 Run의 존재와 상태는 `run.current_status().await?`로 확인한다. 원 요청에서 이어진 현재 Run과 사용량은 `run.progress(&by).await?`로 읽는다. 메시지를 함께 저장할 때는 메시지 ID가 접수 키다. 추가 지시와 승인 응답은 각 실행이 제공하는 별도 연산으로 보낸다.

### 모델이 시작한 Task의 출처

기존 앱은 `RunRequest`와 `TaskRequest`를 그대로 사용한다. 저장소 구현에서 `StoredRunRequest`를 직접 구성할 때는 `source: None`과 빈 `task_roots`로 시작한다. 저장소가 접수한 공개 메시지 한 건의 ID와 순번만 같은 트랜잭션에 기록한다. 이미 저장된 요청에서 출처가 빠져 있으면 최근 대화로 추정하지 않는다. 별도 표시 방을 허용하는 사용자 저장소는 `TeamStore::save_team_for_run`에서 발신 Run과 대상 대화를 함께 검사하고, 최초 호출의 루트 키를 `task_roots`에 같은 트랜잭션으로 기록한다. 기본 구현은 대화를 넘는 쓰기를 거절한다. [원 요청 조회](../design/collaboration.md#task-origin)

### Rust AG-UI

`use stonetread::agui;`를 추가한다. 기존 `Runtime`의 HTTP 요청, 대화 구독, 화면 이력 함수는 `agui`에서 호출하며, 첫 인자는 `&runtime`이다. `Received`, `Subscribe`, `SubscribeStart`, `Subscription`과 `RunText*` 타입도 같은 모듈에서 가져온다.

| 용도 | 0.4.5 호출 |
|---|---|
| 단일 요청에 응답 | `agui::respond_run(&runtime, &thread, key, &input, &user)` |
| 접수만 하거나 예약한 Run ID 반환 | `agui::accept`, `agui::accept_with` |
| 앱에서 메시지별 계획 선택 | `agui::dispatch(&runtime, &thread, &input, &user, route)` |
| 저장된 대화 이벤트 이어 받기 | `agui::subscribe(&runtime, &thread, agui::Subscribe::after(seq))` |
| 한 Run의 본문만 이어 받기 | `agui::subscribe_run_text(&runtime, &thread, &id, &user, cursor.as_ref())` |

[전체 호출표](../design/api.md#ag-ui-요청-받기) · [화면 재접속 예제](../../examples/handbook/src/bin/run-text.rs)

## Python

설정은 `Runtime(worker=WorkerSettings(...), limits=ExecutionLimits(...), ...)`로 묶는다. 시간 단위는 초다. Python의 `MemoryAgents` 별칭은 `from stonetread.definition import AgentStore`로 바꾼다. `AgentStore()`가 메모리 저장소를 만든다. 정의를 발행할 때는 이 객체를 앱에서 보유한다. Python에서도 `validator = await runtime.validator()`로 한 번 준비한 뒤 `await validator.check(spec)`을 쓴다. 동적 위임 후보를 미리 인가해 읽었다면 `candidates=refs`를 함께 전달한다. 배포 판본은 `await agents.install(drafts, by=editor)`로 설치한다. 일반 도구와 Skill 전용 도구를 함께 등록한 뒤 `skill_only`로 전용 이름을 지정한다. 전문 기능은 `stonetread.definition`, `stonetread.store`, `stonetread.dispatch` 등의 모듈에서 직접 가져온다.

- `await runtime.start_task(thread, agent, text, by=by, request_id=key)`로 지시를 보낸다. `Message`를 세 번째 인자로 주면 별도의 `request_id`를 보내지 않는다.
- `run = runtime.run_handle(ref)`는 저장소 조회 없이 즉시 핸들을 만든다. 이때 `run.status`는 `None`이다. `await run.current_status()`는 해당 실행의 현재 상태를 읽고, `await run.progress(by=by)`는 요청자의 승인 후속 실행과 누적 사용량을 읽는다. 없는 실행은 첫 조회에서 `RunNotFoundError`가 발생한다.
- 질문을 받은 원래 핸들로 `await run.answer(answers, by=by)`를 호출한다. 재전송할 때는 `await run.answer_once(answers, by=by, request_id=key)`에 같은 요청 키와 응답을 준다.
- 실행 단위 취소와 사용량 확인은 `await run.cancel()`, `await task.usage(by=by)`를 사용한다. 대화 전체를 대상으로 하는 요청에는 대화 ID를 사용한다.

### Python AG-UI

`from stonetread import agui`로 가져와 실행 중인 `runtime`을 첫 인자로 넘긴다. 대화 접근 권한은 앱에서 먼저 확인한다.

| 0.4.4 | 0.4.5 |
|---|---|
| `runtime.receive(...)`, `runtime.respond(...)` | `agui.receive(runtime, ...)`, `agui.respond(runtime, ...)` |
| `runtime.accept_agui(...)`, `runtime.accept_agui_with(...)` | `agui.accept(runtime, ...)`, `agui.accept_with(runtime, ...)` |
| `runtime.dispatch_agui(...)` | `agui.dispatch(runtime, ...)` |
| `runtime.subscribe(...)`, `runtime.snapshot(...)` | `agui.subscribe(runtime, ...)`, `agui.snapshot(runtime, ...)` |
| `agui_interrupt(question)` | `agui.interrupt(question)` |

`respond_run`, `respond_thread`, `respond_with`, `subscribe_run_text`, `subscribe_task`, `sse`, `watch`, `run_snapshot`도 같은 방식으로 옮긴다. `Received`, `ResponseStream`, `RunTextCursor`, `RunTextEvent`는 `stonetread.agui`에서 가져온다. 일반 메시지의 순차 계획은 `runtime.dispatch`로 접수한다. [재접속 예제](../../examples/handbook/python/trail-notice.py)와 [Run 텍스트 구독 예제](../../examples/handbook/python/run-text.py)에서 기존 커서와 요청 ID를 유지하는 방법을 확인한다.

[패키지 소비자 시험](../../scripts/release/consumer.rs) · [Python 설치 시험](../../scripts/release/smoke.py) · [릴리스 절차](release.md)

## 대화에서 독립 업무 시작하기

고정 Agent가 고정 리더를 쓰는 경우 기존 설정을 유지한다. 소스에서 읽는 정의는 카탈로그에 등록한 `background_agent`를 선택하거나 서버가 조립 시 대상을 지정한다. `task_lead_policy`로 직접 업무 접수를 허용한 앱도 모델의 시작·목록·추가 지시·중단은 `background_task_policy`에서 별도로 승인해야 한다. Rust의 `AgentSpec` 구조체 리터럴은 `background_agent`를 지정한다. 직접 저장 어댑터를 구현한 경우 `StoredRunRequest.source`와 `task_roots`를 보존한다. 처음에는 원 입력이 없는 상태와 빈 매핑으로 두고, 원 Run의 호출 ID와 Task 키는 업무 접수와 같은 트랜잭션에서만 확정한다. 기존 저장 요청에서 해당 정보가 없을 때는 원본을 추정하지 않는다.

- [대화와 동시 검색](../../examples/handbook/src/bin/library-chat.rs) · [Python](../../examples/handbook/python/library-chat.py)
- [동적 리더와 접수 상한](../../examples/handbook/src/bin/background-check.rs)
- [재시작 후 실행과 업무 연결](../../examples/handbook/src/bin/catalogue-origin.rs) · [Python](../../examples/handbook/python/library-origins.py)
