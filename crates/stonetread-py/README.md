# StoneTread for Python

StoneTread는 대화와 독립 작업에서 agent를 실행하고 도구 승인, 중단과 재개를 관리한다.
[빠른 시작](https://budeul-ai.github.io/stonetread/examples/quickstart/) · [Python API와 바인딩](https://budeul-ai.github.io/stonetread/design/python-bindings/) · [승인 정책](https://budeul-ai.github.io/stonetread/components/permissions/)

## 설치와 첫 실행

```sh
uv add stonetread
```

CPython 3.14 이상을 사용한다. Linux x86_64(glibc 2.28 이상)와 macOS 11 이상 arm64에서
일반 CPython과 free-threaded CPython용 wheel을 제공한다. 소스에서 빌드하려면 Rust 1.100 이상과
시스템 빌드 도구가 필요하다.

아래 예제는 메모리 저장소와 모델 대역을 사용한다. API 키 없이 실행하면 `안녕하세요!`가 출력된다.

```python
import asyncio

from stonetread import Agent, MemoryStore, Message, Runtime
from stonetread.testing import ScriptedProvider, Text


async def main():
    model = ScriptedProvider([Text("안녕하세요!")])
    async with Runtime(
        store=MemoryStore(),
        agents=[Agent("helper", model="scripted")],
        model_providers=[model],
    ) as runtime:
        run = await runtime.run("room", "helper", messages=[Message.user("안녕")])
        print((await run.wait()).text)


asyncio.run(main())
```

## 대화와 독립 작업

대화에서 agent를 실행할 때는 `await runtime.run(thread, agent_key, messages=messages)`를 사용한다. 위키 편집처럼 독립적으로 수행할 작업은 `await runtime.run(agent=agent_key, threadless=True, messages=sources, run_id=revision_id)`로 시작한다. 반환된 handle의 `thread_id`는 `None`이며, 같은 저장소를 여는 Runtime에서 `await runtime.run_handle(run_id=revision_id)`로 상태와 결과를 다시 읽을 수 있다. [위키 초안 예제](https://budeul-ai.github.io/stonetread/examples/memory/#대화-없이-위키-초안-만들기)

## asyncio 연동

Rust 작업 결과를 호출자의 `asyncio.Future`로 전달할 때 [pyo3-async-runtimes](https://docs.rs/pyo3-async-runtimes/0.30.0/pyo3_async_runtimes/)를 사용한다. StoneTread가 소유하는 Tokio 실행기에 연결하므로 별도의 실행기를 시작하지 않는다. 프로세스가 종료될 때 새 Python 호출을 차단하고 이미 실행 중인 호출이 끝나기를 제한된 시간 동안 기다린다.

앱 콜백은 Runtime을 시작한 루프와 그때 저장한 `contextvars`를 사용한다. `handle.wait()`의 대기를 취소해도 Run은 계속된다. 작업을 멈추려면 `await runtime.cancel(handle)`을 호출한다. 처리가 끝난 뒤 다른 루프에서 결과를 읽어도 그 결과는 조회한 루프로 전달된다.

설치한 wheel의 상태 조회(단건·16건 병행), 종료 결과 조회, 비동기 콜백 왕복, 모델 대본을 사용한 실행 지연을 측정하려면 이 디렉터리에서 `python benchmarks/async_bridge.py`를 실행한다. 각 항목은 준비 호출을 제외한 중앙값, 95백분위 시간과 작업당 평균 프로세스 CPU 시간을 마이크로초 단위로 출력한다.

## OpenAI Responses 선택

기본 `openai()`는 Chat Completions를 사용한다. Responses를 사용하려면 `OPENAI_API_KEY`와 필요에 따라 `OPENAI_BASE_URL`을 지정하고, 모델 이름에 `openai-responses:`를 붙인다.

```python
from stonetread import Agent, MemoryStore, Runtime, openai_responses

runtime = Runtime(
    store=MemoryStore(),
    model_providers=[openai_responses()],
    agents=[Agent("assistant", model="openai-responses:gpt-5")],
)
```

서버를 직접 지정할 때는 `OpenAiCompatible("local", url, key, responses=True)`와 `local:<모델 ID>`를 함께 사용한다. 요청은 `/responses`로 보내고 서버의 응답 저장은 기본으로 끈다. Chat Completions 전용 옵션인 `thinking_field`를 함께 지정하면 오류가 발생한다.

## 위임과 독립 업무

모델이 자식의 답을 모아 다음 단계로 진행하면 `Agent(..., subagents=[Subagent("researcher", "자료 조사")])`로 위임할 대상을 등록한다. `delegate_task`로 맡긴 일은 `await runtime.subagent_runs(thread)`로 확인한다. `context="conversation"`을 선택하면 자식에게 대화 배경도 전달된다. 앱은 자식의 비공개 기록에 대한 접근을 확인한 뒤 `await runtime.run_messages(child.run)`을 사용한다.

조사를 맡기고 메인 Agent도 일을 계속하려면 `Collaboration`을 설정하고 `start_task`로 독립 업무를 시작한다. 아래 예제는 자식을 시작한 메인이 결과를 기다리기로 선택한 경우다.

```python
import asyncio

from stonetread import Agent, Collaboration, MemoryStore, Runtime, Subagent
from stonetread.testing import Call, ScriptedProvider, Text


async def main():
    model = ScriptedProvider().script("lead", [
        Call("spawn_agent", {"agent": "researcher", "task": "일정 확인"}),
        Call("wait_agent", {"tasks": [], "mode": "all", "timeout_ms": 30000}),
        Text("회의는 금요일입니다."),
    ]).script("researcher", [Text("금요일")])
    lead = Agent("lead", model="scripted:lead", collaboration=Collaboration(),
                 subagents=[Subagent("researcher", "일정을 확인한다")])
    worker = Agent("researcher", model="scripted:researcher")
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=[lead, worker]) as rt:
        task = await rt.start_task("team", "lead", "회의 일정 알려줘", by="user:sam", request_id="r1")
        print((await task.wait()).result)
        print([(item.agent, item.status) for item in await rt.tasks("team")])
    model.assert_done()


asyncio.run(main())
```

- 같은 업무를 다시 접수할 때는 원래의 요청 ID와 입력을 유지한다. 핸들만 필요하면 `await rt.task_handle(thread, task.id)`로 다시 연다.
- `await task.steer("이달만 확인", by="user:sam", message_id="m2")`는 진행 중인 해당 업무에 지시를 추가한다.
- `await task.cancel()`은 해당 업무와 하위 작업을 중단한다. `task.wait()`를 기다리는 코루틴만 취소하면 업무는 계속된다.
- `Collaboration(peer_messaging=True)`는 같은 팀의 동료 간 통신을 허용한다. 공유 업무 목록은 `shared_tasks=True`로 선택하고, 작업 수와 메시지 수는 `max_tasks`와 `max_messages`로 제한한다.
- 앱은 대화 조회와 작업 제어 권한을 검사한다. 도구는 `ctx.team`에서 대화·루트 업무·현재 업무·Agent 인스턴스의 ID를 읽는다.

## AG-UI 요청 접수와 사용량

앱에서 고른 스킬, 출력 속도, 선행 Run ID를 새 메시지에 적용하려면 `accept_agui_with`를 쓴다. 입력 저장과 실행 예약을 함께 처리하고 실제 예약된 Run ID 목록을 돌려준다. 새로 처리할 일이 없으면 빈 목록일 수 있다. 이 호출은 응답 스트림을 열지 않는다.

```python
from stonetread import AguiRunOptions, OutputSpeed

options = AguiRunOptions(skills=["brief"], output_speed=OutputSpeed.unlimited())
run_ids = await rt.accept_agui_with(thread, "lead", request, by=owner, options=options)
report = await rt.thread_usage(thread, by=owner)
for run in report.runs:
    print(run.run_id, run.kind, run.status, run.usage)
```

- 앱이 대화 접근 권한을 검사하고 인증한 사용자를 `by`에 지정한다. 예제의 `lead`에는 `brief` 스킬이 등록되어 있어야 한다.
- 요청의 `threadId`는 `thread`와 일치해야 한다. 재시도할 때는 `runId`, 입력 ID와 실행 옵션을 유지한다. 선행 Run을 기다리려면 `AguiRunOptions(starts_after=run_id)`를 사용한다. 승인에 대한 답만 보내면 원래 설정으로 이어 간다.
- `ThreadUsage.usage`는 해당 요청자의 보관된 대화 실행, 동기 자식 실행과 비동기 작업 실행의 확정 사용량을 합친다. 아직 합계가 저장되지 않은 `RunUsage.usage`는 `None`이다. 독립 업무가 진행 중이면 대화 구독이 종료돼도 `ThreadUsage.active`는 참일 수 있다.
- `await rt.task_usage(thread, task.id, by=owner)`의 `usage`는 해당 업무 자체의 사용량이고 `subtree_usage`는 하위 업무까지 합친 값이다. 부모와 자식의 `subtree_usage`를 더하면 중복 집계된다. 다른 사용자 소유의 작업과 없는 작업은 모두 `InvalidArgumentError`를 돌려준다.

## 라이선스

StoneTread의 Python 바인딩과 Rust SDK에는 [Apache License 2.0](LICENSE)이 적용된다.
