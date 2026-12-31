# 운영: pod, 속도, 압축

Agent Navigator 서버를 여러 Kubernetes pod에서 실행한다. 각 pod는 같은 MySQL 데이터베이스에 접속해 run의 담당 기한, 마지막으로 저장한 단계, 클라이언트에 전달할 이벤트를 읽는다. 이 기록으로 서버를 재시작하거나 다른 pod에 연결해도 실행을 이어갈 수 있다. [Store](../components/store.mdx)

## 설정

[빠른 시작](quickstart.md)의 Rust와 Python 예제는 `MemoryStore`를 쓰며 워커 설정과 실행 한도를 생략한다. 운영 환경에서는 `WorkerSettings`로 프로세스가 맡을 일을, `ExecutionLimits`로 각 작업의 허용량을 조정한다.

배포할 때는 모든 pod에 같은 MySQL 데이터베이스를 연결하고 `POD_NAME`으로 워커를 구분한다. 아래 예제는 같은 설정으로 워커 하나를 시작하고 짧은 run이 성공하면 종료한다. 기본값으로 실행하면 `local → 배포 준비를 마쳤습니다.`가 출력된다. 전체 코드는 고정 Agent와 ScriptedProvider를 사용한다. 앱 DB에서 Agent를 조회하고 완료 알림을 피드에 기록하는 예제는 [앱의 기억 정책](memory.md)에 있다.

| 설정 | 이 예제의 값 | 하는 일 |
| --- | --- | --- |
| `store` | 로컬은 MemoryStore, 배포 시 예제 전용 MySQL | 모든 pod가 같은 DB를 쓰도록 연결한다 |
| `worker.name` | pod 이름 | run을 맡은 pod로 적히는 이름. 어느 pod가 어떤 run을 돌리는지 볼 때 쓴다 |
| `worker.lease_duration` | 15초 | 담당 기한의 길이. 맡은 pod가 이 시간 안에 기한을 뒤로 미루지 않으면 다른 pod가 run을 인계받는다. 5초마다 미룬다 |
| `worker.flush_interval` | 100ms | 쓰기 주기. 모아 둔 이벤트를 DB에 쓰고 다른 pod의 기록을 따라 읽는 주기다 |
| `worker.store_retry_for` | 기본값 사용 | 기본은 펜스 쓰기 실패 후 50·200·800ms 간격으로 세 번 재시도한다. 예를 들어 Rust에서 `WorkerSettings { store_retry_for: Some(Duration::from_secs(5)), ..WorkerSettings::default() }`, Python에서 `WorkerSettings(store_retry_for=5)`로 설정하면 첫 일시 오류 후 5초 동안 같은 내용을 같은 순번으로 재시도할 수 있다. `worker_status()`의 `write_retries`와 `write_timeouts`로 해당 워커에서 일어난 재시도를 확인한다. |
| `worker.max_concurrent_runs` | 200 | 이 pod가 한 번에 돌리는 run의 수. 인계 때 한 pod에 몰리지 않게 한다. 기본은 64이고, 이 예제는 큰 pod라 200을 준다 |
| `worker.max_attempts` | 5 | 한 run을 시작하고 인계받는 횟수의 한도. 넘으면 `TOO_MANY_ATTEMPTS`로 실패하고 `RUN_ERROR`가 나간다 |
| `worker.shutdown_timeout` | 20초 | `shutdown`이 도는 run마다 다음 단계가 저장되기를 기다리는 시간. 실행 중인 도구도 여기에 든다 |
| `limits.operation_max_model_calls` | 12 | 한 작업과 후속 실행에서 허용할 모델 호출 수다. 기본값은 제한 없음이다. |
| `limits.operation_timeout` | 180초 | 실행 중인 시간만 더한다. 기본값은 제한 없음이다. |
| `limits.client_tool_timeout` | 60초 | 화면이 Client Tool의 결과를 보내기를 기다리는 시간. 지나면 화면이 제때 결과를 보내지 않았다(실행됐는지는 모른다)는 결과가 된다. 그 Agent의 다음 run이 적는다 |
| `worker.observer_retry_for` | 24시간(기본) | 실패하는 RunObserver를 run이 끝난 때부터 다시 부르는 기간. 지나면 그만두고 ERROR 로그 한 줄을 남긴다 |
| `handle_signals` (Python) | 켬 | `SIGTERM`이나 `SIGINT`를 받으면 바로 `shutdown`을 시작하고, 마친 뒤 신호대로 끝난다. 서버가 자기 처리기를 두었든 아니든 같다 |

**Rust**

```rust
let runtime = Runtime::builder()
    .store(store)
    .worker(stonetread::WorkerSettings {
        name: worker.clone(),
        max_concurrent_runs: 200,
        ..stonetread::WorkerSettings::default()
    })
    .limits(stonetread::ExecutionLimits {
        operation_max_model_calls: Some(12),
        operation_timeout: Some(Duration::from_secs(180)),
        ..stonetread::ExecutionLimits::default()
    })
    .model_provider(model)
    .output_speed(OutputSpeed::Unlimited)
    .context_policy(policy)
    .agent(Agent::builder("writer").model("scripted").build()?)
    .build()
    .await?;
```

