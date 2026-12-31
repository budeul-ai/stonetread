# StoneTread 0.4.5 전환

**0.4.5는 패치 번호로 배포하는 공개 API 호환 중단 버전이다.** Cargo에서 `stonetread = "0.4"` 또는 `"0.4.4"`를 사용하면 새로 의존성을 풀거나 잠금 파일을 갱신할 때 0.4.5가 선택될 수 있다. 기존 호출을 유지할 때는 Cargo에서 `stonetread = "=0.4.4"`, Python에서 `stonetread==0.4.4`로 정확히 고정한다.

0.4.4에서 사용하는 Rust import와 Python 호출을 함께 바꾼다. 구 이름을 허용하는 별칭은 없다. 먼저 저장된 실행의 승인·복구 시험을 통과시킨 뒤 워커를 교체한다. 기존 MySQL 스키마, 실행 ID, 승인 지문, Grant 범위는 유지한다.

## 정의를 검사하는 앱

1. `AgentSpec`에 기본 도구만 선언한다. Skill이 추가하는 도구는 `tool_refs`에서 참조한다. 구현은 `tool`, `tool_group`, `toolset` 또는 `toolset_provider`에 한 번 등록한다. 기존 `skill_tool`과 `skill_toolset_source`로 감추던 구현은 등록 시 `skill_only`에 이름을 지정한다. 기본 도구로 직접 선택하는 초안을 거절하는 조건이다.
2. `AgentUses`를 `AgentResources`로, `spec.uses()`를 `spec.declared_resources()`로, `checked.uses()`를 `checked.resources()`로 바꾼다. Rust의 `stonetread::definition::AgentValidator`는 워커를 시작하지 않고 발행 전에 검사한다. 정의를 쓸 권한이 필요한 코드에는 `AgentStore`를 직접 주입한다.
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

`skill_only`에는 구현을 등록한 이름을 적는다. 이름이 없거나 도구와 Toolset 양쪽에 해당하면 등록을 거절한다. 선언형 Agent의 기본 도구와 Skill 전용 멤버를 함께 관리하는 방법은 [편집국 예제](../../examples/handbook/src/bin/press-desk.rs)에서 확인한다.

[발행 검사](../../examples/handbook/src/bin/print-catalog.rs) · [허용 목록](../../examples/handbook/src/bin/library-counter.rs) · [조립 중에만 유지되는 자료](../../examples/handbook/src/bin/assembly-labels.rs)

## Rust

일반 실행에는 `stonetread::prelude::*`를 쓴다. 정의 저장소는 `stonetread::definition::AgentStore`, MySQL은 `stonetread::store::MysqlStore`, 작업 큐는 `stonetread::jobs::Jobs`, 전달 상태는 `stonetread::dispatch::DispatchHandle`에서 가져온다. 선택 설정에는 `RuntimeBuilder::worker(WorkerSettings { .. })`와 `limits(ExecutionLimits { .. })`를 사용한다. 기본값은 `..Default::default()`로 유지한다. 시간은 `Duration`이다.

| 0.4.4 | 0.4.5 |
|---|---|
| `start_task`, `start_task_with` | `runtime.start_task(TaskRequest::new(&thread, agent, &by, key, text).options(options))` |
| `start_task_for_message` | `runtime.start_task(TaskRequest::for_message(&thread, agent, &by, message))` |
| `answer_run`, `answer_run_once` | `run.answer(answers, &by)`, `run.answer_once(key, answers, &by)` |
| `cancel`, `run_messages`, `dispatch_for_run` | `run.cancel()`, `run.messages()`, `run.dispatch()` |
| `run_progress`, `withdraw_approval` | `run.progress(&by)`, `run.withdraw_approval(&question)` |
| `task_usage` | `task.usage(&by)` |

각 비동기 호출은 `.await`로 기다린다. 연결을 끊은 뒤에는 `runtime.run_handle(&run_ref)` 또는 `runtime.task_handle(&thread, task_id)`로 같은 실행을 찾는다. 메시지를 함께 저장할 때는 메시지 ID가 접수 키다. 추가 지시와 승인 응답은 각 실행이 제공하는 별도 연산으로 보낸다.

## Python

설정은 `Runtime(worker=WorkerSettings(...), limits=ExecutionLimits(...), ...)`로 묶는다. 시간 단위는 초다. Python의 `MemoryAgents` 별칭은 `from stonetread.definition import AgentStore`로 바꾼다. `AgentStore()`가 메모리 저장소를 만든다. 정의를 발행할 때는 이 객체를 앱에서 보유한다. 일반 도구와 Skill 전용 도구를 함께 등록한 뒤 `skill_only`로 전용 이름을 지정한다. 전문 기능은 `stonetread.definition`, `stonetread.store`, `stonetread.dispatch` 등의 모듈에서 직접 가져온다.

- `await runtime.start_task(thread, agent, text, by=by, request_id=key)`로 지시를 보낸다. `Message`를 세 번째 인자로 주면 별도의 `request_id`를 보내지 않는다.
- `run = await runtime.run_handle(ref)`로 실행을 다시 연다. `await run.answer(answers, by=by)`로 답한다. 재시도 가능한 답변에는 `await run.answer_once(answers, by=by, request_id=key)`를 사용한다.
- 실행 단위 취소와 사용량 확인은 `await run.cancel()`, `await task.usage(by=by)`를 사용한다. 대화 전체를 대상으로 하는 요청에는 대화 ID를 사용한다.

[패키지 소비자 시험](../../scripts/release/consumer.rs) · [Python 설치 시험](../../scripts/release/smoke.py) · [릴리스 절차](release.md)
