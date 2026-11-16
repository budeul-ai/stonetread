# Rust와 Python API

공개 API의 표면. Rust와 Python에서 같은 이름으로 같은 일을 한다.

## 원칙

**엔진은 Rust 하나이고 표면이 둘이다.** 프레임워크를 두 벌 만드는 것이 아니다. 비용은 표면의
크기에 비례하고, 그 가운데서도 Python에서 구현할 수 있는 확장점의 수에 비례한다.

Rust API가 Python으로 자연스럽게 이어지려면 Rust의 공개 API가 아래를 지켜야 한다.

| Rust에서 지킬 것 | Python에서 되는 것 |
| --- | --- |
| 공개 타입에 제네릭과 수명을 쓰지 않는다 | 타입 하나가 클래스 하나가 된다 |
| 설정은 값이다(직렬화할 수 있다) | 키워드 인자가 된다 |
| 확장점은 object-safe한 trait이고 메서드는 `BoxFuture`를 돌려준다 | Python 함수나 코루틴을 감싼 어댑터가 그 trait을 구현한다 |
| 스트림은 `next().await`로 받는다 | `async for`가 된다 |
| 오류는 코드를 가진 enum 하나다 | 예외 클래스가 된다 |
| 언어에만 맞는 문법은 얇게 얹는다 | Rust는 `#[tool]`, Python은 `@tool`과 타입 힌트 |

이름을 맞추는 규칙이다.

- **Python의 키워드 인자는 Rust 빌더의 메서드와 이름이 같다.** 다만 여러 번 부르는 단수 메서드는 복수
  키워드 인자가 된다: `.tool`과 `tools=`, `.agent`와 `agents=`, `.observer`와 `observers=`,
  `.model_provider`와 `model_providers=`, `.context_source`와 `context_sources=`, `.skill`과 `skills=`,
  `.toolset`과 `toolsets=`.
- **id와 key.** API의 `X_id`는 SQL의 `X_key`이고 wire의 `XId`다. `thread_id`는 SQL의 `thread_key`이고
  AG-UI의 `threadId`다. SQL의 `X_id`는 DB 안에서만 쓰는 번호다. 손으로 `WHERE thread_id = 't-1'`이라고
  쓰면 MySQL은 경고만 내고 돈다.
- **id는 두 언어에서 모두 `thread_id`, `run_id`로 부른다.** `id` 하나만 쓰지 않는다. Python에서
  `id`는 내장 함수를 가린다.

**앱이 만드는 값은 생성자와 builder로 만든다.** `ModelParams`, `ToolAnnotations`, `Ask`, `RememberOffer`, `RunRef`,
조회(`RunSummaryQuery`, `GrantQuery` 같은 것), `ThreadInput`, `ContextPolicy`, 그리고 앱의 `ContextSource`, `Toolset`,
압축, 요약이 돌려주는 값이 그렇다. 필드는 읽을 수 있게 공개되어 있고, 나중에 필드가 더해져도 앱이 깨지지 않는다.
저장소가 돌려주는 기록은 읽기만 한다.

**crate `stonetread`의 기능.** `mysql`이 기본이다(`MysqlStore`). `mcp`(`stonetread::mcp`)와 `testing`(시험에서 시간을
옮기고 프로세스를 죽여 보기)은 켜서 쓴다. `#[tool]`은 proc-macro crate `stonetread-macros`에 있고 `stonetread`가 다시
내보낸다. axum은 출력부와 함께 늘 들어 있어서 따로 된 기능이 없다(`agui::sse`, `agui::Input`).

앱이 어디서 무엇을 가져오는지다.

| 모듈 | 담는 것 |
| --- | --- |
| `stonetread::prelude` | 예제가 쓰는 이름 전부. id는 `ThreadId`와 함께 `RunId`, `AgentKey`, `MessageId`, `QuestionId`, `ToolCallId`도 있어서 handler와 observer가 그것만으로 쓴다. `Result`, `Error`, `json!`은 없다(glob으로 가져오면 표준의 이름을 가린다) |
| `stonetread::agui` | `Input`, `InputLimit`, `decode`, `sse`, `Sse`, `frame`(프레임 하나를 `Sse` 응답이 쓰는 그대로의 SSE 글로), `last_event_id`, `Event`, `Message`(AG-UI의 메시지 타입), `RunAgentInput`, `Tool`, `ThreadSnapshot`. 기능 `testing`이면 `StreamCheck`도 |
| `stonetread::model` | core의 모델 타입(`ModelRequest`, `ModelStream`, `ModelError`, `ModelEvent`, `ChatMessage`, `FrameworkMessage` 같은 것). 모델 제공자를 직접 만드는 앱도 `stonetread` 하나면 된다 |
| `stonetread::sentences` | 실행부가 모델에게 하는 말 가운데 앱의 코드도 되풀이해야 할 것. 지금은 `PERMISSION_NOT_CHECKED`("권한을 확인하지 못했다") 하나다. Python 바인딩도 실패한 gate에 같은 말을 쓴다 |
| `stonetread::chrono` | crate `chrono`를 다시 내보낸 것. `FinishedRun::{started_at, finished_at}` 같은 시각이 `chrono`의 타입이다 |
| `stonetread::tools`, `stonetread::testing`, `stonetread::mcp` | 들어 있는 도구, 시험용, MCP toolset(기능 `mcp`) |

내보낸 trait이나 메서드가 이름을 대는 타입은 모두 함께 내보낸다: `ToolOutput`, `ToolsetCall`, `ToolsetCallError`,
`ToolsetListing`, 그리고 `CustomCompaction`과 `CustomSummary`의 입력과 출력(`CompactionInput`, `CompactionOutput`,
`SummaryInput`, `SummaryOutput`). 그래서 앱은 `Toolset`, `ContextSource`, `AgentResolver`, `RunObserver`, `ModelProvider`,
`CustomCompaction`, `CustomSummary`를 `stonetread` 하나로 구현한다.

## `Runtime`

앱이 들고 있는 것은 이것 하나다. 저장소, 모델 제공자, agent, 뒤에서 도는 일(이벤트 묶어 쓰기,
담당 기한 미루기, 버려진 run 인계받기)을 갖는다. 값싸게 복제되는 핸들이다.

**Rust**

```rust
let store = MysqlStore::connect(&url).await?;       // 연결을 16개까지 연다. 실행부는 프로세스마다 11개를 쓴다
store.migrate().await?;                             // 스키마를 적용한다. 배포할 때나 첫 run 전에
let runtime = Runtime::builder()
    .store(store)                                   // 또는 MemoryStore::new(). Arc<dyn Store>도 받는다
    .model_provider(qwen_cloud()?)                  // 여러 번 부를 수 있다. 이름이 겹치면 build()가 INVALID_ARGUMENT
    .agent(agent)                                   // 고정된 agent. 여러 번 부를 수 있다. resolver보다 먼저 찾는다
    .agent_resolver(resolver)                       // 또는 run마다 조립하는 AgentResolver. 둘 다 없으면 AGENT_NOT_FOUND
    .observer("feed", Feed::new(db))                // 이름을 붙인 RunObserver. 여러 번 부를 수 있다. 이름은 공백 없는 인쇄할 수 있는 ASCII 1~64자, 겹치지 않는다
    .data(app_state)                                // 도구가 cx.data::<T>()로 꺼낸다
    .gate(app_gate)                                 // 모든 도구 호출이 지나가는 앱의 gate. 조이기만 한다
    .may_answer(may_answer)                         // 질문에 답할 수 있는 사람. 주지 않으면 기본 규칙
    .context_policy(ContextPolicy::default())       // agent가 덮어쓰는 기본값
    .output_speed(OutputSpeed::Unlimited)           // run, agent, 모델이 덮어쓰는 기본값
    .lease_duration(Duration::from_secs(15))
    .flush_interval(Duration::from_millis(100))
    .worker_name("pod-1")                           // run을 맡은 프로세스로 적히는 이름(lease_owner). 주지 않으면 worker-와 UUID v7의 16진수 12자리
    .max_concurrent_runs(64)                        // 이 프로세스가 함께 돌리는 run의 수
    .max_attempts(5)                                // run을 맡은 쪽이 실패해도 되는 횟수. 닿으면 실패로 끝낸다
    .client_tool_timeout(Duration::from_secs(60))   // 클라이언트 도구의 결과를 기다리는 시간
    .question_timeout(Duration::from_secs(24 * 60 * 60))  // 만료를 주지 않은 질문의 만료 시간. 주지 않으면 만료되지 않는다
    .observer_retry_for(Duration::from_secs(24 * 60 * 60))  // 실패하는 observer를 다시 부르는 기간
    .shutdown_timeout(Duration::from_secs(20))      // shutdown이 run마다 다음 단계의 저장을 기다리는 시간(실행 중인 도구 포함)
    .build()                                        // 저장소가 없으면 INVALID_ARGUMENT
    .await?;
```

**Python**

```python
store = MysqlStore(url)
await store.migrate()                            # 스키마를 적용한다. 배포할 때나 첫 run 전에
runtime = Runtime(
    store=store,                                 # 또는 MemoryStore()
    model_providers=[qwen_cloud()],
    agents=[agent],                              # 고정된 agent의 목록
    agent_resolver=resolver,                     # 또는 run마다 조립하는 AgentResolver
    observers={"feed": feed},                    # 이름을 붙인 RunObserver
    data={"db": db},                             # 도구가 ctx.data[...]로 꺼낸다
    gate=app_gate,                               # 모든 도구 호출이 지나가는 앱의 gate. 조이기만 한다
    may_answer=may_answer,                       # 질문에 답할 수 있는 사람. 주지 않으면 기본 규칙
    context_policy=ContextPolicy(),
    output_speed=OutputSpeed.unlimited(),        # run, agent, 모델이 덮어쓰는 기본값
    lease_duration=15.0,
    flush_interval=0.1,
    worker_name="pod-1",                         # run을 맡은 프로세스로 적히는 이름(lease_owner)
    max_concurrent_runs=64,                      # 이 프로세스가 함께 돌리는 run의 수
    max_attempts=5,                              # run을 맡은 쪽이 실패해도 되는 횟수. 닿으면 실패로 끝낸다
    client_tool_timeout=60.0,                    # 클라이언트 도구의 결과를 기다리는 시간
    question_timeout=86400.0,                    # 만료를 주지 않은 질문의 만료 시간. 주지 않으면 만료되지 않는다
    observer_retry_for=86400.0,                  # 실패하는 observer를 다시 부르는 기간
    shutdown_timeout=20.0,                       # shutdown이 run마다 다음 단계의 저장을 기다리는 시간(실행 중인 도구 포함)
    handle_signals=True,                         # SIGTERM, SIGINT를 받으면 깨끗이 끝낸다. 서버가 처리기를 두었든 아니든
)
await runtime.start()                            # 또는 async with Runtime(...) as runtime:
```

설정과 기본값이다. 위의 예는 `question_timeout` 말고는 기본값을 그대로 적었다. 저장소는 꼭 줘야 한다. 주지 않으면
`build()`가 `INVALID_ARGUMENT`다. 기본으로 `MemoryStore`를 쓰면 저장소를 잊은 앱이 말없이 모든 것을 잃는다.

| 설정 | 기본값 | 하는 일 |
| --- | --- | --- |
| `lease_duration` | 15초. 5초마다 담당 기한을 뒤로 미룬다 | 담당 기한의 길이. 맡은 pod가 이 시간 안에 기한을 미루지 않으면 다른 pod가 run을 인계받는다 |
| `flush_interval` | 100ms | 쓰기 주기. 모아 둔 이벤트를 DB에 쓰고 다른 pod의 기록을 따라 읽는 주기다 |
| `max_concurrent_runs` | 64 | 이 프로세스가 함께 돌리는 run의 수. 줄 선 run을 시작하거나 인계받는 것도 이 안에서다 |
| `max_attempts` | 5 | run을 맡은 쪽이 실패해도 되는 횟수다. 실패는 담당 기한이 지난 것과 run의 본문이 panic한 것이다. `shutdown`에서 넘긴 것은 세지 않는다. 실패가 `max_attempts`에 닿으면 run은 `TOO_MANY_ATTEMPTS`로 실패하고 `RUN_ERROR`가 나간다 |
| `shutdown_timeout` | 20초 | `shutdown`이 run마다 다음 단계의 저장을 기다리는 시간. 실행 중인 도구도 여기에 든다. 기한이 되면 글을 서둘러 내보내고, 도구에 멈추라고 알리고, run의 본문에 500ms까지 준다(깨끗이 멈춘 도구의 호출은 `cancelled`로 적는다). 그다음 본문을 도구와 함께 끊고, 마지막 쓰기 주기를 한 번 쓰고, run마다 담당을 넘긴다(실패로 세지 않는다). 저장소가 어떻든 기한에 2초를 더한 때까지 모두 끝나고, `shutdown`이 돌아온 뒤에는 어떤 본문도 시작하지 않는다. 도구는 기한에야 듣는다. Kubernetes의 유예 시간(기본 30초)보다 짧아야 한다([운영](../examples/operations.md)) |
| `client_tool_timeout` | 60초 | 클라이언트 도구의 결과를 기다리는 시간. 지나면 호출이 `expired`가 되고, 화면이 제때 결과를 보내지 않았다(실행됐는지는 모른다)는 결과가 그 호출의 것이 된다. 결과는 그 agent의 다음 run이 적고, 만료가 run을 줄 세우지는 않는다. 이 시계는 thread에 열린 interrupt(기다리는 승인, 입력, `retry`)가 없는 동안에만 간다. interrupt가 생기면 멈추고(`expires_at`이 비워진다), 마지막 interrupt가 닫히면 처음부터 다시 간다. 표준 클라이언트는 interrupt에 모두 답하기 전에는 아무것도 보내지 않기 때문이다 |
| `question_timeout` | 없다 | 질문을 묻는 코드가 `.expires_in(d)`를 주지 않았을 때 쓰는 만료 시간. 주지 않으면 질문은 만료되지 않는다 |
| `observer_retry_for` | 24시간 | 실패하는 observer를 run이 끝난 때부터 다시 부르는 기간. 간격은 1, 2, 4, .. 초이고 5분을 넘지 않는다. 지나면 그만두고 `ERROR` 줄 하나를 남긴다 |

`build()`는 설정이 이 규칙에 맞지 않으면 `INVALID_ARGUMENT`로 무엇이 틀렸는지 말한다: `worker_name`은 id의 규칙(공백
없는 인쇄할 수 있는 ASCII 1~128자)을 따르고, 시간은 모두 0보다 길고, `lease_duration`은 `flush_interval`의 세 배 이상, `max_concurrent_runs`와
`max_attempts`는 1 이상이다. 모델 제공자가 하나는 있어야 하고, 고정한 agent나 resolver 가운데 하나도 있어야 한다.
저장소가 담을 수 있는 한도도 여기서 본다. 모델 제공자의 이름은 64자까지, observer의 이름은 공백 없는 인쇄할 수 있는
ASCII 1~64바이트, `worker_name`은 128자까지다. `lease_duration`, `flush_interval`, `shutdown_timeout`(그리고 엔진의
`sweep_interval`)은 24시간까지, `client_tool_timeout`, `question_timeout`, `observer_retry_for`는 366일까지다. 어긋나면 그 설정을 말하는
`INVALID_ARGUMENT`다. 같은 이름의 모델 제공자를 둘 등록해도 `build()`가 `INVALID_ARGUMENT`다.

값 하나를 받는 설정(`.store`, `.gate`, `.may_answer`, `.agent_resolver`)은 builder가 늘 그렇듯 앞의 부름을 바꾼다.
여러 번 부를 수 있는 것(`.model_provider`, `.agent`, `.observer`)은 더한다.

**MySQL 저장소.** `MysqlStore::connect`는 연결을 16개까지 여는 pool을 만들고 스키마는 적용하지 않는다. 앱이 정한 때에
`migrate()`를 부른다(Python `await store.migrate()`). 스키마가 없거나 오래된 데이터베이스를 쓰면 `STORE_FAILED`이고,
글이 저장소에 `migrate`를 부르라고 말한다. pool의 크기를 직접 정하려는 앱은 `MysqlStore::pool_options()`(저장소의
세션 설정이 든 것)로 pool을 만들어 `MysqlStore::from_pool(pool).await?`에 준다. `from_pool`은 `async`이고 `Result`를
돌려주며, 세션이 strict(`STRICT_TRANS_TABLES`)가 아닌 pool은 `INVALID_ARGUMENT`로 받지 않는다. 그 pool에는 실행부가
쓰는 11개(쓰기 일 8개와 3개)가 들어갈 자리가 있어야 한다. 저장소의 pool은 SQL 문장을 로그에 남기지 않는다. 그러지
않으면 sqlx가 1초 넘게 걸린 문장을 SQL과 그 값(메시지의 글)까지 `warn`으로 남긴다. `from_pool`에 줄 pool을 직접
만드는 앱은 연결 설정에 같은 것을 둔다: 문장의 로그는 끄고, 느린 문장은 많아야 `debug`로(sqlx의 `log_statements`와
`log_slow_statements`).

**저장소는 실행할 때 고를 수 있다.** `.store(..)`는 `IntoStore`인 것을 받는다: 저장소 그 자체, 그것의 `Arc`, 그리고
`Arc<dyn Store>`다. 저장소의 `Arc`가 그 자체로 `Store`인 것은 아니다. 그래서 앱은 `DATABASE_URL`이 있으면 MySQL을, 없으면 메모리를 쓸 수 있다.

```rust
use std::sync::Arc;
use stonetread::Store;                          // trait은 prelude에 없다

let store: Arc<dyn Store> = match url {
    Some(url) => {
        let store = MysqlStore::connect(&url).await?;
        store.migrate().await?;
        Arc::new(store)
    }
    None => Arc::new(MemoryStore::new()),
};
let runtime = Runtime::builder().store(store) /* .. */ .build().await?;
```

**Rust**

| 하는 일 | Rust |
| --- | --- |
| AG-UI 요청을 받는다 | `receive(&thread, &request, &by) -> Received` |
| run을 시작한다 | `run(RunRequest) -> RunHandle` |
| 다른 프로세스가 시작한 run의 handle을 얻는다 | `run_handle(&RunRef) -> RunHandle` |
| 다른 run이 끝난 뒤에 시작하게 한다 | `run(RunRequest::new(..).starts_after(run_id)) -> RunHandle` |
| run 없이 메시지를 더한다 | `append(&thread, messages) -> u64`. 돌려주는 것은 그 thread의 마지막 메시지 순번(`last_message_seq`)이다. 기다리지 않는 질문의 답(`question_id`가 있는 메시지)에는 글쓴이가 있어야 한다 |
| 질문에 답한다 | `answer(&thread, answers, &by) -> RunHandle` |
| 클라이언트 도구의 결과를 낸다 | `submit_tool_results(&thread, results) -> Vec<RunHandle>` |
| 멈춘다 | `cancel(&RunRef)`, `cancel_thread(&thread)`. run의 id는 thread 안에서만 하나라서 thread와 짝인 `RunRef`를 받는다. `RunHandle::run_ref()`가 준다. 아직 아무도 쓰지 않은 thread의 `cancel_thread`는 `Ok(())`다 |
| thread를 구독한다 | `subscribe(&thread, Subscribe) -> Subscription` |
| 같은 것을 SSE로 싣는다 | `agui::sse(subscription)` (axum 응답) |
| agent 하나가 요청 하나에 답하게 하고 그 스트림을 받는다 | `respond(&thread, agent, &request, &by, after) -> Subscription` |
| 사람이 보는 대화를 읽는다 | `snapshot(&thread) -> ThreadSnapshot` |
| 저장된 메시지를 숨은 것까지 모두 읽는다 | `stored_messages(&thread) -> Vec<StoredMessage>` |
| thread의 마지막 이벤트 순번 | `last_event_seq(&thread) -> u64` |
| 여러 thread가 움직였는지 지켜본다 | `watch(threads) -> ThreadWatch` |
| run 요약을 찾는다 | `run_summaries(RunSummaryQuery) -> Vec<RunSummary>`. `.threads(..)`를 주지 않으면 저장소의 모든 thread를 읽는다. 빈 목록이면 아무것도 읽지 않는다 |
| 기억한 승인을 읽는다 | `grants(GrantQuery) -> Vec<Grant>` |
| 질문 없이 기억한 승인을 넣는다 | `grant(NewGrant) -> Grant` |
| 기억한 승인을 거둔다 | `revoke_grant(grant_id, &by)` |
| thread를 보관한다 | `archive_thread(&thread)`. 아무것도 멈추지 않는다 |
| thread를 지운다 | `delete_thread(&thread)`. 표시하고 멈춘 뒤 내용을 나눠서 지우고, 돌아오기 전에 다 지운다. 중간에 끊겼으면 지운 thread에 다시 부르면 남은 내용을 마저 지운다 |
| 끝낸다 | `shutdown()` |

