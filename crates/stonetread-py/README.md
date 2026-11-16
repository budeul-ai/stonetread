# stonetread-py

StoneTread의 Python 바인딩. pyo3 확장 모듈 `stonetread._native`(maturin으로 빌드)와 순수 Python 패키지
`stonetread`(`python/stonetread`), 타입 스텁(`_native.pyi`), pytest 테스트(`tests/`)로 되어 있다.

## 상태

- **2026-11-16에 멈췄다.** Rust API의 설계와 구현이 끝날 때까지 쉰다(사용자의 결정). Rust 표면이 아직
  바뀔 수 있어서(단순화 검토, `#[non_exhaustive]` 2단계), 바인딩은 나중에 한 번에 다시 맞춘다.
- **운영에 쓰지 않는다.** 아래의 알려진 문제가 남아 있다.
- CI의 Python job은 꺼져 있고, 이 crate는 `cargo lint`와 `cargo t`에서 빠졌다. workspace member라서
  `cargo fmt --all --check`에는 들어 있다.

### 구현된 것

- `Runtime`: start/shutdown(`async with`), receive, run, append, answer, submit_tool_results, cancel,
  cancel_thread, run_handle, subscribe/sse/watch, snapshot, stored_messages, last_event_seq,
  run_summaries, grant/grants/revoke_grant, archive_thread/delete_thread, SIGTERM/SIGINT 처리.
- `@tool`(타입 힌트, pydantic 모델, `Literal`, 기본값)과 `Tool.function`, `McpToolset`, hooks(agent
  resolver, context source, skill, gate, `may_answer`, observer), 기록 타입, 오류 코드마다 하나인 예외 클래스,
  `MemoryStore`/`MysqlStore`(`migrate()`), 모델 공급자(OpenAI 호환, `qwen_cloud`), `stonetread.testing`
  (`ScriptedProvider`, `ScriptedToolset`, `tool_context`, `observers_delivered`).
- 다리(bridge): 프로세스마다 tokio runtime 하나(`src/rt.rs`가 갖는다). `async def` hook은 `start()`를 부른
  event loop에서, 일반 `def` hook은 그 loop의 기본 executor에서(`asyncio.to_thread`처럼) 돈다. Python이
  기다리는 것은 모두 코루틴이다.
- `docs/examples`의 Python 블록을 테스트가 쓰인 그대로 돌린다(`tests/support/pages.py`로 복사본을 맞춘다).
  Rust 테스트와 짝은 `tests/parity.toml`(`python -m support.parity --write`)에 있다.

### 검증된 것

- **첫 단계**(2026-11-16, lead가 확인): 3.11과 3.14에서 MySQL 포함 260 passed, 1 xfailed.
  `mypy --strict python`, `mypy tests`, stubtest 모두 깨끗.
- **그 뒤에 바뀐 것**: facade 2차 반영(수거된 Runtime의 `_close_now`와 GC 연동, `run_handle`,
  `client_tools=None`, `run_summaries(threads=None)`), P1과 P2(아래), `assert_done`이 `check_done()`을 쓴다,
  스냅샷은 camelCase dict(N6), 열린 `watch`는 shutdown 때 `ShutDownError`(D3), 페이지 batch3j 반영,
  `pyo3-async-runtimes`를 뺐다(awaitable은 `src/rt.rs`가 직접 만든다).
- **멈출 때**(2026-11-16): 3.14 MySQL 필수로 297 passed, 2 xpassed. 3.11도 같다(sync point 1).
  `cargo check`/`cargo fmt --check`/`cargo clippy --all-targets --all-features -D warnings` 깨끗,
  `mypy --strict python`, `mypy tests`, stubtest 깨끗. 2 xpassed는 S1 전까지
  `xfail(strict=False)`로 둔 `test_example_server.py`의 테스트 둘이다(스트림이 늦게 열려 느린 러너에서
  글자가 빠진다).

### 알려진 문제

