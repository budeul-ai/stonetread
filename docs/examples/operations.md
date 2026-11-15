# 운영: pod, 속도, 압축

서버 pod 여러 대를 DB 하나에 붙인다. 내릴 때와 죽었을 때 일어나는 일, idempotent 도구, 글자가 나오는 속도, 압축과 run 요약의 정책.

> **설계 스케치**
>
> 아직 구현되지 않은 API다. 이름과 모양을 정하려고 쓴 예제다.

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
| `client_tool_timeout` | 60초 | 화면이 클라이언트 도구의 결과를 보내기를 기다리는 시간. 지나면 "화면이 답하지 않았다"가 결과가 된다 |
| `handle_signals` (Python) | 켬 | `SIGTERM`을 받으면 바로 `shutdown`을 시작한다. uvicorn 아래에서 필요하다 |

**Rust**

```rust
use std::time::Duration;
use stonetread::prelude::*;

let url = std::env::var("DATABASE_URL")?;
let runtime = Runtime::builder()
    // 모든 pod가 같은 데이터베이스를 쓴다.
    .store(MysqlStore::connect(&url).await?)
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
    .context_policy(ContextPolicy {
        compaction: Compaction::auto().trigger_at(0.8).keep_recent(20).summary_model("qwen3.6-flash"),
        run_summary: SummaryPolicy::cut().request_chars(400).response_chars(800),
    })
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

runtime = Runtime(
    # 모든 pod가 같은 데이터베이스를 쓴다.
    store=MysqlStore(os.environ["DATABASE_URL"]),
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
  pod가 부른다.
- `max_concurrent_runs`는 pod마다의 한도다. 줄 선 run을 시작하거나 담당 기한이 지난 run을 인계받는 것도 이 안에서다.
  agent마다의 동시 실행 한도는 첫 구현에 넣지 않는다([설계 검토](../design/review.md)).
- 여러 pod가 함께 뜨면 잠금을 잡은 pod 하나가 스키마를 올리고, 나머지는 기다린다.

## 내릴 때

배포하면 Kubernetes가 pod에 `SIGTERM`을 보낸다. pod는 맡은 run의 담당을 내려놓고 나간다. 다른 pod가
담당 기한이 지나기를 기다리지 않고 바로 인계받는다.

**Rust**

```rust
axum::serve(listener, router)
    .with_graceful_shutdown(async move {
        shutdown_signal().await; // SIGTERM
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
async with Runtime(
    store=MysqlStore(os.environ["DATABASE_URL"]),
    # ...
    handle_signals=True,  # SIGTERM, SIGINT: 구독을 끝내고 run을 내려놓은 뒤 원래의 처리기를 부른다
) as runtime:
    app.state.runtime = runtime
    yield
```

- **순서가 중요하다.** HTTP 서버는 열린 SSE 스트림이 끝나기를 기다리고, 스트림은 thread가
  한가해질 때까지 열려 있다. `shutdown`이 이 pod의 구독을 끝내므로, HTTP 서버가 멈추기 전에
  부르면 기다릴 것이 없어진다. [HTTP 서버에 붙이기](server.md)도 이 순서다. Rust는
  `with_graceful_shutdown` 안에서 부르고, Python은 `handle_signals=True`가 신호를 받는 즉시 시작한다.
  `handle_signals`는 그다음에 원래의 처리기를 부르므로 uvicorn도 평소처럼 멈춘다.
- **`shutdown`이 하는 일.** 먼저 이 pod의 구독을 끝낸다. 새 run을 시작하지 않는다. 도는 run마다 다음
  단계가 저장되기를 `shutdown_timeout`만큼 기다린다. 받던 모델 응답이 끝나 답이 저장되거나, 실행 중인
  도구가 끝나 결과가 저장되는 것이 한 단계다. 그다음 담당을 내려놓는다. 그래서 배포할 때 메일 보내기 같은 도구가
  "결과를 모른다"가 되지 않는다. `shutdown_timeout` 안에 다음 단계에 닿지 못한 run만 아래의 "죽었을
  때"와 같다.
- Kubernetes의 유예 시간(기본 30초)은 `shutdown_timeout`보다 길어야 한다. 짧으면 기다리는 도중에 pod가
  죽는다.

## pod가 죽었을 때

pod 2가 갑자기 죽었다. 그때 thread t1에서는 AA가 답을 쓰고 있었고, thread t2에서는 `send_mail`이 돌고
있었다.

1. pod 2가 담당 기한을 뒤로 미루지 못한다. 15초가 지나면 두 run의 담당 기한이 지난다. 시각은 DB의
   시계로만 비교한다.
2. pod 1이 담당 기한이 지난 두 run을 보고 인계받는다. 자기 DB 호출이 담당 기한의 길이만큼 끊김 없이
   성공한 pod만, 기한이 여유 있게 지난 run만 인계받는다. run의 `attempt`가 오른다. 되살아난 pod 2는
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
나간다.

속도는 이 순서로 찾고, 먼저 찾은 것을 쓴다.

1. 이 run: `RunRequest::output_speed`
2. agent: `Agent::builder(..).output_speed`
3. 모델: `ModelSpec::output_speed`
4. Runtime의 기본값: `Runtime::builder().output_speed`

**Rust**

```rust
// agent: Instances가 nodeul을 조립할 때. 화면에서 읽히는 속도로 쓴다.
Agent::builder(start.agent().clone())
    .output_speed(OutputSpeed::chars_per_sec(40).max_lag(Duration::from_secs(2)))
    // ...

// run: 위젯의 버튼이 시작한 run. 사람이 글자가 나오는 것을 지켜보지 않는다.
RunRequest::new(&thread, "instance:nodeul").output_speed(OutputSpeed::Unlimited)
```

**Python**

```python
# agent: Instances가 nodeul을 조립할 때. 화면에서 읽히는 속도로 쓴다.
Agent(
    start.agent,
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

**Rust**

```rust
// 대화가 짧고 답이 긴 agent. 압축은 끄고, 다른 thread에 전할 응답은 짧게 자른다.
Agent::builder(start.agent().clone())
    .context_policy(ContextPolicy {
        compaction: Compaction::Off,
        run_summary: SummaryPolicy::cut().request_chars(200).response_chars(300),
    })
    // ...
```

**Python**

```python
# 대화가 짧고 답이 긴 agent. 압축은 끄고, 다른 thread에 전할 응답은 짧게 자른다.
Agent(
    start.agent,
    context_policy=ContextPolicy(compaction=Compaction.off(), run_summary=SummaryPolicy.cut(request_chars=200, response_chars=300)),
    # ...
)
```

## 오래된 이벤트

**끝난 run의 이벤트는 24시간 뒤에 지운다**([결정 J](../design/decisions.md)). `st_events`는 내보낸 AG-UI
이벤트를 한 행에 하나씩 쌓고, 같은 글의 메시지보다 스무 배쯤 크다. 지워도 대화 내역은 메시지에 남는다.

지우는 방법은 이렇다. 지우는 쪽은 thread 행을 먼저 잡고, 가장 새 이벤트와 도는 run의 이벤트는 지우지
않고, 조금씩 나눠 지운다. 지운 위치는 `st_threads.last_pruned_event_seq`에 적고([저장부](../design/storage.md)), 지운
범위를 가리키는 `after`는 `join`으로 바뀐다([출력부](../design/output.md#시작하는-방법)).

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