**Python**

| 하는 일 | Python |
| --- | --- |
| AG-UI 요청을 받는다 | `receive(thread, request, by=…) -> Received` |
| run을 시작한다 | `run(thread, agent, messages=…, client_tools=…, requested_by=…, run_id=…, starts_after=…, skills=…) -> RunHandle`. `client_tools=[]`이면 클라이언트 도구가 없고, 빼거나 `None`이면 이 run이 이어 가는 run(물은 run)의 것을 물려받는다. 물은 run의 단계를 이어 가는 run이면 물은 run의 것에서 좁히기만 한다 |
| 다른 프로세스가 시작한 run의 handle을 얻는다 | `run_handle(thread, run_id) -> RunHandle` |
| 다른 run이 끝난 뒤에 시작하게 한다 | `run(thread, agent, starts_after=run_id) -> RunHandle` |
| run 없이 메시지를 더한다 | `append(thread, messages) -> int` |
| 질문에 답한다 | `answer(thread, answers, by=…) -> RunHandle` |
| 클라이언트 도구의 결과를 낸다 | `submit_tool_results(thread, results) -> list[RunHandle]` |
| 멈춘다 | `cancel(run)`, `cancel_thread(thread)` |
| thread를 구독한다 | `subscribe(thread, after=…, …) -> AsyncIterator[Frame]` |
| 같은 것을 SSE로 싣는다 | `sse(thread, after=…, …) -> AsyncIterator[bytes]` |
| 사람이 보는 대화를 읽는다 | `snapshot(thread) -> dict` |
| 저장된 메시지를 숨은 것까지 모두 읽는다 | `stored_messages(thread) -> list[StoredMessage]` |
| thread의 마지막 이벤트 순번 | `last_event_seq(thread) -> int` |
| 여러 thread가 움직였는지 지켜본다 | `watch(threads) -> ThreadWatch` |
| run 요약을 찾는다 | `run_summaries(agent=…, threads=…, limit=…) -> list[RunSummary]`. `threads`를 빼거나 `None`이면 모든 thread, `threads=[]`는 아무것도 읽지 않는다 |
| 기억한 승인을 읽는다 | `grants(granted_by=…, …) -> list[Grant]` |
| 질문 없이 기억한 승인을 넣는다 | `grant(agent, key, account=…, granted_by=…) -> Grant` |
| 기억한 승인을 거둔다 | `revoke_grant(grant_id, by=…)` |
| thread를 보관한다 | `archive_thread(thread)` |
| thread를 지운다 | `delete_thread(thread)` |
| 끝낸다 | `shutdown()` |

모두 `async`다. Rust는 `stonetread::Result<T>`를 돌려주고, Python은 예외를 던진다.

