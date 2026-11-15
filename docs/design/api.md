# Rust와 Python API

공개 API의 표면. Rust와 Python에서 같은 이름으로 같은 일을 한다.

> **설계 스케치.** 아직 구현되지 않았다. [사용 예제](../examples/quickstart.md)를 쓰면서 정한 표면이고,
> 예제는 모두 이 문서를 따른다.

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

## `Runtime`

앱이 들고 있는 것은 이것 하나다. 저장소, 모델 제공자, agent, 뒤에서 도는 일(이벤트 묶어 쓰기,
담당 기한 미루기, 버려진 run 인계받기)을 갖는다. 값싸게 복제되는 핸들이다.

**Rust**

```rust
let runtime = Runtime::builder()
    .store(MysqlStore::connect(&url).await?)        // 또는 MemoryStore::new()
    .model_provider(qwen_cloud()?)                  // 여러 번 부를 수 있다
    .agent(agent)                                   // 고정된 agent. 여러 번 부를 수 있다
    .agent_resolver(resolver)                       // 또는 run마다 조립하는 AgentResolver
    .observer("feed", Feed::new(db))                // 이름을 붙인 RunObserver. 여러 번 부를 수 있다
    .data(app_state)                                // 도구가 cx.data::<T>()로 꺼낸다
    .gate(app_gate)                                 // 모든 도구 호출이 지나가는 앱의 gate. 조이기만 한다
    .may_answer(may_answer)                         // 질문에 답할 수 있는 사람. 주지 않으면 기본 규칙
    .context_policy(ContextPolicy::default())       // agent가 덮어쓰는 기본값
    .output_speed(OutputSpeed::Unlimited)           // run, agent, 모델이 덮어쓰는 기본값
    .lease_duration(Duration::from_secs(15))
    .flush_interval(Duration::from_millis(100))
    .worker_name("pod-1")                           // run을 맡은 프로세스로 적히는 이름(lease_owner)
    .max_concurrent_runs(64)                        // 이 프로세스가 함께 돌리는 run의 수
    .max_attempts(5)                                // run을 맡을 수 있는 횟수. 넘으면 실패로 끝낸다
    .client_tool_timeout(Duration::from_secs(60))   // 클라이언트 도구의 결과를 기다리는 시간
    .shutdown_timeout(Duration::from_secs(20))      // shutdown이 run마다 다음 단계의 저장을 기다리는 시간(실행 중인 도구 포함)
    .build()
    .await?;
```

**Python**

```python
runtime = Runtime(
    store=MysqlStore(url),                       # 또는 MemoryStore()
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
    max_attempts=5,                              # run을 맡을 수 있는 횟수. 넘으면 실패로 끝낸다
    client_tool_timeout=60.0,                    # 클라이언트 도구의 결과를 기다리는 시간
    shutdown_timeout=20.0,                       # shutdown이 run마다 다음 단계의 저장을 기다리는 시간(실행 중인 도구 포함)
    handle_signals=True,                         # SIGTERM, SIGINT를 받으면 바로 끝내기를 시작한다
)
await runtime.start()                            # 또는 async with Runtime(...) as runtime:
```

설정과 기본값이다. 위의 예는 기본값을 그대로 적었다.

| 설정 | 기본값 | 하는 일 |
| --- | --- | --- |
| `lease_duration` | 15초. 5초마다 담당 기한을 뒤로 미룬다 | 담당 기한의 길이. 맡은 pod가 이 시간 안에 기한을 미루지 않으면 다른 pod가 run을 인계받는다 |
| `flush_interval` | 100ms | 쓰기 주기. 모아 둔 이벤트를 DB에 쓰고 다른 pod의 기록을 따라 읽는 주기다 |
| `max_concurrent_runs` | 64 | 이 프로세스가 함께 돌리는 run의 수. 줄 선 run을 시작하거나 인계받는 것도 이 안에서다 |
| `max_attempts` | 5 | run을 맡을 수 있는 횟수. 넘으면 `TOO_MANY_ATTEMPTS`로 실패하고 `RUN_ERROR`가 나간다 |
| `shutdown_timeout` | 20초 | `shutdown`이 run마다 다음 단계의 저장을 기다리는 시간. 실행 중인 도구도 여기에 든다. Kubernetes의 유예 시간(기본 30초)보다 짧아야 한다([운영](../examples/operations.md)) |
| `client_tool_timeout` | 60초 | 클라이언트 도구의 결과를 기다리는 시간. 지나면 호출이 `expired`가 되고 "화면이 답하지 않았다"가 그 호출의 결과가 된다. 이 시계는 thread에 열린 interrupt(기다리는 승인, 입력, `retry`)가 없는 동안에만 간다. interrupt가 생기면 멈추고(`expires_at`이 비워진다), 마지막 interrupt가 닫히면 처음부터 다시 간다. 표준 클라이언트는 interrupt에 모두 답하기 전에는 아무것도 보내지 않기 때문이다 |
| `question_timeout` | 없다 | 질문을 묻는 코드가 `.expires_in(d)`를 주지 않았을 때 쓰는 만료 시간. 주지 않으면 질문은 만료되지 않는다 |

**Rust**

| 하는 일 | Rust |
| --- | --- |
| AG-UI 요청을 받는다 | `receive(&thread, &request, &by) -> Received` |
| run을 시작한다 | `run(RunRequest) -> RunHandle` |
| 다른 run이 끝난 뒤에 시작하게 한다 | `run(RunRequest::new(..).starts_after(run_id)) -> RunHandle` |
| run 없이 메시지를 더한다 | `append(&thread, messages) -> u64` |
| 질문에 답한다 | `answer(&thread, answers, &by) -> RunHandle` |
| 클라이언트 도구의 결과를 낸다 | `submit_tool_results(&thread, results) -> Vec<RunHandle>` |
| 멈춘다 | `cancel(&run)`, `cancel_thread(&thread)` |
| thread를 구독한다 | `subscribe(&thread, Subscribe) -> Subscription` |
| 같은 것을 SSE로 싣는다 | `agui::sse(subscription)` (axum 응답) |
| 사람이 보는 대화를 읽는다 | `snapshot(&thread) -> ThreadSnapshot` |
| 저장된 메시지를 숨은 것까지 모두 읽는다 | `stored_messages(&thread) -> Vec<StoredMessage>` |
| thread의 마지막 이벤트 순번 | `last_event_seq(&thread) -> u64` |
| 여러 thread가 움직였는지 지켜본다 | `watch(threads) -> ThreadWatch` |
| run 요약을 찾는다 | `run_summaries(RunSummaryQuery) -> Vec<RunSummary>` |
| 기억한 승인을 읽는다 | `grants(GrantQuery) -> Vec<Grant>` |
| 질문 없이 기억한 승인을 넣는다 | `grant(NewGrant) -> Grant` |
| 기억한 승인을 거둔다 | `revoke_grant(grant_id, &by)` |
| thread를 보관한다 | `archive_thread(&thread)` |
| thread를 지운다 | `delete_thread(&thread)` |
| 끝낸다 | `shutdown()` |