[전체 코드](../../examples/handbook/src/bin/operations-worker.rs)

**Python**

```python
runtime = Runtime(
    store=store,
    worker=WorkerSettings(name=worker, max_concurrent_runs=200),
    limits=ExecutionLimits(operation_max_model_calls=12, operation_timeout=180),
    model_providers=[model], agents=[Agent("writer", model="scripted")],
    output_speed=OutputSpeed.unlimited(), context_policy=policy,
)
```

[전체 코드](../../examples/handbook/python/operations-worker.py)

- 실제 Qwen 배포에서는 Rust의 `qwen_cloud()?.model(..)`, Python의 `qwen_cloud(models=...)`로 답변 모델과 요약 모델의 사양을 각각 등록한다. `ModelSpec`의 context window는 압축 시점을, `output_speed`는 그 모델의 기본 속도를 정한다. 131,072토큰은 예제에서 가정한 값이다. [모델 연결](../components/model-provider.mdx)
- pod는 서로의 주소를 몰라도 된다. 다른 pod의 구독자에게는 기록을 따라 읽어서 전한다. run이 도는
  thread는 쓰기 주기마다, 나머지는 1초에 한 번 확인한다. 도는 run의 지연은 같은 pod에서 쓰기 주기 한 번,
  다른 pod에서는 쓰기와 읽기 두 주기가 걸릴 수 있다. DB와 네트워크 지연은 별도다.
- 앱의 코드는 pod의 메모리에 둔 상태에 기대면 안 된다. AgentResolver, `ContextSource`, RunObserver는 어느
  pod에서든 불린다. RunObserver는 run을 끝낸 pod가 맡아 부르고, 그 pod가 죽으면 맡은 시간이 지난 뒤 다른
  pod가 부른다. 계속 실패하는 RunObserver는 기다림을 늘려 가며(1초, 2초, 4초, … 많아야 5분 간격) run이 끝난 때부터
  24시간(`worker.observer_retry_for`) 다시 부르고, 그 뒤에 그만둔다. ERROR 로그 한 줄(RunObserver, run, 시도 횟수, 마지막
  오류)이 남고 그 행에 `abandoned_at`이 적힌다. RunObserver가 전달 기한인 30초 안에 반환하지 않아도 실패한 시도로 기록한다.
- `worker.max_concurrent_runs`는 pod마다의 한도다. 줄 선 run을 시작하거나 담당 기한이 지난 run을 인계받는 것도 이 안에서다.
- 스키마는 `migrate`가 올린다(`MysqlStore::connect`는 올리지 않는다). 여러 pod가 함께 뜨며 부르면 잠금을 잡은
  pod 하나가 올리고, 나머지는 기다린다. 이미 올라가 있으면 아무것도 하지 않는다.
- **연결 풀.** `MysqlStore::connect`는 연결을 16개까지 연다. Engine은 프로세스마다 11개까지 쓴다(쓰기 일
  여덟과 그 밖의 셋). Store의 세션은 `READ COMMITTED`로 쓰고 잠금을 2초까지 기다린다. 풀을 직접 만들려면(크기를
  달리할 때) `MysqlStore::pool_options()`로 만들어 `MysqlStore::from_pool(pool).await?`에 준다. 세션이 strict가
  아닌 풀은 받지 않는다(`INVALID_ARGUMENT`). Python의 `MysqlStore(url)`은 자기 풀을 만든다.
- **SQL 문은 로그에 남지 않는다.** Store의 문에는 사람의 메시지와 답, 이벤트가 들어 있다. sqlx는 그대로 두면 모든 문을
  `sqlx::query` target의 debug로, 1초를 넘는 문을 warn으로 글째 남긴다. Store가 만드는 풀은 둘 다 끈다. 풀을 직접
  만들면 같은 설정으로 붙는다:
  `MysqlStore::pool_options().max_connections(32).connect_with(MysqlStore::connect_options(&url)?).await?`.
  `connect_options`를 쓰지 않는 풀이라면 sqlx의 `log_statements`를 끄고 `log_slow_statements`를 debug 아래로 둔다.
- **MySQL의 `max_prepared_stmt_count`.** Store가 여는 연결 하나는 서버에 준비된 문(prepared statement)을 128개까지
  둔다(`connect_options`가 sqlx의 문 캐시를 128로 두고, `MysqlStore::connect`도 그것을 쓴다). 그래서 프로세스 하나는
  많아야 풀의 크기 × 128개를 쥔다: 기본 풀 16개면 2,048개이고, `pool_options()`로 더 큰 풀을 만들면 더 많다. 서버의
  `max_prepared_stmt_count`(기본 16,382)가 모든 클라이언트의 것을 합쳐 막으므로, 기본값이면 Store를 쓰는 프로세스
  8개쯤이 들어간다. 운영하는 쪽은 그 값을 프로세스 수 × 풀의 크기 × 128에 서버를 쓰는 다른 것을 더한 것보다 크게
  둔다. 한도에 닿으면 문이 MySQL 오류 1461로 실패하고 Store는 `STORE_FAILED`를 낸다.