- Python 바인딩은 2026-11-16부터 멈춰 있다. 아래의 일부는 아직 코드에 없다([지금 어디까지 왔나](../status.md#구현)).
  Python에는 `respond`가 아직 없다. agent 하나인 서버도 `receive`, `run`, `sse`를 부른다.
- Python의 `subscribe()`, `sse()`, `watch()`는 부를 때 연다. 여는 오류(`THREAD_DELETED`, `SHUT_DOWN` 같은 것)는
  스트리밍 응답이 시작하기 전에 나므로, handler가 410이나 503으로 답할 수 있다.
- Python에서 저장소, 모델 제공자, `Runtime`은 fork한 뒤의 자식에서 만든다. fork 앞에 만든 것을 자식이 처음 쓰면 자식에서
  만들라고 말하는 오류가 난다. 그래서 gunicorn의 uvicorn worker는 worker 안에서 만들면 되고, 그것들을 `--preload`하지
  않는다.

- `answer()`는 답을 읽을 run의 handle을 돌려준다. 기다리는 질문이면 그 agent의 줄 선 run 가운데 물은
  run과 시킨 사람이 같은 것이고, 없으면 만든다. 기다리지 않는 질문의 답은 그 agent의 run 가운데 시킨 사람이
  물은 run과 같은 run이 읽는다: 물은 run이 아직 돌고 있으면 그 run, 아니면 그 시킨 사람의 도는 run, 아니면 그
  시킨 사람의 줄 선 run, 아니면 물은 run을 이어 가는 새 run이다. 다른 사람이 시킨 run은 읽지 않는다(결정 I). 기다리지 않는 질문에 `answer()`로 답하면
  프레임워크가 답한 사람의 메시지를 만들어 thread에 넣는다. 그런 질문에 주는 답은 `Answer::reply(..)`이고,
  `approve`나 `reject`이면 `INVALID_ARGUMENT`다. 클라이언트 도구의 질문에 `Answer`를 주어도 `INVALID_ARGUMENT`다(결과는
  `submit_tool_results`로 낸다). 답을 여럿 주면 첫 답을 이어 가는 run의 handle을 돌려준다. 없는 질문의 id는 닫힌
  질문과 같게 다룬다(`QUESTION_NOT_PENDING`). 답한 사람(`by`)이 그 질문에 답할 수 없으면
  `ANSWER_NOT_ALLOWED`이고 아무것도 저장하지 않는다([권한](#권한)).
- `run_handle`은 이 `Runtime`이 시작하지 않은 run의 handle을 준다: 다른 pod의 run, 다시 뜨기 전의 run, run의 id만
  받은 엔드포인트. 저장소를 한 번 읽고, 그런 run이 없으면 `RUN_NOT_FOUND`다(내용을 지운 thread의 run도
  `current_status()`처럼 그렇다). handle의 `status`는 그 읽기 때의 상태다. `wait()`와 `current_status()`는 다른 handle과
  같다: 합쳐진 run은 합친 run을 따라가고, `shutdown()` 뒤에 끝나지 않은 run의 `wait()`는 `SHUT_DOWN`이다.
- **범위로 준 목록은 비어도 넓어지지 않는다.** `RunSummaryQuery::threads(..)`에 빈 목록을 주면 아무것도 읽지 않고,
  `RecentRuns::in_threads(..)`에 빈 목록을 주면 아무것도 더하지 않는다(`RunSummaryQuery`의 `threads`는
  `Option<Vec<ThreadId>>`다: `None`은 어느 thread든, 빈 `Some`은 아무것도 아니다). 거꾸로 `run_summaries`에
  `.threads(..)`를 주지 않으면 저장소의 모든 thread를 읽으므로, 앱이 범위를 정한다.
- `starts_after(run_id)`를 준 run은 그 run이 끝난 뒤에만 시작한다. 승인으로 끝난 run은 그 일이 끝까지
  이어진 뒤에야 끝난 것으로 본다. 한 메시지가 부른 두 번째 agent가, 첫 agent가 승인을 기다리는 동안에도
  첫 agent의 응답을 읽고 답하게 하려는 것이다([결정 H](decisions.md)).
- `cancel(run)`과 `cancel_thread`는 run을 멈추고, 그 run의 열린 질문(기다리는 것과 기다리지 않는 것)을
  `cancelled`로 닫고, `awaiting_approval`, `awaiting_client`, `approved`인 호출을 `cancelled`로 둔다. 승인된 호출은
  중지 뒤에 실행되지 않는다. `cancel_thread`는 도는 run과 줄 선 run을 모두 멈춘다. 아직 아무도 쓰지 않은 thread면
  멈출 것이 없어 `Ok(())`다. 그런 thread의 `snapshot`과 `subscribe`도 성공한다. 질문에서 끝난 run(`interrupted`,
  또는 클라이언트 도구 호출이 열린 채 `succeeded`)도 `cancel(run)`할 수 있다. 질문과 호출은 같은 식으로 닫히고
  run의 상태는 그대로다. 합쳐진 run을 `cancel(run)`하면 그 run을 합친 run을 멈춘다. 합쳐진 요청은 같은 사람의 일로
  그 run 안에 있기 때문이다(합친 run을 끝까지 따라간다). 시작하기 전에 멈춘 줄 선 run은 observer에게 알리지 않는다.
  알려진 한계가 하나 있다: 중지 직전에 성공한 run의 observer가 그 뒤에 새 run을 시작할 수 있다.
  - **중지는 그 단계에 닿는다.** `cancel(run)`은 그 run과, 그 run이 이어 가는 run(`continues`)과, 그 run을 이어 가는
    run에 한 단계씩 적용된다. 이어 가는 run을 멈추면 물은 run의 승인된 호출도 `cancelled`가 되고 다른 열린 질문도
    닫힌다. 물은 run을 멈추면 그것을 이어 가는 run도 멈춘다.
  - **중지 뒤에는 run을 줄 세우지 않는다.** 멈춘 이어 가는 run을 새로 만들지 않는다. 그 호출들은 그 agent의 다음
    run이 결과 없는 호출을 대신하는 결과로 읽는다.
  - **멈춘 run이 `unknown`으로 남긴 호출은 그대로 끝이다.** 다시 실행하지도, 다시 실행할지 묻지도 않고, 결과는
    "결과를 모른다"로 적힌다. 자세한 것은 [실행부](runtime.md#run-lifecycle-누가-언제-도는가)에 있다.
- **아무도 제때 답하지 않은 질문 가운데 도구 호출을 실행하게 하는 것**(승인, gate가 물은 입력, 다시 실행할지 묻는
  질문)은 규칙이 하나다. 질문과 호출이 `expired`가 되고, 모델이 그것을 받으며, 그 agent의 run이 줄에 서서 이어 간다.
  승인이면 승인이 만료되어 실행하지 않았다는 것을, gate가 물은 입력이면 입력이 제때 오지 않아 실행하지 않았다는 것을,
  `retry`면 결과를 모르고, 다시 실행할지 아무도 답하지 않았고, 다시 실행하지 않았다는 것을 받는다.
- `snapshot`은 사람이 보는 대화다. 아직 답이 없는 질문(`pending_questions`, 항목은 `PendingQuestion`)도 들어 있다.
  그 JSON은 안에 든 AG-UI 메시지처럼 모두 camelCase다: 맨 위의 열쇠는 `threadId`, `messages`, `pendingQuestions`,
  `state`이고, 열린 질문의 열쇠도 camelCase다(`gatesCall`, `runId`, `requestedBy`, `toolCallId`, `responseSchema`,
  `accountOwner`, `remember`, `expiresAt`). Rust struct의 필드는 그대로다. Python의 `snapshot()`은 같은 camelCase
  JSON을 이름을 바꾸지 않은 dict로 돌려준다(`snapshot["pendingQuestions"]`). Python의 record는 snake_case 속성을
  그대로 갖고, dict만 wire의 JSON이다. `stored_messages`는
  숨은 메시지까지 저장된 메시지 전부이고, 메시지마다 `seq`, `visible`, `for_agent`가 있다.
- `watch`가 돌려주는 `ThreadWatch`는 thread의 `last_event_seq`가 오를 때마다 `ThreadUpdated { thread_id,
  last_event_seq, deleted }`를 낸다. `deleted`는 지운 thread에 한 번 참으로 오고, watch는 그 thread를 뺀다. 끝나는
  것은 `shutdown`이나 버릴 때뿐이다. `shutdown()`이 닫은 watch는 `Err(SHUT_DOWN)`을 한 번 내고 끝난다.
- `shutdown()`(또는 버린 `Runtime`)이나 thread의 지우기가 닫은 구독은 `stonetread.closing` 프레임으로 끝난다
  (`{"reason": "shutdown" | "thread_deleted", "lastEventSeq": ..}`, [출력부](output.md#시작하는-방법)).
- 보관한 thread는 run도, 메시지도, 답도 받지 않는다(`THREAD_ARCHIVED`). `run()`, `append`, `answer`,
  `submit_tool_results`, `receive`, `respond`가 모두 그렇다. 보관은 아무것도 멈추지 않는다: 이미 도는 run은 끝까지 가고, 보관한
  thread에 답을 쓸 수 있다. 그 뒤로 그 thread는 run, 메시지, 답을 받지 않는다. 지우기는 멈춘다: 그 thread의 run을
  멈추고, 구독을 `stonetread.closing`(`thread_deleted`)으로 끝내고, 그 뒤의 읽기는 `THREAD_DELETED`다(서버라면 410).
  지운 thread는 내용이 지워지고 행만 남아, 그 키를 다시 쓰지 못한다.

### AG-UI 요청 받기

`receive`는 AG-UI 요청 하나를 통째로 받는다. 그래서 요청에 든 것을 하나도 놓치지 않는다. 요청의 본문은
`agui::Input`(axum extractor)이나 `agui::decode(bytes)`로 읽는다. ag-ui-rust의 호환 경계라서, 클라이언트가 보내는
것 가운데 그냥 serde가 받지 않는 것(`forwardedProps: null` 같은 것)도 받고(`"state": null`도 상태가 없는 것으로 읽는다), `Content-Type`이 없어도 읽는다. 읽지
못하면 `INVALID_ARGUMENT`이고 `Input`은 400으로 답한다. `Input`의 본문 한도는 16 MiB이고, route가
`.layer(Extension(agui::InputLimit::mib(64)))`로 다른 한도를 줄 수 있다. 넘으면 413이다. 표준 클라이언트는 run 요청마다
서버 도구의 결과까지 메시지 목록 전체를 보내므로 긴 thread의 요청은 크다. axum의 기본 한도(2 MB)로는 받지 못한다.
Python의 `receive`는 요청을 `dict`, `bytes`, `str` 가운데 하나로 받아 같은 식으로 읽는다. 서버의 예제는 받은 본문을 그대로
넘긴다(`await request.body()`).
저장하는 것은 셋이다.

- 질문에 대한 답. 기다리는 질문의 답은 요청의 `resume`으로 오고, 기다리지 않는 질문의 답은
  `metadata.stonetread.questionId`가 붙은 사람의 메시지로 온다.
- 결과를 기다리던 클라이언트 도구 호출의 결과. tool 메시지는 지금 결과를 기다리는(`awaiting_client`) 클라이언트 도구
  호출을 가리킬 때만 결과로 읽는다. 요청은 그런 호출을 한 번 읽어 그것과 맞춘다. 결과는 그 메시지의 id로 저장한다.
  그래서 보낸 화면은 같은 결과를 두 번 받지 않고, 같은 tool 메시지를 다시 보내도 저장되는 것이 없다. 이미 결과가 있는
  호출의 tool 메시지는 서버 도구의 결과를 되돌려 보낸 것처럼 오류 없이 버린다. tool 메시지의 id가 그 thread의 다른
  메시지의 것이면 요청 전체가 `INVALID_ARGUMENT`이고 아무것도 저장하지 않는다.
- 사람의 새 메시지. 요청의 user 메시지를 모두 넘기고, 무엇이 새것인지는 저장소가 id로 가른다(이미 그 thread에 있는
  id는 다시 저장하지 않는다). 글이 없는 메시지는 빠지고, 그림 같은 내용 조각은 버린다.

요청의 `threadId`, `runId`, `parentRunId`, `state`, `context`, `forwardedProps`는 보지 않는다. thread는 앱이 넘긴
것이고, 응답의 run은 서버의 id를 갖는다. 다만 본문에는 `threadId`, `runId`, `messages`가 있어야 한다. 표준 클라이언트는
늘 보낸다. 그것이 빠진 손으로 쓴 `curl` 본문은 빠진 필드 하나씩 거절된다(`INVALID_ARGUMENT`, `Input`은 400). `resume`의 `remember`가 `"thread"`도 `"always"`도 아니면 그 요청 전체가
`INVALID_ARGUMENT`다. 사람의 답을 말없이 바꾸지 않는다. 클라이언트가 보낸 목록의 다른 메시지는 무시한다. 이미 닫힌 질문을 가리키는 메시지는 보통 메시지로
저장하고, 요청을 실패시키지 않는다. `resume`의 항목이 더는 열려 있지 않은 질문을 가리키면 그 항목만 건너뛰고
요청의 나머지를 처리한다. 건너뛴 것은 `received.skipped_answers`에 있다. 없는 질문의 id도 닫힌 질문과 같다.
`status: cancelled`인 `resume` 항목은 건너뛴다. 아무것에도 답하지 않고 질문은 열린 채다. 거절은 `resolved` 항목의
`{"approved": false}`다. 표준 클라이언트는 열린 interrupt마다 항목을 하나씩 보내므로, agent x의 승인에 답한 사람은
agent y의 것에도 항목을 보낸다. `cancelled`가 거절이면 그 항목이 y의 승인을 거절하거나, 그 사람이 y에 답할 수 없을 때
요청 전체를 `ANSWER_NOT_ALLOWED`로 실패시킨다. 항목이 모두 건너뛰어지고 다른 것도 없는 요청도 스트림을 받는다: 열린
interrupt를 싣는 `RUN_FINISHED`로 끝나는 run 하나다. 따라잡기 run이라 아무것도 저장하지 않는다. 새 메시지에 어느 agent가 답할지는 정하지 않는다. 그것은 앱이
`received.messages`를 보고 정한다. 읽는 새 메시지는 사람의 메시지(user 역할)뿐이다. `received.client_tools`는 화면이
내놓은 도구를 그대로 담는다.

**질문의 답은 `answer()`와 같은 확인을 지난다.** 답마다 이 순서로 본다: 질문이 열려 있는가, 답한 사람(`by`)이
답할 수 있는가(기본 규칙이나 앱의 `may_answer`), 기억이 내놓아졌는가. 열려 있지 않은 질문의 `resume` 항목은
건너뛴다. `ANSWER_NOT_ALLOWED`와 `REMEMBER_NOT_OFFERED`는 요청 전체를 받지 않는다. 그 요청의 메시지도 저장하지
않는다. 절반만 저장된 요청은 생기지 않는다. `answer()`는 열려 있지 않은 질문에 계속 `QUESTION_NOT_PENDING`을
돌려준다. 기억하게 내놓은 승인에는
`resume`에 `{"approved": true, "remember": "thread"}`처럼 기억할 범위가 실려 온다. 클라이언트 도구의 결과는 기본으로
막지 않는다: 앱이 들여보낸 사람이면 누구나 보낼 수 있다. 앱이 `may_answer`를 주었으면 `receive`가 사람(`by`)과 함께
가져온 결과도 답처럼 본다. `may_answer`는 클라이언트 도구의 질문과 `Answer::reply(question_id, 결과의 글)`을 받고, 안
된다고 하면 요청이 `ANSWER_NOT_ALLOWED`로 실패하고 아무것도 저장하지 않는다. 사람이 없는 `submit_tool_results`(앱 자신의
부름)는 보지 않는다. 더는 기다리지 않는 호출의 결과는 보지 않고 버린다.

`Received`의 필드는 두 언어에서 이름이 같다.

| 필드 | 담는 것 |
| --- | --- |
| `messages` | 저장한 새 사람 메시지 가운데 질문의 답이 아닌 것. 글쓴이와 그 이름은 `by`에서 온다. 누가 답할지는 앱이 정한다 |
| `answers` | 기다리지 않는 질문의 답으로 읽은 메시지. 물은 agent에게 프레임워크가 이미 전했다 |
| `client_tools` | 화면이 내놓은 도구. 빈 목록이어도 그 요청의 것이다: 넘기면 그 run은 클라이언트 도구가 없다 |
| `continued` | 이 요청이 질문에 답했거나 클라이언트 도구의 결과를 실어 와서 줄에 세운 run의 handle. 둘이 한 요청에 함께 올 수 있다. 물은 run의 단계를 이어 가는 run은 좁히기만 한다: 물은 run의 클라이언트 도구 가운데 이 요청의 `tools`가 아직 이름을 대는 것만 물은 run의 정의 그대로 남기고(`tools: []`이면 하나도 없다), 물은 run이 내놓지 않은 도구는 받지 않는다. 물은 run이 `[a, b]`를 내놓았고 요청이 `[b, c]`를 대면 `b`다. 목록을 받지 않은 이어 가는 run(`answer()`, `append`, `submit_tool_results`, 만료)은 물은 run의 것을 모두 둔다. 이미 도는 run은 바뀌지 않는다 |
| `skipped_answers` | 더는 열려 있지 않은 질문을 가리켜서 건너뛴 `resume`의 항목 |

run 요청은 클라이언트가 가진 위치(`after`)를 함께 받는다. 응답 스트림은 그 다음부터 시작하고, 위치가
없으면 `join`으로 시작한다. agent 하나가 답하는 서버의 run 요청 처리는 부름 하나다.

**Rust**

```rust
let events = app.runtime.respond(&thread, "assistant", &request, &me.author(), q.after).await?;
Ok(agui::sse(events))
```

- **agent는 언제나 이름으로 준다.** run이 시작할 때 그 키의 고정 agent를, 없으면 resolver를 찾는다. 맞는 agent가 없는
  것은 이 부름의 오류가 아니다: 그 run이 `AGENT_NOT_FOUND`로 실패하고 스트림에 그 `RUN_ERROR`가 실린다. 키의 모양이
  틀렸으면 아무것도 저장하기 전에 `INVALID_ID`다.
- **run은 요청이 사람의 새 메시지를 가져왔을 때만 시작한다.** 답과 클라이언트 도구의 결과는 `receive`가 줄 세운 run이
  이어 가고, 두 번 보낸 요청에는 한 번 답한다. 그런 요청도 스트림은 받는다.
- **run은 화면이 그 요청에 내놓은 도구를 받는다.** 빈 목록도 그렇다.
- **스트림은 thread가 한가해지면 끝난다.**
- 요청을 저장하는 것과 run을 시작하는 것은 쓰기 둘이다. 그 사이에 프로세스가 끝나거나 저장소가 실패하면 메시지는
  저장되고 그것에 답하는 run은 없다. `respond`는 그 오류를 돌려준다(프로세스가 끝났으면 아무것도 돌려주지 못한다). 같은
  요청을 다시 보내도 새 메시지가 없으므로 run을 시작하지 않는다. 사람이 다시 쓰면 그 thread의 다음 run이 그 메시지를
  읽는다. 답하지 않은 메시지를 남기면 안 되는 앱은 `receive`와 `run`을 직접 부르고, 실패하면 `run`을 다시
  부른다. `respond`는 스스로 다시 하지 않는다.

`respond`는 agent 하나가 요청 하나에 답하게 한다. 메시지 하나에 agent 여럿이 답하거나, 앱이 메시지를 보고 agent를
고르거나, run 사이에 차례(`starts_after`)가 있어야 하면 서버가 `receive`, `run`, `subscribe`를 직접 부른다(아래). 화면의
도구 가운데 일부만 넘기거나, run에 스킬이나 run id를 고르거나, 스트림이 필요 없을 때(`POST /messages`)도 그렇다.
`Received`(건너뛴 답, 이어 가는 run의 handle)를 쓰는 handler도 두 단계를 쓴다.

agent가 여럿이면 이렇게 된다.

**Rust**

```rust
let received = app.runtime.receive(&thread, &request, &me.author()).await?;
for agent in app.db.responders(&thread, &received.messages).await? {
    app.runtime
        .run(RunRequest::new(&thread, agent)
            .client_tools(received.client_tools.clone())
            .requested_by(me.author()))
        .await?;
}
let at = match q.after {
    Some(seq) => Subscribe::after(seq),
    None => Subscribe::join(),
};
Ok(agui::sse(app.runtime.subscribe(&thread, at.until_idle()).await?))
```

**Python**

```python
received = await runtime.receive(thread, request, by=me.author)
for agent in await db.responders(thread, received.messages):
    await runtime.run(thread, agent, client_tools=received.client_tools, requested_by=me.author)
return sse(runtime.sse(thread, after=after, until_idle=True))   # after가 없으면 join으로 시작한다
```

run이 도는 중에 화면이 보내는 메시지와 답은 SSE를 돌려주지 않는 `POST /threads/{id}/messages`로 받는다.
`receive`와 `run`을 부르는 것은 같다. agent 하나인 서버도 이것은 `receive`와 `run`으로 쓴다(`received.messages`가
비어 있지 않을 때만 run). `respond`는 언제나 스트림을 돌려주기 때문이다.
[도는 run에 온 입력과 기다리지 않는 질문](mid-run-input.md#일하는-중에-화면이-보내는-방법)에 있다.

`append`, `answer`, `submit_tool_results`, `last_event_seq`는 AG-UI 요청을 받지 않는 앱을 위해 그대로
둔다. `answer`, `append`, `submit_tool_results`는 배열이나 `Vec` 같은 것을 받고(`impl IntoIterator`), `watch`는
thread id로 바뀌는 것들을 받는다.

브라우저의 `EventSource`는 끊기면 `Last-Event-ID` 헤더로 다시 붙는다. 응답 자체는 그 헤더를 읽지 않는다.
따르고 싶은 handler는 `agui::last_event_id(&headers)`로 그 값을 위치로 바꾼다:
`agui::last_event_id(&headers).map_or_else(Subscribe::join, Subscribe::after)`. SSE 응답은 15초 동안 보낼 것이
없으면 keep-alive 주석을 보낸다.

### 끝내기

`shutdown()`은 HTTP 서버가 멈추기 전에 부른다. 먼저 이 프로세스의 구독을 끝내므로 열려 있던 SSE 응답이
끝난다. 그다음 실행부를 끝내고(돌리던 run을 내려놓는다), 이벤트 기록 따라 읽기를 멈춘다. 두 번 불러도 된다. 끝나기
전에 다시 부르면 첫 부름이 끝날 때까지 기다렸다가 돌아온다.
돌려주는 것은 없다.

**Rust**

```rust
axum::serve(listener, router)
    .with_graceful_shutdown(async move {
        shutdown_signal().await;
        runtime.shutdown().await;
    })
    .await?;
```

`shutdown_signal()`은 `stonetread::shutdown_signal()`이고 prelude에 있다. 프로세스에 멈추라는 요청이 오면 끝나는
future다: Unix에서는 SIGTERM이나 SIGINT(Ctrl-C), 그 밖에서는 Ctrl-C다. 처음 기다릴 때부터 듣는다. 앱이 따로 쓰지
않는다.

**끝내는 동안과 끝낸 뒤.**

| 때 | 되는 것 |
| --- | --- |
| `shutdown()`이 도는 동안 | 요청(`run`, `receive`, `append`)은 저장하지만 시작하지 않는다. `respond`는 요청을 저장하고 그 run을 줄 세운 뒤 `SHUT_DOWN`을 돌려준다. 다른 프로세스나, 다시 뜬 이 프로세스가 이어 간다. 답과 중지는 그대로 된다. 열려 있던 구독은 `stonetread.closing`으로 끝나고, 새 구독과 watch는 끝내기가 시작된 때부터 `SHUT_DOWN`이다. 끝내기가 끝날 때 아직 기다리던 `wait()`는 `SHUT_DOWN`을 돌려준다 |
| `shutdown()`이 돌아온 뒤 | 실행부가 있어야 하는 부름은 모두 `SHUT_DOWN`이다: `run`, `receive`, `respond`, `append`, `answer`, `submit_tool_results`, `cancel`, `cancel_thread`, `grant`, `revoke_grant`, `archive_thread`, `delete_thread`, `subscribe`, `watch`. 저장소를 읽는 것은 그대로 된다: `snapshot`, `stored_messages`, `last_event_seq`, `run_summaries`, `grants`, `run_handle`, `RunHandle::current_status`. `wait()`는 run이 끝나지 않은 동안 `SHUT_DOWN`을 주고, run이 다른 곳에서 끝났으면 그 결과를 준다. 버린 `Runtime`의 handle도 같다 |

**`Runtime`을 버리면.** `shutdown()` 없이 마지막 복제본을 버리면 그 실행부가 멈춘다. 새 run은 시작하지 않고, 도는
run은 멈춰서 바로 다른 프로세스에 넘긴다. 기다리지 않고 할 수 있는 데까지만 하며, 도는 run이 있었으면 경고를 남긴다.
`shutdown()`이 여전히 깨끗하게 끝내는 길이다: 다음 단계가 저장되기를 기다린다. 마지막이 아닌 복제본을 버리는 것은
아무것도 바꾸지 않는다.

**Python**

Python 바인딩은 2026-11-16부터 멈춰 있다. 아래의 일부는 아직 코드에 없다([지금 어디까지 왔나](../status.md#구현)). uvicorn은 열린 연결이 닫힌 뒤에야 lifespan을 나간다. 그래서 `async with Runtime(...)`을 나가는
것으로는 SSE 응답을 끝내기에 늦다. Python의 `Runtime`은 `handle_signals=True`를 받는다. SIGTERM이나
SIGINT를 받으면 서버가 자기 처리기를 두었든 아니든 깨끗이 끝낸다: 바로 끝내기를 시작하고(구독을 끝내고, 그다음 남은
일을 마친다), 그 뒤에 원래의 처리기가 돌게 한다. 그냥 `asyncio.run`으로 도는 프로그램이면 `shutdown()`을 마친 뒤
신호가 그랬을 대로 프로세스를 끝낸다.

```python
@asynccontextmanager
async def lifespan(app: FastAPI):
    async with Runtime(..., handle_signals=True) as runtime:   # 신호를 받으면 바로 구독을 끝낸다
        app.state.runtime = runtime
        yield
```

## agent

**Rust**

```rust
let agent = Agent::builder("assistant")        // AgentKey. 앱이 정한다
    .name("조수")                               // 표시 이름
    .model("qwen3.7-plus")
    .instructions("너는 ...")                   // 여러 번 부르면 층이 쌓인다
    .instruction(Instruction::new("project", "이 프로젝트는 ..."))   // 출처를 붙인 층
    .tool(search)
    .tools([send_mail, transfer])
    .context_source(RecentRuns::in_threads(threads).limit(20))   // 여러 번 부를 수 있다
    .context_policy(ContextPolicy::new() /* .compaction(..).run_summary(..).tool_result_limit(..) */)
    .output_speed(OutputSpeed::chars_per_sec(40))
    .max_steps(20)
    .read_messages_while_running(true)         // 기본값. 일하는 중에 같은 사람이 보낸 메시지를 다음 단계에서 읽는다
    .build()?;
```

- **기본값.** `max_steps`는 20이다. `.context_policy(..)`를 주지 않으면 `Runtime`의 기본값을 쓰고, 그것도 주지
  않으면 `ContextPolicy::default()`다: `Compaction::auto()`(0.8에서, 최근 20개를 두고, agent의 모델로 압축 요약)와
  `SummaryPolicy::cut()`(요청 400자, 응답 800자). `.params(ModelParams::new().temperature(0.2))`로 그 agent의 모델 설정을 준다(`.top_p`,
  `.max_tokens`, `.thinking(bool)`도 있다). 모델마다의 기본은 `ModelSpec`에 있다([모델](#모델)).
- **`build()`가 받지 않는 것.** 키가 맞지 않으면 `INVALID_ID`다. 모델이 비었거나, `max_steps`가 0이거나, 도구나
  스킬이나 toolset 둘이 같은 이름이거나, 서버 도구가 예약된 이름(`read_skill`, `read_skill_file`)이거나, 서버 도구의
  이름이 모델이 받는 도구 이름이 아니거나(1~64자의 `A-Z`, `a-z`, `0-9`, `_`, `-`이고 첫 글자는 영문자나 `_`다), 서버 도구의 입력 schema가 object schema
  (`"type": "object"`)가 아니거나, toolset의 이름이 규칙에 맞지 않거나(글자, 숫자, `_`, `-`로 쓰고 첫 글자는 영문자나 `_`이며, `__`를 담지 않고, `_`로 끝나지 않고, 61자까지다), `.loader(..)`로 만든 스킬을
  미리 싣거나, 스킬이나 압축 정책이 규칙에 맞지 않으면 `INVALID_ARGUMENT`다.
- **`.tool(..)`과 `.tools([..])`** 는 `Tool`도, `#[tool]`이 만든 것도 받는다. `.toolset(..)`은 toolset을 값으로나
  `Arc<dyn Toolset>`으로 받는다(agent는 toolset을 값이나 `Arc`로 쥔다). `.context_source(..)`는
  `Arc<dyn ContextSource>`와 `Box<dyn ContextSource>`도 받는다.
- **속도**(`.output_speed(..)`, `RunRequest::output_speed(..)`, `ModelSpec::output_speed(..)`)는 유한하고 0보다 커야
  한다. 아니면 `INVALID_ARGUMENT`다.
- **agent가 쓴 메시지의 글쓴이**는 agent의 키를 id로, 표시 이름을 이름으로 한 `Author`다.

**Python**

```python
agent = Agent(
    "assistant",
    name="조수",
    model="qwen3.7-plus",
    instructions=["너는 ...", Instruction("project", "이 프로젝트는 ...")],
    tools=[search, send_mail, transfer],
    context_sources=[RecentRuns(threads=threads, limit=20)],
    context_policy=ContextPolicy(),
    output_speed=OutputSpeed.chars_per_sec(40),
    max_steps=20,
    read_messages_while_running=True,          # 기본값
)
```

`read_messages_while_running`을 끄면 그 agent의 run은 시작할 때의 thread까지만 읽고, 일하는 중에 온 새 메시지는
다음 run이 읽는다. 기다리지 않는 질문의 답은 어느 쪽이든 다음 단계에서 읽는다.

agent를 가리키는 것은 키(`AgentKey`)다. `name`은 표시 이름이고, runtime이 그 agent가 쓴 메시지에
붙인다.

agent를 run마다 조립하려면 `AgentResolver`를 준다. run이 시작할 때, 그리고 다른 pod가 run을
인계받을 때 불린다. 인계받을 때는 도구의 코드를 얻으려고만 부른다. 지침, 모델, 정책은 run에 남은
agent 스냅숏의 것을 쓴다.

**Rust**

```rust
pub trait AgentResolver: Send + Sync + 'static {
    fn resolve<'a>(&'a self, start: &'a RunStart) -> BoxFuture<'a, Result<Agent, ResolveError>>;
}
// RunStart: thread_id(&ThreadId), run_id(&RunId), agent(&AgentKey), requested_by(Option<&Author>), attempt(u32)
```

**Python**

```python
class Instances:                               # 또는 async def resolve(start) 함수 하나
    async def resolve(self, start: RunStart) -> Agent: ...
# RunStart: start.thread_id, start.run_id, start.agent, start.requested_by, start.attempt
```

## 도구

**Rust**

```rust
/// 문서 주석이 설명이 된다.
#[tool]                                        // #[tool(approval)], #[tool(gate = f)], #[tool(idempotent)]
                                               // 함께 쓸 수 있다: #[tool(approval, idempotent)]
                                               // approval과 gate를 함께 쓰면 더 엄한 쪽이다(거절, 입력, 승인, 연다 순)
async fn search(cx: &ToolContext, query: String, limit: Option<u32>) -> ToolResult<String> { /* ... */ }
```

**Python**

```python
@tool                                          # @tool(approval=True), @tool(gate=f), @tool(idempotent=True)
                                               # 함께 쓸 수 있다: @tool(approval=True, idempotent=True)
async def search(ctx: ToolContext, query: str, limit: int = 5) -> str:
    """docstring이 설명이 된다."""
```

**Rust**

| | Rust |
| --- | --- |
| 실행 전 판단 | `Gate::Open`, `Gate::approval(msg)`, `Gate::input(msg, schema)`, `Gate::deny(reason)`. 승인과 입력은 기다리는 질문이다 |
| 기억하게 내놓기 | `Gate::approval(msg).remember(key)`. 누가 시킨 일에든 맞게 하려면 `.any_requester()`를, 기억한 승인의 수명을 정하려면 `.remember_expires_in(d)`를 더한다. 이것들은 어느 차례로 불러도 같은 gate가 된다. 승인이 아닌 gate에 붙인 `.remember(..)`는 아무것도 하지 않는다 |
| 만료 | `Gate::approval(..).expires_in(d)`, `Gate::input(..).expires_in(d)`, `Question::new(..).expires_in(d)`. 주지 않으면 `Runtime`의 `question_timeout` |
| 기다리지 않고 묻는다 | `cx.post_question(Question::new("...").choices([...])).await?`. 질문을 남기고 바로 돌아온다. 돌려받는 것의 `id`가 질문의 id다 |
| 도구가 읽는 것 | `cx.thread_id()`, `cx.run_id()`, `cx.agent()`, `cx.requested_by()`, `cx.approved_by()`, `cx.tool_call_id()`, `cx.data::<T>()`(등록하지 않은 타입이면 그 타입을 말하며 panic한다. `cx.try_data::<T>()`는 `None`), `cx.input()`(도구의 gate가 `Gate::input`으로 물었을 때 사람의 답. 그 밖에는 `None`) |
| 진행을 알린다 | `cx.emit(ToolEvent::State(..))`, `ToolEvent::Activity { .. }`, `ToolEvent::ActivityPatch { .. }`, `ToolEvent::Custom { .. }`. 공유 상태, activity 메시지와 그 patch, custom 이벤트다. run의 이벤트(시작, 끝 같은 것)는 보낼 수 없다. custom 이벤트의 이름은 `stonetread.`로 시작할 수 없다: 그것은 StoneTread의 것이라, 그런 이벤트는 화면에 보내지도 저장하지도 않고 호출마다 WARN 한 줄(thread, run, 호출, 이름)을 남긴다([출력부](output.md#표준-클라이언트가-스트림에-요구하는-것)) |
| 멈춤을 본다 | `cx.is_cancelled()`, `cx.cancelled().await`(run을 멈추는 중이면 끝난다). 멈춘 도구는 `Err(ToolError::stopped("..."))`로 알린다. 알리지 않고 끝나지 않은 도구의 호출은 `unknown`이 된다 |
| 실패 | `Err(ToolError::new("..."))`. 일이 일어났는지 알 수 없으면(보낸 뒤에 시간 한도가 지났다 같은) `Err(ToolError::unknown("..."))`: 그 호출은 결과를 모르는 호출의 규칙을 따른다. 준 까닭은 모델이 읽는 글과 `retry` 질문의 글 끝에 " The tool said: {reason}"으로 붙고, 호출의 `error`에 저장된다. `idempotent`인 도구는 다시 실행하고, 승인된 것은 다시 실행할지 묻고, 그 밖에는 모델이 "결과를 모른다"를 읽는다. panic하는 도구도 그 호출이 실패한다: 모델은 "Error: the tool failed unexpectedly, and it is not known whether it had any effect."를 읽고 run은 계속된다. 호출은 `failed`로 남고 다시 실행할지 묻지 않으며, 프로세스는 run, 도구, 호출을 대는 `WARN` 줄 하나를 남긴다. run의 본문이 panic하는 것은 따로 된 경우다(`max_attempts`) |
| 들어 있는 도구 | `stonetread::tools::ask_user()`. 모델이 부를 때 `wait`를 고른다. `.always_wait()`, `.never_wait()`로 고정한다. `wait` 없이 부르면 기다린다. 입력 schema는 `question`(문자열), `choices`(문자열의 배열, 없어도 된다), `wait`(참거짓, 없어도 된다. 고정했으면 schema에 없다)다 |

**Python**

| | Python |
| --- | --- |
| 실행 전 판단 | `Gate.open()`, `Gate.approval(msg)`, `Gate.input(msg, schema)`, `Gate.deny(reason)`. 승인과 입력은 기다리는 질문이다 |
| 기억하게 내놓기 | `Gate.approval(msg, remember=key)`. 누가 시킨 일에든 맞게 하려면 `any_requester=True`를, 기억한 승인의 수명을 정하려면 `remember_expires_in=`을 더한다 |
| 만료 | `Gate.approval(.., expires_in=…)`, `Gate.input(.., expires_in=…)`, `post_question(.., expires_in=…)`. 주지 않으면 `Runtime`의 `question_timeout` |
| 기다리지 않고 묻는다 | `await ctx.post_question("...", choices=[...])`. 질문을 남기고 바로 돌아온다. 돌려받는 것의 `id`가 질문의 id다 |
| 도구가 읽는 것 | `ctx.thread_id`, `ctx.run_id`, `ctx.agent`, `ctx.requested_by`, `ctx.approved_by`, `ctx.tool_call_id`, `ctx.data`, `ctx.input`(도구의 gate가 입력을 물었을 때 사람의 답) |
| 진행을 알린다 | `ctx.emit(ToolEvent..)` |
| 멈춤을 본다 | `ctx.is_cancelled`, `await ctx.cancelled()`. 멈춘 도구는 `ToolStopped`를 던진다 |
| 실패 | 예외를 던진다 |
| 들어 있는 도구 | `stonetread.tools.ask_user()`. 모델이 부를 때 `wait`를 고른다. `ask_user(wait=True)`나 `ask_user(wait=False)`로 고정한다. `wait` 없이 부르면 기다린다 |

매크로 없이도 만들 수 있다: `Tool::builder(name).description(text).input_schema(schema).function(f)`. 설명을 주지
않으면 빈 글이고, schema를 주지 않으면 인자가 없는 도구(`{"type": "object", "properties": {}}`)다. `.function(f)`가
빌더를 끝내고, `.gate(..)`, `.approval()`, `.idempotent()`는 그것이 돌려준 `Tool`에 붙인다. 이름은 모델이 받는 도구 이름이어야
하고(1~64자의 `A-Z`, `a-z`, `0-9`, `_`, `-`이고 첫 글자는 영문자나 `_`다), schema는 object schema(`"type": "object"`)여야 한다. 아니면 `Agent::build()`가
`INVALID_ARGUMENT`다. `#[tool(approval)]`의 질문 글은 도구의
설명의 첫 문단에서 끝의 마침표를 뺀 것, ": ", 인자의 값들을 ", "로 이은 것이고, 200자에서 자른다. 값은 인자의 차례다.
설명 없이 만든 도구에 `.approval()`을 주면 "Run {name}?"으로 묻는다(toolset 도구의 기본 gate와 같은 글이다).

**Python의 hook이 도는 곳.** Python 바인딩은 2026-11-16부터 멈춰 있다. 아래의 일부는 아직 코드에 없다([지금 어디까지 왔나](../status.md#구현)). `async def` hook은 앱의 event loop에서 돌고, 그냥 `def` hook은 바인딩이 따로 두는 크기가
정해진 daemon thread의 pool에서 돈다(event loop의 기본 executor가 아니다). 도구, resolver, `ContextSource`, observer,
`may_answer`, 앱의 gate, 스킬을 가져오는 함수, 인증 정보 함수가 모두 그렇다. 도구의 gate와 toolset의 gate는 바로
불리므로 인자만 보는 순수한 함수여야 하고, 도구의 gate는 기본값이 채워진 인자를 받는다(함수가 받을 그대로).

- **돌아오지 않는 `def` 도구.** `def` 도구는 끊을 수 없고 `ctx.is_cancelled`로 멈춤을 본다. 돌아오지 않는 도구는 앱의
  다른 `run_in_executor` 일을 굶기지도 프로세스가 끝나는 것을 막지도 않고, pool이 차면 `WARN`이 남는다. 중지는 그래도
  run을 끝내고(그 호출은 `unknown`이다), 그 thread는 함수가 돌아올 때까지 잃는다. 막히는 도구에는 시간 한도를 둔다.
- **`async def` 도구의 중지.** `await ctx.cancelled()`와 `ctx.post_question`은 `async def` 도구의 것이다. 중지는
  `async def` 도구에 `CancelledError`를 바로 넣지 않는다: `ctx.cancelled()`를 보는 도구는 자기 결과로 깨끗이 끝나고,
  보지 않는 도구는 유예 뒤에 끊기고 `unknown`으로 적힌다. 아무 `await`에서나 끊긴 coroutine은 일을 했을 수 있기
  때문이다. 실행부가 일으키지 않은 `CancelledError`도 확실한 실패가 아니라 `unknown`이다.
- **hook이 도는 문맥.** hook은 `start()`를 부른 문맥에서 돈다. 요청의 문맥이 아니다. 그래서 요청마다의 context
  변수는 도구에 닿지 않고, `start()`는 앱이 시작할 때 부른다. 도구가 필요한 것은 `ToolContext`와 `Runtime`의 `data`로
  준다.
- **밖으로 나가는 글.** 도구가 던진 것(`TypeName: message`)은 모델이 읽고 저장된다. 모델은 그것을 보고 고치기
  때문이다. 그러니 비밀을 담아 던지지 않는다. run을 준비하거나 run을 위해 정하는 hook(resolver, `ContextSource`, 스킬을
  가져오는 함수, 인증 정보 함수, gate, `may_answer`, observer)에서는 프레임워크의 예외 클래스만 그 글을 wire와 모델에
  싣는다. 그 밖의 예외는 그 클래스의 이름을 단 정해진 글이 되고, 그 글과 traceback은 로그로 간다. hook 안에서 던진
  `SystemExit`와 `KeyboardInterrupt`도 그 hook의 실패이고(traceback과 함께 `ERROR`), 프로세스의 것이 아니다.
- **도구 결과의 바꿈.** Python 개발자가 바라는 대로 바꾼다: `datetime`과 `date`는 ISO 글, `Decimal`과 `UUID`는 글,
  `set`, `frozenset`, `tuple`은 list, dataclass는 그 dict, pydantic 모델은 `model_dump(mode="json")`, `Enum`은 그 값이다.
  그래도 바꿀 수 없는 값은 실행된 호출을 실패로 만들지 않는다: 모델은 도구가 돌았지만 결과를 읽을 수 없었다는 것을
  그 타입의 이름과 함께 읽는다.

**`#[tool]`이 만드는 것.**

- 함수를 `fn 이름() -> Tool`로 바꾸고(함수의 공개 범위 그대로), 그 옆에 인자의 struct `{이름의 PascalCase}Args`를
  쓴다(`TransferArgs`, `SendMailArgs`. 필드는 모두 `pub`이고 `Debug`, `Clone`, `Deserialize`다). 그래서 `.tool(search)`와
  `.tools([a, b])`가 받는다. 다른 모듈이나 시험에서 도구를 쓰려면 함수를 `pub`으로 둔다(`pub async fn`). 시험은 도구를
  `search().call(cx, json!({..}))`로 부른다. `.call(..)`은 `ToolResult<ToolOutput>`을 돌려주고, 결과의 글은
  `.content`로 읽는다(`ToolOutput`은 `stonetread`가 내보낸다). `ToolError`는 `std::error::Error`가 아니어서
  `anyhow::Result` 안에서 `?`로 받지 못하므로, 시험은 `.expect(..)`로 받는다.
- 원래 함수의 본문은 그 안으로 들어가고, 앱이 쓴 attribute(`#[deprecated]`, `#[allow(..)]`, `#[cfg(..)]`)는 앱이 보는
  함수(`fn 이름() -> Tool`)에 남는다. 그래서 deprecated인 도구는 쓰는 곳에서 경고가 난다.
- 도구의 이름은 함수의 이름이고(모델이 받는 도구 이름이어야 한다: 1~64자의 `A-Z`, `a-z`, `0-9`, `_`, `-`이고 첫 글자는 영문자나 `_`다), 설명은 문서 주석 전체다(줄을 `\n`으로 잇는다). **문서 주석이 없으면 컴파일
  오류다.** 모델이 읽는 설명이기 때문이다. 문자 그대로가 아닌 문서 주석(`#[doc = include_str!("search.md")]`,
  `#[doc = concat!(..)]`)도 받는다. 그 줄은 다른 줄과 함께 `\n`으로 이어지고, 도구를 만들 때 전체의 앞뒤 공백을
  뗀다. 설명을 따로 주는 선택(`description = ..`)은 없다.
- 첫 인자가 `&ToolContext`이면 문맥을 받는다. 없어도 된다.
- 그 밖의 인자는 입력 schema의 속성 하나씩이 되고, 타입은 이 가운데 하나다. `Option`이 아닌 인자는 인자의 차례대로
  `required`에 든다.

| Rust 타입 | 속성의 schema |
| --- | --- |
| `String` | `{"type": "string"}` |
| `bool` | `{"type": "boolean"}` |
| `i8`, `i16`, `i32`, `i64`, `isize` | `{"type": "integer", "minimum": .., "maximum": ..}`. 그 타입의 범위다(`i8`이면 -128과 127) |
| `u8`, `u16`, `u32`, `u64`, `usize` | `{"type": "integer", "minimum": 0, "maximum": ..}`. 그 타입의 범위다(`u8`이면 255) |
| `f32`, `f64` | `{"type": "number"}` |
| `Vec<T>`(T는 이 표의 타입. `Vec`도 된다) | `{"type": "array", "items": T의 schema}` |
| `Option<T>`(T는 `Option`이 아닌 이 표의 타입) | T의 schema. `required`에서 빠진다 |
| `serde_json::Value` | `{}`. 모양은 문서 주석으로만 알린다 |

- **인자를 확인한다.** 모르는 인자는 받지 않는다. 모델은 어느 인자를 모르는지와 도구가 받는 인자를 읽고 다시 부를
  수 있다. 범위를 넘는 정수도 그 까닭을 말하며 받지 않고, 그 타입에 담기지 않는 실수도 그렇다. 인자가 없는 도구는
  `null`이나 `{}`를 인자로 받는다.
- **타입은 경로의 마지막 이름으로 읽는다.** 그래서 앱의 타입을 `Value`, `String`, `Vec`, `Option`이라고 부르면 그
  타입으로 읽힌다. 그런 이름을 쓰지 않는다.
- **그 밖의 타입은 컴파일 오류다.** 그 타입을 말하고 `Tool::builder`를 가리킨다. `&str`과 다른 참조, `char`,
  `i128`, tuple, 배열, map, `Box<T>`, 날짜와 시각, 앱의 struct와 enum, 타입 별칭(`type Email = String;`)이 그렇다.
  - **struct**(모델이 채우는 객체): 필드가 이 표의 타입이면 필드를 인자로 하나씩 쓴다. 안에 객체가 있거나 객체의
    목록이면 `Tool::builder`로 schema를 손으로 쓰고 본문에서 deserialize한다.
  - **enum**(값 가운데 고르기): `String` 인자로 받고, 값들을 문서 주석에 적고 본문에서 확인한다. 모르는 값이면
    `ToolError::new("priority is one of low, normal, high")`를 돌려주면 모델이 읽고 고친다. schema에 목록이 있어야
    하면(`{"type": "string", "enum": [..]}`) `Tool::builder`를 쓴다.
  - `serde_json::Value` 인자를 본문에서 deserialize하는 것은 권하지 않는다. 모델은 문서 주석 밖의 모양을 모른다.
- **Python의 `@tool`은 이 표의 타입에 더해** `str`, `int`, `bool`의 `Literal[...]`(`enum` schema), `dict`
  (`{"type": "object"}`), pydantic v2 모델(그 모델의 schema. 부르기 전에 인자를 확인한다)을 받는다.
  `Annotated[T, "글"]`은 그 인자의 설명이 되어 schema에 실린다(말없이 버리지 않는다. Python 바인딩이 2026-11-16부터
  멈춰 있어 이것은 아직 코드에 없을 수 있다). Rust에는 아직 그것에
  맞는 것이 없다.
- **`#[tool(gate = f)]`의 함수는 인자의 struct를 받는다**(`fn transfer_gate(args: &TransferArgs, cx: &ToolContext) ->
  Gate`). 인자가 그 struct로 읽히지 않으면 gate는 연다. 그 호출은 본문에 닿기 전에 인자의 오류로 실패하므로 도구의
  코드는 읽지 못하는 인자로 돌지 않는다. 앱의 gate는 그래도 지난다. 거절하면 모델이 오타를 두고 "허용되지 않으니
  다른 길로 하지 말라"를 듣게 된다.
- **컴파일 오류가 되는 것:** `async`가 아닌 함수, 메서드(`self`), 제네릭 인자, 이름이 아닌 패턴, `impl Trait`나 첫
  `&ToolContext` 밖의 참조 타입, 모르는 선택이나 겹친 선택, 경로 없는 `gate`. 돌려주는 타입이 틀리면 그 타입에 오류
  하나가 나고, 도구가 돌려줄 수 있는 것을 말한다: `ToolResult<T>`이고 `T`는 `String`, `&'static str`,
  `serde_json::Value`, `ToolOutput` 가운데 하나다.

**gate.** `Gate::deny(reason)`이면 호출은 실행되지 않고 사람에게 묻지도 않는다. 이유가 그 호출의 결과로 모델에게
가고 run은 계속된다. 도구의 gate는 인자만 보는 동기 함수다. 도구의 gate 다음에 앱의 gate(`Runtime`의
`.gate(f)`)가 불리고, 더 엄한 쪽이 이긴다. 승인된 호출은 실행 직전에 gate 둘을 저장된 인자로 다시 부르고, 그때
통과하는 것은 거절뿐이다. `cx.approved_by()`는 승인으로 실행되면 답한 사람, 기억한 승인으로 실행되면 그 승인을 준
사람이고(결과를 모르는 호출을 다른 run이 스스로 다시 실행할 때도 그렇다), gate가 열었으면 없다. 자세한 것은 [권한](#권한)에 있다.

**기다리는 질문과 기다리지 않는 질문.** 기다리는 질문(`wait=true`, `Gate::input`, 승인, `retry`)이면 run은
interrupt로 끝나고, 그 agent의 줄 선 run은 답이 올 때까지 시작하지 않는다. 기다리지 않는 질문
(`wait=false`, `cx.post_question`)이면 도구 호출은 "물었다"로 바로 성공하고 run은 계속한다. 답은 그 agent의 run
가운데 시킨 사람이 물은 run과 같은 run이 읽는다: 물은 run이 아직 돌고 있으면 그 run의 다음 단계, 아니면 그
시킨 사람의 도는 run, 아니면 그 시킨 사람의 줄 선 run, 아니면 물은 run을 이어 가는 새 run이다. 다른 사람이
시킨 run은 읽지 않는다. `ask_user(wait=false)`는 질문, "물었다"라는 결과, 카드를 한 트랜잭션에 쓴다.
`cx.post_question`은 질문과 카드를 한 트랜잭션에 쓰고, 도구의 결과는 도구가 돌아올 때 쓴다. 그 사이에
프로세스가 죽으면 질문은 열린 채 남고 호출은 보통의 규칙대로 `unknown`이 된다. 도구가 n번째로 묻는 질문의 키는
`<tool call 키>:q<n>`이라서, 다시 실행된 도구가 같은 순서로 물으면 같은 질문을 두 번 만들지 않는다. 키는
`QuestionId::for_call(&call)`(승인, gate가 물은 입력, 클라이언트 도구), `QuestionId::retry_of(&call)`(`:retry`),
`QuestionId::posted(&call, n)`(`:q<n>`)으로 만든다. 기다리지 않는 `ask_user`는 `posted(&call, 1)`이고, 그 카드의 id는
`card-`와 질문의 id다. 질문은
답이 왔을 때, 만료됐을 때(`expires_in`), 그 run이나 thread를 중지했을 때 닫힌다. 모델이 고르는 인자 `wait`와
저장소의 컬럼 `blocking`은 짝이다. 기다리지 않는 승인은 없다. 자세한 것은
[도는 run에 온 입력과 기다리지 않는 질문](mid-run-input.md)에 있다.

## 스킬

일하는 방법을 적은 Markdown(Agent Skills 규격의 `SKILL.md`)을 agent에 붙인다. 모델은 목록만 지침에서 보고,
본문과 딸린 파일은 필요할 때 도구로 읽는다. 설계와 그 이유는 [스킬과 toolset](skills-and-toolsets.md#스킬)에
있다.

**Rust**

```rust
let agent = Agent::builder("assistant")
    .model("qwen3.7-plus")
    .skill(Skill::from_dir("skills/meeting-notes")?)        // SKILL.md와 딸린 파일을 읽고 확인한다
    .skill(Skill::builder("tone").description("답하는 말투").body("존댓말로 짧게 답한다.").build().preload())   // 지침에 미리 싣는다
    .skill(Skill::builder("release").description("릴리스를 내는 방법").loader(move || {   // 본문은 읽을 때 가져온다
        let db = db.clone();
        async move { db.skill_body("release").await }
    }).build())
    .build()?;

// 사람이 스킬을 골랐을 때. 그 run의 지침에 본문이 든다.
runtime.run(RunRequest::new(&thread, "assistant").skill("meeting-notes")).await?;
```

**Python**

```python
agent = Agent(
    "assistant",
    model="qwen3.7-plus",
    skills=[
        Skill.from_dir("skills/meeting-notes"),                         # SKILL.md와 딸린 파일을 읽고 확인한다
        Skill("tone", "답하는 말투", "존댓말로 짧게 답한다.", preload=True),   # 지침에 미리 싣는다
        Skill("release", "릴리스를 내는 방법", load=lambda: db.skill_body("release")),   # 본문은 읽을 때 가져온다
    ],
)

# 사람이 스킬을 골랐을 때. 그 run의 지침에 본문이 든다.
await runtime.run(thread, "assistant", skills=["meeting-notes"])
```

- **`Skill::from_dir(path)`**(Python `Skill.from_dir`)는 `SKILL.md`와 딸린 글 파일을 읽고 확인한다. 맞지
  않으면 그 스킬 전체를 거절한다. 머리말은 모르는 열쇠까지 `front_matter()`로 읽는다.
- **`Skill::builder(name).description(text).body(text).build()`**(Python `Skill(name, description, body)`)는 코드로
  만든 스킬이다. 설명을 주지 않으면 `build()`는 되지만 `Agent::build()`가 그 스킬을 거절한다(`INVALID_ARGUMENT`). 본문이
  비었거나 공백뿐이고 `.loader(..)`도 없는 스킬도 그렇다("skill `x` needs a body").
  `.preload()`(Python `preload=True`)를 주면 본문이 지침에 미리 실린다. 미리 실린 스킬은 본문이 이미
  지침에 있으므로 목록에 다시 싣지 않는다.
- **`Skill::builder(name).description(text).loader(f).build()`**(Python `Skill(name, description, load=...)`)는
  본문을 읽을 때 `f`로 가져온다. 앱의 저장소에 둔 스킬에 쓴다. 딸린 파일이 없어서 `read_skill`의 `files`는 비어 있다.
  `.body(..)`와 `.loader(..)` 가운데 나중에 준 것이 이긴다. `f`는 부를 때마다 새 future를 돌려주는 함수다. 잡은 값은 `async move` 안으로 clone해 넣는다(위의 예).
- **agent에는 `.skill(..)`나 `.skills([..])`**(Python `skills=[..]`)로 붙인다. 한 agent에 같은 이름의 스킬이
  둘이면 오류다. 스킬의 이름은 `name()`(Python `.name`)으로 읽는다.
- **사람이 고른 스킬**은 `RunRequest::new(..).skill(name)`(Python `run(.., skills=[..])`)으로 준다. 그 스킬의
  본문이 그 run의 지침에 들어간다. 그 agent가 가진 스킬만 되고, 메시지는 바뀌지 않는다. 없는 스킬을 고르면
  그 run은 시작할 때 `SKILL_NOT_FOUND`로 실패한다. 고른 스킬이 `.loader(..)`로 만든 것이고 그 본문을 가져오지 못해도 같다. 스킬의 목록은
  agent를 조립해야 나오므로 `run()`을 부를 때에는 확인할 수 없다.
- **모델이 받는 도구는 둘이다.** `read_skill(name)`은 JSON 객체 `{"name", "body", "files", "fingerprint"}`를
  돌려준다. 본문, 읽을 수 있는 글 파일의 목록, 읽은 판의 지문이다. run이 시작한 뒤에 그 스킬이 바뀌었으면
  `"changed_since_start": true`가 붙고 지금의 본문이 온다. `read_skill_file(name, path)`는 그 목록에 있는 글
  파일 하나의 글을 그대로 돌려준다. 스킬이 있는 agent만 이 도구를 받는다. 두 이름은 언제나 예약되어 있어서,
  클라이언트 도구나 toolset 도구가 같은 이름을 쓰면 그 agent에 스킬이 있든 없든 그 run은 시작할 때 실패한다.
- **두 도구의 오류는 문장이다.** 없는 스킬이나 파일을 부르면 모델이 읽을 문장이 도구 결과로 가고 run은
  계속된다. 같은 run에서 두 번째로 못 찾으면(스킬이든 파일이든 합쳐서 센다) 그만 찾으라고 답한다. 이 수는
  run을 돌리는 프로세스에서 세므로 인계받은 pod는 처음부터 센다.

## toolset

toolset은 밖에 있는 도구 서버의 도구 묶음이다. 그 서버의 도구가 agent의 도구가 된다. 프레임워크는 목록을 읽고,
run에 고정하고, 호출마다 gate를 거치게 하고, 보내고, 실패를 다룬다. 프레임워크가 하는 일은 그것뿐이다. 계정을
연결하는 화면, OAuth, 토큰의 저장은 앱의 것이다. Agent Navigator는 그것을 커넥터라 부르고, `AgentResolver`가
커넥터 하나로 `McpToolset` 하나를 만든다. 프레임워크는 trait `Toolset`과 그 MCP 구현 `McpToolset`을 준다. MCP
구현은 crate `stonetread-mcp`에 있고, 앱은 `stonetread`의 `mcp` 기능을 켜서 쓴다(`stonetread::mcp`). 설계와 그
이유는 [스킬과 toolset](skills-and-toolsets.md)에 있다.

**Rust**

```rust
use stonetread::mcp::McpToolset;

let notion = McpToolset::http("notion", "https://mcp.example.com/mcp")
    // 이 agent의 계정으로 붙는다. 토큰은 앱이 갖고 있다.
    .credentials(move |req| {                      // req: CredentialRequest
        let tokens = tokens.clone();
        // Result<Option<String>, ToolError>을 돌려준다. None이면 토큰 없이 보낸다
        async move { tokens.bearer_for(req.agent(), "notion").await }
    })
    .account("jiyoung@example.com")                 // 이 toolset이 쓰는 계정의 이름표. 질문에 실린다
    .account_owner(Author::user("jiyoung"))         // 계정의 주인. 승인은 기본으로 이 사람이 한다
    .tools(["search", "fetch", "create_page"])      // 이 셋만 모델에 보인다
    .gate(|tool, _cx| match tool.name() {            // 주지 않으면 모든 호출이 승인을 거친다
        "search" | "fetch" => Gate::Open,
        _ => Gate::approval(format!("Notion에서 {}을 실행할까요?", tool.name()))
            .remember("notion.write"),               // "계속"이나 "항상"으로 답할 수 있다
    })
    .idempotent(["search", "fetch"])                 // 결과를 모를 때 다시 불러도 되는 것
    .timeout(Duration::from_secs(30))
    .build()?;

let agent = Agent::builder("assistant").model("qwen3.7-plus").toolset(notion).build()?;

// GitHub의 서버는 도구 묶음과 읽기 전용을 요청 헤더로 고른다. 토큰은 credentials로 준다.
let github = McpToolset::http("github", "https://api.githubcopilot.com/mcp/")
    .credentials(move |req| {
        let tokens = gh_tokens.clone();
        async move { tokens.bearer_for(req.agent(), "github").await }
    })
    .account("github:jiyoung")                      // credentials를 주면 이름표가 있어야 한다
    .header("X-MCP-Toolsets", "repos,issues")       // 비밀이 아닌 고정 헤더. 요청마다 실린다
    .header("X-MCP-Readonly", "true")
    .tool_list_ttl(Duration::from_secs(600))         // 목록의 유효 시간을 알려 주지 않는 서버
    .build()?;
```

**Python**

```python
from stonetread.mcp import McpToolset

async def notion_token(req):
    return await tokens.bearer_for(req.agent, "notion")   # 이 agent의 계정

def notion_gate(tool, ctx):
    if tool.name in ("search", "fetch"):
        return Gate.open()
    return Gate.approval(f"Notion에서 {tool.name}을 실행할까요?", remember="notion.write")

notion = McpToolset(
    "notion", "https://mcp.example.com/mcp",
    credentials=notion_token,
    account="jiyoung@example.com",           # 이 toolset이 쓰는 계정의 이름표. 질문에 실린다
    account_owner="user:jiyoung",            # 계정의 주인. 승인은 기본으로 이 사람이 한다
    tools=["search", "fetch", "create_page"],
    gate=notion_gate,                        # 주지 않으면 모든 호출이 승인을 거친다
    idempotent=["search", "fetch"],
    timeout=30,
)
agent = Agent("assistant", model="qwen3.7-plus", toolsets=[notion])

# GitHub의 서버는 도구 묶음과 읽기 전용을 요청 헤더로 고른다. 토큰은 credentials로 준다.
github = McpToolset(
    "github", "https://api.githubcopilot.com/mcp/",
    credentials=github_token,
    account="github:jiyoung",                # credentials를 주면 이름표가 있어야 한다
    headers={"X-MCP-Toolsets": "repos,issues", "X-MCP-Readonly": "true"},   # 비밀이 아닌 고정 헤더
    tool_list_ttl=600,                       # 목록의 유효 시간을 알려 주지 않는 서버
)
```

- **모델이 보는 이름은 `toolset이름__도구이름`이다**(`notion__search`). 그 전체 이름이 모델이 받는 도구 이름이어야
  한다(1~64자의 `A-Z`, `a-z`, `0-9`, `_`, `-`이고 첫 글자는 영문자나 `_`다). toolset의 이름은 글자, 숫자, `_`, `-`로 쓰고 첫 글자는 영문자나 `_`이며, `__`를 담지 않고, `_`로 끝나지 않고, 61자까지다(한 글자 도구 이름도 64자 안에 들게).
  `McpToolset::build()`와 `Agent::build()`가 같은 규칙으로 본다. 목록에서 전체 이름이 규칙에 맞지 않거나 입력 schema가
  맞지 않는 도구는 빠지고 로그에 경고가 남는다([한도](#한도)).
  toolset 도구의 전체 이름이 서버 도구나 클라이언트 도구의 이름과 같으면 그 run은 시작할 때
  `TOOL_NAME_CONFLICT`로 실패한다.
- **`.credentials(f)`**(Python `credentials=`)는 목록을 읽을 때와 호출마다 쓸 인증 정보를 앱에게 묻는다. 함수는
  `CredentialRequest`를 받는다: `agent()`, `requested_by()`, `purpose()`(`ListTools`나 `Call { tool }`),
  `refused()`(Python `req.agent`, `req.requested_by`, `req.purpose`, `req.refused`). 그래서 누가 시킨 일에 어느 계정을
  쓸지 앱이 정한다. 돌려주는 것은 `Result<Option<String>, ToolError>`다. `None`이면 토큰 없이 보내고, 오류면 그
  호출은 `TOOLSET_UNAVAILABLE`이다. 프레임워크는 인증 정보를 저장하지 않는다. 서버가 401을 주면 `refused()`가 참인
  채 한 번 더 묻고, 403이면 다시 묻지 않는다([스킬과 toolset](skills-and-toolsets.md#규칙)). `.credentials(f)`를 주면
  `.account(label)`도 있어야 한다. 없으면 `build()`가 `INVALID_ARGUMENT`다: 이름표가 호출이 누구의 계정으로
  도는지를 말하고, 다시 볼 때 견주는 것이 그것이다.
- **`.account(label)`**(Python `account=`)는 이 toolset이 쓰는 계정의 이름표다. 비밀이 아니다. toolset 도구의
  질문에는 `agent`, `requested_by` 옆에 `toolset`(toolset의 이름), `account`(이 이름표), `account_owner`가
  실린다. `snapshot().pending_questions`의 항목에도 같은 필드가 있다. 계정은 호출이 gate를 지날 때 tool call에
  적히므로 gate가 연 호출에도 있다. 승인된 호출을 실행하기 직전에 지금 조립한 toolset의 이름표와 견준다. 다르면
  아무것도 보내지 않고 그 호출은 `TOOLSET_ACCOUNT_CHANGED`로 거절된다.
- **`.account_owner(author)`**(Python `account_owner=`)는 그 계정의 주인이다. 앱이 `may_answer`를 주지 않으면
  toolset 도구의 승인에는 이 사람만 답할 수 있다. 주인이 없으면 물은 run을 시킨 사람이 답한다. 시킨 사람마다
  계정이 다른 앱은 `AgentResolver`에서 그 사람의 계정으로 toolset을 조립한다.
- **`.tools([..])`**(Python `tools=`)로 고른 도구만 모델에 보인다. `.tools([])`는 아무것도 내놓지 않는다. 주지 않으면
  서버가 주는 전부이고, 64개까지다. 넘으면 서버가 준 차례로 앞의 64개이고, 경고를 로그에 남긴다. 목록을 읽을
  때마다 경고 하나가 `.tools([..])`와 `.idempotent([..])`에 적었는데 서버에 없는 이름을 댄다.
- **`.gate(f)`**(Python `gate=`)를 주지 않으면 toolset 도구의 호출은 모두 승인을 거친다. toolset 도구를 여는 것은
  이 gate뿐이다. `Runtime`의 앱의 gate는 조이기만 한다. 이 gate도 `Gate::deny`로 거절하고 `.remember(key)`로
  기억을 내놓을 수 있다. 서버가 도구에 붙인 표시(`readOnlyHint` 같은 것)는 gate 함수가 참고할 값으로만 넘어온다.
- **`.idempotent([..])`**(Python `idempotent=`)는 결과를 모를 때 다시 불러도 되는 도구다. 누가 허용했든 한 번
  다시 부르고, 그것도 결과를 모르면 모델에게 "결과를 알 수 없다"가 간다. 나머지 도구는 [실행부](runtime.md)의
  결과를 모르는 도구 호출의 규칙을 따른다: 사람이 승인했거나 기억한 승인으로 허용된 호출은 다시 실행할지를
  사람에게 한 번 묻고(`retry` 질문), gate가 연 호출은 모델이 "결과를 알 수 없다"를 받는다. `retry` 질문에는
  기억한 승인을 쓰지 않는다.
- **`.timeout(d)`**(Python `timeout=`)는 하나하나의 시간 한도다: 인증 정보 함수를 한 번 부르는 것, 서버에 붙는 일
  전체(두 번 시도하는 것을 합쳐), 목록의 한 쪽, 호출 하나다. 기본은 30초이고 `Duration::ZERO`는 `build()`가 받지
  않는다(`INVALID_ARGUMENT`). 결과는 64 KiB까지이고 넘으면 자른다.
- **`.header(name, value)`**(Python `headers={..}`)는 요청마다 싣는 고정 헤더다. 비밀이 아닌 것만 둔다. GitHub의
  서버는 도구 묶음과 읽기 전용을 이렇게 고른다(`X-MCP-Toolsets`, `X-MCP-Readonly`). 비밀은 여기에 두지 않고
  `.credentials(f)`로 준다. `build()`는 `Authorization`, `Cookie` 같은 비밀의 헤더와 전송이 쓰는 헤더를 받지
  않는다(`INVALID_ARGUMENT`).
- **`.tool_list_ttl(d)`**(Python `tool_list_ttl=`)는 서버가 목록의 유효 시간을 알려 주지 않을 때 도구 목록을 두는
  시간이다. 기본은 5분이다. 2026-07-28 판의 서버가 `ttlMs`와 `cacheScope`를 주면 그것을 따른다. `ttlMs`가 0이면
  run이 시작할 때마다 다시 읽는다. 알려 주지 않는 서버의 목록은 언제나 계정마다 따로 둔다.
- **목록과 세션을 가르는 것.** 도구 목록의 캐시, 마지막으로 읽은 목록, 클라이언트, 옛 판의 세션은 서버의 주소,
  고정 헤더, 계정의 이름표, 인증 정보의 지문으로 가른다. 프로세스에 하나씩이다. 지문은 메모리에만 있고 저장하거나
  로그에 남기지 않는다. 토큰이 다르면 목록도 세션도 나누지 않으므로, 한 시간마다 바뀌는 토큰이면 한 시간마다 새로
  붙고 목록을 새로 읽는다. 클라이언트의 이름과 판(`.client_info`)도 그 열쇠에 들고, 목록은 toolset이 고른 도구로도
  가른다(고른 도구가 다른 두 toolset은 목록을 나누지 않고, 클라이언트와 세션은 나눈다). 유효한 목록과 마지막으로 읽은
  목록은 1000개씩까지 두고, 하루가 지난 마지막 목록은 버린다. 마지막으로 읽은 목록은 서버가 답하지 않았을 때만 쓴다.
  HTTPS는 시스템의 CA 인증서를 쓰고, 로그의 target은 `stonetread_mcp`다.
- **`.client_info(name, version)`**(Python `client_info=("nodeul", "1.2")`)은 붙을 때 서버에 주는 클라이언트의 이름과
  판(MCP `clientInfo`)이다. 주지
  않으면 `mcp-client`와 `0`이라서, 앱이 밝히지 않는 한 남의 서버는 앱이 어느 프레임워크 위에 있는지 모른다. 빈 이름은
  `build()`가 받지 않는다(`INVALID_ARGUMENT`, Python `InvalidArgumentError`).
- **MCP 규격판.** 2026-07-28로 먼저 붙고, 서버가 그것을 말하지 못하면 2025년 판(2025-11-25와 그 전의 Streamable
  HTTP 판)으로 붙는다. 전송은 Streamable HTTP뿐이고 옛 HTTP+SSE는 받지 않는다. 옛 판의 서버가 세션 id를 주면 그
  세션은 pod 안에서만 다시 쓰고 저장하지 않는다. 서버가 세션이 없어졌다고 하면 새 세션을 열고 요청을 한 번 더
  보내며, 그 요청은 보내지 못한 것으로 친다. 인계받은 pod는 자기 세션을 연다. 세션 안에 상태를 두는 서버는 지원
  범위 밖이다. 어느 판으로 붙었는지는 agent 스냅숏에 적는다.
- **서버에 닿지 않을 때.** 연결이 안 되어 호출을 아예 보내지 못했으면 그 호출은 일어나지 않은 것이고, 결과는
  오류 `TOOLSET_UNAVAILABLE`이다. 모델이 그것을 보고 run은 계속된다. 보냈는데 `.timeout(d)` 안에 답이 없거나
  보낸 뒤에 연결이 끊겼으면 결과를 모르는 호출(`unknown`)이고 위의 규칙을 따른다. HTTP 상태와 JSON-RPC 오류를
  어느 쪽으로 치는지는 [스킬과 toolset](skills-and-toolsets.md#실패를-가르는-법)에 있다. agent를 조립할 때 도구 목록을
  읽지 못하는 것은 따로 된 경우다. 마지막으로 읽은 목록을 쓰고, 그것도 없으면 그 toolset 없이 run을 시작해 그
  사실을 agent 스냅숏에 적는다. "마지막으로 읽은 목록"은 pod 하나의 메모리라서, 서버가 죽어 있을 때 run이
  toolset을 받는지는 어느 pod가 run을 시작하느냐에 따라 다를 수 있다. 그렇게 둔다.
- **`TOOLSET_TOOL_CHANGED`가 나는 때는 둘이다.** 호출 중에 서버가 그 도구가 없다고 할 때, 그리고 승인된 호출을
  실행하기 직전에 다시 볼 때다. 다시 보는 것은 넷이고 이 차례다: 도구가 아직 붙어 있는가, 그 입력 schema가 물은
  run의 agent 스냅숏에 있던 것과 같은가, 계정이 같은가, 지금 거절하는 gate가 없는가. 도구가 없거나 schema가
  바뀌었으면 호출을 보내지 않는다.
- **agent에는 `.toolset(..)`이나 `.toolsets([..])`**(Python `toolsets=[..]`)로 붙인다.
- **다른 도구 서버**를 붙이려면 Rust로 `Toolset` trait을 구현한다. Python으로는 구현하지 않는다. trait의
  메서드는 [스킬과 toolset](skills-and-toolsets.md#toolset-trait)에 있다: 이름, 계정과 그 주인, run을 위한 도구
  목록, gate(기본은 모든 호출에 "Run {toolset}__{tool}?"으로 묻는 승인), 호출. 8단계에서 `rmcp`에 붙여 보았고 그대로다.

## 권한

도구 호출을 누가 어디서 허용하는지는 gate 셋, 답할 수 있는 사람, 기억한 승인으로 정한다. 설계와 그 이유는
[권한](permissions.md)에 있다.

**앱의 gate와 답할 수 있는 사람**

**Rust**

```rust
let db = app.db.clone();
let runtime = Runtime::builder()
    .store(store)
    // 모든 도구 호출이 지나간다. 조이기만 한다.
    .gate(move |call: ToolCall, cx: ToolContext| {
        let db = db.clone();
        async move {
            let Some(who) = cx.requested_by() else {
                return Gate::deny("시킨 사람이 없는 run은 도구를 쓰지 못한다");
            };
            if !db.is_member(cx.thread_id(), who).await {
                return Gate::deny("이 thread의 참여자가 아니다");
            }
            if call.name == "send_mail" && !db.may_send_mail(who).await {
                return Gate::deny("메일을 보낼 권한이 없다");
            }
            Gate::Open
        }
    })
    // 주지 않으면 기본 규칙이다: 계정의 주인, 없으면 시킨 사람.
    .may_answer(|question: PendingQuestion, answer: Answer, by: Author| async move {
        match (&question.account_owner, answer.remember) {
            (Some(owner), _) => owner == &by,                   // 남의 계정을 쓰는 일은 주인만
            (None, Some(Remember::Always)) => false,            // 주인 없는 "항상"은 받지 않는다
            (None, _) => question.requested_by.as_ref() == Some(&by),
        }
    })
    .build()
    .await?;
```

**Python**

```python
async def app_gate(call, ctx):
    who = ctx.requested_by
    if who is None:
        return Gate.deny("시킨 사람이 없는 run은 도구를 쓰지 못한다")
    if not await db.is_member(ctx.thread_id, who):
        return Gate.deny("이 thread의 참여자가 아니다")
    if call.name == "send_mail" and not await db.may_send_mail(who):
        return Gate.deny("메일을 보낼 권한이 없다")
    return Gate.open()


async def may_answer(question, answer, by):
    if question.account_owner is not None:
        return question.account_owner == by
    if answer.remember == "always":
        return False
    return question.requested_by == by


runtime = Runtime(store=store, gate=app_gate, may_answer=may_answer)
```

- **앱의 gate**(`.gate(f)`, Python `gate=`)는 `Runtime`에 하나다. 모든 도구 호출이 지나간다: 서버 도구, toolset
  도구, 클라이언트 도구, Python으로 쓴 도구, 프레임워크의 도구(`ask_user`, `read_skill`)까지. 호출 전체(이름,
  인자, 어디서 도는지, toolset과 계정, thread, agent, 시킨 사람)를 보고, 묻게 하거나 거절할 수만 있다. 도구가
  묻기로 한 것을 열지 못한다. 클라이언트 도구 호출과 프레임워크의 도구(`ask_user`, `read_skill`,
  `read_skill_file`)에는 거절만 할 수 있다. 이런 호출에 "묻는다"고 답하면 그 호출은 "이 도구에는 승인을 물을 수
  없다"로 거절된다. I/O를 해도 되므로 비동기다. 오류를 내면 그 호출은 "권한을 확인하지 못했다"로 거절되고 run은
  계속된다. gate에는 따로 된 시간 한도가 없다. 돌아오지 않는 gate는 그 호출을 `pending`으로, run을 `running`으로
  두고, 중지(또는 끝내기의 기한)가 그 기다림을 끝낸다. 그때 run은 `cancelled`로 끝난다
  ([실행부](runtime.md#run-lifecycle-누가-언제-도는가)).
- **gate가 셋일 때.** 도구(또는 toolset)의 gate가 먼저, 앱의 gate가 그다음이고, 더 엄한 쪽이 이긴다. 어느 한쪽이
  거절하면 거절이다. 도구의 gate가 `Gate::input`으로 묻고 앱의 gate도 물으면 질문은 도구의 것 하나다.
- **실행 직전에 다시 본다.** 호출의 첫 시작이 아닌 시작마다(승인된 호출을 이어 가는 run이 실행할 때, 결과를 모르는
  호출을 다시 실행할 때) 넷을 이 차례로 본다: 도구가 아직 그 agent에 붙어 있는가, 그 입력 schema가 그 호출을 만든
  run의 agent 스냅숏에 있던 것과 같은가, toolset의 계정이 질문에 보여 준
  계정과 같은가, gate 둘이 저장된 인자로 지금은 거절하지 않는가. 통과하는 것은 거절뿐이고 다시 묻지 않는다. 거절은
  `denied`이고, 그 run이 toolset의 목록을 읽지 못해 볼 수 없었으면 `TOOLSET_UNAVAILABLE`로 `failed`다
  ([실행부](runtime.md#실행-직전에-다시-본다)). 앱의 gate는 이때 `cx.approved_by()`로 누가 승인했는지 볼 수 있다.
- **`may_answer(question, answer, by)`**(Python `may_answer=`)를 주면 그 함수가 누가 답할 수 있는지 정한다. 실패하거나
  panic하면 안 된다로 본다(`ANSWER_NOT_ALLOWED`). panic하는 gate가 그 호출을 거절하는 것과 같다. 주지 않으면 기본 규칙이다.
- **두 hook은 인자를 값으로 받는다**(`.gate`는 `ToolCall`, `ToolContext`, `.may_answer`는 `PendingQuestion`, `Answer`,
  `Author`). 그래서 `async move` 블록이 복사하지 않고 그것을 쓴다. 받는 모양은 셋이다: 바로 준비된 future를 돌려주는
  closure(`std::future::ready(..)`), `async move` 블록을 돌려주는 closure, `async fn`. 돌려주는 값은 그냥 값이어도
  `Result`여도 된다.

기본 규칙은 질문의 종류가 아니고 `gates_call`로 가른다. 답하면 도구 호출이 실행되는 질문(승인, `retry`, gate가
물은 입력)이 `gates_call`이다.

| 질문 | 답할 수 있는 사람(기본 규칙) |
| --- | --- |
| `gates_call`. 그 호출이 쓰는 계정에 주인(`account_owner`)이 적혀 있다 | 계정의 주인 |
| `gates_call`. 그 밖 | 물은 run을 시킨 사람 |
| `gates_call`. 계정의 주인도 시킨 사람도 없다 | 아무도 없다. 앱이 규칙을 줘야 한다 |
| `gates_call`이 아닌 질문(`ask_user`, `post_question`) | 앱이 들여보낸 사람 누구나 |

`receive`의 `resume`과 `answer()`가 같은 확인을 지난다. 안 되면 `ANSWER_NOT_ALLOWED`이고 아무것도 저장하지
않는다. 입력을 묻는 질문(gate가 물은 입력, 기다리는 `ask_user`)의 답은 `reply`나 `reject`이고, `approve`는
`INVALID_ARGUMENT`다. 클라이언트 도구의 결과는 기본으로 막지 않는다. 앱이 `may_answer`를 주었으면 `receive`가 사람과
함께 가져온 결과도 `may_answer`가 본다(`Answer::reply(question_id, 결과의 글)`). `submit_tool_results`는 보지 않는다
([AG-UI 요청 받기](#ag-ui-요청-받기)).

**앱의 gate와 `may_answer`가 받는 것**

앱의 gate는 `ToolCall`을 받는다. 끝난 run의 `result.client_tool_calls`의 항목도 `ToolCall`이다. 두 언어 모두
필드로 읽는다(`call.name`).

| `ToolCall`의 필드 | 담는 것 |
| --- | --- |
| `id` | 호출의 id(`tool_call_id`) |
| `name` | 도구의 이름. toolset 도구는 `toolset이름__도구이름` |
| `arguments` | 모델이 낸 그대로의 글(`String`). 모델이 틀린 JSON을 낼 수 있어서 글로 두고, JSON으로는 `arguments_json()`으로 읽는다 |
| `runs_on` | 어디서 도는가: `server`, `client`, `toolset` |
| `toolset` | toolset의 이름. toolset 도구가 아니면 없다 |
| `account` | toolset 계정의 이름표. 없으면 없다 |
| `account_owner` | toolset 계정의 주인. 없으면 없다 |

`may_answer`는 `PendingQuestion`을 받는다. `snapshot().pending_questions`의 항목도 `PendingQuestion`이다.

| `PendingQuestion`의 필드 | 담는 것 |
| --- | --- |
| `id` | 질문의 id |
| `kind` | Rust `QuestionKind`(`Approval`, `Input`, `ClientTool`, `Retry`), Python 문자열(`"approval"`, `"input"`, `"client_tool"`, `"retry"`). `Retry`는 결과를 모르는 호출을 다시 실행할까 |
| `blocking` | 기다리는 질문인가 |
| `gates_call` | 답하면 도구 호출이 실행되는가. 승인, `retry`, gate가 물은 입력이면 그렇다 |
| `agent` | 물은 agent |
| `run_id` | 물은 run |
| `requested_by` | 물은 run을 시킨 사람 |
| `message` | 질문의 글 |
| `choices`, `response_schema` | 선택지와 답의 schema. 입력을 묻는 질문을 화면이 그릴 때 쓴다 |
| `tool_call_id` | 질문이 묶인 tool call. 없으면 없다 |
| `tool`, `arguments` | 승인과 `retry`일 때 도구의 이름과 저장된 인자 |
| `toolset`, `account`, `account_owner` | toolset 도구의 승인일 때 toolset의 이름, 계정의 이름표, 계정의 주인 |
| `remember` | gate가 내놓은 기억: 키와, 누가 시키든 맞는지. 내놓지 않았으면 없다 |
| `expires_at` | 만료 시각. 없으면 없다 |

`Outcome::Interrupted`가 싣는 `Interrupt`는 `PendingQuestion`과 같은 타입이다(열린 기다리는 승인, 입력, `retry`).

**승인을 기억하기**

답은 넷이다: 거절, 한 번, 이 thread에서 계속, 항상. 뒤의 둘은 gate가 `Gate::approval(..).remember(key)`(Python
`Gate.approval(.., remember=key)`)로 물었을 때만 고를 수 있다. 내놓지 않은 질문에 "계속"이나 "항상"으로 답하면
`REMEMBER_NOT_OFFERED`다. 시킨 사람이 없는 run의 질문에는 gate가 무엇이라 하든 기억이 실리지 않는다. `retry`
질문도 기억을 내놓지 않는다. 기억한 승인의 수명은 gate가 정한다: `.remember(key).remember_expires_in(d)`(Python
`remember_expires_in=`). 주지 않으면 끝이 없다.

**Rust**

```rust
let answer = match body.choice {
    Choice::Once => Answer::approve(&question_id),
    Choice::Thread => Answer::approve(&question_id).remember(Remember::Thread),
    Choice::Always => Answer::approve(&question_id).remember(Remember::Always),
    Choice::Reject => Answer::reject(&question_id).reason(body.reason.unwrap_or_default()),
};
// 답해도 되는 사람인지는 runtime이 본다. 안 되면 ANSWER_NOT_ALLOWED다.
let handle = app.runtime.answer(&thread, [answer], &me.author()).await?;
```

**Python**

```python
reply = {
    "once": Answer.approve(question_id),
    "thread": Answer.approve(question_id, remember="thread"),
    "always": Answer.approve(question_id, remember="always"),
    "reject": Answer.reject(question_id, reason=body.reason),
}[body.choice]
handle = await runtime.answer(thread, [reply], by=me.author)   # 안 되면 AnswerNotAllowedError
```

- 기억한 승인(`st_grants`)은 agent, 키, 계정, 시킨 사람, 어디서(이 thread 또는 모든 thread)로 맞춘다. agent와
  계정은 언제나 맞추고, 시킨 사람은 묻는 코드가 `.any_requester()`(Python `any_requester=True`)로 "누가
  시키든"으로 넓힐 수 있다. "누가 시키든"은 `st_grants.any_requester`라는 따로 된 컬럼이다. 시킨 사람이 없는 run에는
  "누가 시키든"인 기억한 승인만 맞는다. 다른 agent, 다른 계정, 다른 키에는 맞지 않는다. "모든 thread"는 그 agent
  키를 쓰는 모든 thread다.
- gate가 먼저다. gate가 거절하면 기억한 승인을 찾아보지 않는다. 거절은 기억하지 않는다. 결과를 모르는 호출을
  다시 실행할지(`retry`)는 기억한 승인으로 답하지 않는다. 기억한 승인으로 호출을 `running`으로 두는 쓰기는 같은
  문장에서 그 승인이 아직 살아 있는지 보므로, 바로 앞에 커밋된 거두기가 호출을 멈춘다. 기억한 승인이 생겨도 이미 열린 다른
  질문을 대신 닫지 않는다.
- 기억한 승인은 답과 한 트랜잭션에 쓴다. 같은 것을 다시 승인하면 살아 있는 행 하나가 갱신된다. 수명을 줄 수
  있고(`NewGrant::expires_in(d)`, Rust는 `Duration`, Python은 초나 `timedelta`: `expires_in=timedelta(days=30)`), 저장소는
  `expires_at = 지금 + expires_in`을 적는다. 거둘 수 있다. thread의 것은 thread의 내용과 함께 지워진다.

| 하는 일 | Rust | Python |
| --- | --- | --- |
| 기억한 승인을 읽는다 | `grants(GrantQuery::new().granted_by(&me)) -> Vec<Grant>` | `grants(granted_by=me) -> list[Grant]` |
| 질문 없이 넣는다 | `grant(NewGrant::new(agent, key).account(..).requested_by(author)` 또는 `.any_requester()`, `.thread(&thread)` 또는 `.every_thread()`, `.granted_by(&me)`, 있어도 없어도 되는 `.expires_in(d)`) `-> Grant` | `grant(agent, key, account=…, requested_by=…` 또는 `any_requester=True`, `thread=…` 또는 `every_thread=True`, `granted_by=me`, `expires_in=…) -> Grant` |
| 거둔다 | `revoke_grant(grant.id, &me)` | `revoke_grant(grant.id, by=me)` |
| 도구가 승인한 사람을 읽는다 | `cx.approved_by() -> Option<&Author>` | `ctx.approved_by` |
| 화면이나 앱이 누가 호출을 열었는지 읽는다 | 결과의 `metadata.stonetread.allowedBy`, `approvedBy`. Rust에서는 저장된 tool 메시지의 `allowed_by`, `approved_by` | 결과의 `metadata`(바인딩에는 아직 필드가 없다) |

`NewGrant`는 누구의 일에 맞는지(`.requested_by(author)` 또는 `.any_requester()`)와 어디서 맞는지(`.thread(&thread)`
또는 `.every_thread()`)를 반드시 말한다. 하나라도 빠지면 오류다. 기억의 키는 id와 같은 규칙(공백 없는 인쇄할 수 있는
ASCII 1~128자)이고 계정은 255자까지다. gate가 내놓은 키가 이 규칙에 맞지 않으면 그 gate의 실패로 보고 호출을
거절한다("권한을 확인하지 못했다"). 없거나 이미 거둔 기억한 승인을 `revoke_grant`해도 오류가 아니다.

`Grant`의 필드는 `id`, `agent`, `key`, `account`, `requested_by`, `any_requester`, `thread`, `granted_by`,
`question_id`, `created_at`, `expires_at`, `revoked_at`, `revoked_by`이다.

## 메시지, run, 구독

**Rust**

```rust
let thread = ThreadId::parse("t-1")?;          // id를 확인한다. 맞지 않으면 INVALID_ID다
let thread = ThreadId::generate();             // 새로 만든다

let me = Author::new("user:1").name("민수");   // 글쓴이와 그 표시 이름
Message::user("...").author(me.clone())        // 이름은 글쓴이에서 온다
Message::user("...").author("user:1")          // 문자열도 된다. 이름은 없다
Message::user("...").id("m-1")                 // id를 주지 않으면 만든다

RunRequest::new(&thread, "assistant")
    .run_id(run_id)                            // 앱이 정하는 run id
    .message(msg)                              // 저장하고 시작한다. append 뒤라면 생략한다
    .client_tools(tools)                       // 화면이 실행하는 도구. 빈 목록이면 없다. 주지 않으면 이 run이 이어 가는 run의 것을 물려받는다
    .starts_after(first_run_id)                // 이 run이 끝난 뒤에 시작한다
    .requested_by(author)                      // 시킨 사람
    .output_speed(OutputSpeed::chars_per_sec(60))   // 이 run에만

let handle: RunHandle = runtime.run(request).await?;   // handle.run_id, handle.status, handle.run_ref()
let now: RunStatus = handle.current_status().await?;   // 저장소에서 지금의 상태를 읽는다. 기다리지 않는다
let result: RunResult = handle.wait().await?;          // 다른 프로세스에서 끝난 run도 기다린다. result.outcome, result.text(), result.messages, result.usage,
                                                       // result.client_tool_calls, result.pending_questions

Subscribe::join()                              // 처음 붙는다
Subscribe::after(seq)                          // 이벤트 순번 seq 다음부터. seq가 run 안이면 먼저 그 run을 다시 여는
                                               // 따라잡기 프레임(seq가 없고 마지막 것만 seq를 싣는다)이 오고
                                               // 그다음 seq + 1이 온다
Subscribe::beginning()                         // 처음부터 전부
    .until_idle()                              // thread가 한가해지면 끝낸다

let frame: Frame = subscription.next().await;  // frame.event (agui::Event), frame.seq: Option<u64>
                                               // 이 프레임까지 적용하면 닿는 이벤트 순번. 따라잡기 이벤트는 None이고
                                               // 마지막 것만 그 위치를 싣는다
```

**Python**

```python
me = Author("user:1", name="민수")             # 글쓴이와 그 표시 이름
Message.user("...", author=me, id="m-1")       # 이름은 글쓴이에서 온다
Message.user("...", author="user:1")           # 문자열도 된다. 이름은 없다

handle = await runtime.run(thread, "assistant", messages=[msg], client_tools=tools,
                           requested_by="user:1", output_speed=OutputSpeed.chars_per_sec(60), run_id=run_id,
                           starts_after=first_run_id)   # 이 run이 끝난 뒤에 시작한다
# handle.run_id, handle.status
now = await handle.current_status()            # 저장소에서 지금의 상태를 읽는다
result = await handle.wait()                   # result.outcome, result.text, result.messages, result.usage,
                                               # result.client_tool_calls, result.pending_questions

async for frame in runtime.subscribe(thread, after=seq, until_idle=True):
    frame.seq, frame.event                     # event는 AG-UI 이벤트 dict. seq는 int | None
# 처음 붙을 때는 after를 빼고, 처음부터 전부는 beginning=True
```

- **id는 문자열에서 바로 바꿀 수 있다.** `"t-1".into()`나 `&String`처럼 id를 받는 자리에 문자열을 주면 확인하지
  않고 바꾸고, `runtime`이 받을 때 확인한다(`INVALID_ID`). 먼저 확인하려면 `parse()`를 쓴다.
- **사람의 이름은 글쓴이에서 온다.** `Author`는 id와, 있어도 없어도 되는 표시 이름을 갖는다. 두 `Author`는
  id로만 견준다. 한쪽에 표시 이름이 없어도 같은 사람이다. 글쓴이를
  받는 자리에는 문자열도 되고, 그때는 이름이 없다. `Author::user("1")`은 `Author::new("user:1")`의 줄임이다.
  Python은 문자열 `"user:1"`을 그대로 쓴다. `Message::user(...).author(author)`(Python
  `author=`)와 `receive`, `answer`의 `by` 인자는 메시지를 그 글쓴이와 이름으로 저장한다. agent의 표시
  이름은 agent에 있다.
- **이름은 메시지와 함께 간다.** 다른 참여자의 메시지는 말한 사람의 이름을 단 user 역할의
  메시지로 모델에게 간다. 참여자의 이름을 따로 모아 두는 표(`participants`)는 없다.
- **메시지의 내용은 글이다.** 첫 구현에는 그림 같은 내용 조각이 없다. assistant 메시지의 `tool_calls`는 `ToolCall`
  전체를 담는다. tool 메시지는 그 호출이 어떻게 허용됐는지(`allowed_by`)와 누가 승인했는지(`approved_by`)도 가질 수
  있다. 그 둘은 실행하고 돌아온 호출의 결과에만 있다: 성공했든 실패했든, 도구가 스스로 멈췄다고 했든
  ("Stopped: ..", 상태 `cancelled`) 그렇다. 돌아오지 않은 결과 대신 프레임워크가 쓴 결과(결과를 모른다는 문장)에는
  둘 다 없고, 거절(gate의 것도 사람의 것도), 만료, `ask_user`, 클라이언트 도구의 결과(화면의 것이다)에도 없다. 글은
  도구의 결과 그대로다. 두 필드는 엔진의 것이다: 앱이 `append`하거나, run의 요청에 싣거나, `receive`로 보내는
  메시지에 하나라도 있으면 `INVALID_ARGUMENT`다.
- **run의 id는 앱이 정할 수 있다.** 이미 있는 id로 `run()`을 부르면 그 run의 handle을 돌려주고
  아무것도 시작하지 않는다.
- **줄 선 run이 요청을 받아들인다.** 그 thread에 같은 agent의 run이 같은 사람이 시킨 것으로 이미 줄 서 있으면,
  `run()`은 새 run을 만들지 않고 그 run의 handle을 돌려준다. 줄 선 run이 요청이 실어 온 것을 받아들인다: 고른
  스킬은 더해지고, 새 요청의 `starts_after`가 줄 선 run의 것을 대신한다. 다만 멈춘 단계를 이어 가는 run(`continues_run_id`가
  있는 run)은 줄에 있는 동안 내내 아무것도 기다리지 않으므로, 그런 run이 받아들인 요청의 `starts_after`는 버린다. 스킬은
  그래도 더하고, `run_id`도 그래도 `merged` 행을 남긴다. `continues_run_id`가 있는 run에는 `starts_after_run_id`가 없다.
  요청에 앱이 정한 `run_id`가 있으면 그 키의 행이 `merged` 상태로 줄 선 run을 가리키며 저장된다. 그래서 그 키가 있고,
  같은 키로 `run()`을 다시 부르면 같은 handle이 돌아온다.
- **합쳐진 run.** 같은 사람이 같은 agent에게 일하는 중에 더 보낸 메시지의 run은, 그 agent의 run이 돌고
  있으면 그 run이 다음 단계에서 합쳐 읽고 상태가 `merged`가 된다. 도는 run은 `starts_after`도 고른 스킬도 없는
  줄 선 run만 합친다. 둘 가운데 하나라도 있으면 그 run은 줄에 남아 뒤에 돈다. 합쳐진 run은 시작하지 않는다. 그
  handle의 `wait()`는 합친 run이 끝나기를 기다리고, 합쳐진 run의 결과는 합친 run의 결과다.
- **`until_idle`은 thread가 한가해지면 스트림을 끝낸다.** 한가하다는 것은 도는 run이 없고, 지금
  시작할 수 있는 줄 선 run이 없고, thread의 끝난 run마다 그 observer를 모두 한 번씩 불러 보았다는
  것이다. 실패한 시도도 한 번으로 센다. 그래서 실패하는 observer가 응답을 붙잡아 두지 않는다. 열린
  기다리지 않는 질문은 한가한지를 정하는 데 들지 않는다. ([출력부](output.md#끝나는-방법))

**Rust**

`Outcome`은 넷이다: `Succeeded`, `Interrupted(interrupts)`, `Cancelled`, `Failed(error)`.

`RunHandle`의 `status`는 `RunStatus`다: `Queued`, `Running`, `Interrupted`, `Succeeded`, `Failed`,
`Cancelled`, `Merged`. 그 값은 handle을 만들 때의 상태이고 움직이지 않는다. 지금의 상태는
`handle.current_status().await`(Python `await handle.current_status()`)가 저장소에서 기다리지 않고 읽는다. "기다리는
중 / 도는 중"을 보여 주는 화면이 쓴다. `shutdown()` 뒤에도 된다. 그 thread의 내용이 지워졌으면 `RUN_NOT_FOUND`다.

**Python**

Python에서는 `result.outcome`이 문자열(`"succeeded"`, `"interrupted"`, `"cancelled"`, `"failed"`)이고
`result.interrupts`, `result.error`가 따로 있다.

`handle.status`는 같은 낱말을 소문자로 쓴다: `queued`, `running`, `interrupted`, `succeeded`, `failed`,
`cancelled`, `merged`.

**합쳐질 run의 handle.** 도는 run에 합쳐질 요청에 `run()`이 돌려주는 handle의 `status`는 `queued`다. 도는
run이 다음 단계에서 그 입력을 읽으면 저장소의 그 run이 `merged`가 되고, `current_status()`가 그것을 읽는다. 합쳐진 run의 `wait()`는 합친 run이 끝날 때
돌아오고, 결과는 합친 run의 것이다.

wire의 `outcome.type`은 AG-UI의 낱말(`success`, `interrupt`) 그대로다. API의 낱말은 `RunStatus`와 SQL에
맞춘다.

`Answer`는 셋이다: `Answer::approve(id)`, `Answer::reject(id).reason("...")`, `Answer::reply(id, json)`. 승인에는
기억할 범위를 붙일 수 있다: `Answer::approve(id).remember(Remember::Thread)`, `.remember(Remember::Always)`(Python
`Answer.approve(id, remember="thread")`, `remember="always"`). 아무것도 붙이지 않으면 한 번이다. `.remember(scope)`는 답을 만드는 쪽이고, 받은 답의 기억
범위는 필드 `answer.remember`(`Option<Remember>`)로 읽는다(`may_answer`가 그렇게 읽는다).

화면이 내놓은 도구는 `RunRequest::client_tools(..)`로 넘긴다. 그 이름도 모델이 받는 도구 이름이어야 하고(1~64자의 `A-Z`, `a-z`, `0-9`, `_`, `-`이고 첫 글자는 영문자나 `_`다),
아니면 `run()`이 `INVALID_ARGUMENT`다. 그 항목 `stonetread::agui::Tool`은 core의 `ToolSpec`
(이름, 설명, 입력 schema)과 같은 타입이다.

브라우저 없이 클라이언트 도구에 답할 때는, 끝난 run의 `client_tool_calls`에서 화면이 실행할 호출(`ToolCall`의
`id`, `name`, `arguments`)을 꺼내고 결과를 `ClientToolResult`로 만들어 `submit_tool_results`에 넘긴다. 결과의 tool
메시지는 `ClientToolResult::message_id(id)`가 준 id로 저장한다. 주지 않으면 저장소가 만든다. AG-UI 요청의 tool
메시지로 온 결과는 `receive`가 그 메시지의 id를 준다.

**Rust**

```rust
let call = &result.client_tool_calls[0];       // call.id, call.name, call.arguments
runtime.submit_tool_results(&thread, vec![ClientToolResult::new(&call.id, json!("..."))]).await?;
```

**Python**

```python
call = result.client_tool_calls[0]             # call.id, call.name, call.arguments
await runtime.submit_tool_results(thread, [ClientToolResult(call.id, "...")])
```

## 정책

**Rust**

```rust
ContextPolicy::new()
    .compaction(Compaction::auto().trigger_at(0.8).keep_recent(20).summary_model("qwen3.6-flash"))
    .run_summary(SummaryPolicy::cut().request_chars(400).response_chars(800))   // 요청 400자, 응답 800자
    .tool_result_limit(128 * 1024)   // 도구 결과 하나에서 모델이 읽는 바이트
Compaction::Off          SummaryPolicy::Off
Compaction::custom("trim", MyCompaction)          SummaryPolicy::custom("short", MySummary)
OutputSpeed::Unlimited          OutputSpeed::chars_per_sec(40).max_lag(Duration::from_secs(2))
```

- **`ContextPolicy`는 builder로 만든다.** `ContextPolicy::new()`가 기본 정책이고, 부르지 않은 것은 기본값으로
  남는다. 필드는 읽을 수 있지만 `#[non_exhaustive]`라서 core 밖에서는 struct literal로 만들 수 없다.
- **도구 결과의 한도(`tool_result_limit(bytes)`)** 는 도구 결과 하나에서 모델이 읽는 양이다. 기본은 128 KiB
  (`DEFAULT_TOOL_RESULT_LIMIT`, 131,072)이고, 1 KiB(`limits::MIN_TOOL_RESULT_BYTES`)에서 1 MiB
  (`limits::MAX_TOOL_RESULT_BYTES`)까지다. 그 밖이면 agent를 만들 때 `INVALID_ARGUMENT`다("the tool result limit
  must be 1024 to 1048576 bytes, not N"). 더 긴 결과는 글자의 경계에서 자르고 "[Cut: the result was {n} bytes; only
  the first {kept} bytes are kept.]"를 붙인다. 자르기 전의 결과는 어디에도 남지 않는다: 저장소에도 화면에도 없다.
  모델의 context window에 달린 값이라 `ContextPolicy`에 있고, 인계받은 pod도 같은 데서 자른다. 클라이언트 도구의
  결과는 그 호출을 만든 run의 한도를 쓴다. 전에 고정이던 1 MiB는 이제 위의 한계다. 1 MiB의 결과가 그 thread의
  뒤의 요청마다 실리면, 이 문서들이 쓰는 131k의 context window를 넘친다.
- **앱이 만드는 압축과 run 요약**(Rust만). `Compaction::custom(name, code)`의 code는 trait `CustomCompaction`을
  구현한다(비동기, `ContextError`를 돌려준다). `SummaryPolicy::custom(name, code)`의 code는 trait `CustomSummary`를
  구현한다(동기). 앱이 자기 hook(앱의 압축이나 run 요약) 안에서 부른 모델은 프레임워크가 적지 않는다: 그 run의 모델
  호출에도 사용량에도 들지 않는다. 모델 호출을 적는 것은 단계와 들어 있는 압축(`Compaction::auto()`)뿐이다. 들어 있는
  run 요약(`SummaryPolicy::cut()`)은 모델을 부르지 않고 글을 자른다. 이름은 공백 없는 인쇄할 수 있는 ASCII 1~64자이고, 아니면 `INVALID_ARGUMENT`다. 값은
  agent 스냅숏에 방식과 이름으로만 남는다(`{"mode": "custom", "name": "trim"}`). 코드는 run을 인계받을 때 다시 조립한
  agent에서 같은 종류와 같은 이름의 정책을 찾아 가져온다. 없으면 경고를 남기고 압축은 그 run의 나머지 동안 하지
  않으며, run 요약은 `SummaryPolicy::cut()`의 기본값(400, 800)으로 만든다. 동작은
  [실행부](runtime.md#압축과-run-요약-contextpolicy)에 있다.

**Python**

```python
ContextPolicy(
    compaction=Compaction.auto(trigger_at=0.8, keep_recent=20, summary_model="qwen3.6-flash"),
    run_summary=SummaryPolicy.cut(request_chars=400, response_chars=800),
    tool_result_limit=128 * 1024,            # 도구 결과 하나에서 모델이 읽는 바이트
)
Compaction.off()         SummaryPolicy.off()
OutputSpeed.unlimited()         OutputSpeed.chars_per_sec(40, max_lag=2.0)
```

## 모델

모델마다의 설정(context window 크기, 기본 속도)은 제공자에 `ModelSpec`으로 넣는다.

**Rust**

```rust
qwen_cloud()?.model("qwen3.7-plus", ModelSpec::new().context_window(131_072).output_speed(OutputSpeed::chars_per_sec(40)))
```

**Python**

```python
qwen_cloud(models={"qwen3.7-plus": ModelSpec(context_window=131_072, output_speed=OutputSpeed.chars_per_sec(40))})
```

속도는 이 run, agent, 모델, `Runtime`의 기본값 순으로 찾는다. 속도는 하나이고, 생각(reasoning)에 따로 된 속도는 없다.

**모델 이름으로 제공자를 찾는 순서.** agent의 모델 이름이 `provider:model`이고 앞부분이 등록한 제공자의 이름이면 그
제공자의 그 모델이다. 이름이 등록한 제공자의 이름 자체이면 그 제공자다(테스트의 `"scripted"`). 그 밖에는 처음
등록한 제공자의 모델이다. 제공자가 그 모델의 `ModelSpec`을 모르면 기본값(context window 32,000)을 쓴다.

**제공자는 자기 `ModelSpec`을 스스로 적용한다.** spec의 모델 설정에서 시작해 요청이 준 것(agent의 `.params(..)`)으로
덮고, spec이 thinking을 언제나 켜거나 언제나 끄는 모델에는 thinking을 보내지 않는다. 엔진은 agent의 설정을 보낼 뿐
spec과 합치지 않는다. 직접 만든 제공자도 그렇게 한다.

**프레임워크가 스스로 쓴 메시지에는 그 표시가 있다.** 요청의 user 메시지와 tool 메시지는 `framework`를 가질 수 있다:
그 메시지가 프레임워크가 쓴 것 가운데 어느 것인지다(`FrameworkMessage`). `message.framework()`나
`message.is_from_framework()`로 읽는다. `ChatMessage::user(..)`와 `ChatMessage::tool(..)`은 표시가 없는 메시지를 만든다.

| 종류 | 무엇에 붙는가 |
| --- | --- |
| `HiddenMessage` | 그 agent에게 전하는 숨은 메시지. `ContextSource`가 준 것이고, `RecentRuns`의 run 요약도 그렇다. user 메시지 |
| `CompactionSummary` | 압축 앞의 대화를 대신하는 요약. user 메시지 |
| `CompactionInput` | 압축 요청 자체의 user 메시지: 요약하는 모델에게 써 준 대화 |
| `StandInResult` | 결과가 없는 호출을 대신하는 결과. tool 메시지 |
| `Continue` | 요청이 agent 자신의 글로 끝나게 될 때 붙이는 이어 가라는 짧은 글. user 메시지 |

- 모델이 읽는 글은 표시가 있든 없든 같다. 숨은 메시지와 압축 요약 앞의 머리 글도 그대로다.
- 직렬화하면 열쇠 `framework`이고 값은 `hidden_message`, `compaction_summary`, `compaction_input`, `stand_in_result`,
  `continue`다. 표시가 있을 때만 있다. 그 열쇠는 어느 모델 API의 것도 아니다: 제공자는 자기 API에 보낼 메시지를
  스스로 쓰고 그 열쇠를 뺀다. 들어 있는 제공자도 그렇게 하므로 보내는 바이트는 표시가 생기기 전과 같다.
- 표시가 없는 것: system 메시지, 사람의 메시지(압축 뒤에 남긴 것도), 다른 agent의 답, thread의 보이는 system과
  developer 메시지(앱이 쓴 것이다), 저장된 도구의 결과. 저장된 결과는 프레임워크가 쓴 문장(gate의 거절, 승인의 만료,
  "There is no tool named ..", 감싼 도구의 오류)이어도 그 호출의 결과이므로 표시가 없다. 표시는 결과가 없을 때 넣는
  대신하는 결과에만 붙는다.
- 표시는 요청을 만들 때마다 저장된 기록에서 정한다. 그래서 인계 뒤에 다시 만든 요청도 같은 표시를 가진다.

**제공자의 실패는 `ModelError`다**(`stonetread::model`). `Api`(제공자가 오류로 답했다. HTTP 상태, 제공자의 코드와
글, 요청 id), `Transport`(닿지 못했거나 연결이 끊겼다), `Protocol`(읽지 못하는 답), `UnknownModel`(그 모델을 맡는
제공자가 없다), `Config`(제공자가 설정되지 않았다), `Other(String)`(제공자가 자기 말로 적은 실패. 그대로 찍힌다)이다.
직접 만든 제공자는 맞는 것이 없으면 `Other`를 쓴다. 다시 해 볼 만한 것(`is_retryable()`)은 `Api`의 408, 429, 500,
502, 503, 504와 `Transport`다. run은 `MODEL_FAILED`로 실패한다.

## 앱이 끼어드는 자리

**Rust**

```rust
pub trait ContextSource: Send + Sync + 'static {
    /// run이 시작할 때. 더할 지침과 숨은 메시지를 돌려준다.
    fn before_run<'a>(&'a self, start: &'a RunStart) -> BoxFuture<'a, Result<ContextAddition, ContextError>>;
}
// ContextAddition::new().instructions(..).messages(..)

pub trait RunObserver: Send + Sync + 'static {
    /// run이 끝난 뒤. 적어도 한 번 불린다.
    fn run_finished<'a>(&'a self, runtime: &'a Runtime, run: &'a FinishedRun) -> BoxFuture<'a, Result<(), ObserverError>>;
}
// FinishedRun: run_id, thread_id, agent, requested_by, outcome, run_summary, usage, started_at, finished_at, text(), messages()
// run_summary: Option<RunSummary>. RunSummary에는 request와 response가 있다
```

**Python**

```python
async def before_run(start: RunStart) -> ContextAddition: ...                 # Agent(context_sources=[before_run])
async def run_finished(runtime: Runtime, run: FinishedRun) -> None: ...       # Runtime(observers={"feed": run_finished})
# FinishedRun: run_id, thread_id, agent, requested_by, outcome, interrupts, error, run_summary, usage, started_at, finished_at, text, messages
# run_summary: RunSummary | None. RunSummary에는 request와 response가 있다
```

`RunObserver`는 `Runtime`을 인자로 받는다. 그래서 crate `stonetread`에 있다. core에는 실행부가 부르는
`RunFinishedHandler`가 있고, `Runtime`이 앱의 `RunObserver`를 그것으로 감싼다. 끝난 run을 보고 다음 run을 시작할 때 쓰고, observer가
`Runtime`을 따로 붙잡아 둘 필요가 없다. observer에는 이름이 있고, 끝난 run은 observer마다 따로
알린다. 계속 실패하는 observer는 1, 2, 4, .. 초로 늘려 가되 5분을 넘지 않는 간격으로 다시 부르고, run이 끝난 때부터 기본 24시간 동안 그렇게 한다(`observer_retry_for(d)`, Python `observer_retry_for=`). 그 뒤에는 그만두고 observer, run, 시도한 횟수, 마지막 오류를 대는 `ERROR` 줄 하나를 남긴다. 그 행에 `abandoned_at`을 적고, 아무도 다시 부르지 않는다. 30초 쥐는 시간을 넘겨 멈춘 알림도 실패한 시도로 센다. 합쳐진 run은 따로 알리지 않고, 합친 run이 끝날 때 한 번만 알린다. `FinishedRun`의
`text()`(Python `text`)는 끝난 응답 전체이고, `messages()`(Python `messages`)는 그 run이 thread에 더한
메시지다.

observer 안에서 `runtime.shutdown()`을 부르면 `shutdown_timeout`까지 자기를 기다린다. 끝내기는 알리고 있는 것을, 자기
것까지 기다리기 때문이다. 프로세스를 멈추고 싶은 observer는 앱에게 신호를 보낸다.

**hook의 오류.** `ResolveError`, `ContextError`, `ObserverError`, `ToolError`, `GateError`는 표시할 수 있는 무엇에서든
만들 수 있다(`?`로 `std::error::Error`를 바로 받고, `anyhow` 같은 것은 `.map_err(ToolError::from_error)?`). 반대로
`stonetread::Error`로 바뀌는 것은 `ResolveError`와 `ContextError`뿐이다(`From`). 그래서 resolver나 `ContextSource`를
부르는 시험은 `.map_err(stonetread::Error::from)?`로 쓴다. `ToolError`, `ObserverError`, `GateError`에는 맞는 오류
코드가 없어 바뀌지 않는다. observer의 오류는 시험에서 `.unwrap()`이나 `.expect(..)`로 받는다.

`ContextSource`가 실패하면 그 run은 `AGENT_SETUP_FAILED`로 실패한다. 글에 그 source와 그 오류가 있다. 지침이
빠진 채 시작하지 않는다.

들어 있는 `ContextSource`는 하나다.

**Rust**

`RecentRuns::in_threads(threads).limit(20)`은 그 thread들에서 같은 agent가 끝낸 run들의 run 요약
가운데, 이 thread에 아직 전하지 않은 것을 숨은 메시지로 돌려준다. `limit`이 한 번에 돌려주는 수를
정한다. 빈 목록이면 아무것도 더하지 않고 저장소에 묻지도 않는다.

**Python**

`RecentRuns(threads=threads, limit=20)`은 그 thread들에서 같은 agent가 끝낸 run들의 run 요약 가운데,
이 thread에 아직 전하지 않은 것을 숨은 메시지로 돌려준다. `limit`이 한 번에 돌려주는 수를 정한다.
`RecentRuns([])`는 아무것도 더하지 않는다.

## 테스트용

네트워크와 DB 없이 앱을 테스트하려고 둔다. `MemoryStore`는 저장소 계약을 메모리에서 지키고,
`ScriptedProvider`는 정해 둔 응답을 차례로 내는 모델 제공자다. agent의 `model`을 `"scripted"`로 둔다.
`ScriptedProvider`는 `stonetread::testing`(Python `stonetread.testing`)에 있고, 모델이 받은 요청을 받은
차례로 기억한다. 기억한 요청의 `instructions()`는 system 글이고 `messages()`는 그 밖의 메시지다. 구현은
`stonetread-model-provider`에 있고 `stonetread::testing`이 다시 내보낸다. 받은 요청은 `ScriptedRequest`다. 응답마다
제공자의 tool call id가 `call_0`부터 다시 시작한다. 그런 제공자가 있고, 프레임워크는 그 id를 쓰지 않는다.

| `ScriptedProvider`의 메서드 | 하는 일 |
| --- | --- |
| `then_text(..)`, `then_call(..)`, `then(reply)` | `build()` 전에 정해 두는 응답. `self`를 받는다. `then(reply)`는 어느 `Reply`든 더한다 |
| `script(model, replies)` | 모델마다 따로 된 script. agent 여럿이면 모델을 `"scripted:writer"`, `"scripted:reviewer"`처럼 나눈다 |
| `queue(reply)`, `queue_for(model, reply)` | Runtime을 만든 뒤에 더하는 응답. `&self`를 받는다 |
| `requests()`, `requests_for(model)` | 받은 요청 전부, 모델 하나가 받은 요청 |
| `remaining()` | 아직 쓰지 않은 응답의 수 |
| `overdrawn()` | script가 비어 있을 때 온 모델 요청의 수. 그 요청은 `MODEL_FAILED`로 답한다 |
| `assert_done()` | 시험의 끝에 부른다. 남은 응답, script가 비어 있을 때 온 요청, 요청이 내놓지 않은 도구를 부른 정해 둔 호출이 있으면 그것을 늘어놓으며 panic한다. `&self`를 받는다 |

**응답 하나는 `Reply`다.** `Reply::text(..)`, `Reply::call(name, args)`, `Reply::fails(error)`로 만들고(JSON이 아닌
인자는 `Reply::call_raw(name, 글)`), `.and_text(..)`, `.and_call(..)`, `.reasoning(..)`, `.in_pieces(chars)`,
`.pause_after(events, pause)`, `.fails_after(events, error)`, `.ends_early(events)`, `.usage(..)`로 모양을 정한다.
`.pause_after(events, pause)`는 그만큼의 이벤트 뒤에 응답을 멈추고, 시험이 `pause.release()`를 부를 때까지 기다린다.
"모델이 답하는 동안 사람이 쓴다"를 시험하는 도구다.

**정해 둔 응답으로 도는 시험은 `model.assert_done()`으로 끝난다.** 맞지 않으면 "the scripted model was not used as
scripted:"와 그 목록(모델마다 쓰지 않은 응답, 요청이 내놓지 않은 도구를 부른 호출)으로 panic한다. Python은 같은 글로
`AssertionError`를 던진다. 요청이 내놓지 않은 도구를 부르는 호출을 바라는 시험(엔진이 모르는 도구를 어떻게 다루는지
보는 시험)은 그 응답에 그렇다고 밝힌다: `Reply::call("no_such_tool", json!({})).allow_unoffered()`(Python
`Reply(.., allow_unoffered=True)`, 호출 하나인 응답이면 `Call(name, arguments, allow_unoffered=True)`). 그 호출은
`assert_done()`이 세지 않는다. `remaining()`과 `overdrawn()`은 읽는 것으로 남는다. Python의 `ScriptedProvider`도
그것을 갖는다(`model.remaining`과 `model.overdrawn`은 속성이다). script가 다 떨어지면 그 오류는 정해 둔 모델이
script에 있는 것보다 한 번 더 요청받았다고 말하고 그 모델의 이름을 댄다: "the scripted model `m` was asked for reply
2, but its script has 1".

같은 곳에 `run_start`와 `observers_delivered`가 있다. `run_start(agent, thread)`는
resolver를 테스트할 `RunStart`를 만들고, `observers_delivered`는 아직 알리지 않은 observer가 없어질
때까지 기다린다. 이 `Runtime`의 알리기가 한 번 실패했고 남은 행이 있으면 바로 그 observer와 그 마지막 오류를 말하는
오류(`OBSERVER_FAILED`)를 돌려준다. `shutdown()` 뒤에는 바로 돌아온다: 남은 알리기가 없으면 `Ok(())`, 있으면
`SHUT_DOWN`이다(남은 것은 다른 프로세스나, 다시 뜬 이 프로세스가 알린다). Python은 `None`, `ShutDownError`,
`ObserverFailedError`다. `tool_context(agent)`는 도구를 직접 불러 볼 `ToolContext`를 만든다(`.thread(..)`, `.run(..)`,
`.tool_call(..)`, `.requested_by(..)`, `.approved_by(..)`, `.input(..)`, `.data(..)`, `.build()`). 그 문맥으로는 질문을
남길 수 없다(`post_question`이 실패한다). `#[tool]`이 만든 도구는 `send_mail().call(tool_context("assistant").build(),
json!({..})).await`로 부른다.

`stonetread::testing`은 언제나 컴파일된다. 기능 `testing`을 켜면 시간을 옮기고 프로세스를 죽여 볼 수 있다:
`Runtime::builder().clock(offset)`과 `.manual_ticks()`, `runtime.test_control()`(쓰기 주기, 담당, 주기적인 점검, 기록
따라 읽기를 손으로 돌리고, 프로세스를 죽이거나 멈춘다). 만료, 인계, 이벤트 지우기는 이것으로만 시험할 수 있다.
`.manual_ticks()`이면 기록 따라 읽기(`EventTailer`)도 손으로 돌아서, 구독을 읽는 시험은 읽는 사이에
`runtime.test_control().tick_tail()`을 부른다.

`ScriptedToolset`도 같은 곳에 있다. 테스트용 toolset으로, 정해 둔 도구 목록을 내놓고, 불리면 정해 둔 결과를
돌려주고, 받은 호출을 기억한다(`calls()`, Python `calls`). 값싸게 복제되는 핸들이라 agent에 붙인 뒤에도
테스트가 들고 있을 수 있다. `McpToolset`과 같은 선택을 받는다: `.gate(f)`, `.idempotent([..])`,
`.account(label)`, `.account_owner(author)`(Python `gate=`, `idempotent=`, `account=`, `account_owner=`). gate를 주지
않으면 MCP toolset처럼 모든 호출이 승인을 거치고, 계정의 주인을 주면 그 사람만 승인할 수 있다. 그래서 서버 없이
toolset 도구와 그 승인, 답할 수 있는 사람을 테스트할 수 있다. 도구의 입력 schema는 `{"type": "object"}`이고,
`.returns(..)`가 없는 도구는 빈 글을 돌려준다. 목록에 없는 도구를 부르면 서버가 그 도구가 없다고 한 것과 같다
(`TOOLSET_TOOL_CHANGED`).

**Rust**

```rust
use stonetread::testing::{observers_delivered, run_start, ScriptedToolset, ScriptedProvider};

let model = ScriptedProvider::new()
    .then_call("send_mail", json!({"to": "team@example.com", "subject": "취소", "body": "..."}))
    .then_text("보냈습니다");

let notion = ScriptedToolset::new("notion")
    .tool("create_page", "Notion에 페이지를 만든다")
    .returns("create_page", json!({"url": "https://notion.example/p/1"}))
    .account("jiyoung@example.com")
    .account_owner(Author::user("jiyoung"));      // 승인은 이 사람만 한다
// agent에 .toolset(notion.clone())로 붙인다. gate가 없으니 호출은 모두 승인을 거친다

// run이 끝난 뒤
let request = &model.requests()[0];            // 모델이 받은 첫 요청
request.instructions();                        // 그 요청의 지침
request.messages();                            // 그 요청의 메시지
observers_delivered(&runtime).await?;          // observer가 모두 불릴 때까지
notion.calls();                                // toolset이 받은 호출
model.assert_done();                           // 남은 응답도, 모자란 응답도 없다

// resolver 테스트
let agent = resolver.resolve(&run_start("assistant", &thread)).await.map_err(stonetread::Error::from)?;
```

**Python**

```python
from stonetread.testing import Call, ScriptedToolset, ScriptedProvider, Text, observers_delivered, run_start

model = ScriptedProvider([
    Call("send_mail", {"to": "team@example.com", "subject": "취소", "body": "..."}),
    Text("보냈습니다"),
])

notion = ScriptedToolset(
    "notion",
    tools={"create_page": "Notion에 페이지를 만든다"},
    results={"create_page": {"url": "https://notion.example/p/1"}},
    account="jiyoung@example.com",
    account_owner="user:jiyoung",              # 승인은 이 사람만 한다
)
# Agent(..., toolsets=[notion])로 붙인다. gate가 없으니 호출은 모두 승인을 거친다

# run이 끝난 뒤
request = model.requests[0]                    # 모델이 받은 첫 요청
request.instructions, request.messages         # 그 요청의 지침과 메시지
await observers_delivered(runtime)             # observer가 모두 불릴 때까지
notion.calls                                   # toolset이 받은 호출

# resolver 테스트
agent = await resolver.resolve(run_start("assistant", thread))
```

## Python에서 구현할 수 있는 것

넷이다: 도구, `AgentResolver`, `ContextSource`, `RunObserver`. 모델 제공자, 저장소, 압축기는 Rust로만
구현하고 Python에서는 설정으로 고른다. 결정 Q로 앱은 `Runtime`에 함수 둘, 앱의 gate와 `may_answer`도 준다. 둘
다 Python으로 쓸 수 있다. 스킬과 toolset도 Python에서는 설정으로 주고, toolset의 인증 정보 resolver와 gate 함수는
Python 함수다. `Toolset` trait을 Python으로 새로 구현하는 것은 넣지 않는다. Python 앱은 Python 도구로 같은 일을
할 수 있다.

## 한도

저장소가 담을 수 있는 값의 한도는 [저장부](storage.md#값의-한계)에 있다. 넘는 값은 만드는 쪽이나 저장소가
`INVALID_ARGUMENT`(id는 `INVALID_ID`)로 받지 않는다. 실행부는 앱이 만나는 몇 가지를 받지 않는 대신 자른다.

| 무엇 | 한도 | 넘으면 |
| --- | --- | --- |
| 도구의 결과 | agent의 `tool_result_limit`. 기본 128 KiB, 많아야 1 MiB | 앞을 남기고 글자의 경계에서 자르고, 끝에 "[Cut: the result was {n} bytes; only the first {kept} bytes are kept.]"를 적는다. 모델이 더 있었다는 것을 안다. 자르기 전의 결과는 어디에도 남지 않는다 |
| 오류의 글(run, 호출, observer의 `last_error`) | 65,535바이트 | 글자의 경계에서 자르고 "…"로 끝낸다. 글 때문에 쓰기가 거절되지 않는다 |
| 모델의 답(글이나 생각) | 16 MiB | 그 메시지를 `incomplete`로 닫고 run은 `MODEL_FAILED`로 실패한다 |
| 모델이 낸 인자 | 16 MiB, JSON은 100단계 | 인자를 `{}`로 저장하고 그 호출은 인자의 오류로 실패한다 |
| 앱이 만든 run 요약 | 16 MiB | 자르고 "…"로 끝낸다 |
| 저장소의 시계에 더하는 시간 | 1,000년 | 가장 긴 값으로 보고 경고를 남긴다 |
| run 요청의 본문(`agui::Input`) | 16 MiB | 413. route가 `agui::InputLimit`으로 바꾼다 |
| 모델이 받는 도구 이름(서버 도구, 클라이언트 도구, toolset 도구의 전체 이름) | 1~64자의 `A-Z`, `a-z`, `0-9`, `_`, `-`, 첫 글자는 영문자나 `_` | 서버 도구와 클라이언트 도구는 `INVALID_ARGUMENT`. toolset 도구는 빠지고 경고 하나가 남는다. 저장소는 모델이 쓴 호출의 이름을 128자까지 그대로 담는다 |
| toolset 도구의 입력 schema | object schema, 32단계, JSON으로 64 KiB | 그 도구는 빠지고 toolset, 도구, 까닭을 대는 경고 하나가 남는다 |
| toolset 도구의 설명 | 16 KiB | 글자의 경계에서 자르고 " [Cut: the description was {n} bytes.]"로 끝낸다 |
| MCP 목록 하나 | 도구 1000개, 도구 정의 8 MiB(JSON으로), 100쪽 | 그 목록은 읽지 못한 것이다(`TOOLSET_UNAVAILABLE`). 마지막 목록을 쓰지 않는다 |
| MCP 도구의 결과, 고르지 않은 도구의 수 | 64 KiB, 64개 | 자르고 잘랐다고 적는다. 앞의 64개를 쓰고 경고를 남긴다([스킬과 toolset](skills-and-toolsets.md#규칙)) |

## 오류

| 코드 | 언제 |
| --- | --- |
| `INVALID_ID` | id가 공백 없는 인쇄할 수 있는 ASCII(graphic) 1~128자가 아니다. 공백을 받지 않는 것은 `ascii_bin`의 비교가 끝의 공백을 무시해 `t-1`과 `t-1 `이 unique 키에서 부딪치기 때문이다 |
| `INVALID_ARGUMENT` | 만드는 쪽이 받지 않는 값을 주었다: `Agent::build()`의 규칙, 누구와 어디를 밝히지 않은 `NewGrant`, id의 규칙에 맞지 않는 기억의 키나 255자를 넘는 계정, 규칙에 맞지 않는 `Skill::from_dir`, 모델이 받는 도구 이름이 아닌 서버 도구나 클라이언트 도구의 이름, object schema가 아닌 서버 도구의 입력 schema, 규칙에 맞지 않는 toolset 이름, 이름표(`.account`) 없이 `.credentials(f)`를 준 toolset, `.timeout(Duration::ZERO)`, 빈 `.client_info` 이름, 고정 헤더의 `Authorization`, 유한하지 않거나 0 이하인 속도, 이름이 규칙에 맞지 않는 사용자 정책, 기다리지 않는 질문에 `approve`나 `reject`로 답하기, 클라이언트 도구의 질문에 `Answer`로 답하기, 승인이나 `retry`에 `Answer::reply`로 답하기, 입력을 묻는 질문(gate가 물은 입력, 기다리는 `ask_user`)에 `Answer::approve`로 답하기, tool 메시지의 id가 그 thread의 다른 메시지의 것인 클라이언트 도구의 결과, 저장소의 한도를 넘는 값([저장부](storage.md#값의-한계): 64자를 넘는 모델 제공자의 이름, 48바이트를 넘는 이벤트 종류, 16 MiB를 넘는 payload, 100단계보다 깊은 JSON, 저장소가 담지 못할 만큼 긴 시간). 데이터베이스가 결코 담지 못할 데이터는 `STORE_FAILED`가 아니고 이것이라 아무도 다시 하지 않는다 |
| `THREAD_NOT_FOUND`, `RUN_NOT_FOUND` | 없는 것을 가리켰다 |
| `QUESTION_NOT_PENDING` | 이미 닫혔거나 없는 질문에 `answer()`로 답했다 |
| `TOOL_CALL_NOT_FOUND` | 클라이언트 도구의 결과가 그 thread에 없는 호출을 가리켰다 |
| `THREAD_ARCHIVED` | 보관한 thread에 run을 시작하거나, 메시지를 더하거나, 답했다 |
| `THREAD_DELETED` | 지운 thread에 run을 시작했다 |
| `AGENT_NOT_FOUND` | 그 키의 agent가 없거나 resolver가 찾지 못했다. 고정된 agent도 resolver도 없을 때도 이것이다 |
| `AGENT_SETUP_FAILED` | agent를 조립하지 못했다: resolver가 "찾지 못했다" 밖의 이유로 실패했거나, `ContextSource`가 실패했다. 글에 그 까닭(그 source와 그 오류)이 있다. run은 실패로 끝난다 |
| `MODEL_FAILED` | 모델 제공자가 실패했다 |
| `STORE_FAILED` | 저장소가 실패했다 |
| `TOO_MANY_STEPS` | agent loop가 `max_steps`를 넘었다 |
| `TOO_MANY_ATTEMPTS` | run을 맡은 쪽의 실패(담당 기한이 지났거나, 본문이 panic해 내려놓았다)가 `max_attempts`에 닿았다. `shutdown`에서 넘긴 것은 세지 않는다. run은 실패로 끝나고 `RUN_ERROR`가 나간다 |
| `INTERNAL` | 실행부 자신의 잘못이다: 저장소가 받지 않은 쓰기(글은 `a write was refused: {code}: {message}`), 오류 없이 실패한 본문, 실행부가 읽지 못하는 저장된 값(저장된 모양이 다시 읽히지 않는 답 같은 것). run은 실패로 끝나고 `RUN_ERROR`가 나간다 |
| `SHUT_DOWN` | 이 `Runtime`은 끝났다(`shutdown()`이 돌아왔다). 그 부름은 실행부가 있어야 한다. 다른 프로세스나, 다시 뜬 이 프로세스가 맡는다. HTTP 서버라면 503으로 바꾼다([끝내기](#끝내기)) |
| `OBSERVER_FAILED` | 시험의 `observers_delivered`가 돌려준다: observer에 알리는 것이 실패했다. 글에 그 observer와 마지막 오류가 있다 |
| `SKILL_NOT_FOUND` | run에 고른 스킬이 그 agent에 없다. run은 시작할 때 실패한다 |
| `TOOLSET_UNAUTHORIZED` | toolset 서버가 인증 정보를 받지 않았다. 401이면 앱에게 한 번 더 물은 뒤에도 거절됐다. 403이면 다시 묻지 않는다: 계정은 알아보았고 그 권한이 없다 |
| `TOOLSET_UNAVAILABLE` | 연결이 안 되어 호출을 아예 보내지 못했다. 그 호출은 일어나지 않았고, 모델이 이 오류를 본다. 보낸 뒤에 시간 안에 답이 없거나 연결이 끊겼으면 이 오류가 아니고 결과를 모르는 호출(`unknown`)이다. 앱의 인증 정보 함수가 오류를 냈을 때와, 승인된 호출을 다시 볼 때 그 run이 toolset의 목록을 읽지 못했을 때도 이것이다 |
| `TOOLSET_TOOL_CHANGED` | run이 시작할 때 고정한 toolset 도구가 없어졌거나 바뀌었다. 호출 중에 서버가 그 도구가 없다고 했거나, 승인된 호출을 실행하기 직전에 다시 보니 도구가 없거나 입력 schema가 달랐다 |
| `TOOLSET_ACCOUNT_CHANGED` | 승인한 뒤에 toolset의 계정이 바뀌었다. 호출은 보내지 않았다 |
| `TOOL_NAME_CONFLICT` | toolset 도구의 전체 이름이 서버 도구나 클라이언트 도구의 이름과 같다. run은 시작할 때 실패한다 |
| `ANSWER_NOT_ALLOWED` | 이 사람은 이 질문에 답할 수 없다. 아무것도 저장되지 않았다 |
| `REMEMBER_NOT_OFFERED` | 기억하게 내놓지 않은 질문에 "계속"이나 "항상"으로 답했다. 거절에 기억을 붙이거나, 승인이 아닌 질문에 붙여도 이것이다 |

Rust는 `stonetread::Error`와 `error.code()`, Python은 `StoneTreadError`의 하위 클래스다. Rust의
`ErrorCode`의 변형은 코드를 PascalCase로 쓴 이름이다(`InvalidArgument`, `QuestionNotPending`, `ToolCallNotFound`,
`AgentNotFound`, `AgentSetupFailed`, `TooManyAttempts`, `ThreadArchived`, `ThreadDeleted`, `SkillNotFound`, `ToolsetUnauthorized`,
`ToolsetUnavailable`, `ToolsetToolChanged`, `ToolsetAccountChanged`, `ToolNameConflict`, `AnswerNotAllowed`, `RememberNotOffered`,
`Internal`, `ShutDown`, `ObserverFailed`, …). Python의 하위 클래스는 거기에 `Error`를 붙인다(`QuestionNotPendingError`, `ToolCallNotFoundError`,
`AgentNotFoundError`, `TooManyAttemptsError`, `ThreadArchivedError`, `ThreadDeletedError`, `SkillNotFoundError`,
`ToolsetUnauthorizedError`, `ToolsetUnavailableError`, `ToolsetToolChangedError`,
`ToolsetAccountChangedError`, `ToolNameConflictError`, `AnswerNotAllowedError`, `RememberNotOfferedError`, `InternalError`,
`ShutDownError`, `ObserverFailedError`, …).

- 기다리는 질문이 열려 있는 thread에서도 `run()`은 실패하지 않는다. 그 run은 줄을 서서 기다린다.
- 같은 호출에 클라이언트 도구의 결과가 두 번 오면 먼저 온 것만 받고 뒤의 것은 무시한다.
- thread는 클라이언트 도구의 결과를 `client_tool_timeout`(기본 60초)만큼 기다린다. 이 시계는 thread에 열린
  interrupt가 없는 동안에만 간다. interrupt가 생기면 멈추고, 마지막 interrupt가 답으로든 중지로든 닫히면 처음부터
  다시 간다. 시간이 지나면 그 호출은 `expired`가 되고, run은 새로 줄 서지 않는다. 그 agent의 다음 run이 그 호출의
  결과로 화면이 제때 결과를 보내지 않았다(실행됐는지는 모른다)는 것을 적고 읽는다. 그 뒤에 온 결과는 무시한다.
- 이미 닫혔거나 없는 질문을 가리키는 답 메시지가 요청에 오면 보통 메시지로 저장한다. `resume`의 항목이 닫힌 질문을
  가리키면 그 항목만 건너뛰고(`received.skipped_answers`) 나머지를 처리한다. 요청은 실패하지 않는다.
- toolset의 오류 넷(`TOOLSET_*`)은 그 도구 호출의 오류로 적힌다.
- `ANSWER_NOT_ALLOWED`와 `REMEMBER_NOT_OFFERED`는 `answer()`나 `receive`, `respond`가 돌려주는 오류이고, 그 답은 받지 않는다.
  둘 다 그 요청의 것은 메시지까지 아무것도 저장되지 않는다. HTTP 서버라면 앞의 것을 403으로, 뒤의 것을 400으로
  바꾼다.
- gate가 거절한 호출은 오류 코드가 없다. tool call의 상태가 `denied`이고, 이유가 그 호출의 결과로 모델에게 간다.

## 비용이 드는 곳

- **확장점마다 어댑터와 양쪽 테스트가 든다.** 그래서 Python에서 구현할 수 있는 것을 넷으로 둔다.
- **비동기를 잇는 부분.** Rust의 실행기가 Python 코루틴인 도구를 부르고 기다려야 한다. 이벤트
  루프, 중지의 전달, 예외를 `ToolError`로 바꾸는 일이 여기에 있다. `pyo3-async-runtimes`가 해
  주지만 직접 테스트해야 하고, 아직 한 줄도 해 보지 않았다.
- **GIL.** 엔진은 GIL 밖에서 돈다. Python 도구가 CPU를 오래 쓰면 그동안 다른 Python 도구가
  기다린다.
- **HTTP.** Python 앱은 FastAPI 같은 서버를 쓰고, StoneTread는 SSE 바이트를 내는 `runtime.sse(...)`를
  준다([결정 E](decisions.md)).
- **배포.** 플랫폼마다 wheel을 만든다(maturin).
- **문서와 예제가 두 벌이다.** 예제가 두 언어를 나란히 보여 주는 이유다.

둘을 묶는 방법은 두 가지다. 개념을 정할 때 두 언어의 표기를 나란히 적고, 한쪽에서 쓸 수 없으면
다시 정한다. 그리고 같은 시나리오를 두 API로 돌리는 테스트를 둔다.

바인딩은 PyO3로 쓰고 그 위에 얇은 Python 층(데코레이터, 타입 힌트에서 스키마 만들기, 타입
스텁)을 둔다.
