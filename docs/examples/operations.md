# 운영: pod, 속도, 압축

> Python 바인딩은 2026-11-16에 멈췄다. 이 쪽의 Python 코드와 글은 그날까지의 구현과 결정을 적은 것이고, 그 가운데
> 일부는 아직 코드에 없다. 무엇을 돌려 보았는지는 [상태](../status.md)에 있다.

서버 pod 여러 대를 DB 하나에 붙인다. 내릴 때와 죽었을 때 일어나는 일, idempotent 도구, 글자가 나오는 속도, 압축과 run 요약의 정책.

Agent Navigator 서버는 pod 여러 대로 돈다. pod는 모두 같은 일을 하고, 서로를 모른다. 만나는 곳은
데이터베이스 하나다. 순번, 어느 pod가 어느 run을 맡았는지, 이벤트 기록이 모두 거기 있다([전체 구조](../design/overview.md)).

## 설정

앱이 정할 것은 적다. 모든 pod가 같은 데이터베이스를 가리키면 된다. 나머지는 필요할 때 정한다.

| 설정 | 이 예제의 값 | 하는 일 |
| --- | --- | --- |
| `store` | `DATABASE_URL`의 MySQL | 모든 pod가 같은 MySQL을 쓴다. 반드시 준다 |
| `worker_name` | pod 이름 | run을 맡은 pod로 적히는 이름. 어느 pod가 어떤 run을 돌리는지 볼 때 쓴다 |
| `lease_duration` | 15초 | 담당 기한의 길이. 맡은 pod가 이 시간 안에 기한을 뒤로 미루지 않으면 다른 pod가 run을 인계받는다. 5초마다 미룬다 |
| `flush_interval` | 100ms | 쓰기 주기. 모아 둔 이벤트를 DB에 쓰고 다른 pod의 기록을 따라 읽는 주기다 |
| `max_concurrent_runs` | 200 | 이 pod가 한 번에 돌리는 run의 수. 인계 때 한 pod에 몰리지 않게 한다. 기본은 64이고, 이 예제는 큰 pod라 200을 준다 |
| `max_attempts` | 5 | 한 run을 시작하고 인계받는 횟수의 한도. 넘으면 `TOO_MANY_ATTEMPTS`로 실패하고 `RUN_ERROR`가 나간다 |
| `shutdown_timeout` | 20초 | `shutdown`이 도는 run마다 다음 단계가 저장되기를 기다리는 시간. 실행 중인 도구도 여기에 든다 |
| `client_tool_timeout` | 60초 | 화면이 클라이언트 도구의 결과를 보내기를 기다리는 시간. 지나면 화면이 제때 결과를 보내지 않았다(실행됐는지는 모른다)는 결과가 된다. 그 agent의 다음 run이 적는다 |
| `observer_retry_for` | 24시간(기본) | 실패하는 observer를 run이 끝난 때부터 다시 부르는 기간. 지나면 그만두고 ERROR 로그 한 줄을 남긴다 |
| `handle_signals` (Python) | 켬 | `SIGTERM`이나 `SIGINT`를 받으면 바로 `shutdown`을 시작하고, 마친 뒤 신호대로 끝난다. 서버가 자기 처리기를 두었든 아니든 같다 |

**Rust**

```rust
use std::time::Duration;
use stonetread::prelude::*;

let url = std::env::var("DATABASE_URL")?;
// 모든 pod가 같은 데이터베이스를 쓴다. connect는 스키마를 올리지 않는다. 배포할 때 migrate가 올린다.
let store = MysqlStore::connect(&url).await?;
store.migrate().await?; // 아직 올리지 않은 것만 올린다. 여러 pod가 함께 불러도 차례로 돈다
let runtime = Runtime::builder()
    .store(store)
    // run을 맡은 pod로 적히는 이름. Kubernetes라면 pod 이름을 준다.
    .worker_name(std::env::var("POD_NAME").unwrap_or_else(|_| "local".into()))
    .lease_duration(Duration::from_secs(15))
    .flush_interval(Duration::from_millis(100))
    .max_concurrent_runs(200)
    .max_attempts(5) // 이 run 때문에 pod가 거듭 죽으면 여기서 멈춘다
    .shutdown_timeout(Duration::from_secs(20))
    .client_tool_timeout(Duration::from_secs(60))
    .model_provider(
        qwen_cloud()?
            // Qwen Cloud는 context window를 알려 주지 않는다. 압축 시점을 정하려면 넣어야 한다.
            .model("qwen3.7-plus", ModelSpec::new().context_window(131_072).output_speed(OutputSpeed::chars_per_sec(60)))
            .model("qwen3.6-flash", ModelSpec::new().context_window(131_072)),
    )
    .output_speed(OutputSpeed::Unlimited)
    .context_policy(
        ContextPolicy::new()
            .compaction(Compaction::auto().trigger_at(0.8).keep_recent(20).summary_model("qwen3.6-flash"))
            .run_summary(SummaryPolicy::cut().request_chars(400).response_chars(800)),
    )
    .agent_resolver(Instances::new(db.clone()))
    .observer("feed", Feed::new(db.clone()))
    .data(db.clone())
    .build()
    .await?;
```