- **P1**(순환하거나 아주 깊은 값에서 SIGSEGV): 끝났다. Python에서 JSON으로 가는 모든 변환이 깊이 100과
  "지금 경로에 이미 있는 컨테이너"를 검사하고 경로를 적은 `TypeError`를 낸다. JSON에서 Python으로는 128.
  S8이 들어오면 도구 결과에서만은 실패가 아니라 "돌았지만 결과를 읽을 수 없다"가 된다.
- **P2**(run이 도는 채로 끝나는 프로그램이 종료 중 SIGSEGV): 끝났다. tokio 쪽에서 Python에 들어가는
  곳은 모두 `rt::with_python`을 지나고 `FINALIZING`을 본다. import 때 등록한 `atexit`가 살아 있는 Runtime을
  기다리지 않고 멈추고, `_finalize`가 1초 안에 runtime을 내린다. `tests/test_exit.py`가 프로그램 60개씩 돌린다.
  남은 것: 종료 때 아직 도는 일반 `def` hook은 `asyncio.run`이 기다린다(S4가 푼다). 1초 뒤에도 Python 안에
  있는 동기 gate는 3.11에서 위험하다(드물다).
- **S1**: `subscribe()`/`sse()`/`watch()`는 부르는 순간 연다. 여는 오류(`THREAD_DELETED`, `SHUT_DOWN`)는
  스트리밍 응답이 시작되기 전에 나와서 handler가 410/503으로 답할 수 있다. 지금은 첫 항목에서 연다.
- **S2**: 반복자는 async generator가 아닌 진짜 async iterator 객체(deque)다. `wait_for(anext(it), t)`가 시간을
  넘기면 그 읽기 하나만 취소되고 다음 읽기는 이어진다.
- **S3**: `handle_signals=True`는 서버가 따로 handler를 깔지 않아도 SIGTERM/SIGINT에 graceful shutdown을 한다.
  두 번째 신호는 강제, 모든 shutdown 시작, INFO 한 줄, 이전 handler 호출(SIG_DFL이면 shutdown을 기다린 뒤
  `raise_signal`), 마지막 Runtime이 내려가면 이전 handler를 되돌린다.
- **S4**: 일반 `def` hook은 바인딩 자신의 daemon 스레드 풀(32개, `run_in_executor` + `ctx.run`)에서 돈다.
  돌아오지 않는 도구가 앱의 executor를 굶기거나 종료를 막지 않는다. 풀이 차면 WARNING(1분에 한 번).
- **S5**(Q1, Q5, M2 포함): 엔진이 일으키지 않은 `CancelledError`는 `Err(ToolError::unknown("the tool's task
  was cancelled by its event loop, not by a stop"))`(호출은 `unknown`). home loop가 닫혔거나 멈췄으면 Runtime이
  버려진 것처럼 멈추고(ERROR 한 줄) "the event loop is closed"를 모델에게 넘기지 않는다.
- **S6**(Q8): 최소형으로 정해졌다. runtime은 import가 아니라 처음 쓸 때 시작하고 그 pid를 적는다. 그 뒤 fork된
  자식에서는 옛 객체든 새 객체든 쓰는 순간 `RuntimeError("stonetread: the framework's runtime was started
  before this process was forked; create stores, providers and Runtimes after the fork, for example in the
  worker's startup, and do not preload them")`. 지금은 import 때 시작하고 pid를 보지 않는다.
- **S7**(Q2): run을 세우거나 결정하는 hook(resolver, context source, skill loader, credentials, gate,
  `may_answer`, observer)에서는 프레임워크 예외 클래스만 메시지를 밖으로 보낸다. 다른 예외는 클래스 이름을
  담은 고정 문장으로 나가고 본문과 traceback은 로그에 간다. 도구는 그대로(`TypeName: message`).