**Python**

| 하는 일 | Python |
| --- | --- |
| AG-UI 요청을 받는다 | `receive(thread, request, by=…) -> Received` |
| run을 시작한다 | `run(thread, agent, messages=…, client_tools=…, requested_by=…, run_id=…, starts_after=…, skills=…) -> RunHandle` |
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
| run 요약을 찾는다 | `run_summaries(agent=…, threads=…, limit=…) -> list[RunSummary]` |
| 기억한 승인을 읽는다 | `grants(granted_by=…, …) -> list[Grant]` |
| 질문 없이 기억한 승인을 넣는다 | `grant(agent, key, account=…, granted_by=…) -> Grant` |
| 기억한 승인을 거둔다 | `revoke_grant(grant_id, by=…)` |
| thread를 보관한다 | `archive_thread(thread)` |
| thread를 지운다 | `delete_thread(thread)` |
| 끝낸다 | `shutdown()` |

모두 `async`다. Rust는 `stonetread::Result<T>`를 돌려주고, Python은 예외를 던진다.

- `answer()`는 답을 읽을 run의 handle을 돌려준다. 기다리는 질문이면 그 agent의 줄 선 run 가운데 물은
  run과 시킨 사람이 같은 것이고, 없으면 만든다. 기다리지 않는 질문의 답은 그 agent의 run 가운데 시킨 사람이
  물은 run과 같은 run이 읽는다: 물은 run이 아직 돌고 있으면 그 run, 아니면 그 시킨 사람의 도는 run, 아니면 그
  시킨 사람의 줄 선 run, 아니면 물은 run을 이어 가는 새 run이다. 다른 사람이 시킨 run은 읽지 않는다(결정 I). 기다리지 않는 질문에 `answer()`로 답하면
  프레임워크가 답한 사람의 메시지를 만들어 thread에 넣는다. 답한 사람(`by`)이 그 질문에 답할 수 없으면
  `ANSWER_NOT_ALLOWED`이고 아무것도 저장하지 않는다([권한](#권한)).
- `starts_after(run_id)`를 준 run은 그 run이 끝난 뒤에만 시작한다. 승인으로 끝난 run은 그 일이 끝까지
  이어진 뒤에야 끝난 것으로 본다. 한 메시지가 부른 두 번째 agent가, 첫 agent가 승인을 기다리는 동안에도
  첫 agent의 응답을 읽고 답하게 하려는 것이다([결정 H](decisions.md)).
- `cancel(run)`과 `cancel_thread`는 run을 멈추고, 그 run의 열린 질문(기다리는 것과 기다리지 않는 것)을
  `cancelled`로 닫고, `awaiting_approval`, `awaiting_client`, `approved`인 호출을 `cancelled`로 둔다. 승인된 호출은
  중지 뒤에 실행되지 않는다. `cancel_thread`는 도는 run과 줄 선 run을 모두 멈춘다. 질문에서 끝난 run(`interrupted`,
  또는 클라이언트 도구 호출이 열린 채 `succeeded`)도 `cancel(run)`할 수 있다. 질문과 호출은 같은 식으로 닫히고
  run의 상태는 그대로다. 알려진 한계가 하나 있다: 중지 직전에 성공한 run의 observer가 그 뒤에 새 run을 시작할
  수 있다.
- **아무도 제때 답하지 않은 질문 가운데 도구 호출을 실행하게 하는 것**(승인, `retry`)은 규칙이 하나다. 질문과 호출이
  `expired`가 되고, 모델이 그것을 받으며, 그 agent의 run이 줄에 서서 이어 간다. 승인이면 승인이 만료되어 실행하지
  않았다는 것을, `retry`면 결과를 모르고, 다시 실행할지 아무도 답하지 않았고, 다시 실행하지 않았다는 것을 받는다.
- `snapshot`은 사람이 보는 대화다. 아직 답이 없는 질문(`pending_questions`, 항목은 `PendingQuestion`)도 들어 있다. `stored_messages`는
  숨은 메시지까지 저장된 메시지 전부이고, 메시지마다 `seq`, `visible`, `for_agent`가 있다.
- `watch`가 돌려주는 `ThreadWatch`는 움직인 thread마다 `ThreadUpdated`를 낸다.
- 보관한 thread에서는 run이 시작하지 않는다(`THREAD_ARCHIVED`). 지운 thread는 내용이 지워지고 행만
  남아, 그 키를 다시 쓰지 못한다(`THREAD_DELETED`).

### AG-UI 요청 받기

`receive`는 AG-UI 요청 하나를 통째로 받는다. 그래서 요청에 든 것을 하나도 놓치지 않는다. 저장하는 것은
셋이다.

- 질문에 대한 답. 기다리는 질문의 답은 요청의 `resume`으로 오고, 기다리지 않는 질문의 답은
  `metadata.stonetread.questionId`가 붙은 사람의 메시지로 온다.
- 결과를 기다리던 클라이언트 도구 호출의 결과.
- 사람의 새 메시지.

클라이언트가 보낸 목록의 다른 메시지는 무시한다. 이미 닫힌 질문을 가리키는 메시지는 보통 메시지로
저장하고, 요청을 실패시키지 않는다. `resume`의 항목이 더는 열려 있지 않은 질문을 가리키면 그 항목만 건너뛰고
요청의 나머지를 처리한다. 건너뛴 것은 `received.skipped_answers`에 있다. 새 메시지에 어느 agent가 답할지는 정하지 않는다. 그것은 앱이
`received.messages`를 보고 정한다.

**질문의 답은 `answer()`와 같은 확인을 지난다.** 답마다 이 순서로 본다: 질문이 열려 있는가, 답한 사람(`by`)이
답할 수 있는가(기본 규칙이나 앱의 `may_answer`), 기억이 내놓아졌는가. 열려 있지 않은 질문의 `resume` 항목은
건너뛴다. `ANSWER_NOT_ALLOWED`와 `REMEMBER_NOT_OFFERED`는 요청 전체를 받지 않는다. 그 요청의 메시지도 저장하지
않는다. 절반만 저장된 요청은 생기지 않는다. `answer()`는 열려 있지 않은 질문에 계속 `QUESTION_NOT_PENDING`을
돌려준다. 기억하게 내놓은 승인에는
`resume`에 `{"approved": true, "remember": "thread"}`처럼 기억할 범위가 실려 온다. 클라이언트 도구의 결과는 이
확인을 지나지 않는다.

`Received`의 필드는 두 언어에서 이름이 같다.

| 필드 | 담는 것 |
| --- | --- |
| `messages` | 저장한 새 사람 메시지 가운데 질문의 답이 아닌 것. 글쓴이와 그 이름은 `by`에서 온다. 누가 답할지는 앱이 정한다 |
| `answers` | 기다리지 않는 질문의 답으로 읽은 메시지. 물은 agent에게 프레임워크가 이미 전했다 |
| `client_tools` | 화면이 내놓은 도구 |
| `continued` | 이 요청이 질문에 답했거나 클라이언트 도구의 결과를 실어 와서 줄에 세운 run의 handle. 둘이 한 요청에 함께 올 수 있다 |
| `skipped_answers` | 더는 열려 있지 않은 질문을 가리켜서 건너뛴 `resume`의 항목 |

run 요청은 클라이언트가 가진 위치(`after`)를 함께 받는다. 응답 스트림은 그 다음부터 시작하고, 위치가
없으면 `join`으로 시작한다. 서버의 run 요청 처리는 이렇게 된다.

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
`receive`와 `run`을 부르는 것은 같다.
[도는 run에 온 입력과 기다리지 않는 질문](mid-run-input.md#일하는-중에-화면이-보내는-방법)에 있다.

`append`, `answer`, `submit_tool_results`, `last_event_seq`는 AG-UI 요청을 받지 않는 앱을 위해 그대로
둔다.

### 끝내기

`shutdown()`은 HTTP 서버가 멈추기 전에 부른다. 이 프로세스의 구독을 끝내므로 열려 있던 SSE 응답이
끝난다.

**Rust**

```rust
axum::serve(listener, router)
    .with_graceful_shutdown(async move {
        shutdown_signal().await;
        runtime.shutdown().await;
    })
    .await?;
```

**Python**

uvicorn은 열린 연결이 닫힌 뒤에야 lifespan을 나간다. 그래서 `async with Runtime(...)`을 나가는
것으로는 SSE 응답을 끝내기에 늦다. Python의 `Runtime`은 `handle_signals=True`를 받는다. SIGTERM이나
SIGINT를 받으면 바로 끝내기를 시작하고(구독을 끝내고, 그다음 남은 일을 마친다), 그 뒤에 원래의
처리기가 돌게 한다.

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
    .context_policy(ContextPolicy { /* ... */ })
    .output_speed(OutputSpeed::chars_per_sec(40))
    .max_steps(20)
    .read_messages_while_running(true)         // 기본값. 일하는 중에 같은 사람이 보낸 메시지를 다음 단계에서 읽는다
    .build()?;
```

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
| 기억하게 내놓기 | `Gate::approval(msg).remember(key)`. 누가 시킨 일에든 맞게 하려면 `.any_requester()`를, 기억한 승인의 수명을 정하려면 `.remember_expires_in(d)`를 더한다 |
| 만료 | `Gate::approval(..).expires_in(d)`, `Gate::input(..).expires_in(d)`, `Question::new(..).expires_in(d)`. 주지 않으면 `Runtime`의 `question_timeout` |
| 기다리지 않고 묻는다 | `cx.post_question(Question::new("...").choices([...])).await?`. 질문을 남기고 바로 돌아온다. 돌려받는 것의 `id`가 질문의 id다 |
| 도구가 읽는 것 | `cx.thread_id()`, `cx.run_id()`, `cx.agent()`, `cx.requested_by()`, `cx.approved_by()`, `cx.tool_call_id()`, `cx.data::<T>()` |
| 실패 | `Err(ToolError::new("..."))` |
| 들어 있는 도구 | `stonetread::tools::ask_user()`. 모델이 부를 때 `wait`를 고른다. `.always_wait()`, `.never_wait()`로 고정한다 |

**Python**

| | Python |
| --- | --- |
| 실행 전 판단 | `Gate.open()`, `Gate.approval(msg)`, `Gate.input(msg, schema)`, `Gate.deny(reason)`. 승인과 입력은 기다리는 질문이다 |
| 기억하게 내놓기 | `Gate.approval(msg, remember=key)`. 누가 시킨 일에든 맞게 하려면 `any_requester=True`를, 기억한 승인의 수명을 정하려면 `remember_expires_in=`을 더한다 |
| 만료 | `Gate.approval(.., expires_in=…)`, `Gate.input(.., expires_in=…)`, `post_question(.., expires_in=…)`. 주지 않으면 `Runtime`의 `question_timeout` |
| 기다리지 않고 묻는다 | `await ctx.post_question("...", choices=[...])`. 질문을 남기고 바로 돌아온다. 돌려받는 것의 `id`가 질문의 id다 |
| 도구가 읽는 것 | `ctx.thread_id`, `ctx.run_id`, `ctx.agent`, `ctx.requested_by`, `ctx.approved_by`, `ctx.tool_call_id`, `ctx.data` |
| 실패 | 예외를 던진다 |
| 들어 있는 도구 | `stonetread.tools.ask_user()`. 모델이 부를 때 `wait`를 고른다. `ask_user(wait=True)`나 `ask_user(wait=False)`로 고정한다 |

매크로 없이도 만들 수 있다: `Tool::function(name, description, schema, f)`.

**gate.** `Gate::deny(reason)`이면 호출은 실행되지 않고 사람에게 묻지도 않는다. 이유가 그 호출의 결과로 모델에게
가고 run은 계속된다. 도구의 gate는 인자만 보는 동기 함수다. 도구의 gate 다음에 앱의 gate(`Runtime`의
`.gate(f)`)가 불리고, 더 엄한 쪽이 이긴다. 승인된 호출은 실행 직전에 gate 둘을 저장된 인자로 다시 부르고, 그때
통과하는 것은 거절뿐이다. `cx.approved_by()`는 승인으로 실행되면 답한 사람, 기억한 승인으로 실행되면 그 승인을 준
사람이고, gate가 열었으면 없다. 자세한 것은 [권한](#권한)에 있다.

**기다리는 질문과 기다리지 않는 질문.** 기다리는 질문(`wait=true`, `Gate::input`, 승인, `retry`)이면 run은
interrupt로 끝나고, 그 agent의 줄 선 run은 답이 올 때까지 시작하지 않는다. 기다리지 않는 질문
(`wait=false`, `cx.post_question`)이면 도구 호출은 "물었다"로 바로 성공하고 run은 계속한다. 답은 그 agent의 run
가운데 시킨 사람이 물은 run과 같은 run이 읽는다: 물은 run이 아직 돌고 있으면 그 run의 다음 단계, 아니면 그
시킨 사람의 도는 run, 아니면 그 시킨 사람의 줄 선 run, 아니면 물은 run을 이어 가는 새 run이다. 다른 사람이
시킨 run은 읽지 않는다. `ask_user(wait=false)`는 질문, "물었다"라는 결과, 카드를 한 트랜잭션에 쓴다.
`cx.post_question`은 질문과 카드를 한 트랜잭션에 쓰고, 도구의 결과는 도구가 돌아올 때 쓴다. 그 사이에
프로세스가 죽으면 질문은 열린 채 남고 호출은 보통의 규칙대로 `unknown`이 된다. 도구가 n번째로 묻는 질문의 키는
`<tool call 키>:q<n>`이라서, 다시 실행된 도구가 같은 순서로 물으면 같은 질문을 두 번 만들지 않는다. 질문은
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
    .skill(Skill::new("tone", "답하는 말투", "존댓말로 짧게 답한다.").preload())   // 지침에 미리 싣는다
    .skill(Skill::lazy("release", "릴리스를 내는 방법", move || db.skill_body("release")))   // 본문은 읽을 때 가져온다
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
  않으면 그 스킬 전체를 거절한다.
- **`Skill::new(name, description, body)`**(Python `Skill(name, description, body)`)는 코드로 만든 스킬이다.
  `.preload()`(Python `preload=True`)를 주면 본문이 지침에 미리 실린다. 미리 실린 스킬은 본문이 이미
  지침에 있으므로 목록에 다시 싣지 않는다.
- **`Skill::lazy(name, description, loader)`**(Python `Skill(name, description, load=...)`)는 본문을 읽을 때
  `loader`로 가져온다. 앱의 저장소에 둔 스킬에 쓴다. 딸린 파일이 없어서 `read_skill`의 `files`는 비어 있다.
- **agent에는 `.skill(..)`나 `.skills([..])`**(Python `skills=[..]`)로 붙인다. 한 agent에 같은 이름의 스킬이
  둘이면 오류다. 스킬의 이름은 `name()`(Python `.name`)으로 읽는다.
- **사람이 고른 스킬**은 `RunRequest::new(..).skill(name)`(Python `run(.., skills=[..])`)으로 준다. 그 스킬의
  본문이 그 run의 지침에 들어간다. 그 agent가 가진 스킬만 되고, 메시지는 바뀌지 않는다. 없는 스킬을 고르면
  그 run은 시작할 때 `SKILL_NOT_FOUND`로 실패한다. 스킬의 목록은 agent를 조립해야 나오므로 `run()`을 부를
  때에는 확인할 수 없다.
- **모델이 받는 도구는 둘이다.** `read_skill(name)`은 JSON 객체 `{"name", "body", "files", "fingerprint"}`를
  돌려준다. 본문, 읽을 수 있는 글 파일의 목록, 읽은 판의 지문이다. run이 시작한 뒤에 그 스킬이 바뀌었으면
  `"changed_since_start": true`가 붙고 지금의 본문이 온다. `read_skill_file(name, path)`는 그 목록에 있는 글
  파일 하나의 글을 그대로 돌려준다. 스킬이 있는 agent만 이 도구를 받는다. 두 이름은 예약되어 있어서,
  클라이언트 도구나 toolset 도구가 같은 이름을 쓰면 그 run은 거절된다.
- **두 도구의 오류는 문장이다.** 없는 스킬이나 파일을 부르면 모델이 읽을 문장이 도구 결과로 가고 run은
  계속된다. 같은 run에서 두 번째로 못 찾으면(스킬이든 파일이든 합쳐서 센다) 그만 찾으라고 답한다.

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
    .credentials(move |cx| {
        let tokens = tokens.clone();
        async move { tokens.bearer_for(cx.agent(), "notion").await }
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
    .credentials(move |cx| {
        let tokens = gh_tokens.clone();
        async move { tokens.bearer_for(cx.agent(), "github").await }
    })
    .header("X-MCP-Toolsets", "repos,issues")       // 비밀이 아닌 고정 헤더. 요청마다 실린다
    .header("X-MCP-Readonly", "true")
    .tool_list_ttl(Duration::from_secs(600))         // 목록의 유효 시간을 알려 주지 않는 서버
    .build()?;
```

**Python**

```python
from stonetread.mcp import McpToolset

async def notion_token(ctx):
    return await tokens.bearer_for(ctx.agent, "notion")   # 이 agent의 계정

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
    headers={"X-MCP-Toolsets": "repos,issues", "X-MCP-Readonly": "true"},   # 비밀이 아닌 고정 헤더
    tool_list_ttl=600,                       # 목록의 유효 시간을 알려 주지 않는 서버
)
```

- **모델이 보는 이름은 `toolset이름__도구이름`이다**(`notion__search`). toolset의 이름에는 `__`를 쓸 수 없다.
  toolset 도구의 전체 이름이 서버 도구나 클라이언트 도구의 이름과 같으면 그 run은 시작할 때
  `TOOL_NAME_CONFLICT`로 실패한다.
- **`.credentials(f)`**(Python `credentials=`)는 호출마다 쓸 인증 정보를 앱에게 묻는다. `cx.agent()`와
  `cx.requested_by()`(Python `ctx.agent`, `ctx.requested_by`)를 받으므로, 누가 시킨 일에 어느 계정을 쓸지
  앱이 정한다. 프레임워크는 인증 정보를 저장하지 않는다. 서버가 401을 주면 한 번 더 묻는다.
- **`.account(label)`**(Python `account=`)는 이 toolset이 쓰는 계정의 이름표다. 비밀이 아니다. toolset 도구의
  질문에는 `agent`, `requested_by` 옆에 `toolset`(toolset의 이름), `account`(이 이름표), `account_owner`가
  실린다. `snapshot().pending_questions`의 항목에도 같은 필드가 있다. 계정은 호출이 gate를 지날 때 tool call에
  적히므로 gate가 연 호출에도 있다. 승인된 호출을 실행하기 직전에 지금 조립한 toolset의 이름표와 견준다. 다르면
  아무것도 보내지 않고 그 호출은 `TOOLSET_ACCOUNT_CHANGED`로 거절된다.
- **`.account_owner(author)`**(Python `account_owner=`)는 그 계정의 주인이다. 앱이 `may_answer`를 주지 않으면
  toolset 도구의 승인에는 이 사람만 답할 수 있다. 주인이 없으면 물은 run을 시킨 사람이 답한다. 시킨 사람마다
  계정이 다른 앱은 `AgentResolver`에서 그 사람의 계정으로 toolset을 조립한다.
- **`.tools([..])`**(Python `tools=`)로 고른 도구만 모델에 보인다. 주지 않으면 서버가 주는 전부이고, 개수에
  한도가 있다.
- **`.gate(f)`**(Python `gate=`)를 주지 않으면 toolset 도구의 호출은 모두 승인을 거친다. toolset 도구를 여는 것은
  이 gate뿐이다. `Runtime`의 앱의 gate는 조이기만 한다. 이 gate도 `Gate::deny`로 거절하고 `.remember(key)`로
  기억을 내놓을 수 있다. 서버가 도구에 붙인 표시(`readOnlyHint` 같은 것)는 gate 함수가 참고할 값으로만 넘어온다.
- **`.idempotent([..])`**(Python `idempotent=`)는 결과를 모를 때 다시 불러도 되는 도구다. 누가 허용했든 한 번
  다시 부르고, 그것도 결과를 모르면 모델에게 "결과를 알 수 없다"가 간다. 나머지 도구는 [실행부](runtime.md)의
  결과를 모르는 도구 호출의 규칙을 따른다: 사람이 승인했거나 기억한 승인으로 허용된 호출은 다시 실행할지를
  사람에게 한 번 묻고(`retry` 질문), gate가 연 호출은 모델이 "결과를 알 수 없다"를 받는다. `retry` 질문에는
  기억한 승인을 쓰지 않는다.
- **`.timeout(d)`**(Python `timeout=`)는 호출 하나를 기다리는 시간이다.
- **`.header(name, value)`**(Python `headers={..}`)는 요청마다 싣는 고정 헤더다. 비밀이 아닌 것만 둔다. GitHub의
  서버는 도구 묶음과 읽기 전용을 이렇게 고른다(`X-MCP-Toolsets`, `X-MCP-Readonly`). 비밀은 여기에 두지 않고
  `.credentials(f)`로 준다.
- **`.tool_list_ttl(d)`**(Python `tool_list_ttl=`)는 서버가 목록의 유효 시간을 알려 주지 않을 때 도구 목록을 두는
  시간이다. 기본은 5분이다. 2026-07-28 판의 서버가 `ttlMs`와 `cacheScope`를 주면 그것을 따른다. 알려 주지 않는
  서버의 목록은 언제나 계정마다 따로 둔다.
- **목록과 세션을 가르는 것.** 도구 목록의 캐시와 옛 판의 세션은 서버의 주소, 고정 헤더, 계정의 이름표, 인증
  정보의 지문으로 가른다. 지문은 메모리에만 있고 저장하거나 로그에 남기지 않는다. 토큰이 다르면 목록도 세션도
  나누지 않는다.
- **MCP 규격판.** 2026-07-28로 먼저 붙고, 서버가 그것을 말하지 못하면 2025년 판(2025-11-25와 그 전의 Streamable
  HTTP 판)으로 붙는다. 전송은 Streamable HTTP뿐이고 옛 HTTP+SSE는 받지 않는다. 옛 판의 서버가 세션 id를 주면 그
  세션은 pod 안에서만 다시 쓰고 저장하지 않는다. 서버가 세션이 없어졌다고 하면 새 세션을 열고 요청을 한 번 더
  보내며, 그 요청은 보내지 못한 것으로 친다. 인계받은 pod는 자기 세션을 연다. 세션 안에 상태를 두는 서버는 지원
  범위 밖이다. 어느 판으로 붙었는지는 agent 스냅숏에 적는다.
- **서버에 닿지 않을 때.** 연결이 안 되어 호출을 아예 보내지 못했으면 그 호출은 일어나지 않은 것이고, 결과는
  오류 `TOOLSET_UNAVAILABLE`이다. 모델이 그것을 보고 run은 계속된다. 보냈는데 `.timeout(d)` 안에 답이 없거나
  보낸 뒤에 연결이 끊겼으면 결과를 모르는 호출(`unknown`)이고 위의 규칙을 따른다. agent를 조립할 때 도구 목록을
  읽지 못하는 것은 따로 된 경우다. 마지막으로 읽은 목록을 쓰고, 그것도 없으면 그 toolset 없이 run을 시작해 그
  사실을 agent 스냅숏에 적는다. "마지막으로 읽은 목록"은 pod 하나의 메모리라서, 서버가 죽어 있을 때 run이
  toolset을 받는지는 어느 pod가 run을 시작하느냐에 따라 다를 수 있다. 그렇게 둔다.
- **`TOOLSET_TOOL_CHANGED`가 나는 때는 둘이다.** 호출 중에 서버가 그 도구가 없다고 할 때, 그리고 승인된 호출을
  실행하기 직전에 다시 볼 때다. 다시 보는 것은 넷이다: 도구가 아직 붙어 있는가, 그 입력 schema가 물은 run의
  agent 스냅숏에 있던 것과 같은가, 지금 거절하는 gate가 없는가, 계정이 같은가. schema가 바뀌었으면 호출을 보내지
  않는다.
- **agent에는 `.toolset(..)`이나 `.toolsets([..])`**(Python `toolsets=[..]`)로 붙인다.
- **다른 도구 서버**를 붙이려면 Rust로 `Toolset` trait을 구현한다. Python으로는 구현하지 않는다. trait의
  메서드는 구현할 때 정한다([지금 어디까지 왔나](../status.md#구현할-때-정하는-것)).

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
    .may_answer(|question: &PendingQuestion, answer: &Answer, by: &Author| {
        let allowed = match (&question.account_owner, answer.remember()) {
            (Some(owner), _) => owner == by,                    // 남의 계정을 쓰는 일은 주인만
            (None, Some(Remember::Always)) => false,            // 주인 없는 "항상"은 받지 않는다
            (None, _) => question.requested_by.as_ref() == Some(by),
        };
        async move { allowed }
    })
    .build()?;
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
  계속된다.
- **gate가 셋일 때.** 도구(또는 toolset)의 gate가 먼저, 앱의 gate가 그다음이고, 더 엄한 쪽이 이긴다. 어느 한쪽이
  거절하면 거절이다. 도구의 gate가 `Gate::input`으로 묻고 앱의 gate도 물으면 질문은 도구의 것 하나다.
- **실행 직전에 다시 본다.** 승인된 호출을 이어 가는 run은 실행하기 전에 넷을 본다: 도구가 아직 그 agent에
  붙어 있는가, 그 입력 schema가 물은 run의 agent 스냅숏에 있던 것과 같은가, gate 둘이 저장된 인자로 지금은
  거절하지 않는가, toolset의 계정이 질문에 보여 준 계정과 같은가. 통과하는 것은 거절뿐이고 다시 묻지 않는다. 앱의 gate는 이때 `cx.approved_by()`로 누가 승인했는지 볼 수 있다.
- **`may_answer(question, answer, by)`**(Python `may_answer=`)를 주면 그 함수가 누가 답할 수 있는지 정한다. 실패하면
  안 된다로 본다. 주지 않으면 기본 규칙이다.

기본 규칙은 질문의 종류가 아니고 `gates_call`로 가른다. 답하면 도구 호출이 실행되는 질문(승인, `retry`, gate가
물은 입력)이 `gates_call`이다.

| 질문 | 답할 수 있는 사람(기본 규칙) |
| --- | --- |
| `gates_call`. 그 호출이 쓰는 계정에 주인(`account_owner`)이 적혀 있다 | 계정의 주인 |
| `gates_call`. 그 밖 | 물은 run을 시킨 사람 |
| `gates_call`. 계정의 주인도 시킨 사람도 없다 | 아무도 없다. 앱이 규칙을 줘야 한다 |
| `gates_call`이 아닌 질문(`ask_user`, `post_question`) | 앱이 들여보낸 사람 누구나 |

`receive`의 `resume`과 `answer()`가 같은 확인을 지난다. 안 되면 `ANSWER_NOT_ALLOWED`이고 아무것도 저장하지
않는다. 클라이언트 도구의 결과는 이 확인을 지나지 않는다.

**앱의 gate와 `may_answer`가 받는 것**

앱의 gate는 `ToolCall`을 받는다. 끝난 run의 `result.client_tool_calls`의 항목도 `ToolCall`이다. 두 언어 모두
필드로 읽는다(`call.name`).

| `ToolCall`의 필드 | 담는 것 |
| --- | --- |
| `id` | 호출의 id(`tool_call_id`) |
| `name` | 도구의 이름. toolset 도구는 `toolset이름__도구이름` |
| `arguments` | 모델이 준 인자 |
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
| `tool`, `arguments` | 승인과 `retry`일 때 도구의 이름과 저장된 인자 |
| `toolset`, `account`, `account_owner` | toolset 도구의 승인일 때 toolset의 이름, 계정의 이름표, 계정의 주인 |
| `remember` | gate가 내놓은 기억: 키와, 누가 시키든 맞는지. 내놓지 않았으면 없다 |
| `expires_at` | 만료 시각. 없으면 없다 |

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
- 기억한 승인은 답과 한 트랜잭션에 쓴다. 같은 것을 다시 승인하면 살아 있는 행 하나가 갱신된다. 만료
  시각(`expires_at`)을 줄 수 있고, 거둘 수 있다. thread의 것은 thread의 내용과 함께 지워진다.

| 하는 일 | Rust | Python |
| --- | --- | --- |
| 기억한 승인을 읽는다 | `grants(GrantQuery::new().granted_by(&me)) -> Vec<Grant>` | `grants(granted_by=me) -> list[Grant]` |
| 질문 없이 넣는다 | `grant(NewGrant::new(agent, key).account(..).requested_by(author)` 또는 `.any_requester()`, `.thread(&thread)` 또는 `.every_thread()`, `.granted_by(&me)`, 있어도 없어도 되는 `.expires_at(t)`) `-> Grant` | `grant(agent, key, account=…, requested_by=…` 또는 `any_requester=True`, `thread=…` 또는 `every_thread=True`, `granted_by=me`, `expires_at=…) -> Grant` |
| 거둔다 | `revoke_grant(grant.id, &me)` | `revoke_grant(grant.id, by=me)` |
| 도구가 승인한 사람을 읽는다 | `cx.approved_by() -> Option<&Author>` | `ctx.approved_by` |

`NewGrant`는 누구의 일에 맞는지(`.requested_by(author)` 또는 `.any_requester()`)와 어디서 맞는지(`.thread(&thread)`
또는 `.every_thread()`)를 반드시 말한다. 하나라도 빠지면 오류다.

`Grant`의 필드는 `id`, `agent`, `key`, `account`, `requested_by`, `any_requester`, `thread`, `granted_by`,
`question_id`, `created_at`, `expires_at`, `revoked_at`이다.

## 메시지, run, 구독

**Rust**

```rust
let thread = ThreadId::parse("t-1")?;          // id를 확인한다. 맞지 않으면 오류다
let thread = ThreadId::generate();             // 새로 만든다

let me = Author::new("user:1").name("민수");   // 글쓴이와 그 표시 이름
Message::user("...").author(me.clone())        // 이름은 글쓴이에서 온다
Message::user("...").author("user:1")          // 문자열도 된다. 이름은 없다
Message::user("...").id("m-1")                 // id를 주지 않으면 만든다

RunRequest::new(&thread, "assistant")
    .run_id(run_id)                            // 앱이 정하는 run id
    .message(msg)                              // 저장하고 시작한다. append 뒤라면 생략한다
    .client_tools(tools)                       // 화면이 실행하는 도구
    .starts_after(first_run_id)                // 이 run이 끝난 뒤에 시작한다
    .requested_by(author)                      // 시킨 사람
    .output_speed(OutputSpeed::chars_per_sec(60))   // 이 run에만

let handle: RunHandle = runtime.run(request).await?;   // handle.run_id, handle.status
let result: RunResult = handle.wait().await?;          // result.outcome, result.text(), result.messages, result.usage,
                                                       // result.client_tool_calls, result.pending_questions

Subscribe::join()                              // 처음 붙는다
Subscribe::after(seq)                          // 이벤트 순번 seq 다음부터
Subscribe::beginning()                         // 처음부터 전부
    .until_idle()                              // thread가 한가해지면 끝낸다

let frame: Frame = subscription.next().await;  // frame.seq(이벤트 순번), frame.event (agui::Event)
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
result = await handle.wait()                   # result.outcome, result.text, result.messages, result.usage,
                                               # result.client_tool_calls, result.pending_questions

async for frame in runtime.subscribe(thread, after=seq, until_idle=True):
    frame.seq, frame.event                     # event는 AG-UI 이벤트 dict
# 처음 붙을 때는 after를 빼고, 처음부터 전부는 beginning=True
```

- **사람의 이름은 글쓴이에서 온다.** `Author`는 id와, 있어도 없어도 되는 표시 이름을 갖는다. 글쓴이를
  받는 자리에는 문자열도 되고, 그때는 이름이 없다. `Author::user("1")`은 `Author::new("user:1")`의 줄임이다.
  Python은 문자열 `"user:1"`을 그대로 쓴다. `Message::user(...).author(author)`(Python
  `author=`)와 `receive`, `answer`의 `by` 인자는 메시지를 그 글쓴이와 이름으로 저장한다. agent의 표시
  이름은 agent에 있다.
- **이름은 메시지와 함께 간다.** 다른 참여자의 메시지는 말한 사람의 이름을 단 user 역할의
  메시지로 모델에게 간다. 참여자의 이름을 따로 모아 두는 표(`participants`)는 없다.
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
`Cancelled`, `Merged`.

**Python**

Python에서는 `result.outcome`이 문자열(`"succeeded"`, `"interrupted"`, `"cancelled"`, `"failed"`)이고
`result.interrupts`, `result.error`가 따로 있다.

`handle.status`는 같은 낱말을 소문자로 쓴다: `queued`, `running`, `interrupted`, `succeeded`, `failed`,
`cancelled`, `merged`.

**합쳐질 run의 handle.** 도는 run에 합쳐질 요청에 `run()`이 돌려주는 handle은 처음에 `queued`다. 도는
run이 다음 단계에서 그 입력을 읽으면 `merged`가 된다. 합쳐진 run의 `wait()`는 합친 run이 끝날 때
돌아오고, 결과는 합친 run의 것이다.

wire의 `outcome.type`은 AG-UI의 낱말(`success`, `interrupt`) 그대로다. API의 낱말은 `RunStatus`와 SQL에
맞춘다.

`Answer`는 셋이다: `Answer::approve(id)`, `Answer::reject(id).reason("...")`, `Answer::reply(id, json)`. 승인에는
기억할 범위를 붙일 수 있다: `Answer::approve(id).remember(Remember::Thread)`, `.remember(Remember::Always)`(Python
`Answer.approve(id, remember="thread")`, `remember="always"`). 아무것도 붙이지 않으면 한 번이다.

브라우저 없이 클라이언트 도구에 답할 때는, 끝난 run의 `client_tool_calls`에서 화면이 실행할 호출(`ToolCall`의
`id`, `name`, `arguments`)을 꺼내고 결과를 `ClientToolResult`로 만들어 `submit_tool_results`에 넘긴다.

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
ContextPolicy {
    compaction: Compaction::auto().trigger_at(0.8).keep_recent(20).summary_model("qwen3.6-flash"),
    run_summary: SummaryPolicy::cut().request_chars(400).response_chars(800),   // 요청 400자, 응답 800자
}
Compaction::Off          SummaryPolicy::Off
OutputSpeed::Unlimited          OutputSpeed::chars_per_sec(40).max_lag(Duration::from_secs(2))
```

**Python**

```python
ContextPolicy(
    compaction=Compaction.auto(trigger_at=0.8, keep_recent=20, summary_model="qwen3.6-flash"),
    run_summary=SummaryPolicy.cut(request_chars=400, response_chars=800),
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

속도는 이 run, agent, 모델, `Runtime`의 기본값 순으로 찾는다.

## 앱이 끼어드는 자리

**Rust**

```rust
pub trait ContextSource: Send + Sync + 'static {
    /// run이 시작할 때. 더할 지침과 숨은 메시지를 돌려준다.
    fn before_run<'a>(&'a self, start: &'a RunStart) -> BoxFuture<'a, Result<ContextAddition, ContextError>>;
}
// ContextAddition { instructions: Vec<Instruction>, messages: Vec<Message> }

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
# FinishedRun: run_id, thread_id, agent, requested_by, outcome, run_summary, usage, started_at, finished_at, text, messages
# run_summary: RunSummary | None. RunSummary에는 request와 response가 있다
```

`RunObserver`는 `Runtime`을 인자로 받는다. 끝난 run을 보고 다음 run을 시작할 때 쓰고, observer가
`Runtime`을 따로 붙잡아 둘 필요가 없다. observer에는 이름이 있고, 끝난 run은 observer마다 따로
알린다. 합쳐진 run은 따로 알리지 않고, 합친 run이 끝날 때 한 번만 알린다. `FinishedRun`의
`text()`(Python `text`)는 끝난 응답 전체이고, `messages()`(Python `messages`)는 그 run이 thread에 더한
메시지다.

들어 있는 `ContextSource`는 하나다.

**Rust**

`RecentRuns::in_threads(threads).limit(20)`은 그 thread들에서 같은 agent가 끝낸 run들의 run 요약
가운데, 이 thread에 아직 전하지 않은 것을 숨은 메시지로 돌려준다. `limit`이 한 번에 돌려주는 수를
정한다.

**Python**

`RecentRuns(threads=threads, limit=20)`은 그 thread들에서 같은 agent가 끝낸 run들의 run 요약 가운데,
이 thread에 아직 전하지 않은 것을 숨은 메시지로 돌려준다. `limit`이 한 번에 돌려주는 수를 정한다.

## 테스트용

네트워크와 DB 없이 앱을 테스트하려고 둔다. `MemoryStore`는 저장소 계약을 메모리에서 지키고,
`ScriptedProvider`는 정해 둔 응답을 차례로 내는 모델 제공자다. agent의 `model`을 `"scripted"`로 둔다.
`ScriptedProvider`는 `stonetread::testing`(Python `stonetread.testing`)에 있고, 모델이 받은 요청을 받은
차례로 기억한다. 같은 곳에 `run_start`와 `observers_delivered`가 있다. `run_start(agent, thread)`는
resolver를 테스트할 `RunStart`를 만들고, `observers_delivered`는 아직 알리지 않은 observer가 없어질
때까지 기다린다.

`ScriptedToolset`도 같은 곳에 있다. 테스트용 toolset으로, 정해 둔 도구 목록을 내놓고, 불리면 정해 둔 결과를
돌려주고, 받은 호출을 기억한다(`calls()`, Python `calls`). 값싸게 복제되는 핸들이라 agent에 붙인 뒤에도
테스트가 들고 있을 수 있다. `McpToolset`과 같은 선택을 받는다: `.gate(f)`, `.idempotent([..])`,
`.account(label)`, `.account_owner(author)`(Python `gate=`, `idempotent=`, `account=`, `account_owner=`). gate를 주지
않으면 MCP toolset처럼 모든 호출이 승인을 거치고, 계정의 주인을 주면 그 사람만 승인할 수 있다. 그래서 서버 없이
toolset 도구와 그 승인, 답할 수 있는 사람을 테스트할 수 있다.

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

// resolver 테스트
let agent = resolver.resolve(&run_start("assistant", &thread)).await?;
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

## 오류

| 코드 | 언제 |
| --- | --- |
| `INVALID_ID` | id가 인쇄할 수 있는 ASCII 128자를 넘거나 벗어난다 |
| `THREAD_NOT_FOUND`, `RUN_NOT_FOUND` | 없는 것을 가리켰다 |
| `QUESTION_NOT_PENDING` | 이미 닫힌 질문에 `answer()`로 다시 답했다 |
| `TOOL_CALL_NOT_FOUND` | 클라이언트 도구의 결과가 그 thread에 없는 호출을 가리켰다 |
| `THREAD_ARCHIVED` | 보관한 thread에 run을 시작했다 |
| `THREAD_DELETED` | 지운 thread에 run을 시작했다 |
| `AGENT_NOT_FOUND` | 그 키의 agent가 없거나 resolver가 찾지 못했다 |
| `MODEL_FAILED` | 모델 제공자가 실패했다 |
| `STORE_FAILED` | 저장소가 실패했다 |
| `TOO_MANY_STEPS` | agent loop가 `max_steps`를 넘었다 |
| `TOO_MANY_ATTEMPTS` | run을 맡은 횟수가 `max_attempts`를 넘었다. run은 실패로 끝나고 `RUN_ERROR`가 나간다 |
| `SKILL_NOT_FOUND` | run에 고른 스킬이 그 agent에 없다. run은 시작할 때 실패한다 |
| `TOOLSET_UNAUTHORIZED` | toolset 서버가 인증 정보를 받지 않았다. 앱에게 한 번 더 물은 뒤에도 거절됐다 |
| `TOOLSET_UNAVAILABLE` | 연결이 안 되어 호출을 아예 보내지 못했다. 그 호출은 일어나지 않았고, 모델이 이 오류를 본다. 보낸 뒤에 시간 안에 답이 없거나 연결이 끊겼으면 이 오류가 아니고 결과를 모르는 호출(`unknown`)이다 |
| `TOOLSET_TOOL_CHANGED` | run이 시작할 때 고정한 toolset 도구가 없어졌거나 바뀌었다. 호출 중에 서버가 그 도구가 없다고 했거나, 승인된 호출을 실행하기 직전에 다시 보니 도구가 없거나 입력 schema가 달랐다 |
| `TOOLSET_ACCOUNT_CHANGED` | 승인한 뒤에 toolset의 계정이 바뀌었다. 호출은 보내지 않았다 |
| `TOOL_NAME_CONFLICT` | toolset 도구의 전체 이름이 서버 도구나 클라이언트 도구의 이름과 같다. run은 시작할 때 실패한다 |
| `ANSWER_NOT_ALLOWED` | 이 사람은 이 질문에 답할 수 없다. 아무것도 저장되지 않았다 |
| `REMEMBER_NOT_OFFERED` | 기억하게 내놓지 않은 질문에 "계속"이나 "항상"으로 답했다 |

Rust는 `stonetread::Error`와 `error.code()`, Python은 `StoneTreadError`의 하위 클래스다. Rust의
`ErrorCode`의 변형은 코드를 PascalCase로 쓴 이름이다(`QuestionNotPending`, `ToolCallNotFound`,
`AgentNotFound`, `TooManyAttempts`, `ThreadArchived`, `ThreadDeleted`, `SkillNotFound`, `ToolsetUnauthorized`,
`ToolsetUnavailable`, `ToolsetToolChanged`, `ToolsetAccountChanged`, `ToolNameConflict`, `AnswerNotAllowed`, `RememberNotOffered`,
…). Python의 하위 클래스는 거기에 `Error`를 붙인다(`QuestionNotPendingError`, `ToolCallNotFoundError`,
`AgentNotFoundError`, `TooManyAttemptsError`, `ThreadArchivedError`, `ThreadDeletedError`, `SkillNotFoundError`,
`ToolsetUnauthorizedError`, `ToolsetUnavailableError`, `ToolsetToolChangedError`,
`ToolsetAccountChangedError`, `ToolNameConflictError`, `AnswerNotAllowedError`, `RememberNotOfferedError`, …).

- 기다리는 질문이 열려 있는 thread에서도 `run()`은 실패하지 않는다. 그 run은 줄을 서서 기다린다.
- 같은 호출에 클라이언트 도구의 결과가 두 번 오면 먼저 온 것만 받고 뒤의 것은 무시한다.
- thread는 클라이언트 도구의 결과를 `client_tool_timeout`(기본 60초)만큼 기다린다. 이 시계는 thread에 열린
  interrupt가 없는 동안에만 간다. interrupt가 생기면 멈추고, 마지막 interrupt가 닫히면 처음부터 다시 간다. 그 뒤에는 그 호출의 결과가 "화면에서 답이 없다"가 되고 thread는 나아간다. 그
  뒤에 온 결과는 무시한다.
- 이미 닫힌 질문을 가리키는 답 메시지가 요청에 오면 보통 메시지로 저장한다. `resume`의 항목이 닫힌 질문을
  가리키면 그 항목만 건너뛰고(`received.skipped_answers`) 나머지를 처리한다. 요청은 실패하지 않는다.
- toolset의 오류 넷(`TOOLSET_*`)은 그 도구 호출의 오류로 적힌다.
- `ANSWER_NOT_ALLOWED`와 `REMEMBER_NOT_OFFERED`는 `answer()`나 `receive`가 돌려주는 오류이고, 그 답은 받지 않는다.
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
