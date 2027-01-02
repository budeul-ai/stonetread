# Python 바인딩

StoneTread는 일반 CPython 3.14 이상과 free-threaded CPython 3.14t 이상을 지원한다. Python 앱은 도구와 정책을 정의하고, 실행·승인·재접속은 Rust `Runtime`에서 처리한다. 바인딩은 입력과 결과 변환, asyncio와 Tokio 사이의 취소, Python 콜백과 객체의 수명을 관리한다. [Python 공개 API와 예제](python-api.html) · [공통 API](api.md)

## 가져오기

`from stonetread import Agent, AgentCatalog, AgentSpec, Runtime`으로 시작한다. 발행한 정의와 판본은 `stonetread.definition`, MySQL은 `stonetread.store`, 실행 계획은 `stonetread.dispatch`, 작업 그래프는 `stonetread.task`에서 가져온다. `StoneTreadError`와 `ToolError`는 최상위에서 제공하고 구체적인 예외는 `stonetread.errors`에 있다. [Rust와 Python import 비교](api.md#imports)

## 입력과 결과

- `@tool`은 검증한 인자와 기본값을 gate와 함수에 동일하게 전달한다. `Annotated[T, "설명"]`의 설명은 입력 schema에 들어간다. 도구가 정상 반환한 뒤 결과 직렬화에 실패하면 호출을 실행했다는 사실을 보존한다.
- 기본값이 있는 인자는 모델이 생략하거나 `null`을 보내면 함수 기본값을 적용한다. `@tool(expose_defaults=True)`를 설정하면 타입에 맞는 스칼라 기본값을 스키마와 자동 승인 문구에 공개한다. 민감한 값은 공개하지 않는다. [도구 인자 설정](../components/tools.mdx)
- 앱 공통 gate만 설정한 경우도 도구의 인자를 먼저 검사하고 승인 시점의 입력 지문과 재개 시점의 지문을 비교한다. 이전 버전에서 지문 없이 승인 대기 중인 호출은 업그레이드 후 실행이 거절될 수 있으므로, 배포 전에 해당 대기를 처리한다.
- 실행한 서버 도구의 결과 본문은 도구가 반환한 값이다. `Message`와 `StoredMessage`에는 승인 출처 `allowed_by`, `approved_by`가 따로 있다. `ScriptedProvider`의 요청을 읽으면 프레임워크가 넣은 메시지의 종류를 `testing.ChatMessage.framework`에서 확인할 수 있다.
- 시각은 UTC 시간대가 있는 `datetime`이다. 선택값이 없으면 `None`을 받으며, 대화 스냅숏의 AG-UI 키는 camelCase다. [UTC 시각과 정밀도](timestamps.md)

## 정의 검사와 저장소

앱이 발행할 때는 `agents = store.agents()`로 얻은 쓰기 핸들을 보관한다. `Runtime(agent_source=agents, ...)`에는 조회용으로 전달하고, 실행 중에는 조회 권한을 확인한 뒤 `await runtime.lookup_agent(key)`로 정의와 판본을 받는다. Runtime은 원래 소스 객체를 공개하지 않는다. 발행 코드는 `validator = await runtime.validator()`로 검증기 한 개를 얻어 여러 정의에 재사용한다. 기동 전에는 실행 워커를 만들지 않고, 기동 후에는 실행 중인 Runtime의 등록 정보를 쓴다.

`await validator.check(spec)`은 직접 위임할 동적 후보를 소스에서 읽는다. 앱이 이미 권한을 확인해 일괄 조회했다면 `await validator.check(spec, candidates=refs)`로 동적 후보별 `CandidateRef`를 하나씩 전달한다. 고정 Agent는 제외한다. 빈 목록도 명시한 후보 목록으로 취급한다. 누락·중복·초과가 있으면 소스에서 보충하지 않고 거부한다. 후보 판본은 이번 검증에만 쓰이며 실행 때 권한을 다시 확인해야 한다.

[인쇄소 예제](https://github.com/budeul-ai/stonetread/blob/main/examples/handbook/python/print-catalog.py)처럼 배포 판본마다 키를 정하고 `await agents.install(drafts, by=editor)`로 검증한 정의들을 설치할 수 있다. 같은 키와 같은 내용은 기존 판본을 재사용한다. 일부 저장 후 중단될 수 있으므로 같은 묶음으로 재시도하고 성공 후에만 앱에서 노출한다.

## 실행 자원 검사

`Runtime(agent_policy=authorize)`의 `authorize(start, resources)`는 고정 Agent, `agent_source`에서 읽은 역할, 앱의 `agent_resolver`가 반환한 Agent의 허용 여부를 결정한다. 일반 함수와 비동기 함수 모두 `True`를 반환해야 실행할 수 있다. `source_layer(start, stored)`는 소스에서 읽은 정의에만 앱 설정을 덧붙인다.

- SDK가 정의를 조립할 때는 먼저 권한을 확인한 후 Toolset 공급자에 연결한다. 모델을 복구하거나 레이어가 자원을 추가하거나 공급자가 연결을 선택하면 변경된 자원을 다시 확인한다.
- `AgentResources`에서 `selectors`는 정의에서 지정한 선택값이다. `connections`는 Toolset 이름별로, `local_connections`는 로컬 도구 이름별로 확인한 연결 ID를 담는다. 계정 소유권과 실제 인자, 승인·철회는 도구 호출 시에 별도로 검사한다.
- 사용자 정의 resolver가 직접 수행하는 I/O는 앱이 먼저 인가한다. `await catalog.assemble_for_resolver(spec, start)`에서도 이 책임은 호출자에게 있다. [Agent 정의와 조립](agent-definitions.md#python)에 연결 예제가 있다.

## 외부 입력 접수와 공개 답변

메신저가 같은 이벤트를 재전송해도 같은 출처와 키를 사용하면 최초 접수 순번을 돌려준다. 재시도 시 본문, 작성자 ID, Agent도 유지한다. 실행이 다른 Run으로 합쳐졌다면 `accepted.run`은 현재 처리하는 Run을 가리킨다.

```python
from dataclasses import asdict
from stonetread import ExternalMessage
from stonetread.output import OutputCursor

event = ExternalMessage("inbox", "event-108", "오늘 할 일을 알려 줘")
accepted = await runtime.accept_message("room", "assistant", event, by="user:sam")
result = await accepted.run.wait()

cursor = OutputCursor(**saved_cursor) if saved_cursor else None
while True:
    page = await runtime.read_output_page("room", cursor, scan_limit=20)
    await save_page(page.messages, asdict(page.cursor))
    cursor = page.cursor
    if not cursor.has_more():
        break
```

`saved_cursor`와 `save_page`는 앱에서 제공한다. 빈 페이지도 조회 위치가 전진할 수 있으므로 커서를 저장한다. 공개 출력은 대화 전체에 대한 결과이며 도구 호출의 진행 문구도 담을 수 있다. `has_more()`는 현재 구간에 남은 순번이 있는지 알려준다. 새 메시지는 구간을 끝낸 커서로 다시 조회한다.

AG-UI는 `from stonetread import agui`로 가져온다. 접수·구독·화면 조회 함수의 첫 인자는 실행 중인 `Runtime`이다.

화면에 이미 구독이 열려 있다면 단일 Agent에는 `await agui.accept(runtime, thread, agent, request, by=author)`로 입력만 접수할 수 있다. 멀티 Agent는 메시지별 실행 계획을 `agui.dispatch`에 전달한다. 완료 알림을 처리할 때 `await runtime.run_handle(RunRef(thread_id, run_id)).dispatch()`로 해당 계획을 확인하면 앱이 같은 후속 Agent를 다시 예약하는 일을 피할 수 있다.

### 승인 후 같은 요청의 진행 상태 읽기

앱이 대화 접근 권한을 확인하고 인증한 요청자를 `by`에 전달한다. `runtime.run_handle(ref)`는 저장소를 조회하지 않으며 핸들의 `status`는 `None`이다. `await handle.current_status()`는 참조한 실행 자체를 읽는다. `await handle.progress(by=owner)`는 병합된 실행과 차단 질문의 후속 실행을 따라간다. 요청자가 다르거나 삭제된 실행의 내용을 반환하지 않는다.

```python
handle = runtime.run_handle(ref)
progress = await handle.progress(by=owner)
status = progress.current.status
tokens = progress.usage.input_tokens
```

`progress.origin`은 실제 요청의 첫 실행이다. `progress.usage`는 위임한 자식과 다른 단계의 사용량을 제외한다. 같은 업무의 여러 핸들에서 읽은 값을 더하면 중복 집계된다. [실행 예제](../../examples/handbook/python/export-permission.py)

### 명시적으로 취소된 실행도 받기

`Runtime(observers={"feed": Feed()})`에 등록할 `Feed` 클래스에 `observe_stops = True`를 지정한다.
기본값은 `False`다. 실행 전이나 질문 대기 중 명시적으로 취소하면 해당 관찰자의
`run_finished(runtime, run)`에도 `outcome == "cancelled"`이 전달된다. 이 통지의 메시지와 본문은 비어 있다.
같은 실행의 질문 대기 통지와 순서가 바뀔 수 있으므로 실행 범위·실행 ID·결과를 함께 대조한다.
저장소는 취소와 전달 예약을 함께 저장할 수 있어야 하며, 이 옵션을 켠 이름은 예약된 접두어까지 합쳐 64바이트 이내여야 한다.

## 역할과 실행 범위

`runtime.run`과 `runtime.start_task`는 호스트가 확인한 담당자를 `agent_instance="east"`로 받는다. `delegate_instances={"reader": "reader-1"}`은 허용된 위임 후보의 담당자를 정한다. 이 값으로 권한이나 과거 대화를 가져오지 않는다. `RunStart.agent_instance`로 정책을 검사하고 `TaskSnapshot.agent_instance`와 팀 내부의 `instance_id`를 구분한다. `runtime.grant`와 `runtime.grants`에도 `agent_instance`로 담당자를 지정할 수 있다. [분관별 승인 예제](../../examples/handbook/python/library-inbox.py)

## 독립 작업의 입력과 구독

Python에서는 `Runtime(task_observers={"receipts": desk}, ...)`로 [루트 종료 알림](task-and-run.md#task-observer)을 받는다. `desk`는 `(runtime, event)`를 받는 함수 또는 `task_finished(runtime, event)` 메서드를 갖춘 객체다. `FinishedTask.thread`와 `FinishedTask.task.id`를 묶어 저장하면 전달이 반복돼도 같은 영수증을 유지할 수 있다.

입력 대기도 확인하려면 객체에 `task_waiting_input(runtime, event)`를 구현한다. `WaitingTask.task`는 자식일 수도 있다. `event.run_id`와 현재 보이는 질문을 대조하고 권한을 확인한다. 접근 정책을 바꾼 뒤에는 `await runtime.recheck_waiting_tasks()`로 이 워커가 아는 대기를 다시 검사하도록 요청할 수 있다.

Agent를 해석하거나 문맥을 추가할 때 `start.team`으로 이 실행의 소속을 확인한다. 팀이 시작한 실행에는 원 대화와 루트·대상 Task, 인스턴스를 담은 `TeamLink`가 있다. 일반 대화와 별도 단독 실행은 `None`이다. 소속 정보만으로 접근을 허용하지 않고 요청자와 현재 권한도 대조한다.

여러 루트 Task의 실행 순서는 [`TaskGraph`](task-and-run.md#task-graph)로 계산한다. `watch_tasks`로 받은 현재 상태를 각 노드의 `TaskObservation`에 넣고 `graph.plan(observations, max_active=2)`를 호출한다. 시작과 중단은 앱이 기존 Runtime API로 수행한다. 같은 장비를 쓰는 독립 작업에는 [같은 자원 키](task-and-run.md#exclusive-resource)를 지정한다. 예를 들어 `TaskNode("map", exclusive="scanner")`와 `TaskNode("photo", exclusive="scanner")`는 순서를 기다리되 한 작업의 실패가 다른 작업으로 전파되지 않는다.

`watch_tasks()`의 읽기를 취소하면 해당 generator가 닫히고 Task는 계속 실행된다. 다시 구독하면 현재 목록부터 받는다. 구독이 열린 상태에서 Runtime이 종료되면 대기 중인 읽기에 `ShutDownError`가 전달된다.

앱이 확인한 알림은 `await task.deliver_event(by=owner, source="reports", event_id="e1", reference="r1")`로 보낸다. [입력 기록](collaboration.md#task-inputs)은 `await task.input_receipt(by=owner, source="reports", event_id="e1")`로 조회한다. 사용자가 `steer`로 보낸 지시는 출처와 사건 ID 대신 `message_id`를 지정한다. 같은 인자로 `await task.input_observation(...)`을 호출하면 수신 기록과 그 실행의 `run_status`, `has_output`을 함께 받는다. 후속 실행의 응답은 포함하지 않는다.

`agui.subscribe_task(runtime, thread, task_id, by=owner, after=cursor)`는 [한 작업의 비공개 기록](collaboration.md#task-events)을 읽는 `Stream[Frame]`을 반환한다. 처음에는 `after`를 생략한다. 대화 구독과 달리 현재 상태를 재구성하지 않는다. `await stream.open()`에서 잘못된 작업이나 보존 범위를 벗어난 커서가 확인되면 `InvalidArgumentError`가 발생한다. 읽기 취소 후 같은 스트림에서 다음 프레임을 받을 수 있다. 더 읽지 않을 때는 `await stream.aclose()`로 닫는다.

## 대화에서 독립 업무 시작하기 {#background-tasks}

[도서관 예제](../../examples/handbook/python/library-chat.py)는 [Rust와 같은 YAML](../../examples/handbook/fixtures/library-chat.yaml)을 읽어 판본 1을 발행한다. `subagents`는 대화 중 결과를 기다리는 `delegate_task` 후보이고 `background_agent`는 비공개 Task를 맡길 논리 이름 하나다.

```python
from stonetread import AgentCatalog, AgentSpec
from stonetread.task import BackgroundRequest, BackgroundStart

catalog = AgentCatalog(models={"desk": ("scripted", "chat")}, background_agents=["research"])
spec = AgentSpec.from_yaml("""
key: librarian
model: desk
instructions: Help visitors.
background_agent: research
""")
assert catalog.check(spec)["background_agent"] == "research"

def authorize(request: BackgroundRequest) -> BackgroundStart | None:
    origin = request.origin
    if request.action != "start" or request.requested_by != "visitor":
        return None
    if origin.run.thread_id != "desk" or origin.launcher != "librarian" or origin.lead != "research":
        return None
    return BackgroundStart("desk", "research", instruction="Check the public catalog only.", task_timeout=60)
```

- `AgentCatalog(background_agents=...)`에 정의에서 선택할 이름을 등록한다. 편집기는 `catalog.inventory()["background_agents"]`를 조회한다. 신뢰하는 앱에서 실행 시 선택할 때는 `source_layer`로 `AgentLayer(background_agent="research")`를 준다. 정의에 이미 지정한 대상을 레이어에서 중복 지정하지 않는다. `agent_policy`는 `resources["background_agent"]`로 선택과 변경을 검사한다.
- 발행한 Agent에는 `Runtime(background_task_policy=authorize, ...)`를 별도로 설정한다. 고정 Agent의 기존 고정 리더 등록은 그대로 동작한다. 동적 실행 키의 협업 한도는 `task_leads`나 `task_lead_policy`에서 별도로 확인한다. 이 한도를 지정하는 것만으로는 모델의 시작 요청을 허용하지 않는다.
- 인증한 요청자의 일반 대화에 `start_task`, `list_tasks`, `steer_task`, `cancel_task`를 제공한다. 동기 위임을 받은 자식, Task 내부와 순차 실행 단계에는 제공하지 않는다.
- 독립 Run에서는 `Runtime(allow_threadless_tasks=True, background_task_policy=authorize, ...)`로 명시적으로 허용한 경우에만 `start_task`를 제공한다. 정책이 지정한 대화에만 업무를 시작한다. Task를 시작한 실행은 `origin.run`, 최초 요청은 `origin.request`, 담당자는 `origin.agent_instance`로 찾는다.

### 접수와 제어 시 권한 검사

`BackgroundRequest`는 서버가 확인한 `requested_by`, 호출별 `request_id`, 호출 출처 `origin`과 `action`을 전달한다. 앱은 아래 결정을 반환하거나 `None`으로 거절한다. 비동기 함수도 가능하다. SDK가 최초 저장 직전에 다시 검사하므로 정책 함수는 같은 입력에서 권한이 유지되면 같은 결정을 돌려주고, 호출 자체로 변경을 수행하지 않는다.

| `action` | 검사할 값과 반환값 |
|---|---|
| `start` | 모델의 `instruction`은 제안이다. 허용한 목적과 금지 조건을 반영해 `BackgroundStart(thread, agent, instruction=...)`를 반환한다. 생략한 지시문은 제안 원문을 사용한다. |
| `list` | 현재 요청자가 접근할 수 있는 표시 대화에만 `BackgroundAccess(thread)`를 반환한다. |
| `inspect` | 목록에 넣을 각 루트의 `task_id`와 실제 리더 `agent`를 검사한다. 허용하는 항목에만 같은 대화의 `BackgroundAccess`를 반환한다. |
| `steer`, `cancel` | 해당 `task_id`와 실제 루트 `agent` 및 추가 지시의 `message`를 확인한다. 허용하는 조작에만 `BackgroundAccess(thread)`를 반환한다. |

`BackgroundStart`의 `agent_instance`와 `delegate_instances`는 호스트가 확정한다. `inherit_attachments=True`를 선택할 때는 식별 가능한 원문과 동일한 지시문을 사용한다. 이때 `inherit_context`와 `reply_to`를 함께 지정하지 않는다.

`BackgroundStart`에는 앱이 선택한 `skills`, `subtree_limits`, `task_timeout`, `refuse_questions`, `inherit_context`, `reply_to`를 줄 수 있다. 표시 대화에서 허용한 원문 순번만 `reply_to`로 사용한다. 실행과 결과는 기본적으로 비공개이며 도구 승인·전송 시 현재 권한 검사가 따로 필요하다. 같은 요청의 서로 다른 도구 호출도 하나의 루트로 제한하려면 인증한 요청자와 원 의뢰에 고유하고 재시도에 안정적인 `request_id`를 앱에서 지정한다.

### 재시작 후 원 의뢰 찾기

[두 열람실 예제](../../examples/handbook/python/library-origins.py)는 두 업무가 역순으로 끝난 뒤 저장소를 다시 열어 연결을 확인한다. 원래 대화와 표시 대화 양쪽의 현재 열람 권한을 확인한 뒤 아래 메서드를 호출한다.

```python
roots = await runtime.run_handle(request_ref).launched_tasks(display_thread, by=owner)
for root in roots:
    origin = await root.origin(by=owner)
    if origin and origin.source:
        print(origin.request.run_id, origin.source.message_id)
```

`TaskOrigin.request`는 승인 후 이어진 실행까지 묶는 최초 요청, `run`과 `tool_call_id`는 실제로 업무를 시작한 실행과 호출이다. `launcher`는 요청한 Agent, `lead`는 선언된 논리 이름이다. 원 대화 입력이 하나로 확정될 때만 `source`에 메시지 ID와 순번이 있다. 앱이 직접 접수한 Task는 `origin()`에서 `None`을 받는다. 루트의 `TaskSnapshot.request_id`는 원래 접수한 요청 키다.

대화의 접수 답변, 루트 완료, 외부 서비스 반영 확인을 구분한다. `task_observers`에서 최신 권한과 공개 범위, 필요한 외부 증거를 확인한 뒤 공개를 허용한 결과만 `await root.publish_result(by=owner)`로 게시한다. 재전달에도 같은 `root.result_message_id`를 사용한다.

## 독립 Task와 하위 Agent의 도구 승인

`await rt.start_task(thread, agent, message, by=owner)`는 `Message.user(..., id=...)`와 비공개 업무를 함께 접수한다. 문자열 지시에는 `request_id`를 명시한다. 두 형태 모두 필요한 키워드만 선택한다. [회의실 예제](../../examples/handbook/python/runtime-tasks.py)에서 첫 업무만 공개 대화를 읽고 결과를 자동 게시한다.

`Runtime(..., delegated_approvals=True)`로 위임 승인을 켠다. `start_task`의 `refuse_questions=True`는 무인 작업을 위한 선택이다. `reuse_thread_grants=True`로 특정 Task가 원래 대화에서 받은 허용을 재사용하게 할 수 있다. 하위 Agent의 질문을 막을 때는 `Subagent(..., refuse_questions=True)`를 쓴다.

`page = await runtime.questions_for(me)`로 인증한 사용자의 입력·승인·재시도 요청을 가져온다. `page.items`를 읽고, `page.next`가 있으면 같은 조건의 `after`로 전달한다. 여러 목록을 병합할 때는 마지막으로 소비한 항목의 `page.cursor_after(index)`로 재개한다. `thread`, `task`, `run`, `agent_instance`, `kind`로 범위를 좁힐 수 있다. 맞춤 질문 정책에서는 `thread`나 `run`으로 현재 검사할 범위를 지정한다. 질문에 응답하려면 실제 질문의 `runtime.run_handle(question.run_ref)`에서 `answer_once`를 사용한다. `may_view_question(question, by)`는 열람을, `may_answer(question, answer, by)`는 실제 답변을 검사한다. 두 정책 모두 `def`와 `async def`를 지원한다. `question.origin`과 `ctx.origin`에는 원래 대화와 작업, 하위 Agent의 첫 Run ID와 위임 경로가 있다.

`await task.wait_for_questions(by=me)`는 열람할 수 있는 질문 목록을 반환한다. 작업이 끝나면 `None`을 반환한다. 답은 `await runtime.answer(thread, answers, by=me)`로 제출한다. `await task.tool_outcomes(by=owner)`는 요청자에게 호출별 상태와 사유를 준다. [실행 예제](../components/permissions.mdx#task-approval) · [재접속](delegated-approvals.md#agui)

### 여러 실행의 원문과 진행 상황 읽기

목록의 키와 요청자는 앱이 현재 접근을 검사해 선택한다. `runtime.public_messages([(thread, message_id), ...])`는 100개까지 순서와 중복을 보존하며 숨겨진 항목이나 없는 메시지 자리에 `None`을 둔다. 삭제된 대화가 포함되면 전체 요청이 실패한다. `runtime.run_progress([(run.run_ref, user), ...])`도 순서를 유지한다. 없는 실행과 다른 요청자의 실행은 `None`이다.

업무 하나는 `handle, snapshot = await runtime.open_task(thread, task_id)`로 연다. 같은 루트의 현재 상태는 `await handle.family(by=user)`로 조회한다. 여러 접수 키의 업무는 `await runtime.tasks_for_requests(thread, request_ids)`로 함께 읽는다. `runtime.watch_tasks(thread, by=user, task_id=handle.id)`는 그 업무의 상태만 전달한다.

승인 목록은 `page.task_context(question)`로 원 질문의 루트 ID와 접수 키, 문맥에 참여한 담당자 키만 읽는다. 현재 페이지의 원래 카드 객체가 필요하다. 일반 대화와 타인 계정의 승인자에게는 `None`을 반환한다. [분관별 예제](../../examples/handbook/python/library-inbox.py)에서 질문한 실행에 직접 응답한다. 서버 전용 상태는 화면에 내보내지 않는다.

완료 이벤트는 `FinishedRun.request`와 `task_roots`로 시작 요청과 접수된 업무를 구분한다. `FinishedTask.origin`은 자동 업무를 시작한 실행을, `context_agents`와 `descendants`는 문맥에 참여한 담당자와 하위 업무의 종료 상태를 제공한다. 공개 직전에는 현재 권한과 자료를 재검사한다.

### 도구 원문과 실행 관계

`await run.tool_results(by=user)`와 `await task.tool_results(by=user)`는 각각 요청의 후속 실행과 해당 업무의 하위 업무를 포함한 `(RunToolOutcome, VerifiedToolResult | None)` 목록을 반환한다. 검증된 결과에는 `agent_instance`, `requested_by`, `connection`, `target`이 포함될 수 있다. 거부·실패한 호출의 원문은 제공하지 않는다. 도구 결과를 외부 변경의 성공으로 간주하지 않는다.

답변을 받기 전에 서버가 실행을 시작했는지는 [`await task.tool_dispatch(entry, by=owner)`](delegated-approvals.md#tool-dispatch)로 확인한다. 결과가 불명확한 호출도 확인할 수 있다. 호출의 인자와 연결은 서버에서만 취급한다.

`await run.tool_call(id)`로 호출 상태를 확인하고, 앱에서 현재 권한을 확인한 경우에만 `await run.tool_result(id, by=owner)` 또는 `await task.tool_result(entry, by=owner)`를 호출한다. Rust와 같은 저장 기록을 검사한다. `VerifiedToolResult`의 인자와 본문은 비공개다. 저장할 때는 `result.reference`만 남긴다.

```python
ref = pointer.run
run = runtime.run_handle(ref)
same = await pointer.resolve(run, by=owner)
links = await run.relations()
predecessors = links.ancestors(run.run_id)
affected = links.downstream([run.run_id])
```

판본이 달라지면 `same`은 `None`이다. `ancestors`는 현재 실행부터 직전 실행을 따라가고, `downstream`은 후속 실행과 같은 dispatch의 모든 단계를 포함한다. [원문 대조와 기기 응답](delegated-approvals.md#result-references)에서 확인 범위를 설명한다.

## 구독과 재접속

[한 Run의 텍스트](output.md#run-text)만 읽을 때는 `agui.subscribe_run_text(runtime, run.run_ref, by=user, after=cursor)`를 호출한다. `Stream[RunTextEvent]`의 `kind`는 `start`, `delta`, `end`, `finished`다. `after`는 처음에 생략하고, 다시 연결할 때는 이 Run에 마지막으로 적용한 `RunTextCursor`를 넘긴다. `item.cursor`가 `None`이면 이전 위치를 유지한다. [문서 색인 예제](../components/streaming.mdx#run-text)는 본문 중간에 구독을 닫고 이어 읽는다.

`agui.subscribe()`, `agui.sse()`, `agui.watch()`는 구독 등록을 예약한다. ASGI 핸들러는 `await stream.open()`으로 등록을 끝낸 뒤 응답 헤더를 보낼 수 있다. 서버 예제는 삭제된 대화의 등록 오류(`THREAD_DELETED`)를 HTTP 410으로, 종료 중인 Runtime의 오류(`SHUT_DOWN`)를 503으로 반환한다. 커서가 이미 정리된 이벤트를 가리키면 서버는 현재 대화 상태로 다시 합류하는 프레임을 보낸다. 첫 읽기와 여러 `open()`은 같은 등록 작업을 기다린다. 소비를 끝내면 `aclose()`로 구독을 닫는다.

```python
@app.get("/threads/{thread}/events")
async def events(thread: str, request: Request, after: int | None = None) -> StreamingResponse:
    runtime: Runtime = request.app.state.runtime
    cursor = after if after is not None else agui.last_event_id(request.headers.get("Last-Event-ID"))
    stream = await agui.sse(runtime, thread, after=cursor).open()
    return sse_response(stream)
```

[전체 코드](../../examples/handbook/python/streaming-server.py)

`await agui.respond_run(runtime, ...)`은 요청 하나, `await agui.respond_thread(runtime, ...)`는 대화 전체의 `agui.ResponseStream`을 반환한다. `agui.respond(runtime, ...)`의 [자동 선택 기준](../components/streaming.mdx)은 Rust와 같다. 호출한 loop에서 스트림을 읽거나 SSE로 변환하고 닫는다. [HTTP 서버에 붙이기](../examples/server.md) · [원자적 접수](runtime.md#respond의-입력-접수와-run-예약)

Skill, 출력 속도, 선행 Run을 지정하면서 구독을 열려면 `agui.respond_with()`에 `agui.AguiRunOptions`를 전달한다. 이미 구독이 열려 있으면 같은 옵션으로 `agui.accept_with()`를 호출해 실행 ID 목록만 받을 수 있다.

```python
from stonetread import agui

options = agui.AguiRunOptions(skills=["notice"])
stream = await agui.respond_with(runtime, thread, "guide", request, by=author, after=cursor, options=options)
```

AG-UI 1.0에서 `cursor=None`이면 요청별 응답을 받는다. 대화 전체를 처음부터 읽으려면 `0`, 이어받으려면 마지막으로 적용한 대화 이벤트의 `seq`를 보낸다. 어느 경우에도 경로와 본문의 `threadId`가 일치해야 한다. 재시도에서는 작성자, `runId`, 입력과 옵션을 유지한다. [산책로 안내판 재접속 예제](../../examples/handbook/python/trail-notice.py)

## 콜백과 수명

- 비동기 콜백은 Runtime을 시작한 event loop에서 실행된다. 일반 `def` 콜백은 바인딩의 daemon worker에서 실행된다. 동기 tool 또는 toolset gate는 즉시 결과를 반환한다. 콜백은 `Runtime.start()`에서 복사해 둔 `ContextVar` 문맥에서 실행된다.
- 실행 중인 `def` 콜백은 대기를 취소해도 끝까지 실행될 수 있다. 취소 후 반환한 새 coroutine은 실행하지 않고 닫는다.
- Runtime은 `async with Runtime(...)`이나 `await runtime.shutdown()`으로 종료한다. 종료 요청이 여럿이어도 하나의 정리 작업에 합류하며, 그 작업은 대기자의 취소와 독립적으로 진행된다. 정리가 끝나면 소유한 콜백과 앱 데이터 참조를 놓는다. 완료된 run의 결과는 종료 뒤에도 읽을 수 있다. 도구 클로저가 Runtime을 직접 참조하는 앱은 명시적으로 종료해 순환 참조를 해제한다.
- 신호 처리를 켠 Runtime은 SIGTERM과 SIGINT에 종료를 시작한다. `uvicorn` 같은 ASGI 서버와 함께 쓰는 예제는 [HTTP 서버 가이드](../examples/server.md)에 있다. 프로세스를 fork하는 서버는 부모에서 StoneTread의 Tokio runtime을 처음 사용하기 전에 fork하고, 각 자식에서 Runtime을 시작한다. 초기화 이후 fork했다면 자식에서 실행을 시도할 때 `RuntimeError`가 발생한다.
- free-threaded CPython에서는 동기 도구가 worker thread 여럿에서 실행될 수 있다. `ctx.data`로 공유하는 변경 가능한 앱 상태는 앱이 동시 접근을 조정한다. PyO3 모듈을 불러와도 기본 설정의 free-threaded CPython은 GIL을 켜지 않는다. [바인딩 모듈](../../crates/stonetread-py/src/lib.rs)

## 개발 및 검증

[앱 설치 방법](../examples/quickstart.md)과 SDK 개발 환경을 구분한다. SDK를 수정할 때는 `crates/stonetread-py`에서 다음 명령을 실행한다. `--python 3.14t`는 free-threaded CPython을 선택한다. 일반 3.14와 3.14t가 함께 설치돼 있으면 `--python`에 원하는 실행 파일의 절대 경로를 줄 수 있다.

```sh
uv sync --locked --python 3.14
uv run --locked python -m pytest -q tests/test_tool_authorization.py
```

uv는 Python 의존성을 관리하고 Maturin이 Rust 확장을 빌드한다. Python 코드는 편집한 파일에서 읽고,
Rust 소스, Cargo 설정, SQL 마이그레이션이 바뀌면 다음 `uv sync`에서 확장을 다시 빌드한다.
강제로 새로 설치하려면 `uv sync --locked --reinstall-package stonetread`를 쓴다.

`./scripts/check python`은 저장소 루트에서 실행한다. 새 가상 환경에 디버그용 wheel을 설치해
개발 경로에 의존하는 오류를 찾는다. MySQL 테스트는 전용 서버의 `STONETREAD_TEST_MYSQL_URL`과
`STONETREAD_REQUIRE_MYSQL=1`을 지정한다.

배포 버전은 Cargo 워크스페이스에서 읽는다. [릴리스 워크플로](../../.github/workflows/release.yml)는
`uv build`로 소스 배포본을 한 번 만들고 같은 배포본에서 플랫폼별로 세 wheel을 빌드한다.

| 인터프리터 | wheel 태그 |
| --- | --- |
| CPython 3.14 | `cp314-abi3` |
| CPython 3.14t | `cp314-cp314t` |
| CPython 3.15와 3.15t | `cp315-abi3.abi3t` |

기본 GIL 설정은 `PYTHON_GIL` 환경 변수와 `-X gil` 옵션을 지정하지 않은 새 프로세스에서 검사한다. 전체 코드는 import 직전과 직후의 상태가 같은지 확인한다. 일반 빌드는 두 값이 모두 `True`, free-threaded 빌드는 둘 다 `False`다. 아래 예는 일반 빌드가 PATH의 `python3.14`인 환경에서 저장소 루트를 기준으로 두 빌드를 비교한다. 다른 셸이나 설치 위치에서 실행할 때도 원하는 인터프리터의 절대 경로를 직접 지정할 수 있다.

```sh
uv run --locked --project examples/handbook --python "$(command -v python3.14)" examples/handbook/python/python-gil.py
uv run --locked --project examples/handbook --python 3.14t examples/handbook/python/python-gil.py
```

```python
free_threaded = sysconfig.get_config_var("Py_GIL_DISABLED") == 1
before = sys._is_gil_enabled()
importlib.import_module("stonetread")
after = sys._is_gil_enabled()
```

[전체 코드](../../examples/handbook/python/python-gil.py)

승인된 Python 도구의 인자 지문은 Pydantic의 고정 오프셋 날짜·시간, URL, 경로, bytes, SecretStr·SecretBytes의 값 차이를 보존한다. 지원되지 않은 값은 실행을 거절하고 값 자체를 로그에 쓰지 않는다. Grant 레코드의 scope는 global, thread, standalone 중 하나이며 독립 범위의 식별자는 root_run_id다. 숫자 설정에는 bool을 전달할 수 없다. handle_signals가 켜져 있어도 프로세스가 이미 SIG_IGN으로 지정한 신호는 무시한다.