**Python**

```python
import os

from stonetread import Compaction, ContextPolicy, ModelSpec, MysqlStore, OutputSpeed, Runtime, SummaryPolicy, qwen_cloud

# 모든 pod가 같은 데이터베이스를 쓴다. MysqlStore는 스키마를 올리지 않는다. 배포할 때 migrate가 올린다.
store = MysqlStore(os.environ["DATABASE_URL"])
await store.migrate()  # 아직 올리지 않은 것만 올린다. 여러 pod가 함께 불러도 차례로 돈다
runtime = Runtime(
    store=store,
    # run을 맡은 pod로 적히는 이름. Kubernetes라면 pod 이름을 준다.
    worker_name=os.environ.get("POD_NAME", "local"),
    lease_duration=15.0,
    flush_interval=0.1,
    max_concurrent_runs=200,
    max_attempts=5,  # 이 run 때문에 pod가 거듭 죽으면 여기서 멈춘다
    shutdown_timeout=20.0,
    client_tool_timeout=60.0,
    handle_signals=True,  # SIGTERM을 받으면 바로 shutdown을 시작한다. 아래 "내릴 때"
    model_providers=[
        qwen_cloud(models={
            # Qwen Cloud는 context window를 알려 주지 않는다. 압축 시점을 정하려면 넣어야 한다.
            "qwen3.7-plus": ModelSpec(context_window=131_072, output_speed=OutputSpeed.chars_per_sec(60)),
            "qwen3.6-flash": ModelSpec(context_window=131_072),
        }),
    ],
    output_speed=OutputSpeed.unlimited(),
    context_policy=ContextPolicy(
        compaction=Compaction.auto(trigger_at=0.8, keep_recent=20, summary_model="qwen3.6-flash"),
        run_summary=SummaryPolicy.cut(request_chars=400, response_chars=800),
    ),
    agent_resolver=Instances(db),
    observers={"feed": Feed(db)},
    data={"db": db},
)
```

- 제공자의 `model`(Python은 `models`)이 모델마다 다른 값을 받는다. `ModelSpec`의 context window는
  압축 시점을, `output_speed`는 그 모델의 기본 속도를 정한다. context window의 값은 예시다.
- pod는 서로의 주소를 몰라도 된다. 다른 pod의 구독자에게는 기록을 따라 읽어서 전한다. run이 도는
  thread는 쓰기 주기마다, 나머지는 1초에 한 번 확인한다. 도는 run의 지연은 같은 pod에서 쓰기 주기 한 번,
  다른 pod에서 두 번 안이다.
- 앱의 코드는 pod의 메모리에 둔 상태에 기대면 안 된다. resolver, `ContextSource`, observer는 어느
  pod에서든 불린다. observer는 run을 끝낸 pod가 맡아 부르고, 그 pod가 죽으면 맡은 시간이 지난 뒤 다른
  pod가 부른다. 계속 실패하는 observer는 기다림을 늘려 가며(1초, 2초, 4초, … 많아야 5분 간격) run이 끝난 때부터
  24시간(`observer_retry_for`) 다시 부르고, 그 뒤에 그만둔다. ERROR 로그 한 줄(observer, run, 시도 횟수, 마지막
  오류)이 남고 그 행에 `abandoned_at`이 적힌다. 맡은 시간(30초)을 넘겨 돌아오지 않는 부름도 실패한 시도로 센다.
- `max_concurrent_runs`는 pod마다의 한도다. 줄 선 run을 시작하거나 담당 기한이 지난 run을 인계받는 것도 이 안에서다.
  agent마다의 동시 실행 한도는 첫 구현에 넣지 않는다([설계 검토](../design/review.md)).
- 스키마는 `migrate`가 올린다(`MysqlStore::connect`는 올리지 않는다). 여러 pod가 함께 뜨며 부르면 잠금을 잡은
  pod 하나가 올리고, 나머지는 기다린다. 이미 올라가 있으면 아무것도 하지 않는다.
- **연결 풀.** `MysqlStore::connect`는 연결을 16개까지 연다. 실행부는 프로세스마다 11개까지 쓴다(쓰기 일
  여덟과 그 밖의 셋). 저장소의 세션은 `READ COMMITTED`로 쓰고 잠금을 2초까지 기다린다. 풀을 직접 만들려면(크기를
  달리할 때) `MysqlStore::pool_options()`로 만들어 `MysqlStore::from_pool(pool).await?`에 준다. 세션이 strict가
  아닌 풀은 받지 않는다(`INVALID_ARGUMENT`). Python의 `MysqlStore(url)`은 자기 풀을 만든다.
