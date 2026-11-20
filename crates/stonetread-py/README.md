# stonetread-py

StoneTread의 Python 바인딩이다. 일반 CPython 3.14 이상과 free-threaded CPython 3.14t 이상을 대상으로 한다.
[Python 바인딩](../../docs/design/python-bindings.md) · [공개 API와 예제](../../docs/design/python-api.html)

대화에서 agent를 실행할 때는 `await runtime.run(thread, agent_key, messages=messages)`를 사용한다. 위키 편집처럼 독립적으로 수행할 작업은 `await runtime.run(agent=agent_key, threadless=True, messages=sources, run_id=revision_id)`로 시작한다. 반환된 handle의 `thread_id`는 `None`이며, 같은 저장소를 여는 Runtime에서 `await runtime.run_handle(run_id=revision_id)`로 상태와 결과를 다시 읽을 수 있다. [위키 초안 예제](../../docs/examples/memory.md#대화-없이-위키-초안-만들기)
