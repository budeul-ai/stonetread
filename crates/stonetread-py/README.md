# stonetread-py

StoneTread의 Python 바인딩이다. 일반 CPython 3.14 이상과 free-threaded CPython 3.14t 이상을 대상으로 한다.
[Python 바인딩](../../docs/design/python-bindings.md) · [공개 API와 예제](../../docs/design/python-api.html)

대화에서 agent를 실행할 때는 `await runtime.run(thread, agent_key, messages=messages)`를 사용한다. 위키 편집처럼 독립적으로 수행할 작업은 `await runtime.run(agent=agent_key, threadless=True, messages=sources, run_id=revision_id)`로 시작한다. 반환된 handle의 `thread_id`는 `None`이며, 같은 저장소를 여는 Runtime에서 `await runtime.run_handle(run_id=revision_id)`로 상태와 결과를 다시 읽을 수 있다. [위키 초안 예제](../../docs/examples/memory.md#대화-없이-위키-초안-만들기)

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