- **S8**: 도구 결과를 Python 개발자가 기대하는 대로 바꾼다(`datetime`/`date`는 ISO, `Decimal`/`UUID`는 글자,
  `set`/`frozenset`/`tuple`은 list, dataclass는 dict, pydantic은 `model_dump(mode="json")`, `Enum`은 값).
  그래도 못 바꾸면 실패가 아니라 `Ok(ToolOutput::from(stonetread::sentences::result_unreadable(reason)))`.
- **S9**(Q6): hook 안의 `SystemExit`/`KeyboardInterrupt`는 프로세스가 아니라 그 hook의 실패다
  (`RuntimeError("<Class> raised in the hook")`, ERROR로 traceback과 함께 기록).
- **S10**: `shutdown()`이 Runtime이 쥔 Python 객체를 모두 놓는다(agent와 도구 포함). `shutdown()` 없이
  도구의 closure를 지나는 순환은 샌다(문서로 남긴다).
- **M3**: 도구의 gate는 함수가 받을 모양의 인자(기본값이 채워진 것)를 받는다.
- **M4**: 어떤 repr과 `Debug`도 연결 URL의 자격 증명을 보이지 않는다(`MysqlStore`).
- **M7**: `Annotated[T, "text"]`가 schema의 parameter 설명이 된다(조용히 버리지 않는다).
- **M8**: 스텁에서 `Tool`이 함수에 대해 generic이라 `.fn`이 타입을 갖고, hook은 callable이나 protocol로
  적혀서 `observers={"x": 42}`가 타입 검사에서 걸린다.
- **M9**: 짝 없는 surrogate는 어디서나 같게 다룬다(바꿔 넣고 호출을 실패시키지 않는다).
- **M10**: wheel에 `__pycache__`가 없고(`exclude`), `.python-version`이 개발용 Python(3.14, free-threaded
  아님)을 고정한다.
- 바꾸지 않고 문서로만 남기는 것: Q3(hook은 `start()`의 context에서 돈다), Q4(프로세스에 home loop 하나),
  Q7(멈춤은 `async def` 도구에 `CancelledError`를 바로 넣지 않는다). M1, M5는 끝났고 M6, M11은 그대로 둔다.

### 그 밖에 정해졌지만 아직 안 한 것

- `Message.activity` 팩토리를 뺀다(필드는 남는다). repr은 Python 따옴표로(`RunHandle(thread_id='t-1', ..)`).
- `stonetread.last_event_id(header)`(Rust `agui::last_event_id`의 짝). `stonetread.testing.Pause`
  (`Reply.text(..).pause_after(n, pause)`, `await pause.entered()`, `pause.release()`).
- 도구 이름 규칙을 decoration 때 core의 `check_tool_name`으로 확인. `McpToolset`: `credentials=`는
  `account=`가 있어야 하고 `timeout=0`은 거절, `client_info=(name, version)`.
- `ContextPolicy(tool_result_limit=)`(core builder로), Runtime 설정 `observer_retry_for=`.
- D3: 닫는 스트림의 `stonetread.closing` 테스트, shutdown이 시작된 뒤 subscribe/sse/watch는 부르는 순간
  `ShutDownError`, `ThreadUpdated.deleted`.
- 테스트: `client_tools` 넷(D1b), `run_handle` 다섯, MCP 서버(공식 `mcp` SDK)를 상대로 한 credentials 끝-끝,
  `STONETREAD_LOG` 필터.
- Rust 쪽 struct literal을 core 생성자로: `RunRef::new`, `Activity::new`, `ContextAddition::new`,
  `ModelParams::new`, `Message` builder, `ToolCall::new`, `ContextPolicy` builder.

## 개발

`crates/stonetread-py`에서(도구는 `uv`, 환경은 `.venv`(3.14)와 `.venv/py311`):

```text
uv sync --locked --no-install-project
uv run --no-sync maturin develop
uv run --no-sync pytest                    # MySQL 테스트: STONETREAD_TEST_MYSQL_URL, STONETREAD_REQUIRE_MYSQL=1
uv run --no-sync mypy --strict python
uv run --no-sync mypy tests
uv run --no-sync python -m mypy.stubtest stonetread._native
```