- **SQL 문은 로그에 남지 않는다.** 저장소의 문에는 사람의 메시지와 답, 이벤트가 들어 있다. sqlx는 그대로 두면 모든 문을
  `sqlx::query` target의 debug로, 1초를 넘는 문을 warn으로 글째 남긴다. 저장소가 만드는 풀은 둘 다 끈다. 풀을 직접
  만들면 같은 설정으로 붙는다:
  `MysqlStore::pool_options().max_connections(32).connect_with(MysqlStore::connect_options(&url)?).await?`.
  `connect_options`를 쓰지 않는 풀이라면 sqlx의 `log_statements`를 끄고 `log_slow_statements`를 debug 아래로 둔다.
- **MySQL의 `max_prepared_stmt_count`.** 저장소가 여는 연결 하나는 서버에 준비된 문(prepared statement)을 128개까지
  둔다(`connect_options`가 sqlx의 문 캐시를 128로 두고, `MysqlStore::connect`도 그것을 쓴다). 그래서 프로세스 하나는
  많아야 풀의 크기 × 128개를 쥔다: 기본 풀 16개면 2,048개이고, `pool_options()`로 더 큰 풀을 만들면 더 많다. 서버의
  `max_prepared_stmt_count`(기본 16,382)가 모든 클라이언트의 것을 합쳐 막으므로, 기본값이면 저장소를 쓰는 프로세스
  8개쯤이 들어간다. 운영하는 쪽은 그 값을 프로세스 수 × 풀의 크기 × 128에 서버를 쓰는 다른 것을 더한 것보다 크게
  둔다. 한도에 닿으면 문이 MySQL 오류 1461로 실패하고 저장소는 `STORE_FAILED`를 낸다.
