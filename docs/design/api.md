# Rust와 Python 공개 API

두 SDK는 같은 `Engine`과 저장 형식을 사용한다. 이 페이지에서 호출 이름, 반환값, 기본 설정과 오류를 찾을 수 있다. 실행할 코드는 [Components](../components/index.mdx)에서 언어 탭을 선택한다. Rust 타입과 trait의 전체 시그니처는 저장소 루트에서 `cargo doc -p stonetread --all-features --open`으로 확인한다. Python 시그니처와 예제는 [Python API 레퍼런스](python-api.html)에 있다.

[설치와 첫 실행](../examples/quickstart.md)에 두 언어의 준비 명령이 있다. Rust 앱은 `stonetread`를 추가한다. `mcp`와 `openai-responses`는 선택 기능이다. Cargo에서 `st = { package = "stonetread", version = "0.4.5" }`처럼 의존성 이름을 바꿔도 `st::tool`과 `st::toolset`을 사용할 수 있다. Python 배포판과 import 이름은 모두 `stonetread`다. `stonetread-py`는 Rust 확장을 빌드하는 저장소 내부 패키지 이름이다.

## 공개 import 경로 {#imports}

Rust는 `use stonetread::prelude::*;`로 Agent 생성·도구 선언·실행과 협업 요청을 시작한다. Python은 `from stonetread import Agent, MemoryStore, Runtime`처럼 사용하는 이름을 가져온다. [Rust 예제](../../examples/handbook/src/bin/import-paths.rs)와 [Python 예제](../../examples/handbook/python/import-paths.py)는 같은 YAML을 발행하고 첫 응답을 확인한다.

이전 루트 import와 Rust prelude에서 고급 기능을 쓰던 코드는 아래 모듈을 명시한다. 같은 이름의 옛 경로는 유지하지 않는다.

| 기능 | Rust | Python |
|---|---|---|
| 정의 검증·저장 | `use stonetread::definition::{AgentStore, CheckedAgent};` | `from stonetread.definition import AgentStore, CheckedAgent` |
| 선언·검사한 자원 | `use stonetread::{AgentResources, ToolsetSelection};` | `from stonetread import AgentResources, ToolsetSelection` |
| 워커와 실행 한도 | `use stonetread::{WorkerSettings, ExecutionLimits};` | `from stonetread import WorkerSettings, ExecutionLimits` |
| MySQL | `use stonetread::store::MysqlStore;` | `from stonetread.store import MysqlStore` |
| 예약과 재시도 | `use stonetread::jobs::{job, Jobs};` | Rust 전용 |
| 순차 실행 | `use stonetread::dispatch::DispatchPlan;` | `from stonetread.dispatch import DispatchPlan` |
| 독립 작업 간 의존성 | `use stonetread::task::TaskGraph;` | `from stonetread.task import TaskGraph` |
| 공개 출력 | `use stonetread::output::OutputCursor;` | `from stonetread.output import OutputCursor` |
| [첨부 파일](../components/attachments.mdx) | `use stonetread::{ContentPart, FileRef, files::FileStore};` | `from stonetread import FileRef`와 `from stonetread.files import FileStore` |
| AG-UI | `use stonetread::agui::AguiRunOptions;` | `from stonetread import agui` |
| 특정 오류 | `use stonetread::ErrorCode;` | `from stonetread.errors import InvalidArgumentError` |

Rust prelude는 `AgentStore`, `AgentSource`, `Store` trait과 `WorkerSettings`, `ExecutionLimits`, `Outcome`, `TaskStatus`를 포함한다. 위의 명시적 경로는 필요한 이름만 고를 때 쓴다. `mysql`은 기본 기능이고 `mcp`, `telemetry`, `otlp`, `openai-responses`는 선택 기능이다. MCP와 관측 설정은 각각 `stonetread::mcp`, `stonetread::telemetry`에서 가져온다.

## 순차 실행 계획

[DispatchPlan](multi-agent.md)은 메시지와 실행 순서를 함께 저장한다. `dispatch`로 시작하고 `dispatch_handle`로 다시 연다. `wait`는 입력을 기다리는 중에도 반환하고 `cancel`은 후속 단계까지 중단한다. 화면 요청에는 메시지별로 계획을 지정하는 `agui::dispatch`를 사용한다.

## Runtime

앱이 시작할 때 `Store`, `ModelProvider`와 `Agent` 또는 `AgentResolver`를 등록하고 `Runtime`을 시작한다. Rust에서는 `Runtime::builder().build().await?`, Python에서는 `async with Runtime(...) as runtime`을 쓴다. 고정 agent는 Rust의 `.agent(agent)` 또는 Python의 `agents=[agent]`로 등록한다.

아래 표는 비동기 호출의 인자를 비교한다. Rust 호출은 `.await?`, Python 코루틴은 `await`로 완료를 기다린다. Python의 `agui.subscribe`, `agui.sse`, `agui.watch`는 구독 객체를 즉시 반환하므로 표에 등록을 기다리는 `.open()`까지 표시했다. `thread`는 Rust에서 `ThreadId`, Python에서 대화 ID 문자열이다. `user`는 **앱이 인증한 사용자**다.