- **MCP 서버의 TLS.** `McpToolset`은 `https://` 서버에 시스템의 CA 인증서로 붙는다. 작은 컨테이너 이미지에는
  `ca-certificates`를 넣는다. 없으면 `https://` 서버의 목록 읽기와 호출이 그 까닭을 말하며 보내지 않은 것이 된다. 같은
  말("TLS could not be set up, so https:// tool servers cannot be reached: the system's CA certificates could not be
  loaded; ...")이 target `stonetread_mcp`의 error 로그에 한 번 남는다. `http://` 서버는 그대로 된다.

### Store를 실행할 때 고른다 {#저장소를-실행할-때-고른다}

위 워커는 `STONETREAD_HANDBOOK_MYSQL_URL`이 없으면 MemoryStore를 사용한다. MySQL로 같은 코드를 실행하려면 [예제 전용 MySQL 준비](../components/store.mdx#mysql-스키마-준비하기)에 따라 8.4 이상의 빈 DB를 만들고 그 URL을 설정한다. 워커가 스키마를 적용하고 새 대화에 요청과 결과를 저장한다. Rust의 `.store(..)`는 Store 자체와 `Arc<dyn Store>`를 모두 받는다.

**Rust**

```rust
let store: Arc<dyn Store> = match env::var("STONETREAD_HANDBOOK_MYSQL_URL") {
    Ok(url) => {
        let mysql = MysqlStore::connect(&url).await?;
        mysql.migrate().await?;
        Arc::new(mysql)
    }
    Err(env::VarError::NotPresent) => Arc::new(MemoryStore::new()),
    Err(error) => return Err(error.into()),
};
```

[전체 코드](../../examples/handbook/src/bin/operations-worker.rs)

**Python**

```python
url = os.environ.get("STONETREAD_HANDBOOK_MYSQL_URL")
store: MemoryStore | MysqlStore
if url is None:
    store = MemoryStore()
else:
    store = MysqlStore(url)
    await store.migrate()
```

[전체 코드](../../examples/handbook/python/operations-worker.py)

## 내릴 때

배포하면 Kubernetes가 pod에 `SIGTERM`을 보낸다. pod는 맡은 run의 담당을 내려놓고 나간다. 다른 pod가
담당 기한이 지나기를 기다리지 않고 인계를 시작할 수 있다. 전체 코드는 18086 포트에서 SSE 서버를 연다. 두 번째 터미널에서 `curl -N http://127.0.0.1:18086/threads/ops/events`로 구독한 상태에서 서버에 `Ctrl+C`를 보내면 열린 스트림도 닫힌다.

**Rust**

```rust
axum::serve(listener, routes)
    .with_graceful_shutdown(async move {
        shutdown_signal().await;
        runtime.shutdown().await;
    })
    .await?;
```

[전체 코드](../../examples/handbook/src/bin/streaming-server.rs)

**Python**

```python
@asynccontextmanager
async def lifespan(app: FastAPI) -> AsyncIterator[None]:
    model = ScriptedProvider([Text("안녕하세요!"), Text("추가 메시지를 받았습니다.")])
    agent = Agent("assistant", model="scripted")
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=[agent]) as runtime:
        app.state.runtime = runtime
        yield
```

[전체 코드](../../examples/handbook/python/streaming-server.py)

- **HTTP 연결부터 닫는다.** 일반 실행 응답은 thread가 한가해질 때까지, `/events`는 화면이 떠날 때까지 열려 있다. HTTP 서버가 이 스트림들을 기다리기 전에 `Runtime.shutdown`을 시작하면 이 pod의 구독이 닫힌다. Rust는 `with_graceful_shutdown`에서 호출한다. Python은 `handle_signals=True`일 때 Runtime이 신호를 받아 종료한 뒤 기존 신호 처리기에 넘긴다. [HTTP 서버 연결](server.md)
- **Python 워커에서 초기화한다.** fork를 사용하는 서버에서는 패키지를 미리 import해도 된다. Store·ModelProvider·Runtime 객체는 자식 프로세스의 시작 함수 또는 FastAPI lifespan 안에서 만든다. 부모에서 네이티브 실행 환경을 초기화한 뒤 fork하면 자식에서 StoneTread API를 사용할 때 `RuntimeError`가 발생한다. 종료되지 않은 동기 `def` 도구는 daemon 스레드에서 실행되므로 프로세스 종료를 붙잡지 않는다. 완료 여부를 확인할 수 없는 호출은 `unknown`으로 처리한다.
- **진행 중인 결과를 저장한다.** 종료 중인 pod는 새 run을 시작하지 않는다. 실행 중인 모든 run은 `worker.shutdown_timeout`을 공유한다. 기한 안에 모델 답변이나 도구 결과가 저장되면 그 경계에서 담당을 넘기고, 마지막 단계였다면 현재 pod가 run의 종료까지 기록한다. 기한이 지나도 결과가 없는 도구에는 인계 시 복구 규칙을 적용한다.
- **다른 pod가 이어받는다.** 정상 반납한 run은 1초 유예 뒤 다른 pod의 다음 점검에서 인계할 수 있다. 이 예제의 주기라면 인계까지 통상 약 3초이며, Agent 조립과 외부 서비스 연결 시간은 별도다. 이미 준비된 run의 지침·정책은 AgentSnapshot에서 읽는다. 새 pod에도 정상 반납한 run은 즉시 인계 자격이 생긴다. 담당 기한이 만료된 run에는 별도의 DB 연결 안정성 조건이 적용된다. [담당과 인계](../design/runtime.md#담당과-인계)
- **배포 유예 시간을 맞춘다.** Kubernetes의 프로세스 종료 유예 시간에 모델·도구의 저장 기한과 서버 종료 시간을 포함한다. `shutdown()`을 호출하지 않고 마지막 Rust `Runtime`을 해제하면 경고를 남기고 대기 없이 담당을 반납한다.
- **종료 뒤의 호출.** Engine이 필요한 새 요청은 `SHUT_DOWN`으로 끝난다. `run_handle`로 이미 완료된 run을 다시 읽을 수 있고, 미완료 run을 더 기다리려면 같은 Store에 연결한 다른 워커를 사용한다. 이 예제의 HTTP 서버는 실행할 수 없는 요청에 503을 반환한다. [서버 오류 매핑](server.md#오류를-http-상태로)

## pod가 죽었을 때

pod 2가 갑자기 죽었다. 그때 thread t1에서는 AA가 답을 쓰고 있었고, thread t2에서는 `send_mail`이 돌고
있었다.

1. pod 2가 담당 기한을 뒤로 미루지 못한다. 15초가 지나면 두 run의 담당 기한이 지난다. 시각은 DB의
   시계로만 비교한다.
2. pod 1이 담당 기한이 지난 두 run을 보고 인계받는다. 자기 DB 호출이 담당 기한의 길이만큼 끊김 없이
   성공한 pod만, 기한이 여유 있게 지난 run만 인계받는다. run의 `attempt`가 오른다. 인계받은 pod는 info 로그
   `run taken over`를 남긴다([로그](#로그)). 되살아난 pod 2는
   쓰기마다 `attempt`와 쓰기 번호가 맞지 않아 아무것도 쓰지 못하고, 도구나 모델을 부르기 전에 자기
   담당 기한이 지난 것을 보고 멈춘다.
3. pod 1이 run에 남은 AgentSnapshot에서 지침, 모델, 정책을 꺼낸다. AgentResolver는 도구의 코드를 얻으려고만
   부른다(`RunStart`의 `attempt`가 2다). `ContextSource`는 다시 부르지 않는다. 어디까지 왔는지는
   저장된 것에서 계산한다. 마지막 메시지가 도구 호출 없는 답이면 끝내고, 아직 실행 중으로 표시되지
   않은 도구 호출이 있으면 도구를 실행하고, 아니면 모델에 묻는다. 실행 중으로 표시된 호출은 6번처럼
   다룬다.
4. 쓰다 만 메시지는 화면에 나간 데까지 저장되고 `metadata.stonetread.incomplete`가 붙는다. 기록된 이벤트가 곧
   화면에 나간 것이라 둘이 어긋나지 않는다. 열려 있던 메시지와 tool call을 닫는 이벤트는 pod 1이
   쓴다. 화면을 되돌리는 대화 스냅숏(`MESSAGES_SNAPSHOT`)은 보내지 않는다.
5. t1: AA가 쓰던 답은 화면과 thread에 나간 데까지 쓰다 만 메시지로 남는다. 모델은 그 글을 읽지 않는다.
   pod 1이 모델에 다시 묻고, 새 답이 그 아래에 쓰인다.
6. t2: `send_mail`이 실제로 나갔는지 모른다. 그 tool call은 `unknown`이 된다. 승인을 거치는 도구라서
   사람에게 묻는다: "실행 중에 서버가 멈춰 결과를 알 수 없다. 다시 실행할까?" 화면에는 승인 카드가
   뜬다. 같은 메일을 처음부터 다시 승인하라는 질문이 아니다.

| | |
| --- | --- |
| 잃지 않는다 | 끝난 단계의 메시지와 도구 결과, 질문과 그 답, 끝난 run과 그 run 요약, 화면에 나간 글 |
| 잃는다 | 죽는 순간 받고 있던 모델 응답 가운데 화면에 나가지 않은 부분(다시 요청한다), 실행 중이던 도구의 결과, 마지막 쓰기 주기에 아직 DB에 쓰지 못한 출력 |
| 사용자가 보는 것 | 쓰다 만 답은 쓰다 만 메시지로 남고, 그 아래에 새 답이 쓰인다. 인계될 때까지 담당 기한의 길이만큼 멈춘다 |

run이 끝난 직후에 죽었다면 run과 run 요약은 이미 저장되어 있다. RunObserver에게 알릴 행은 끝낸 pod가 맡아
두었으므로, 맡은 시간이 지나면 다른 pod가 가져가 부른다. 그래서 RunObserver는 두 번 불릴 수 있다
([앱의 기억 정책](memory.md)). 같은 run 때문에 pod가 거듭 죽으면, `worker.max_attempts`를 넘긴 그
run은 `TOO_MANY_ATTEMPTS`로 실패하고 `RUN_ERROR`가 나간다.

직접 인계를 확인하려면 [Store 실습](../components/store.mdx#mysql-스키마-준비하기)의 예제 전용 MySQL을 시작하고 `STONETREAD_HANDBOOK_MYSQL_URL`을 설정한다. 같은 DB의 다른 워커도 인계에 참여하므로 예제 전용 DB에서 한 언어씩 실행한다. 전체 프로그램은 워커를 별도 프로세스로 실행하고, 첫 글 조각이 저장되면 그 프로세스를 종료한다. 두 번째 워커가 같은 run을 열어 마무리한다. 실습에서는 담당 기한을 3초로 줄였다. 저장 기록에는 `작성`이 미완성 메시지로 남고, 출력은 `두 번째 워커가 회의록을 마쳤습니다.`다.

**Rust**

```rust
let runtime = worker("handbook-second", model.clone()).await?;
let run = runtime.run_handle(&RunRef::new(&thread, "minutes"));
let result = tokio::time::timeout(Duration::from_secs(40), run.wait()).await??;
```

[전체 코드](../../examples/handbook/src/bin/operations-takeover.rs)

**Python**

```python
async with await worker("handbook-second", model) as runtime:
    run = runtime.run_handle(RunRef(thread, "minutes"))
    result = await asyncio.wait_for(run.wait(), 40)
    assert result.outcome == "succeeded", result.error
    stored = await runtime.stored_messages(thread)
    assert any(m.incomplete and m.text == "작성" for m in stored)
    model.assert_done()
    print(result.text)
```

[전체 코드](../../examples/handbook/python/operations-takeover.py)

## `idempotent`

인계받은 pod는 실행 중이던 도구 가운데 `idempotent`가 붙은 것만 다시 실행한다. 나머지는 `unknown`으로
남긴다. 승인을 거치는 도구면 사람에게 다시 실행할지 묻고, 그 밖에는 모델에게 결과를 모른다고 알린다.

| 도구 | 표시 | 인계받은 pod가 하는 일 |
| --- | --- | --- |
| `search` | `idempotent` | 다시 실행한다. 몇 번 해도 같다 |
| `memory_write` | `idempotent` | 다시 실행한다. 내용이 같으면 새 판이 생기지 않는다 |
| `send_mail` | 승인만 | 사람에게 묻는다: 결과를 알 수 없다, 다시 실행할까 |
| 키를 단 `send_mail` | 승인과 `idempotent` | 다시 실행한다. 메일 서비스가 같은 키의 두 번째 요청을 버린다 |

마지막 줄처럼 도구가 스스로 중복을 막으면 `idempotent`를 붙일 수 있다. 키로는 tool call의 id가
맞다. 같은 호출을 다시 실행할 때 같은 값이기 때문이다. 이 id는 프레임워크가 만든다. ModelProvider가
준 id는 `call_0`처럼 되풀이될 수 있어 쓰지 않는다.

전체 코드는 승인받은 메일을 로컬 발송함에 저장한 직후 첫 영수증 응답이 끊기는 경우를 재현한다. 재시도는 같은 키의 기존 영수증을 읽고 `도구 실행 2회, 발송 1건`을 출력한다. 실제 서비스는 재시작과 동시 요청에도 이 키가 유지되도록 영수증과 발송 요청을 함께 저장한다.

**Rust**

```rust
#[tool(approval, idempotent)]
async fn send_mail(cx: &ToolContext, to: String) -> ToolResult<String> {
    let key = format!("{}/{}", cx.scope(), cx.tool_call_id());
    cx.data::<Mailer>().send_once(key, to)
}
```

[전체 코드](../../examples/handbook/src/bin/operations-idempotent.rs)

**Python**

```python
@tool(approval=True, idempotent=True)
async def send_mail(ctx: ToolContext, to: str) -> str:
    """배포 일정을 메일로 알린다. 같은 호출에 대해서는 영수증을 재사용한다."""
    key = (ctx.thread_id, ctx.tool_call_id)
    mailer: Mailer = ctx.data["mailer"]
    return mailer.send_once(key, to)
```

[전체 코드](../../examples/handbook/python/operations-idempotent.py)

- run id는 같은 run 안의 다른 호출과 겹쳐서 키가 되지 못한다. `tool_call_id`는 호출마다 다르다.
- 표시가 없을 때가 기본이다. 잘못 붙이면 결제가 두 번 된다. 확실할 때만 붙인다.
- `approval`과 `idempotent`는 함께 쓸 수 있다. 승인은 실행하기 전의 일이고, `idempotent`는 실행하는
  중에 pod가 죽었을 때의 일이다.

## 글자가 나오는 속도

모델의 답은 조각이 몰려서 온다. 그대로 내보내면 화면이 덜컥거린다. `OutputSpeed`는 쓰기 주기마다 내보낼 글자
수를 정한다. 초당 40자에 쓰기 주기가 100ms면 4자씩이다. 모델이 더 빨리 써서 밀린 글자가 `max_lag`보다
오래 걸리게 되면 따라잡도록 빨라진다. 순서는 바뀌지 않는다. 답 뒤에 온 tool call은 답이 다 나간 뒤에
나간다. 속도를 정하지 않았으면 한 쓰기 주기 안에 온 것이 메시지마다 내용 이벤트 하나로 나간다. Engine이 같은 메시지의
이어진 조각을 저장하기 전에 이어 붙이기 때문이다(하나가 64 KiB를 넘지 않을 만큼). 속도를 맞추는 길은 이어 붙이기로
바뀌지 않는다.

속도는 이 순서로 찾고, 먼저 찾은 것을 쓴다.

1. 이 run: `RunRequest::output_speed`
2. Agent: `Agent::builder(..).output_speed`
3. 모델: `ModelSpec::output_speed`
4. Runtime의 기본값: `Runtime::builder().output_speed`

**Rust**

```rust
let mut request =
    RunRequest::new(&thread, "writer").message("글자를 읽어 줘.");
if name == "widget" {
    request = request.output_speed(OutputSpeed::Unlimited);
}
let result = runtime.run(request).await?.wait().await?;
```

[전체 코드](../../examples/handbook/src/bin/operations-speed.rs)

**Python**

```python
speed = OutputSpeed.unlimited() if thread == "widget" else None
run = await runtime.run(
    thread, "writer", output_speed=speed, messages=[Message.user("글자를 읽어 줘.")]
)
result = await run.wait()
```

[전체 코드](../../examples/handbook/python/operations-speed.py)

전체 코드는 Agent에 초당 40자, 쓰기 주기에 100ms를 지정한 뒤 같은 14글자를 두 대화에서 출력한다. 재생한 `TEXT_MESSAGE_CONTENT`의 조각 크기는 `chat → [4, 4, 4, 2]`, 속도를 해제한 위젯은 `widget → [14]`다. 아래 표는 배포 환경에서 모델별 속도까지 등록했을 때의 예다.

| run | 찾은 곳 | 속도 |
| --- | --- | --- |
| budeul, `qwen3.7-plus` | Agent | 초당 40자 |
| 검색봇, `qwen3.7-plus` | 모델 | 초당 60자 |
| 검색봇, `qwen3.6-flash` | Runtime | 받는 대로 |
| 위젯이 시작한 budeul의 run | run | 받는 대로 |

- **속도는 run이 끝나는 시각을 늦춘다.** run은 글자가 다 나간 뒤에 끝난다. 한 thread의 run은 하나씩
  돌므로, 줄 선 다음 Agent도 그만큼 늦게 시작한다. 여러 Agent가 있는 thread에서는 늦어짐이 쌓인다.
  `max_lag`가 그 상한이다.
- 저장하는 단위와 보내는 단위가 같아서, 늦게 붙은 화면은 같은 조각을 같은 순서로 받는다.

## 압축과 run 요약

`ContextPolicy`는 Runtime에 기본값을 두고 Agent가 통째로 덮어쓴다.

- **압축**은 thread 하나의 긴 대화에서 앞부분을 압축 요약으로 대신하는 것이다. 모델 요청을 만들 때,
  입력 토큰 수가 모델 창의 80% 이상이고 요약할 메시지가 충분하면 실행한다. 최근 메시지 20개는 그대로 두고 그 앞의 압축
  요약을 설정의 `summary_model`이 쓴다. Qwen 배포에서 해당 모델에 `qwen3.6-flash`를 지정할 수 있다. 메시지는 지우지 않는다. 압축 요약이 어디까지를 대신하는지(`through_seq`)를
  따로 저장하고, 사람의 화면은 그대로다.
- 압축은 thread와 Agent마다 저장한다. Agent마다 보는 대화가 다르기 때문이다(남의 숨은 메시지는
  빠지고 자기 도구 결과는 들어간다). 경계는 도구를 부른 답과 그 결과들 사이에 오지 않는다.
- 모델별 창 크기는 ModelProvider의 `ModelSpec`으로 등록한다. 사양이 없으면 Engine은 32,000토큰을 가정한다. 압축한 다음 요청은 앞부분이 달라지므로 모델 서버가 캐시를 재사용할 수 있는 구간도 달라진다.
- **run 요약**은 끝난 run 하나가 무엇이었는지를 적은 것이다. 모델을 부르지 않고 요청 400자, 응답
  800자로 자른다. 성공한 run에만 쓰고, 질문을 거친 일이면 처음의 요청과 마지막 응답으로 만든다. run을 끝내는
  트랜잭션에 함께 저장된다. `RecentRuns`와 피드가 이것을 쓴다. `SummaryPolicy::Off`면 둘 다 받을 것이 없다.
- **도구 결과의 한도.** 모델이 읽는 도구 결과 하나는 Agent의 `tool_result_limit`에서 자른다. 기본은 128 KiB이고 1 KiB에서
  1 MiB까지 정한다(`ContextPolicy::new().tool_result_limit(bytes)`, Python `ContextPolicy(.., tool_result_limit=..)`).
  자른 결과의 끝에는 표시가 붙고, 온전한 결과는 Store에도 화면에도 남지 않는다. 긴 도구 결과는 이후 모델 요청에도 포함될 수 있다. 모델 창에서 차지하는 토큰 수는 내용과 토크나이저에 따라 달라진다.
- Agent가 준 `ContextPolicy`는 Runtime의 것을 통째로 갈음한다. `ContextPolicy::new()`에서 시작하므로 정하지 않은 값은
  Runtime의 것이 아니라 기본값이다.

**Rust**

```rust
let agent_policy = ContextPolicy::new()
    .compaction(Compaction::Off)
    .run_summary(SummaryPolicy::cut().request_chars(200).response_chars(300));
let writer = Agent::builder("writer")
    .model("scripted")
    .context_policy(agent_policy)
    .build()?;
```

[전체 코드](../../examples/handbook/src/bin/operations-policy.rs)

**Python**

```python
agent_policy = ContextPolicy(
    compaction=Compaction.off(),
    run_summary=SummaryPolicy.cut(request_chars=200, response_chars=300),
)
writer = Agent("writer", model="scripted", context_policy=agent_policy)
```

[전체 코드](../../examples/handbook/python/operations-policy.py)

전체 코드는 Runtime의 기본 정책에 자동 압축과 요약 끄기를 설정하고, Agent에는 압축 끄기와 요청 200자·응답 300자 보존을 지정한다. 긴 이력을 넣고도 모델 호출은 답변 한 번이며 완료 요약이 남는다. 실제로 오래된 대화를 압축하는 흐름은 [ContextPolicy 예제](../components/context.mdx#긴-회의와-완료된-작업의-요약-설정하기)에 있다.

## thread를 보관하거나 지울 때

- **보관(`archive_thread`)은 아무것도 멈추지 않는다.** 이미 도는 run은 끝까지 돌고, 그 답을 보관한 thread에 쓸 수 있다.
  그 뒤로 그 thread는 run, 메시지, 답을 받지 않는다(`THREAD_ARCHIVED`, 서버는 409).
- **지우기(`delete_thread`)는 멈춘다.** 그 thread의 run을 멈추고, 열린 구독은 `stonetread.closing`
  (`"reason": "thread_deleted"`)을 보내고 끝난다. 그 뒤의 읽기는 `THREAD_DELETED`다(서버는 410). 지운 thread의 id는 다시
  쓸 수 없다. 지운 pod의 구독은 지우기 앞의 이벤트를 먼저 받지만, 다른 pod의 구독은 마지막 이벤트 없이 닫기만 받을 수
  있다(그 pod가 따라 읽기 전에 이벤트가 지워진다).

MemoryStore에 만든 대화에서 실행 중인 모델을 잠시 멈추고 대화를 보관한다. 그 run의 마지막 답은 저장되며 이후 입력은 `THREAD_ARCHIVED`로 거절된다. 이어서 삭제하면 `watch` 구독자가 마지막 삭제 알림을 받고 같은 ID의 조회는 `THREAD_DELETED`가 된다.

**Rust**

```rust
use stonetread::agui;

let mut watch = agui::watch(&runtime, [&thread]).await?;
runtime.delete_thread(&thread).await?;
let update = watch.next().await.expect("삭제 알림")?;
assert!(update.deleted && update.thread_id == thread);
let error = agui::snapshot(&runtime, &thread).await.unwrap_err();
assert_eq!(error.code(), ErrorCode::ThreadDeleted);
println!("{}", error.code());
```

[전체 코드](../../examples/handbook/src/bin/operations-archive.rs)

**Python**

```python
from stonetread import agui

watch = await agui.watch(runtime, [thread]).open()
try:
    await runtime.delete_thread(thread)
    update = await anext(watch)
    assert update.deleted and update.thread_id == thread
finally:
    await watch.aclose()
```

[전체 코드](../../examples/handbook/python/operations-archive.py)

## 오래된 이벤트

**끝난 run의 이벤트는 24시간 뒤에 지운다.** `st_events`에 내보낸 AG-UI 이벤트를 한 행에 하나씩 저장한다. 이벤트를 지운 뒤에도 대화 기록은 메시지에 남는다.

이벤트를 정리하는 워커는 실행 범위 행을 먼저 잠근다. 실행 중인 run의 이벤트를 보존하고, 나머지를 작은 묶음으로 나눠 지운다. 지운 위치는 `st_execution_scopes.last_pruned_event_seq`에 적고([Store](../design/storage.md)), 지운
범위를 가리키는 `after`는 `join`으로 바뀐다([stonetread-agui](../design/output.md#시작하는-방법)).

## 넘으면 잘리거나 빠지는 것

앱을 쓰다 만나는 한도다. 넘어도 run이 실패하지 않고 잘리거나 빠지는 것이 많아서, 무엇이 보이는지를 함께 적는다.

| 넘는 것 | 일어나는 일 | 보이는 것 |
| --- | --- | --- |
| 도구의 결과가 Agent의 `tool_result_limit`(기본 128 KiB, 많아야 1 MiB)를 넘는다 | 글자의 경계에서 자른다. 호출의 상태는 도구가 말한 대로다. 온전한 결과는 어디에도 남지 않는다 | 모델이 결과 끝에서 "[Cut: the result was {n} bytes; only the first {kept} bytes are kept.]"를 읽는다 |
| Toolset 도구의 전체 이름 `{toolset}__{tool}`이 이름의 규칙(1~64자의 영문자, 숫자, `_`, `-`이고 첫 글자는 영문자나 `_`)에 맞지 않거나, 입력 schema가 객체의 schema가 아니거나 32단계보다 깊거나 64 KiB를 넘는다 | 그 run에 그 도구를 내놓지 않는다 | run마다 경고 하나(Toolset, 도구, 까닭). 모델은 그 도구를 모른다 |
| Toolset 도구의 설명이 16 KiB를 넘는다 | 글자의 경계에서 자른다 | 설명이 " [Cut: the description was {n} bytes.]"로 끝난다 |
| MCP 목록 하나가 도구 1000개, 정의 8 MiB, 100쪽을 넘는다 | 그 목록을 읽지 못한 것으로 본다. 마지막으로 읽은 목록도 쓰지 않는다 | 그 Toolset 없이 run이 시작한다. 경고 하나 |
| Toolset이 도구를 64개보다 많이 준다 | 서버가 준 차례로 앞의 64개를 쓴다 | Toolset의 경고 |
| Toolset이 한 도구를 두 번 준다 | 앞의 것을 쓴다 | 경고 하나 |
| Toolset 계정의 이름표가 255자를 넘는다 | run이 시작할 때 실패한다 | `AGENT_SETUP_FAILED`(그 Toolset의 이름이 글에 있다) |
| `expires_in`이 최대값(1,000년)을 넘는다 | 최대값으로 본다. 사실상 만료되지 않는다 | 경고 하나 |
| 모델의 답이 16 MiB에 닿는다 | 받은 데까지를 쓰다 만 메시지로 닫고 run이 실패한다 | `MODEL_FAILED` |
| 도구의 인자가 100단계보다 깊게 들어 있다 | 그 호출은 실행하지 않고 `failed`다 | 모델이 인자가 틀렸다는 결과를 읽는다 |
| 오류의 글이 64 KiB를 넘는다 | 자른다 | 글의 끝이 "…"다 |

Store가 받는 값의 한계(id, 이름, 글과 JSON의 크기)는 [Store](../design/storage.md#값의-한계)에 있다. 그것을 넘는 값은
잘리지 않고 `INVALID_ARGUMENT`(id면 `INVALID_ID`)다.

## 로그

워커나 도구 호출이 정상적으로 끝나지 않았을 때 확인할 주요 로그다.

| 수준 | 줄 | 실린 것 |
| --- | --- | --- |
| info | `run taken over` | thread, run, attempt, 앞의 담당 pod, `lease lapsed`나 `handed over` |
| warn | `run lease lost; stopping its body` | thread, run, attempt, 까닭. 다른 프로세스가 지운 thread의 run도 이것이다 |
| info | `the run's thread was deleted; stopping its body` | thread, run, attempt. 이 프로세스가 run이 있는 thread를 지웠을 때 |
| warn | 도구가 패닉했다 | thread, run, 도구, 호출. 호출은 `failed`이고 일어난 일은 모르며, 다시 실행할지 묻지 않는다 |
| warn | ``a tool's custom event uses StoneTread's own prefix `stonetread.`; it is not passed on`` | thread, run, 호출, 이름. 호출마다 한 번. 도구의 custom 이벤트 이름이 `stonetread.`로 시작해서, 그 이벤트는 저장하지도 화면에 보내지도 않았다 |
| error | RunObserver를 그만두었다 | RunObserver, run, 시도 횟수, 마지막 오류 |

Python 바인딩은 logger `logging.getLogger("stonetread")`에 남긴다.

| 수준 | 줄 | 실린 것 |
| --- | --- | --- |
| warning | `<hook> failed with <ClassName> (ref <ref>): <text>` | traceback. `ref`는 화면의 글이 보여 주는 것과 같다([HTTP 서버에 붙이기](server.md#오류를-http-상태로)) |
| error | hook이 `SystemExit`나 `KeyboardInterrupt`를 던졌다 | traceback. 그 hook의 실패이고 프로세스의 것이 아니다 |
| warning | `stonetread: all 32 threads for plain def hooks are busy; a hook waits (a blocking tool without a timeout?)` | 많아야 1분에 한 번 |
| warning | 끝낼 때 아직 도는 그냥 `def` hook | hook 이름과 실행 경과 시간 |

thread의 run을 상태, attempt, 담당 pod와 함께 보려면 Store를 읽는다. Rust는 `Store::runs`에
`stonetread::store::RunQuery::new(thread)`를 준다(`status`, `attempt`, `lease_owner`).

## 운영 중 확인할 동작

| 증상 | 먼저 확인할 항목 |
| --- | --- |
| 작업이 대기열에 머문다 | 워커별 `worker.max_concurrent_runs`와 아직 답하지 않은 질문 |
| 배포 뒤 인계 횟수가 증가한다 | HTTP 서버 종료 전 `shutdown` 호출 여부와 `worker.shutdown_timeout`. 정상 인계는 `worker.max_attempts`의 실패 횟수에 포함되지 않는다. |
| 재시도에서 외부 효과가 중복된다 | 외부 시스템이 `tool_call_id`로 중복을 제거하는지 확인한 뒤 `idempotent`를 사용한다. |
| 예전 대화의 이벤트를 읽을 수 없다 | [이벤트 보존 기간](#오래된-이벤트)과 메시지 스냅숏 |