- **MCP 서버의 TLS.** `McpToolset`은 `https://` 서버에 시스템의 CA 인증서로 붙는다. 작은 컨테이너 이미지에는
  `ca-certificates`를 넣는다. 없으면 `https://` 서버의 목록 읽기와 호출이 그 까닭을 말하며 보내지 않은 것이 된다. 같은
  말("TLS could not be set up, so https:// tool servers cannot be reached: the system's CA certificates could not be
  loaded; ...")이 target `stonetread_mcp`의 error 로그에 한 번 남는다. `http://` 서버는 그대로 된다.

### 저장소를 실행할 때 고른다

개발하는 컴퓨터에서는 메모리에, 배포한 pod에서는 MySQL에 두려면 저장소를 실행할 때 고른다. `.store(..)`는 저장소
그 자체도, `Arc<dyn Store>`도 받는다(`IntoStore`).

**Rust**

```rust
use std::sync::Arc;
use stonetread::prelude::*;
use stonetread::Store;

// DATABASE_URL이 있으면 MySQL, 없으면 메모리. 메모리의 것은 프로세스가 끝나면 없어진다.
let store: Arc<dyn Store> = match std::env::var("DATABASE_URL") {
    Ok(url) => {
        let store = MysqlStore::connect(&url).await?;
        store.migrate().await?;
        Arc::new(store)
    }
    Err(_) => Arc::new(MemoryStore::new()),
};
let runtime = Runtime::builder().store(store) /* 나머지 설정은 위와 같다 */;
```

**Python**

```python
import os

from stonetread import MemoryStore, MysqlStore

# DATABASE_URL이 있으면 MySQL, 없으면 메모리. 메모리의 것은 프로세스가 끝나면 없어진다.
url = os.environ.get("DATABASE_URL")
store: MysqlStore | MemoryStore
if url:
    store = MysqlStore(url)
    await store.migrate()
else:
    store = MemoryStore()
```

## 내릴 때

배포하면 Kubernetes가 pod에 `SIGTERM`을 보낸다. pod는 맡은 run의 담당을 내려놓고 나간다. 다른 pod가
담당 기한이 지나기를 기다리지 않고 바로 인계받는다.

**Rust**

```rust
axum::serve(listener, router)
    .with_graceful_shutdown(async move {
        stonetread::shutdown_signal().await; // SIGTERM(Kubernetes가 보낸다)이나 Ctrl-C가 오면 끝난다
        // HTTP 서버가 멈추기 전에 부른다. 이 pod의 구독이 끝나서 HTTP 서버가 기다릴 스트림이
        // 없어진다. 끊긴 화면은 after로 다른 pod에 다시 붙는다.
        runtime.shutdown().await;
    })
    .await?;
```

**Python**

```python
# FastAPI의 lifespan 안에서.
# uvicorn은 열린 연결이 닫힌 뒤에야 lifespan을 나간다. async with Runtime(...)을 나갈 때 부르는
# shutdown으로는 열린 SSE 응답을 끝내기에 늦다. 그래서 Runtime이 신호를 직접 받는다.
store = MysqlStore(os.environ["DATABASE_URL"])
await store.migrate()  # 위의 설정과 같다
async with Runtime(
    store=store,
    # ...
    handle_signals=True,  # SIGTERM, SIGINT: 구독을 끝내고 run을 내려놓은 뒤 원래의 처리기를 부른다
) as runtime:
    app.state.runtime = runtime
    yield
```

- **순서가 중요하다.** HTTP 서버는 열린 SSE 스트림이 끝나기를 기다린다. run 요청의 스트림은 thread가
  한가해질 때까지, `/events`의 스트림은 화면이 떠날 때까지 열려 있다. `shutdown`이 이 pod의 구독을 끝내므로, HTTP 서버가 멈추기 전에
  부르면 기다릴 것이 없어진다. [HTTP 서버에 붙이기](server.md)도 이 순서다. Rust는
  `with_graceful_shutdown` 안에서 부르고, Python은 `handle_signals=True`가 신호를 받는 즉시 시작한다.
  `handle_signals`는 그다음에 원래의 처리기를 부르므로 uvicorn도 평소처럼 멈춘다. 서버 없이 `asyncio.run`으로 도는
  프로그램에서도 `shutdown`을 마친 뒤 신호대로 끝난다.
- **fork한 뒤에 만든다(Python).** 저장소, 모델 제공자, `Runtime`은 일할 프로세스 안에서 만든다. 한 프로세스에서
  stonetread의 runtime이 한 번 시작하면(처음 만든 저장소, 제공자, `Runtime`에서. import할 때가 아니다), 그 프로세스가
  fork한 자식에서는 stonetread를 쓰는 것이 모두 `RuntimeError`다. 부모가 만든 것이든 자식이 새로 만든 것이든 같다:
  "stonetread: the framework's runtime was started before this process was forked; create stores, providers and
  Runtimes after the fork, for example in the worker's startup, and do not preload them". 그래서 fork 앞에 import하는
  것은 괜찮고, 부모는 아무것도 만들지 않는다. gunicorn의 `--preload`나 fork로 시작하는 multiprocessing에서 그렇다.
  uvicorn worker를 쓰는 gunicorn은 worker 안에서(lifespan에서) 만들면 되고 `--preload`하지 않는다.
- **막힌 `def` 도구는 프로세스를 붙잡지 않는다(Python).** 그 스레드가 daemon이라서 돌아오지 않는 `def` 도구가 있어도
  프로세스는 끝난다. 그 호출은 `unknown`이다.
- **`shutdown`이 하는 일.** 먼저 이 pod의 구독을 끝낸다. 새 run을 시작하지 않는다. 도는 run마다 다음
  단계가 저장되기를 `shutdown_timeout`만큼 기다린다. 받던 모델 응답이 끝나 답이 저장되거나, 실행 중인
  도구가 끝나 결과가 저장되는 것이 한 단계다. 그다음 담당을 내려놓는다. 그래서 배포할 때 메일 보내기 같은 도구가
  "결과를 모른다"가 되지 않는다. `shutdown_timeout` 안에 다음 단계에 닿지 못한 run만 아래의 "죽었을
  때"와 같다.
- **마지막 단계는 내려가는 pod가 끝낸다.** 답을 쓰는 단계나 승인, 클라이언트 도구에서 멈추는 단계처럼 그 단계로 run이
  끝나면, 내려가는 pod가 run을 끝내고 나간다. 모델에 다시 물어야 하는 run만 넘긴다.
- **넘긴 run은 3초쯤 안에 다른 pod가 가져간다.** 내려놓은 run은 1초의 여유 뒤 다른 pod의 첫 확인에서 인계된다. 그 뒤
  run이 다시 움직이기까지는 그 pod가 agent를 다시 조립하는 시간(resolver, `ContextSource`, toolset의 목록, MCP 서버에
  붙는 일)이다. 뜬 지 담당 기한(15초)이 안 된 pod는 담당 기한이 지난 run은 인계받지 않지만, 내려놓은 run은 가져간다.
  그래서 차례로 배포해도 넘긴 run이 멈춰 있지 않는다.
- Kubernetes의 유예 시간(기본 30초)은 `shutdown_timeout`보다 길어야 한다. 짧으면 기다리는 도중에 pod가
  죽는다.
- **`shutdown()` 없이 `Runtime`을 버리면** 그 실행부가 멈춘다. 설정을 다시 읽느라 `Runtime`을 새로 만드는
  프로세스나 테스트의 도우미가 그렇다. 새 run을 시작하지 않고, 돌던 run은 기다리지 않고 바로 넘기며(다른 pod가
  인계받는다), 경고를 남긴다. 다음 단계가 저장되기를 기다리려면 `shutdown()`을 부른다.
- **`shutdown()`이 끝난 뒤의 부름은 `SHUT_DOWN`이다.** 실행부가 필요한 부름이 모두 그렇고, 그때 기다리던
  `wait()`도 걸려 있지 않고 `SHUT_DOWN`을 돌려준다. 그 pod의 서버는 503으로 답하고, 부하 분산기가 클라이언트를
  다른 pod로 보낸다([HTTP 서버에 붙이기](server.md#오류를-http-상태로)). 내려가는 도중에 온 요청은 저장되고(다른
  pod나 다시 뜬 이 pod가 이어 간다), 답과 중지도 받는다.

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
3. pod 1이 run에 남은 agent 스냅숏에서 지침, 모델, 정책을 꺼낸다. resolver는 도구의 코드를 얻으려고만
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
| 잃는다 | 죽는 순간 받고 있던 모델 응답 가운데 화면에 나가지 않은 부분(다시 요청한다), 실행 중이던 도구의 결과([결정 D](../design/decisions.md)), 마지막 쓰기 주기에 아직 DB에 쓰지 못한 출력 |
| 사용자가 보는 것 | 쓰다 만 답은 쓰다 만 메시지로 남고, 그 아래에 새 답이 쓰인다. 인계될 때까지 담당 기한의 길이만큼 멈춘다 |

run이 끝난 직후에 죽었다면 run과 run 요약은 이미 저장되어 있다. observer에게 알릴 행은 끝낸 pod가 맡아
두었으므로, 맡은 시간이 지나면 다른 pod가 가져가 부른다. 그래서 observer는 두 번 불릴 수 있다
([앱의 기억 정책](memory.md)). 같은 run 때문에 pod가 거듭 죽으면, `max_attempts`를 넘긴 그
run은 `TOO_MANY_ATTEMPTS`로 실패하고 `RUN_ERROR`가 나간다.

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
맞다. 같은 호출을 다시 실행할 때 같은 값이기 때문이다. 이 id는 프레임워크가 만든다. 모델 제공자가
준 id는 `call_0`처럼 되풀이될 수 있어 쓰지 않는다.

**Rust**

```rust
/// 메일을 보낸다. 같은 tool call로는 한 번만 나간다.
#[tool(approval, idempotent)]
async fn send_mail(cx: &ToolContext, to: String, subject: String, body: String) -> ToolResult<String> {
    // 메일 서비스가 같은 키의 두 번째 요청을 버린다. 그래서 다시 실행해도 된다.
    let key = format!("{}/{}", cx.thread_id(), cx.tool_call_id());
    cx.data::<Mailer>().send_once(&key, cx.requested_by(), &to, &subject, &body).await?;
    Ok(format!("{to}에게 보냈다"))
}
```

**Python**

```python
@tool(approval=True, idempotent=True)
async def send_mail(ctx: ToolContext, to: str, subject: str, body: str) -> str:
    """메일을 보낸다. 같은 tool call로는 한 번만 나간다."""
    # 메일 서비스가 같은 키의 두 번째 요청을 버린다. 그래서 다시 실행해도 된다.
    key = f"{ctx.thread_id}/{ctx.tool_call_id}"
    await ctx.data["mailer"].send_once(key, ctx.requested_by, to, subject, body)
    return f"{to}에게 보냈다"
```

- run id는 같은 run 안의 다른 호출과 겹쳐서 키가 되지 못한다. `tool_call_id`는 호출마다 다르다.
- 표시가 없을 때가 기본이다. 잘못 붙이면 결제가 두 번 된다. 확실할 때만 붙인다.
- `approval`과 `idempotent`는 함께 쓸 수 있다. 승인은 실행하기 전의 일이고, `idempotent`는 실행하는
  중에 pod가 죽었을 때의 일이다.

## 글자가 나오는 속도

모델의 답은 조각이 몰려서 온다. 그대로 내보내면 화면이 덜컥거린다. `OutputSpeed`는 쓰기 주기마다 내보낼 글자
수를 정한다. 초당 40자에 쓰기 주기가 100ms면 4자씩이다. 모델이 더 빨리 써서 밀린 글자가 `max_lag`보다
오래 걸리게 되면 따라잡도록 빨라진다. 순서는 바뀌지 않는다. 답 뒤에 온 tool call은 답이 다 나간 뒤에
나간다. 속도를 정하지 않았으면 한 쓰기 주기 안에 온 것이 메시지마다 내용 이벤트 하나로 나간다. 엔진이 같은 메시지의
이어진 조각을 저장하기 전에 이어 붙이기 때문이다(하나가 64 KiB를 넘지 않을 만큼). 속도를 맞추는 길은 이어 붙이기로
바뀌지 않는다.

속도는 이 순서로 찾고, 먼저 찾은 것을 쓴다.

1. 이 run: `RunRequest::output_speed`
2. agent: `Agent::builder(..).output_speed`
3. 모델: `ModelSpec::output_speed`
4. Runtime의 기본값: `Runtime::builder().output_speed`

**Rust**

```rust
// agent: Instances가 nodeul을 조립할 때(나머지 설정은 줄였다). 화면에서 읽히는 속도로 쓴다.
Agent::builder(start.agent().clone())
    .output_speed(OutputSpeed::chars_per_sec(40).max_lag(Duration::from_secs(2)));

// run: 위젯의 버튼이 시작한 run. 사람이 글자가 나오는 것을 지켜보지 않는다.
RunRequest::new(&thread, "instance:nodeul").output_speed(OutputSpeed::Unlimited)
```

**Python**

```python
# agent: Instances가 nodeul을 조립할 때. 화면에서 읽히는 속도로 쓴다.
Agent(
    start.agent,
    model="qwen3.7-plus",   # 모델이 없으면 Agent(..)가 받지 않는다
    output_speed=OutputSpeed.chars_per_sec(40, max_lag=2.0),
    # ...
)

# run: 위젯의 버튼이 시작한 run. 사람이 글자가 나오는 것을 지켜보지 않는다.
await runtime.run(thread, "instance:nodeul", output_speed=OutputSpeed.unlimited())
```

위의 설정에서 각 run이 쓰는 속도다.

| run | 찾은 곳 | 속도 |
| --- | --- | --- |
| nodeul, `qwen3.7-plus` | agent | 초당 40자 |
| 검색봇, `qwen3.7-plus` | 모델 | 초당 60자 |
| 검색봇, `qwen3.6-flash` | Runtime | 받는 대로 |
| 위젯이 시작한 nodeul의 run | run | 받는 대로 |

- **속도는 run이 끝나는 시각을 늦춘다.** run은 글자가 다 나간 뒤에 끝난다. 한 thread의 run은 하나씩
  돌므로, 줄 선 다음 agent도 그만큼 늦게 시작한다. 여러 agent가 있는 thread에서는 늦어짐이 쌓인다.
  `max_lag`가 그 상한이다.
- 저장하는 단위와 보내는 단위가 같아서, 늦게 붙은 화면은 같은 조각을 같은 순서로 받는다.

## 압축과 run 요약

`ContextPolicy`는 Runtime에 기본값을 두고 agent가 통째로 덮어쓴다.

- **압축**은 thread 하나의 긴 대화에서 앞부분을 압축 요약으로 대신하는 것이다. 모델 요청을 만들 때,
  요청이 그 모델의 context window의 80%를 넘으면 일어난다. 최근 메시지 20개는 그대로 두고 그 앞의 압축
  요약을 `qwen3.6-flash`가 쓴다. 메시지는 지우지 않는다. 압축 요약이 어디까지를 대신하는지(`through_seq`)를
  따로 저장하고, 사람의 화면은 그대로다.
- 압축은 thread와 agent마다 저장한다. agent마다 보는 대화가 다르기 때문이다(남의 숨은 메시지는
  빠지고 자기 도구 결과는 들어간다). 경계는 도구를 부른 답과 그 결과들 사이에 오지 않는다.
- 압축하려면 context window를 알아야 한다. 그래서 `ModelSpec`에 넣는다. 압축한 다음 요청은 앞부분이
  달라져서 provider의 캐시를 한 번 잃는다.
- **run 요약**은 끝난 run 하나가 무엇이었는지를 적은 것이다. 모델을 부르지 않고 요청 400자, 응답
  800자로 자른다. 성공한 run에만 쓰고, 질문을 거친 일이면 처음의 요청과 마지막 응답으로 만든다. run을 끝내는
  트랜잭션에 함께 저장된다. `RecentRuns`와 피드가 이것을 쓴다. `SummaryPolicy::Off`면 둘 다 받을 것이 없다.
- **도구 결과의 한도.** 모델이 읽는 도구 결과 하나는 agent의 `tool_result_limit`에서 자른다. 기본은 128 KiB이고 1 KiB에서
  1 MiB까지 정한다(`ContextPolicy::new().tool_result_limit(bytes)`, Python `ContextPolicy(.., tool_result_limit=..)`).
  자른 결과의 끝에는 표시가 붙고, 온전한 결과는 저장소에도 화면에도 남지 않는다. 결과 하나가 1 MiB면 그 thread의 뒤의
  요청마다 들어가서 이 예제의 131,072 토큰 창을 넘친다.
- agent가 준 `ContextPolicy`는 Runtime의 것을 통째로 갈음한다. `ContextPolicy::new()`에서 시작하므로 정하지 않은 값은
  Runtime의 것이 아니라 기본값이다.

**Rust**

```rust
// 대화가 짧고 답이 긴 agent. 압축은 끄고, 다른 thread에 전할 응답은 짧게 자른다.
Agent::builder(start.agent().clone())
    .context_policy(
        ContextPolicy::new()
            .compaction(Compaction::Off)
            .run_summary(SummaryPolicy::cut().request_chars(200).response_chars(300)),
    )
    // ...
```

**Python**

```python
# 대화가 짧고 답이 긴 agent. 압축은 끄고, 다른 thread에 전할 응답은 짧게 자른다.
Agent(
    start.agent,
    model="qwen3.7-plus",
    context_policy=ContextPolicy(compaction=Compaction.off(), run_summary=SummaryPolicy.cut(request_chars=200, response_chars=300)),
    # ...
)
```

## thread를 보관하거나 지울 때

- **보관(`archive_thread`)은 아무것도 멈추지 않는다.** 이미 도는 run은 끝까지 돌고, 그 답을 보관한 thread에 쓸 수 있다.
  그 뒤로 그 thread는 run, 메시지, 답을 받지 않는다(`THREAD_ARCHIVED`, 서버는 409).
- **지우기(`delete_thread`)는 멈춘다.** 그 thread의 run을 멈추고, 열린 구독은 `stonetread.closing`
  (`"reason": "thread_deleted"`)을 보내고 끝난다. 그 뒤의 읽기는 `THREAD_DELETED`다(서버는 410). 지운 thread의 id는 다시
  쓸 수 없다. 지운 pod의 구독은 지우기 앞의 이벤트를 먼저 받지만, 다른 pod의 구독은 마지막 이벤트 없이 닫기만 받을 수
  있다(그 pod가 따라 읽기 전에 이벤트가 지워진다).

## 오래된 이벤트

**끝난 run의 이벤트는 24시간 뒤에 지운다**([결정 J](../design/decisions.md)). `st_events`는 내보낸 AG-UI
이벤트를 한 행에 하나씩 쌓고, 같은 글의 메시지보다 스무 배쯤 크다(모델의 조각마다 이벤트였던 2026-11-15에 잰 것이고,
조각을 잇게 된 뒤로는 다시 재지 않았다). 지워도 대화 내역은 메시지에 남는다.

지우는 방법은 이렇다. 지우는 쪽은 thread 행을 먼저 잡고, 도는 run의 이벤트는 지우지 않고, 조금씩 나눠 지운다. 지운 위치는 `st_threads.last_pruned_event_seq`에 적고([저장부](../design/storage.md)), 지운
범위를 가리키는 `after`는 `join`으로 바뀐다([출력부](../design/output.md#시작하는-방법)).

## 넘으면 잘리거나 빠지는 것

앱을 쓰다 만나는 한도다. 넘어도 run이 실패하지 않고 잘리거나 빠지는 것이 많아서, 무엇이 보이는지를 함께 적는다.

| 넘는 것 | 일어나는 일 | 보이는 것 |
| --- | --- | --- |
| 도구의 결과가 agent의 `tool_result_limit`(기본 128 KiB, 많아야 1 MiB)를 넘는다 | 글자의 경계에서 자른다. 호출의 상태는 도구가 말한 대로다. 온전한 결과는 어디에도 남지 않는다 | 모델이 결과 끝에서 "[Cut: the result was {n} bytes; only the first {kept} bytes are kept.]"를 읽는다 |
| toolset 도구의 전체 이름 `{toolset}__{tool}`이 이름의 규칙(1~64자의 영문자, 숫자, `_`, `-`이고 첫 글자는 영문자나 `_`)에 맞지 않거나, 입력 schema가 객체의 schema가 아니거나 32단계보다 깊거나 64 KiB를 넘는다 | 그 run에 그 도구를 내놓지 않는다 | run마다 경고 하나(toolset, 도구, 까닭). 모델은 그 도구를 모른다 |
| toolset 도구의 설명이 16 KiB를 넘는다 | 글자의 경계에서 자른다 | 설명이 " [Cut: the description was {n} bytes.]"로 끝난다 |
| MCP 목록 하나가 도구 1000개, 정의 8 MiB, 100쪽을 넘는다 | 그 목록을 읽지 못한 것으로 본다. 마지막으로 읽은 목록도 쓰지 않는다 | 그 toolset 없이 run이 시작한다. 경고 하나 |
| toolset이 도구를 64개보다 많이 준다 | 서버가 준 차례로 앞의 64개를 쓴다 | toolset의 경고 |
| toolset이 한 도구를 두 번 준다 | 앞의 것을 쓴다 | 경고 하나 |
| toolset 계정의 이름표가 255자를 넘는다 | run이 시작할 때 실패한다 | `AGENT_SETUP_FAILED`(그 toolset의 이름이 글에 있다) |
| `expires_in`이 최대값(1,000년)을 넘는다 | 최대값으로 본다. 사실상 만료되지 않는다 | 경고 하나 |
| 모델의 답이 16 MiB에 닿는다 | 받은 데까지를 쓰다 만 메시지로 닫고 run이 실패한다 | `MODEL_FAILED` |
| 도구의 인자가 100단계보다 깊게 들어 있다 | 그 호출은 실행하지 않고 `failed`다 | 모델이 인자가 틀렸다는 결과를 읽는다 |
| 오류의 글이 64 KiB를 넘는다 | 자른다 | 글의 끝이 "…"다 |

저장소가 받는 값의 한계(id, 이름, 글과 JSON의 크기)는 [저장부](../design/storage.md#값의-한계)에 있다. 그것을 넘는 값은
잘리지 않고 `INVALID_ARGUMENT`(id면 `INVALID_ID`)다.

## 로그

run에 관해 프레임워크가 남기는 줄이다.

| 수준 | 줄 | 실린 것 |
| --- | --- | --- |
| info | `run taken over` | thread, run, attempt, 앞의 담당 pod, `lease lapsed`나 `handed over` |
| warn | `run lease lost; stopping its body` | thread, run, attempt, 까닭. 다른 프로세스가 지운 thread의 run도 이것이다 |
| info | `the run's thread was deleted; stopping its body` | thread, run, attempt. 이 프로세스가 run이 있는 thread를 지웠을 때 |
| warn | 도구가 패닉했다 | thread, run, 도구, 호출. 호출은 `failed`이고 일어난 일은 모르며, 다시 실행할지 묻지 않는다 |
| warn | ``a tool's custom event uses StoneTread's own prefix `stonetread.`; it is not passed on`` | thread, run, 호출, 이름. 호출마다 한 번. 도구의 custom 이벤트 이름이 `stonetread.`로 시작해서, 그 이벤트는 저장하지도 화면에 보내지도 않았다 |
| error | observer를 그만두었다 | observer, run, 시도 횟수, 마지막 오류 |

Python 바인딩은 logger `logging.getLogger("stonetread")`에 남긴다.

| 수준 | 줄 | 실린 것 |
| --- | --- | --- |
| warning | `<hook> failed with <ClassName> (ref <ref>): <text>` | traceback. `ref`는 화면의 글이 보여 주는 것과 같다([HTTP 서버에 붙이기](server.md#오류를-http-상태로)) |
| error | hook이 `SystemExit`나 `KeyboardInterrupt`를 던졌다 | traceback. 그 hook의 실패이고 프로세스의 것이 아니다 |
| warning | `stonetread: all 32 threads for plain def hooks are busy; a hook waits (a blocking tool without a timeout?)` | 많아야 1분에 한 번 |
| warning | 끝낼 때 아직 도는 그냥 `def` hook | 그 hook과 돈 시간 |

thread의 run을 상태, attempt, 담당 pod와 함께 보려면 저장소를 읽는다. Rust는 `Store::runs`에
`stonetread::store::RunQuery::new(thread)`를 준다(`status`, `attempt`, `lease_owner`).

## 이 예제가 설계에 요구하는 것

- **모델마다의 설정(`ModelSpec`).** 속도를 찾는 순서에 모델이 있고, 압축에는 context window가 필요하다.
- **`shutdown`의 순서.** 이 pod의 구독을 먼저 끝내고, 새 run을 시작하지 않고, 도는 run마다 다음 단계가
  저장되기를 `shutdown_timeout`만큼 기다린 뒤 담당을 내려놓는다. 그리고 HTTP 서버보다 먼저
  불린다.
- **도구가 자기 호출의 id를 읽는 길(`tool_call_id`).** `idempotent`를 안전하게 붙이려면 필요하다.
  id는 프레임워크가 만든다.
- **pod 하나가 맡는 양의 한도(`max_concurrent_runs`)와 한 run을 시작하고 인계받는 횟수의 한도(`max_attempts`).** agent마다의
  한도는 미뤘다.
- **인계받은 run은 처음의 agent 스냅숏으로 돌고, 어디까지 왔는지를 저장된 것에서 계산한다.** 화면에
  나간 글은 쓰다 만 메시지로 남고, 결과를 모르는 승인 도구 호출은 사람에게 묻는다.
- **끝난 run의 이벤트는 24시간 뒤에 지운다.** 지우는 방법은 위와 같다.