| 작업 | Rust | Python |
| --- | --- | --- |
| 실행 계획 접수 | `dispatch(&thread, message, plan)` | `dispatch(thread, message, plan=plan)` |
| 메시지 ID로 계획 열기 | `dispatch_handle(&thread, message_id)` | `dispatch_handle(thread, message_id)` |
| run이 속한 계획 찾기 | `run.dispatch()` | `run.dispatch()` |
| 대화에서 run 시작 | `run(RunRequest::new(&thread, key).message(message))` | `run(thread, key, messages=[message])` |
| 대화 없는 작업 시작 | `run(RunRequest::threadless(key).run_id(id).messages(messages))` | `run(agent=key, threadless=True, run_id=id, messages=messages)` |
| 서버가 지정한 도구 한 건 실행 | [`invoke_tool(request)`](permissions.md#host-invocation) | Rust 전용 |
| 단건 호출의 현재 실행·승인·결과 확인 | `tool_invocation(request.root_id(), &viewer)` | Rust 전용 |
| 기존 run 열기 | `run_handle(&RunRef::new(&thread, id))` | `run_handle(RunRef(thread, id))` |
| 독립 작업의 루트 run 열기 | `run_handle(&RunRef::threadless(id))` | `run_handle(RunRef(None, id))` |
| 독립 작업의 후속 run 열기 | `run_handle(&RunRef::standalone_child(root, id))` | `run_handle(RunRef(None, id, root))` |
| 원 실행과 후속 실행 진행 확인 | `run.progress(&user)` | `await run.progress(by=user)` |
| run 중지 요청 | `run.cancel()` | `run.cancel()` |
| 대화의 대기·실행 작업 중지 | `cancel_thread(&thread)` | `cancel_thread(thread)` |
| 메시지만 추가 | `append(&thread, messages)` | `append(thread, messages)` |
| [독자별 대화 이력](../components/messages.mdx#history) | `read_message_page(&thread, &user, cursor, 25)` | `read_message_page(thread, cursor, by=user, scan_limit=25)` |
| [첨부 원본 읽기](../components/attachments.mdx#read) | `read_file(&thread, &user, &file)` | `read_file(thread, file, by=user)` |
| 특정 run의 질문에 답하기 | `run.answer(answers, &user)` | `run.answer(answers, by=user)` |
| 정책 변경으로 승인 질문 한 건 철회 | [`run.withdraw_approval(&question)`](permissions.md#withdraw-approval) | Rust 전용 |
| 대화에서 질문에 답하기 | `answer(&thread, answers, &user)` | `answer(thread, answers, by=user)` |
| 질문·답변과 요청 ID를 함께 접수 | `answer_once(&thread, request_id, answers, &user)` 또는 `run.answer_once(request_id, answers, &user)` | `run.answer_once(answers, by=user, request_id=request_id)` 또는 `answer_once(thread, answers, by=user, request_id=request_id)` |
| 브라우저 도구 결과 제출 | `submit_tool_results(&thread, results)` | `submit_tool_results(thread, results)` |

`run()`은 접수 시점의 상태를 담은 `RunHandle`을 반환한다. `run_handle()`은 저장소를 읽지 않고 같은 실행의 식별자로 핸들을 만든다. 이때 `status`는 `None`이고, `current_status()`를 호출하면 해당 실행이 있는지와 현재 상태를 확인한다. `run.wait()`는 해당 실행의 결과를 기다린다. 대화 run은 같은 thread의 메시지를 읽고 실행 순서를 공유한다. 독립 작업은 고유한 루트 ID로 이력을 구분한다. 접수 응답이 유실될 수 있는 작업은 호출 전에 `run_id`를 정한 뒤 재시도할 때 같은 입력과 ID를 사용한다. [실행 범위와 재접속](../components/runtime.mdx)

### 대화에 속한 독립 작업

[`Collaboration`을 설정한 Agent](collaboration.md)에 일을 맡기면 `TaskHandle`을 받는다. 실행이 여러 번 이어져도 Rust의 `task.id()`와 Python의 `task.id`로 같은 일을 추적한다. [Task와 Run의 관계 및 두 SDK 예제](task-and-run.md)

| 작업 | Rust | Python |
| --- | --- | --- |
| 새 작업 접수 또는 동일한 요청 재전송 | `start_task(TaskRequest::new(&thread, key, &user, request_id, text))` | `start_task(thread, key, text, by=user, request_id=request_id)` |
| 대화 상속과 결과 공개를 선택해 시작 | `start_task(TaskRequest::new(&thread, key, &user, request_id, text).inherit_context(true).publish_result(true))` | `start_task(thread, key, text, by=user, request_id=request_id, inherit_context=True, publish_result=True)` |
| 새 공개 질문과 Task의 원자적 접수 | `start_task(TaskRequest::for_message(&thread, key, &user, message).inherit_context(true).publish_result(true))` | `start_task(thread, key, message, by=user, inherit_context=True, publish_result=True)` |
| 완료된 답변 게시 | `task.publish_result(&user)` | `task.publish_result(by=user)` |
| 여러 작업의 종료 상태 확인 | `wait_tasks(&thread, [&a, &b], &user)` | `wait_tasks(thread, [a, b], by=user)` |
| 모두 성공한 뒤 다음 질문 접수 | `run(request.wait_for([&a, &b]))` | `run(thread, key, messages=[message], requested_by=user, wait_for=[a, b])` |
| 기존 작업 열기 | `task_handle(&thread, task_id)` | `task_handle(thread, task_id)` |
| 작업 핸들과 검증에 사용한 스냅샷을 한 번에 열기 | `open_task(&thread, task_id)` | `open_task(thread, task_id)` |
| 원 요청별 Root와 하위 작업만 조회 | `tasks_for_requests(&thread, &["a", "b"])` | `tasks_for_requests(thread, ["a", "b"])` |
| 한 Root의 전체 작업 조회 | `task.family(&by)` | `task.family(by=by)` |
| 특정 작업의 변경 구독 | `watch_task(&thread, task_id, &by)` | `watch_tasks(thread, by=by, task_id=task_id)` |
| 필요한 실행만 진행 조회 | `run_progress(&[(run_ref, by)])` | `run_progress([(run_ref, by)])` |
| 원 요청 ID로 최초 작업만 조회 | `task_for_request(&thread, request_id, &by)` | `task_for_request(thread, request_id, by)` |
| 진행 중인 작업에 지시 추가 | `task.steer(&user, message_id, text)` | `task.steer(text, by=user, message_id=message_id)` |
| 같은 사용자의 대화 전체에서 요청 ID를 확인하고 지시 추가 | `task.steer_once(&user, request_id, text)` | `task.steer_once(text, by=user, request_id=request_id)` |
| [서버가 확인한 외부 알림 전달](collaboration.md#task-inputs) | `task.deliver_event(&user, TaskEvent::new(source, event_id, reference)?)` | `task.deliver_event(by=user, source=source, event_id=event_id, reference=reference)` |
| 지시·알림 수신 기록 조회 | `task.input_receipt(&user, TaskInputKey::steer(id))` 또는 `TaskInputKey::event(source, event_id)` | `task.input_receipt(by=user, message_id=id)` 또는 `task.input_receipt(by=user, source=source, event_id=event_id)` |
| [입력을 예약한 실행의 상태와 응답 유무](collaboration.md#task-inputs) | `task.input_observation(&user, key)` | `task.input_observation(by=user, message_id=id)` 또는 `task.input_observation(by=user, source=source, event_id=event_id)` |
| [실행 준비 시 Task 소속 조회](skills-and-toolsets.md) | `start.team()` | `start.team` |
| 현재 상태 조회 또는 종료 대기 | `task.snapshot()`, `task.wait()` | `task.snapshot()`, `task.wait()` |
| 현재 사용자에게 보이는 도구 질문 조회 | `questions_for(&user).thread(&thread)` | `questions_for(user, thread=thread)` |
| 해당 Task와 하위 Task의 질문 대기 | `task.wait_for_questions(&user)` | `task.wait_for_questions(by=user)` |
| 요청자가 [도구 호출별 효과·상태·사유](delegated-approvals.md#outcomes) 조회 | `task.tool_outcomes(&user)` | `task.tool_outcomes(by=user)` |
| 승인한 호출의 응답이 유실되면 [원본을 조회하고 같은 Task 재개](delegated-approvals.md#retry-observation) | `task.retry_target(&user, &question)`, `task.reconcile_retry(&user, &target, &observation)` | Rust 전용 |
| 원 호출과 연결된 별도 관찰 조회 | `task.tool_observation(&user, &outcome)` | Rust 전용 |
| 다른 Toolset 소유자가 승인한 Task 원본 확인 | 앞의 세 메서드에서 `&user` 대신 [`RetryAccess::delegated(&requester, &owner, connection_id)`](delegated-approvals.md#retry-observation)를 사용한다. 고정 대상이 있는 호출에는 본인 승인과 위임 승인 모두 `.target(&target)`을 붙인다 | Rust 전용 |
| [실행 관계](delegated-approvals.md#result-references) 조회 | `run.relations()` | `run.relations()` |
| 원래 실행의 호출 상태 조회 | `run.tool_call(&id)` | `run.tool_call(id)` |
| [Task의 서버 도구 실행 확인](delegated-approvals.md#tool-dispatch) | `task.tool_dispatch(&user, &entry)` | `task.tool_dispatch(entry, by=user)` |
| 승인된 범위에서 저장된 원문 대조 | `task.tool_result(&user, &entry)`, `run.tool_result(&id, Some(&user))` | `task.tool_result(entry, by=user)`, `run.tool_result(id, by=user)` |
| 저장한 판본만 다시 읽기 | `pointer.resolve(&run, Some(&user))` | `pointer.resolve(run, by=user)` |
| 작업과 그 하위 작업 중지 | `task.cancel()` | `task.cancel()` |
| [독립 작업 간 의존·중단 판단](task-and-run.md#task-graph) | `TaskGraph::new(nodes)?.plan(states, limit)?` | `TaskGraph(nodes).plan(states, max_active=limit)` |
| 요청자별 작업 목록 구독 | `watch_tasks(&thread, &user)` | `watch_tasks(thread, by=user)` |
| [한 작업의 비공개 이벤트 재생](collaboration.md#task-events) | `agui::subscribe_task(&runtime, &thread, task_id, &user, agui::Subscribe::after(seq))` | `agui.subscribe_task(runtime, thread, task_id, by=user, after=seq)` |
| 작업별 실행 ID와 사용량 조회 | `task.usage(&user)` | `task.usage(by=user)` |

독립 Task에서 질문이 열리면 상태가 `waiting_input`이 된다. `task.wait()`는 종료를 기다린다. 승인 화면을 띄우려면 `wait_for_questions`나 `questions_for`를 사용한다. `request.refuse_questions(true)`로 질문을 막을 수 있다. `.reuse_thread_grants(true)`로 원래 대화의 허용을 재사용할 수 있다. Python은 `start_task`에서 같은 이름의 키워드 인자를 받는다. 두 옵션의 기본값은 `false`다. [위임 승인](delegated-approvals.md)

독립 Task별 전체 기한은 [Task의 전체 기한과 실행 시간](collaboration.md#time-limits)에서 정한다. Rust는 `request.task_timeout(Duration::from_hours(2))`, Python은 `task_timeout=7200`으로 2시간을 지정한다. 같은 요청을 재전송할 때도 최초 옵션을 유지한다.

[고객지원 예제](../../examples/deskhand/examples/ticket_status.rs)는 같은 대화에서 선택한 요청에 해당하는 작업만 읽는다. `tasks_for_requests`에는 Task ID가 아닌 최초 접수 키를 준다. 없는 요청은 제외하고 중복 키를 한 번만 처리한다. 완료·취소된 작업도 포함하므로 반환 전 소유자와 공개 범위를 확인한다. `open_task`의 스냅샷은 조회 당시 값이며 이후 상태는 핸들에서 다시 확인한다. 특정 Task만 구독할 때도 파일 접근을 전달마다 검사한다.

`run_progress`는 인증한 요청자와 실행 범위가 일치하는 경우에만 입력 위치에 진행 정보를 돌려준다. 없는 실행과 타인 실행은 해당 위치가 비어 있고, 대화가 삭제되면 오류를 반환한다. 병합과 승인 재개는 단건 조회와 동일한 규칙으로 원 요청을 따른다.

`FinishedRun.request`는 일반 실행의 최초 요청을 가리키며, `task_roots`에는 그 요청의 현재 턴까지 실제 접수된 독립 업무 ID가 담긴다. `FinishedTask.origin`은 모델이 시작한 업무의 출처이고, `context_agents`는 이 Root가 실제로 받은 보고에 참여한 역할을 포함한다. `descendants`는 해당 Root의 자식과 후속 작업의 식별자와 상태로 한정한다. 통지는 재전달될 수 있어 앱이 원 요청별로 게시를 중복 제거하고 현재 권한을 확인한다.

### 외부 메시지 재전송

외부 시스템이 같은 알림을 재전송할 수 있으면 `accept_message`를 사용한다. 앱이 인증한 작성자와 대화를 선택하고, 출처와 그 출처 안에서 안정적인 사건 키를 제공한다. 실행 ID는 엔진이 정한다. 첫 접수 때 외부 요청 키를 실제 실행 ID와 메시지 순번에 연결해 둔다. 응답이 유실되어 같은 대화·출처·키로 원문을 다시 보내면 처음 메시지의 순번과 그 입력을 처리하는 실행 핸들이 돌아온다. 같은 키의 본문·작성자 ID·에이전트가 바뀌면 `INVALID_ARGUMENT`로 거절한다.

**Rust**

```rust
let message = ExternalMessage::new("inbox", "event-108", "오늘 할 일을 알려줘");
let first = runtime.accept_message(&thread, "assistant", &owner, message.clone()).await?;
let retry = runtime.accept_message(&thread, "assistant", &owner, message).await?;
assert!(retry.replayed);
assert_eq!(first.message_seq, retry.message_seq);
```

**Python**

```python
from stonetread import ExternalMessage

message = ExternalMessage("inbox", "event-108", "오늘 할 일을 알려줘")
first = await runtime.accept_message(thread, "assistant", message, by=owner)
retry = await runtime.accept_message(thread, "assistant", message, by=owner)
assert retry.replayed
assert first.message_seq == retry.message_seq
```

`MemoryStore`와 `MysqlStore`는 어떤 외부 요청을 어느 실행에 연결했는지 메시지·실행 예약과 함께 저장한다. 저장소를 직접 구현한 앱은 `Store::accept_external_message`가 이 동작을 지원하도록 구현해야 한다. 프로세스 재시작 뒤에도 이 접수 기록을 유지하려면 영속 저장소를 사용한다.

### 공개 답변 이어 읽기

[공개 답변](../components/messages.mdx)은 Rust의 `runtime.read_output_page(&thread, cursor.as_ref(), 50).await?` 또는 Python의 `await runtime.read_output_page(thread, cursor, scan_limit=50)`으로 읽는다.

첫 커서는 `None`이다. 사용자의 대화 접근 권한을 확인한 뒤 페이지를 처리하고 대화별로 커서를 저장한다. `has_more()`가 참이면 결과가 비어 있어도 같은 구간을 계속 읽는다. 거짓이면 다음 조회 때 같은 커서로 새 답변을 읽는다. 실행 완료는 `run.wait()`로 확인한다.

### AG-UI 요청 받기

Rust는 `use stonetread::agui;`, Python은 `from stonetread import agui`로 가져온다. HTTP 요청과 화면 구독 함수에는 실행 중인 `runtime`을 첫 인자로 넘긴다. 앱은 대화와 요청자 권한을 먼저 검사한다.

| 작업 | Rust | Python |
| --- | --- | --- |
| 단일 요청의 응답만 구독 | `agui::respond_run(&runtime, &thread, key, &request, &user)` | `agui.respond_run(runtime, thread, key, request, by=user)` |
| 대화 전체를 유휴 상태까지 구독 | `agui::respond_thread(&runtime, &thread, key, &request, &user, after)` | `agui.respond_thread(runtime, thread, key, request, by=user, after=after)` |
| [응답 범위 자동 선택](../components/streaming.mdx) | `agui::respond(&runtime, &thread, key, &request, &user, after)` | `agui.respond(runtime, thread, key, request, by=user, after=after)` |
| [실행 옵션을 지정하고 응답 구독](runtime.md#skill을-선택해-접수하기) | `agui::respond_with(&runtime, &thread, key, &request, &user, after, options)` | `agui.respond_with(runtime, thread, key, request, by=user, after=after, options=options)` |
| 구독 없이 응답 하나 예약 | `agui::accept(&runtime, &thread, key, &request, &user)` | `agui.accept(runtime, thread, key, request, by=user)` |
| 실행 옵션을 지정하고 예약된 Run ID 조회 | `agui::accept_with(&runtime, &thread, key, &request, &user, options)` | `agui.accept_with(runtime, thread, key, request, by=user, options=options)` |
| 새 메시지마다 계획 예약 | `agui::dispatch(&runtime, &thread, &request, &user, route)` | `agui.dispatch(runtime, thread, request, by=user, plans=plans)` |
| 앱에서 응답할 agent를 선택 | `agui::receive(&runtime, &thread, &request, &user)` | `agui.receive(runtime, thread, request, by=user)` |
| 대화 구독 | `agui::subscribe(&runtime, &thread, agui::Subscribe::after(seq))` | `await agui.subscribe(runtime, thread, after=seq).open()` |
| SSE 응답 | `agui::sse(subscription)` | `subscription.as_sse()` (`agui.respond` 결과) 또는 `await agui.sse(runtime, thread, after=seq).open()` |
| 삭제되지 않은 대화인지 확인 | `thread_exists(&thread)` | `thread_exists(thread)` |
| [개별 실행에서 나온 텍스트 이어 읽기](output.md#run-text) | `agui::subscribe_run_text(&runtime, &run.run_ref(), &user, after.as_ref())` | `agui.subscribe_run_text(runtime, run.run_ref, by=user, after=after)` |
| 대화의 특정 실행 상태와 질문 조회 | `agui::run_snapshot(&runtime, &thread, &run_id)` | `agui.run_snapshot(runtime, thread, run_id)` |
| 화면에 표시할 대화 조회 | `agui::snapshot(&runtime, &thread)` | `agui.snapshot(runtime, thread)` |
| 대화의 공개 메시지 한 건 대조 | `public_message(&thread, &message_id)` | — |
| 숨은 메시지까지 저장 순서로 조회 | `stored_messages(&thread)` | `stored_messages(thread)` |
| 마지막 이벤트 순번 조회 | `last_event_seq(&thread)` | `last_event_seq(thread)` |
| 여러 대화의 변경 알림 받기 | `agui::watch(&runtime, threads)` | `await agui.watch(runtime, threads).open()` |

`respond`는 새 사용자 메시지와 응답 run의 예약을 같은 트랜잭션에 기록한다. 이미 접수된 메시지 ID를 재전송하면 입력을 다시 저장하거나 새 응답 run을 추가하지 않는다. `receive`는 접수 결과 `Received`를 반환한다. 앱은 새 메시지를 보고 응답할 agent를 선택하고, 클라이언트 도구 목록을 해당 run에 전달한다. 승인 답이나 브라우저 도구 결과가 이어가는 실행은 접수 결과에 포함될 수 있다. [원자적 접수](runtime.md#respond의-입력-접수와-run-예약) · [HTTP 서버 예제](../examples/server.md)

`agui::dispatch`의 Rust `route` 함수는 메시지와 클라이언트 도구 목록을 받는다. Python `plans`에는 메시지 ID를 키로, `DispatchPlan`을 값으로 넣는다. [메시지별 실행 계획](multi-agent.md)

### 조회와 관리

| 작업 | Rust | Python |
| --- | --- | --- |
| 대화별 run 요약 | `run_summaries(RunSummaryQuery::new().threads(threads))` | `run_summaries(threads=threads)` |
| 기억한 승인 조회 | `grants(GrantQuery::new().thread(&thread))` | `grants(thread=thread)` |
| 앱에서 승인 등록 | `grant(new_grant)`, `NewGrant`에 대상과 승인자를 지정 | `grant(key_of_agent, grant_key, thread=thread, requested_by=user, granted_by=editor)` |
| 승인 철회 | `revoke_grant(grant_id, &user)` | `revoke_grant(grant_id, by=user)` |
| 일반 대화와 동기 위임이 끝났는지 확인 | `thread_activity(&thread)`, `ThreadActivity::is_idle()` | `thread_activity(thread)`, `ThreadActivity.is_idle()` |
| 대화 보관 | `archive_thread(&thread)` | `archive_thread(thread)` |
| 대화 삭제 | `delete_thread(&thread)` | `delete_thread(thread)` |

`grants`는 저장소 시각을 기준으로 만료되거나 철회된 승인을 기본 목록에서 제외한다. 이력까지 조회하려면 Rust에서 `GrantQuery::new().include_revoked()`를, Python에서 `grants(include_revoked=True)`를 쓴다. 이력 조회로 해당 권한이 다시 활성화되지는 않는다.

`run_summaries`에서 대화 목록을 생략하면 모든 대화를 대상으로 검색한다. 빈 목록을 명시하면 결과도 비어 있다. 독립 작업의 완료 요약은 observer가 받은 `FinishedRun`에서 읽는다. 보관된 대화는 새 실행을 받지 않고, 삭제된 대화는 같은 ID로 다시 만들 수 없다. [Store](../components/store.mdx) · [Permission](../components/permissions.mdx)

### 끝내기

Rust의 `runtime.shutdown().await`와 Python의 `await runtime.shutdown()`이 종료를 요청한다. Python의 `async with`는 블록을 나갈 때 이를 호출한다. 열린 구독을 닫고 진행 중인 작업을 정리한 뒤 담당권을 반납한다. MySQL을 공유하는 다른 워커는 인계된 작업을 이어갈 수 있다. 완료한 run의 결과는 종료 뒤에도 저장소에서 조회할 수 있다. [서버 종료와 워커 인계](../examples/operations.md)

### 설정과 기본값

일반적인 메모리 실행 예제는 저장소, 모델 제공자와 Agent만 지정한다. 운영 코드에서는 필요한 값만 두 그룹으로 전달한다. Rust는 `.worker(WorkerSettings { .. })`와 `.limits(ExecutionLimits { .. })`, Python은 `worker=WorkerSettings(...)`와 `limits=ExecutionLimits(...)`를 사용한다. Rust에서 같은 그룹을 다시 지정하면 전체 그룹이 교체된다. 대화 문맥은 기존 `ContextPolicy`에 둔다. 승인 위임과 질문 열람·답변 권한은 각각 명시적으로 설정한다.

`worker.store_retry_for`를 생략하면 기본 간격으로 세 번 재시도한다. 선택적인 작업 한도를 생략하면 그 한도는 적용하지 않는다. 시간과 횟수를 0으로 지정하면 잘못된 필드 경로를 포함한 오류가 발생한다. Rust `build_validator()`는 모델·도구 등록과 실행 제한을 검사하고 워커 설정은 사용하지 않는다.

| 설정 | 기본값 | 조정하는 동작 |
| --- | --- | --- |
| `worker.name` | 자동 생성 | 워커 식별자. 직접 정하면 공백 없는 인쇄 가능한 ASCII 1~128자를 사용한다. |
| `worker.lease_duration` | 15초 | 워커의 담당 기한. `worker.flush_interval`의 세 배 이상이어야 한다. |
| `worker.flush_interval` | 100ms | 이벤트를 모아 저장하고 다른 워커의 기록을 확인하는 주기 |
| `worker.max_concurrent_runs` | 64 | 한 워커가 동시에 담당하는 run 수 |
| `worker.max_attempts` | 5 | 워커 실패 허용 한도. 정상 종료로 인계한 경우는 실패 횟수에서 제외한다. |
| `worker.shutdown_timeout` | 20초 | 종료 시 실행 중인 작업이 저장 지점에 도달하기를 기다리는 시간 |
| `worker.observer_retry_for` | 24시간 | 완료 시각을 기준으로 observer 전달을 재시도하는 기간 |
| `worker.store_write_timeout` | 15초 | 펜스로 보호하는 개별 쓰기, 소유권 변경·갱신, 커밋 확인 및 인계 복구 조회의 마감. 인계 이벤트는 페이지마다 적용한다. 결과를 모르는 쓰기는 같은 내용과 순번으로 재시도한다. |
| `worker.store_retry_for` | 기본 세 번 재시도 | 일시적인 `STORE_FAILED`를 처음 받은 뒤 펜스 쓰기에 쓸 총 재시도 시간. 양수이며 최대 24시간이다. 설정하면 50ms, 200ms, 이후 800ms 간격으로 남은 시간 안에서 재시도한다. |
| `limits.subagent_timeout` | 30분 | 개별 위임 기한을 생략한 경우에 적용한다. 1초부터 24시간까지 허용한다. |
| `limits.max_subagents_per_step` | 8 | 한 단계에서 대기할 위임 수. 1~64개까지 허용한다. |
| `limits.client_tool_timeout` | 60초 | 브라우저 도구의 결과를 기다리는 시간 |
| `limits.question_timeout` | 일반 질문은 기본 만료 없음 | 질문에 기간을 설정하지 않았을 때 적용한다. [위임 질문의 기한](delegated-approvals.md#clock)은 별도 상한이 있다. |
| `limits.hook_timeout` | 제한 없음 | Resolver, context source, gate 등 앱 콜백을 기다리는 시간. 이미 시작된 동기 콜백의 부수효과는 반환 이후에도 남을 수 있다. |
| `limits.tool_timeout` | 제한 없음 | 디스패치한 도구의 실행을 기다리는 시간. 보낸 요청의 결과를 알 수 없는 경우에는 결과 불명으로 처리한다. |
| `limits.max_parallel_tools` | 제한 없음 | 한 단계에서 동시에 디스패치하는 도구 수 |
| `limits.operation_max_model_calls` | 제한 없음 | 최초 run과 이어지는 run에서 함께 쓰는 모델 호출 수. 압축과 이전 시도에서 예약한 호출을 포함한다. |
| `limits.operation_max_tokens` | 제한 없음 | 제공자가 보고하거나 엔진이 추정한 입력·출력 토큰 합계. 한도에 도달하면 다음 모델 요청을 막는다. 이미 보낸 요청의 사용량으로 한도를 넘을 수 있다. |
| `limits.operation_timeout` | 제한 없음 | 같은 작업의 run들이 실행 중이었던 시간의 합. 대기열과 run 사이의 승인·클라이언트 대기는 제외하며, 실행 중의 워커 복구 시간은 포함한다. |
| `delegated_approvals` | 꺼짐 | 독립 Task와 하위 Agent가 도구 승인, 정책 입력, 재실행 여부를 물을 수 있게 한다. |
| Rust `retire_observer(name)`, Python `retired_observers` | 빈 목록 | 지정한 이름의 처리 기한이 지난 미전달 행을 포기한다. 해당 observer를 전달할 구버전 워커가 배출된 뒤에 설정한다. |

Rust는 `Duration`, Python은 초 또는 `datetime.timedelta`로 기간을 전달한다. `context_policy`와 `output_speed`는 Runtime의 기본 정책이며 agent별로 재정의할 수 있다. [EngineSettings](../../crates/stonetread-engine/src/settings.rs) · [운영 예제](../examples/operations.md)

`is_ready()`는 이 워커의 엔진과 구독 계층이 새 작업을 받을 수 있는지 동기적으로 확인한다. `worker_status()`는 현재 보유한 run 수, 마지막으로 시작한 run의 대기 시간, 인계 횟수, 진행 중인 가장 오래된 쓰기의 경과 시간, 쓰기 재시도·시간 초과 횟수, 구독 계층의 이벤트 조회 재시도 횟수와 공유 저장소의 미전달 observer 행 수를 반환한다. 저장소의 응답을 기다릴 수 있는 상태 조회이며, Rust와 Python 모두 비동기로 호출한다. [실행 상태](../../crates/stonetread-engine/src/status.rs)

Rust에서 OpenTelemetry로 실행을 추적하려면 [Runtime의 OTLP 예제](../components/runtime.mdx#opentelemetry)를 참고한다. [Store 업그레이드](../components/store.mdx#dispatch-store)에는 MySQL 마이그레이션 7과 직접 구현한 Store의 변경점이 있다.

## Agent {#agent}

`Agent`에는 **실행에 사용하는 키**와 모델 이름이 필요하다. Rust는 `Agent::builder("writer").model("scripted").build()?`, Python은 `Agent("writer", model="scripted")`로 만든다. 표시 이름 `name`은 화면에 쓸 수 있다. 실행을 요청할 때는 등록한 agent의 키를 전달한다. 키에 해당하는 고정 agent가 없으면 설정한 resolver의 `resolve(start)`를 호출한다. [Agent & AgentResolver](../components/agents.mdx)

v0.1.0 이후 추가된 [도구 호출 한도](../components/agents.mdx#tool-call-limits)는 Rust의 `max_tool_calls`와 `tool_call_limit`, Python의 `max_tool_calls`와 `tool_call_limits`로 지정한다. 두 설정은 독립적이며 생략하면 해당 한도가 없다. 같은 이름의 설정은 마지막 값이 적용된다.

## 런타임 Agent 정의

`RuntimeBuilder::catalog`로 구현 목록을 등록하고 `agent_source`로 정의를 불러온다. `agent_resolver`와 함께 등록할 수 없다. 앱이 조회를 허용한 뒤 `Runtime::lookup_agent`로 저장된 정의와 버전을 읽는다. `runtime.validator()?.check(spec).await?`로 정적 구성을 확인하고 `CheckedAgent::resources`로 실제 대상을 검사한다. [`agent_policy`](agent-definitions.md#execution-policy)는 고정·소스·사용자 지정 Agent의 실행 권한을 확인한다. `source_layer`는 소스의 정의에만 앱 설정을 더한다. [파일과 DB 정의](agent-definitions.md)

## ModelProvider {#model-provider}

`ModelProvider`는 `Runtime`에 등록한다. `provider:model`에서 접두사가 등록된 제공자 이름이면 그 제공자에 `model`을 전달한다. 전체 이름이 제공자 이름과 같으면 해당 제공자를 선택한다. 콜론이 없는 나머지 이름은 첫 제공자로 보낸다. 등록하지 않은 접두사는 오류다. 콜론을 포함한 모델은 `ollama:qwen3:8b`처럼 제공자를 붙인다. [ModelProvider](../components/model-provider.mdx) · [모델 선택 구현](../../crates/stonetread-core/src/model.rs)

[Gemini Native Provider](../components/model-provider.mdx#gemini)는 두 SDK에서 `GEMINI_API_KEY`를 읽는 `gemini()`와 명시적인 키를 받는 `Gemini`를 제공한다. 에이전트에는 `gemini:<모델 ID>`를 지정한다. 도구 호출 뒤 승인으로 중단하면 동일한 저장소에서 `answer`로 재개할 수 있다.

OpenAI Responses는 Rust에서 `openai-responses` 기능을 켜고 `openai_responses()?`, Python에서 `openai_responses()`로 등록한다. Rust의 `OpenAiCompatible::tool_policy`로 [모델별 그룹 전송과 지연 로딩](../components/model-provider.mdx#tool-groups)을 정한다. `Runtime::builder().tokenizer(model, counter)`는 [모델별 토큰 계산](../components/context.mdx)에 사용할 `TokenCounter`를 지정한다.

모델 요청을 검사할 때는 `ScriptedProvider`의 요청 기록을 읽는다. Rust의 `ChatMessage`와 Python의 `testing.ChatMessage`에는 모델에 전달된 텍스트와 역할이 있다. `framework` 표시는 숨은 참고 메시지, 압축 요약, 압축용 입력, 도구 결과를 대신하는 메시지를 구분한다. [모델 메시지 정의](../../crates/stonetread-core/src/model.rs)

## Tool

Rust의 `#[tool]`과 Python의 `@tool`은 함수 이름·문서 주석 또는 docstring·인자 타입으로 모델에 제공할 도구 설명을 만든다. Rust의 `#[tool(factory = search_tool)]`은 원본 함수를 유지하고 `.tool(search_tool)`로 등록할 함수를 따로 만든다. 도구는 `ToolContext`에서 호출 ID와 앱 데이터를 읽는다. 대화를 전제로 하는 도구는 Rust의 `conversation_id()`, Python의 `ctx.thread_id`로 대화 유무를 확인한다. 비멱등 작업에서 외부 요청의 실행 여부를 알 수 없으면 Rust는 `ToolError::unknown`, Python은 `ToolOutcomeUnknown`으로 알린다. [Tool & ToolContext](../components/tools.mdx) · [Client Tools](../components/client-tools.mdx)

| 도구 작성 | Rust | Python |
| --- | --- | --- |
| 모델에 공개할 이름 | `#[tool(name = "search")]` | 함수명 |
| 인자 설명·기본값 | 인자 위 `///`, 정수에 `#[arg(default = 5, min = 1, max = 100)]` | `Annotated`와 함수 기본값. `@tool(expose_defaults=True)`로 지원하는 기본값을 모델에 공개 |
| 구조체 입력 | `Input<T>`와 `#[derive(Deserialize, JsonSchema)]` | Pydantic 모델 타입 힌트 |
| 앱 데이터 | 필수 `Data<T>`, 선택 `cx.try_data::<T>()` | `ctx.data["key"]` |

### Rust의 로컬 도구 그룹 {#local-toolset}

독립적인 함수는 `#[tool]`로 정의하고 `.tool(function)`으로 등록한다. 이미 만든 목록은 `.tools(tools)`로 전달한다. 같은 객체의 메서드를 묶을 때는 `#[toolset(name = "issues", description = "담당 이슈 관리", target = issue_target)]`을 구체 타입의 `impl`에 붙인다. `issue.into_group()`이 만든 `ToolGroup`을 `.tool_group(...)`으로 등록한다. 멤버는 `RunsOn::Server`로 실행한다. MCP처럼 도구 목록이 동적인 경우 [`Toolset`](#toolset) 제공자를 `.toolset(provider)`로 등록한다.

- `#[tool]`이 붙은 `async fn method(&self, ...)`만 그룹에 포함한다. 원본 메서드를 보존하고 `gate`용 인자 타입에 서비스 타입명을 붙인다. 예를 들어 `Issue::close`는 `IssueCloseArgs`를 만든다.
- 기본 공개명은 `그룹명__멤버명`이다. `#[tool(name = "close")]`로 멤버명을 정할 수 있다. 기존 도구를 이전할 때 `flat_names = "preserve"`를 지정하면 멤버명을 공개명으로 그대로 사용한다.
- `target`에 지정한 동기 메서드는 런타임에서 대조할 `ToolTarget`을 반환한다. 특정 실행 대상이 없는 계산 그룹은 `stateless`를 지정한다. 일반 함수도 `.with_target(target)`으로 실행 대상을 지정할 수 있다.
- 서비스에서 `into_tools()`로 꺼낸 `Vec<Tool>`에도 멤버 정보가 남는다. 멤버마다 공개 범위를 다르게 설정할 때는 [Skill 전용 등록](../examples/tools.md#local-toolset-skill)을 사용한다. 이미 만들어 둔 개별 Tool에 그룹 정보가 없다면 `ToolGroup::new(name, description, tools)`에 접두어 없는 이름의 도구를 전달한다.
- `group.defer(["close"])?`는 멤버명으로 지연 로딩 후보를 지정한다. 존재하지 않거나 중복된 이름은 오류다. 모델 제공자의 로딩 정책이 검색을 허용할 때만 지연한다.

[로컬 도구 그룹 예제](../components/tools.mdx#local-toolset) · [실행 대상과 승인 재개](../components/permissions.mdx#tool-target) · [기존 도구 전환](../examples/tools.md#local-toolset-migration)

## Skill

Rust `Skill::from_dir(path)?.approval(Approval::new().remember_by_name()).pin_content()`와 Python `Skill.from_dir(path, approval=Approval(remember=True), pin_content=True)`는 본문과 첨부까지 같은 버전의 동의만 재사용한다. 지연 로더의 승인에는 불변 `revision`이 필요하다. `Agent::permissions()`는 Skill 이름과 승인 방식, 최종 기억 키도 보여 준다. [읽기 승인](skills-and-toolsets.md#skill-approval)

일반 스킬의 이름과 설명은 모델이 처음부터 볼 수 있다. 본문은 `read_skill`로 읽거나 실행 전에 선택한다. 앱이 등록한 스킬용 도구는 여러 스킬이 이름으로 공유할 수 있다. 모델은 활성 스킬이 선택한 로컬 함수와 원격 도구를 받는다. 한 스킬에 구현을 직접 연결하는 `SkillToolset`도 사용할 수 있다. 미리 싣거나 run 요청에서 선택한 스킬은 첫 요청부터 활성화된다. 모델이 직접 읽으면 다음 요청부터 활성화된다. 실행 시에는 해당 도구의 승인 규칙을 적용한다. [Skill & SkillToolset](../components/skills.mdx)

## Toolset {#toolset}

`McpToolset`은 MCP 2026-07-28 서버의 도구를 `그룹__도구` 형태로 제공한다. 앱이 지정한 계정과 인증 정보로 목록을 조회하고 run에서 사용할 정의를 고정한다. 승인 뒤 실행하기 전에 도구가 사라졌거나 입력 스키마·스킬 연결·계정이 달라졌으면 호출을 거절한다. Rust에서는 `mcp` feature를 켠다. Python 클래스는 `stonetread.mcp`에 있다. [McpToolset](../components/mcp.mdx)

`Toolset::gate(&self, tool, arguments, cx)`는 검증된 JSON 인자를 받는다. `ToolsetPolicy::ask()`, `ask_with(approval)`, `closed(reason)`에서 시작해 명시한 `open`·`approval`·`deny` 규칙을 추가할 수 있다. Python의 `policy=`는 같은 정책을 dict로 받는다. `McpToolset::from_config(config)`와 `McpToolset.from_config(data, credentials=f)`로 저장한 연결을 복원한다. [설정과 사용 예제](../components/mcp.mdx)

## Permission

`Agent::permissions() -> Vec<PermissionInfo>`와 `agent.permissions() -> list[PermissionInfo]`는 이름, 출처, 판정 종류와 동의 조건을 반환한다. `RememberInfo::matches_key`는 후보 검색에 사용한다. `Runtime::builder().require_declared_permissions()` 또는 Python `require_declared_permissions=True`로 로컬 도구의 선언을 강제한다. [정책 목록과 엄격 모드](../components/agents.mdx#declared-permissions)

도구·toolset·앱의 `gate`가 `PermissionDecision`을 반환해 실행 조건을 정한다. 승인이 필요한 호출은 질문을 기록하고 run을 중단한다. 앱이 인증한 사용자의 답을 `answer`에 전달하면 `may_answer`와 질문 상태를 확인하고, 허용된 경우 후속 run에서 호출을 이어간다. `approval`은 사람의 승인 여부를, `idempotent`는 결과를 모를 때 같은 작업을 재시도할 수 있는지를 표현한다. [Permission](../components/permissions.mdx)

| 용도 | Rust | Python |
| --- | --- | --- |
| 승인 선언 | `Tool::approval_with(Approval::new().remember("share:{team}"))` | `@tool(approval=Approval(remember="share:{team}"))` |
| 명시적 허용 | `Tool::open()` | `@tool(open=True)` |
| 전체 범위까지 제안 | `PermissionDecision::approval("공유?").remember("share").upto(Remember::Always)` | `PermissionDecision.approval("공유?", remember="share", upto="always")` |
| 질문의 상한 | `question.remember.as_ref().map(|r| r.upto)` | `question.remember.upto if question.remember else None` |

`may_view_question(question, by)`는 질문을 볼 수 있는지, `may_answer(question, answer, by)`는 실제 제출한 답을 허용할지 결정한다. 위임된 질문에 답하려면 두 검사를 모두 통과해야 한다. Rust `agui::interrupt(&question)`와 Python `agui.interrupt(question)`은 질문을 AG-UI 카드로 변환한다.

기본 상한 `thread`는 해당 범위에만 동의를 만든다. 하위 Agent와 `reuse_thread_grants`를 켠 Task는 원래 대화의 허용을 쓴다. 이 옵션이 꺼진 Task는 새 승인에 기억 선택지를 제공하지 않는다. [기억 키와 범위](declarative-permissions.md#upto)

## Subagent

부모 Agent에 `Subagent`를 등록하면 모델은 `delegate_task(agent, task)`로 작업을 맡길 수 있다. 자식은 독립 실행 범위에서 작업하고 마지막 답을 도구 결과로 돌려준다.

| 작업 | Rust | Python |
| --- | --- | --- |
| 자식 등록 | `.subagent(Subagent::new("researcher").description("자료 조사"))` | `Agent(..., subagents=[Subagent("researcher", "자료 조사")])` |
| 부모 대화 사본 전달 | `.context(SubagentContext::Conversation)` | `context="conversation"` |
| 해당 자식의 질문 금지 | `.refuse_questions(true)` | `Subagent("researcher", "자료 조사", refuse_questions=True)` |
| 위임 내역 조회 | `runtime.subagent_runs(&thread).await?` | `await runtime.subagent_runs(thread)` |
| 자식의 메시지 조회 | `runtime.run_handle(&run_ref).messages().await?` | `await runtime.run_handle(run_ref).messages()` |
| 대화 상태 확인 | `runtime.thread_activity(&thread).await?` | `await runtime.thread_activity(thread)` |

자식만 기다릴 때 `wait()`는 결과를 읽는 후속 run까지 따라간다. 자식이 승인을 요청하면 `Interrupted`로 돌아와 앱이 답할 수 있다. 승인이나 Client Tool 결과도 필요하면 현재 run의 결과를 반환한다. 자식이 작업 중이면 `subagents_pending`이 참이고 `is_idle()`은 거짓이다. 기본 제한은 자식당 30분(`limits.subagent_timeout`), 단계당 8건(`limits.max_subagents_per_step`)이다. [부모 추적과 복구](subagents.md)

## Message, RunHandle, Frame

| 객체 | 확인할 값 |
| --- | --- |
| `Message` | 메시지 ID, 발신 역할, 작성자, 내용. 화면 표시 여부와 모델 입력 포함 여부는 각각 `visible`, `in_context`로 구분한다. |
| `RunHandle` | run ID와 실행 참조. `status`는 접수 또는 진행 확인 시 관측한 상태다. 재접속 핸들에는 `None`이 들어가며, `current_status()`는 최신 상태를 조회한다. 병합된 run의 `wait()`는 작업을 이어받은 run의 결과를 반환한다. |
| `RunResult` | 마지막 완성 답변, 메시지, 사용량, 대기 중인 질문과 클라이언트 도구 호출. 본문과 첨부는 Rust의 `result.text()`와 `result.attachments()`, Python의 `result.text`와 `result.attachments`로 읽는다. |
| `Frame` | Rust는 `text()`, `kind()`, `event()?`를 제공한다. 모르는 종류는 `None`이다. Python은 `event` 딕셔너리를 제공한다. 선택적 `seq`가 있다. 재접속 커서는 화면에 적용한 마지막 순번이다. |

성공·승인 대기·취소·실패는 각각 `succeeded`, `interrupted`, `cancelled`, `failed`로 구분한다. 브라우저 도구를 요청한 run은 성공으로 끝나면서 `client_tool_calls`를 남길 수 있다. 서버 도구의 승인 답은 질문 ID로, 클라이언트 도구의 결과는 tool call ID로 제출한다. [Thread & Message](../components/messages.mdx) · [실행 결과](../components/runtime.mdx) · [브라우저의 결과 제출](../components/client-tools.mdx)

## ContextPolicy

`ContextPolicy`로 대화 압축, 완료 요약, 모델에 전달할 도구 결과의 크기를 설정한다. `RecentRuns`는 지정한 대화의 완료 요약을 다음 실행 문맥에 추가한다. 프로젝트 문서나 사용자별 정보를 제공하려면 `ContextSource`를 등록하고 `ContextAddition`을 반환한다. [Context 구성](../components/context.mdx)

## Extension API

| 앱이 구현할 동작 | Rust | Python |
| --- | --- | --- |
| 실행마다 agent 선택 | `agent_resolver_fn(f)` 또는 `AgentResolver::resolve` | 함수 또는 `resolve` 메서드 |
| 실행 전 지침·참고 메시지 추가 | `context_source_fn(f)` 또는 `ContextSource::before_run` | 함수 또는 `before_run` 메서드 |
| 실행 완료 후 앱 데이터 반영 | `run_observer_fn(f)` 또는 `RunObserver::run_finished` | 함수 또는 `run_finished` 메서드 |
| 도구 실행과 권한 판단 | 서버 도구, 도구·앱 gate, `may_view_question`, `may_answer` | `@tool`, 도구·앱 gate, `may_view_question`, `may_answer` |
| 저장 계층·모델 프로토콜 확장 | `Store`, `ModelProvider`, `Toolset`, 사용자 정의 압축·요약 구현 | 제공되는 저장소·모델·MCP 클래스와 정책을 조합 |

Rust에서는 [비동기 함수 등록 예제](../components/agents.mdx)를 참고한다. Python에서는 비동기 도구·콜백을 Runtime을 시작한 이벤트 루프에서 실행하고, 일반 동기 콜백에는 전용 worker를 사용한다. 도구에 지정한 동기 gate는 호출 즉시 결정을 반환해야 한다. [Python 바인딩](python-bindings.md)

## Testing

`ScriptedProvider`로 모델이 반환할 텍스트와 도구 호출을 정한다. `Pause`로 이벤트 도중 모델을 멈추고, `ScriptedToolset`으로 외부 서버 없이 승인·결과 전달을 확인한다. `assert_done()`은 준비한 대본이 기대한 대로 소비됐는지 검사한다. [Testing](../components/testing.mdx)

## 한도

| 항목 | 한도와 처리 |
| --- | --- |
| thread·run·message ID | 공백 없는 인쇄 가능한 ASCII 1~128자. 위반하면 `INVALID_ID`. |
| 모델에 제시할 도구 이름 | 1~64자의 영문자·숫자·밑줄·하이픈. 첫 글자는 영문자 또는 밑줄. |
| 도구 결과 | `ContextPolicy.tool_result_limit`은 기본 128 KiB, 허용 범위 1 KiB~1 MiB. 초과하면 UTF-8 문자 경계에서 자르고 생략 표시를 붙인다. |
| [첨부 파일](../components/attachments.mdx#providers) | 파일당 16 MiB, 한 메시지 또는 모델 요청당 16개·합계 32 MiB. 반복한 파일은 매번 계산한다. |
| 단일 저장 페이로드 | 최대 16 MiB − 1바이트. 입력 검증에서 초과하면 `INVALID_ARGUMENT`. 저장하는 JSON의 최대 깊이는 100. |
| 저장할 오류 설명 | 최대 65,535바이트. 긴 설명은 문자 경계에서 잘린다. |

MCP 도구 정의와 계정 이름 등 나머지 저장 한도는 [Store](storage.md#값의-한계)와 [공통 상수](../../crates/stonetread-core/src/limits.rs)에 있다.

## 오류

Python에서는 API 호출 자체가 실패하면 예외가 발생한다. **이미 접수된 run의 실패**는 `await run.wait()`가 반환한 `result.outcome`과 `result.error`에서 확인한다. Rust는 호출의 `Result`와 run의 `Outcome::Failed(error)`를 구분한다.

| 코드 | 확인할 대상 |
| --- | --- |
| `INVALID_ID`, `INVALID_ARGUMENT` | ID 형식, 요청 본문, 중복 등록, 범위나 설정 조합 |
| `THREAD_NOT_FOUND`, `RUN_NOT_FOUND` | 저장소와 실행 범위. 독립 작업을 조회할 때는 루트 run ID를 사용한다. |
| `THREAD_ARCHIVED`, `THREAD_DELETED` | 대상 대화가 새 입력을 받을 수 있는지 여부 |
| `AGENT_ALREADY_EXISTS`, `AGENT_REVISION_CONFLICT` | 사용 또는 삭제한 키의 중복 생성, 수정·삭제 시 버전 충돌 |
| `AGENT_NOT_FOUND`, `AGENT_SETUP_FAILED`, `SKILL_NOT_FOUND` | agent 키, resolver·context source, 선택한 스킬 |
| `QUESTION_NOT_PENDING`, `TOOL_CALL_NOT_FOUND` | 아직 답을 기다리는 질문 또는 결과를 기다리는 도구 호출인지 여부 |
| `ANSWER_NOT_ALLOWED`, `REMEMBER_NOT_OFFERED` | 응답 권한과 해당 질문이 제공한 기억 범위 |
| `MODEL_FAILED`, `STORE_FAILED` | 제공자와 저장소의 실패 상세 |
| `BUDGET_EXCEEDED` | 작업 전체의 모델 호출 수·토큰·실행 시간 한도 도달 |
| `TOO_MANY_STEPS`, `TOO_MANY_ATTEMPTS` | 모델 단계 한도 또는 담당 워커의 누적 실패 횟수 |
| `TOOLSET_UNAUTHORIZED`, `TOOLSET_UNAVAILABLE` | MCP 인증 정보, 서버 연결, 프로토콜 협상 |
| `TOOLSET_TOOL_CHANGED`, `TOOLSET_ACCOUNT_CHANGED`, `TOOL_NAME_CONFLICT` | 고정한 도구 정의·계정 또는 최종 도구 이름 |
| `OBSERVER_FAILED`, `SHUT_DOWN`, `INTERNAL` | observer 전달 실패, Runtime 종료, 내부 상태 불일치 |

도구 한 번의 거절·실패는 보통 모델이 읽을 도구 결과로 남고 run은 다음 단계로 진행한다. HTTP 앱의 상태 코드 선택은 [서버 예제](../examples/server.md)에 있다. [오류 코드 정의](../../crates/stonetread-core/src/error.rs)
