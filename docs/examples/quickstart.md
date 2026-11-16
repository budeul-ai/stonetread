# 가장 작은 예제

> Python 바인딩은 2026-11-16에 멈췄다. 이 쪽의 Python 코드와 글은 그날까지의 구현과 결정을 적은 것이고, 그 가운데
> 일부는 아직 코드에 없다. 무엇을 돌려 보았는지는 [상태](../status.md)에 있다.

agent 하나와 도구 하나로 질문에 답한다. Rust와 Python.

agent 하나가 도구 하나를 써서 질문에 답한다. 저장소는 메모리에 두고, 모델은 Qwen Cloud를 쓴다.
키는 환경 변수 `QWEN_API_KEY`와 `QWEN_BASE_URL`에서 읽는다.

## 답을 기다려 받기

**Rust**

```rust
use stonetread::prelude::*;

/// 도시의 지금 날씨를 알려 준다.
#[tool]
async fn weather(city: String) -> ToolResult<String> {
    Ok(format!("{city}: 맑음, 12도"))
}

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let agent = Agent::builder("assistant")
        .model("qwen3.7-plus")
        .instructions("너는 짧고 정확하게 답하는 조수다.")
        .tool(weather)
        .build()?;

    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(qwen_cloud()?)
        .agent(agent)
        .build()
        .await?;

    let thread = ThreadId::generate();
    let run = runtime
        .run(RunRequest::new(&thread, "assistant").message(Message::user("서울 날씨 어때?")))
        .await?;

    let result = run.wait().await?;
    println!("{}", result.text());

    runtime.shutdown().await;
    Ok(())
}
```

**Python**

```python
import asyncio
from stonetread import Agent, MemoryStore, Message, Runtime, qwen_cloud, tool


@tool
async def weather(city: str) -> str:
    """도시의 지금 날씨를 알려 준다."""
    return f"{city}: 맑음, 12도"


async def main() -> None:
    agent = Agent(
        "assistant",
        model="qwen3.7-plus",
        instructions="너는 짧고 정확하게 답하는 조수다.",
        tools=[weather],
    )

    async with Runtime(
        store=MemoryStore(),
        model_providers=[qwen_cloud()],
        agents=[agent],
    ) as runtime:
        thread = "thread-1"
        run = await runtime.run(thread, "assistant", messages=[Message.user("서울 날씨 어때?")])

        result = await run.wait()
        print(result.text)


asyncio.run(main())
```

- `run()`은 run이 생기면 바로 돌아온다. 일은 뒤에서 계속된다. `wait()`는 그 run이 끝날 때까지
  기다린다. 스크립트와 테스트에서 쓰는 편의 기능이다.
- 도구의 이름, 설명, 인자 스키마는 함수에서 나온다. Rust는 함수 이름과 문서 주석과 인자 타입에서,
  Python은 함수 이름과 docstring과 타입 힌트에서 만든다.
- thread는 처음 쓰일 때 생긴다. id는 앱이 정한다.

## 나오는 대로 받기

화면에 글자가 써지는 것처럼 받으려면 thread를 구독한다. 받는 것은 AG-UI 이벤트이고, 이벤트마다
thread 안의 순번이 붙어 있다.

**Rust**

```rust
use stonetread::agui::Event;

let mut frames = runtime.subscribe(&thread, Subscribe::beginning().until_idle()).await?;
runtime
    .run(RunRequest::new(&thread, "assistant").message(Message::user("서울 날씨 어때?")))
    .await?;

while let Some(frame) = frames.next().await {
    let frame = frame?;
    match &frame.event {
        Event::TextMessageContent(e) => print!("{}", e.delta),
        Event::ToolCallStart(e) => println!("\n[도구: {}]", e.tool_call_name),
        Event::RunFinished(_) => println!(),
        _ => {}
    }
}
```

**Python**

```python
frames = runtime.subscribe(thread, beginning=True, until_idle=True)
await runtime.run(thread, "assistant", messages=[Message.user("서울 날씨 어때?")])

async for frame in frames:
    event = frame.event  # AG-UI 이벤트 dict. frame.seq는 순번이고, 따라잡기 이벤트에는 없다(None).
    match event["type"]:
        case "TEXT_MESSAGE_CONTENT":
            print(event["delta"], end="", flush=True)
        case "TOOL_CALL_START":
            print(f"\n[도구: {event['toolCallName']}]")
        case "RUN_FINISHED":
            print()
```

- 구독은 run과 상관없이 thread에 붙는다. 그래서 run을 누가 시작했든 같은 것을 받는다.
- `until_idle`은 thread가 한가해지면 스트림을 끝낸다. 한가하다는 것은 도는 run이 없고, 지금 시작할 수
  있는 run도 없고(줄 선 run이 사람의 답이나 클라이언트 도구의 결과를 기다리는 경우도 여기에 든다), 끝난
  run의 observer를 모두 한 번씩 불러 본 때다. 실패한 시도도 친다. 빼면 계속 열려 있다.
- 글자가 나오는 속도는 따로 정하지 않으면 모델이 주는 대로다. [운영](operations.md)에서
  정한다.

## 화면의 요청에 답하기

화면(AG-UI 클라이언트)이 보낸 요청에 답하는 HTTP 엔드포인트 하나다. 위의 `runtime`을 axum에 붙인다.

**Rust**

```rust
use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::post;
use stonetread::agui;

/// 화면이 보낸 AG-UI 요청을 받고, assistant가 답하게 하고, 이어지는 이벤트를 SSE로 준다.
async fn run(
    State(runtime): State<Runtime>,
    Path(thread): Path<ThreadId>,
    agui::Input(request): agui::Input,
) -> Result<agui::Sse, (StatusCode, String)> {
    let me = Author::user("1"); // 실제 앱은 로그인한 사람을 확인해서 넣는다
    match runtime.respond(&thread, "assistant", &request, &me, None).await {
        Ok(events) => Ok(agui::sse(events)),
        // 오류를 HTTP 상태로 가르는 표는 "HTTP 서버에 붙이기"에 있다. 여기서는 모두 500이다.
        Err(e) => Err((StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    }
}

let router = Router::new()
    .route("/threads/{thread}/runs", post(run))
    .with_state(runtime.clone());
let listener = tokio::net::TcpListener::bind("127.0.0.1:8080").await?;
axum::serve(listener, router).await?;
```

- `respond`는 요청을 저장하고, 사람의 새 메시지가 있으면 assistant의 run을 시작하고, thread가 한가해질 때까지의
  이벤트를 준다. `agui::sse`가 그것을 SSE 응답으로 싣는다. Python에는 아직 없다.
- 오류를 HTTP 상태로 가르는 표와 나머지 엔드포인트(thread에 붙기, 대화 읽기, 멈추기)는
  [HTTP 서버에 붙이기](server.md)에 있다.

## 이 예제가 설계에 요구하는 것

- `Runtime` 하나가 저장소, 모델 제공자, agent, 뒤에서 도는 일을 모두 갖는다. 앱이 들고 있는 것은
  이것 하나다.
- agent 하나가 화면의 요청 하나에 답하는 것은 부름 하나다(`respond`).
- 같은 이름의 것이 두 언어에 있다: `Agent`, `Runtime`, `Message`, `tool`, `run`, `subscribe`.
  Python의 키워드 인자는 Rust 빌더의 메서드와 이름이 같다. 여러 번 부르는 단수 메서드는 복수 키워드
  인자가 된다(`.tool`과 `tools=`).
