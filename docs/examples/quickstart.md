# 빠른 시작

API 키 없이 agent가 도구를 호출하고 답하는 과정을 실행한다. 예제의 `ScriptedProvider`는 첫 번째 모델 요청에서 `weather`를 호출하고, 도구 결과를 받은 다음 요청에서 최종 답을 반환한다. 날씨와 답변은 확인하기 쉽도록 고정했다.

## 프로젝트 준비

저장소 안에서 바로 따라 하려면 각 언어 탭의 **전체 코드**를 펼치고 실행 명령을 복사해 저장소 루트에서 실행한다. 파일 이름이 표시된 코드 블록의 복사 버튼을 누르면 import와 진입점까지 복사된다. 필수 서비스나 환경 변수가 있는 예제는 해당 절의 준비 안내부터 따른다.

다른 파일 이름으로 실험해도 된다. Rust 전체 코드는 `examples/handbook/src/bin/my-example.rs`에 저장하고 명령 끝의 `--bin` 값을 `my-example`로 바꾼다. Python은 원하는 곳에 `my_example.py`로 저장하고 `uv run --locked --project examples/handbook python ./my_example.py`로 실행한다.

새 프로젝트에 빠른 시작 코드를 복사하려면 StoneTread 저장소를 `stonetread/`에 체크아웃하고 그 **상위 디렉터리**에서 아래 명령을 실행한다. 로컬 소스를 빌드하려면 Rust 1.100 이상이 필요하다. Python 예제는 uv와 CPython 3.14 이상을 사용하며, 첫 설치 때 같은 Rust 소스에서 확장 모듈을 빌드한다.

**Rust**

```sh
cargo new hello-stonetread-rs
cd hello-stonetread-rs
cargo add stonetread --path ../stonetread/crates/stonetread
cargo add tokio@1 --features macros,rt-multi-thread
cargo add serde_json@1
```

**Python**

```sh
uv init --python 3.14 hello-stonetread-py
cd hello-stonetread-py
uv add ../stonetread/crates/stonetread-py
```

## 답을 기다려 받기

Rust는 `src/main.rs`에 저장한 뒤 `cargo run`을, Python은 `main.py`에 저장한 뒤 `uv run python main.py`를 실행한다. 두 프로그램 모두 `서울은 맑고 12도입니다.`를 출력한다.

**Rust**

```rust
let message = Message::user("서울 날씨 어때?");
let request = RunRequest::new(&thread, "assistant").message(message);
let run = runtime.run(request).await?;

let result = run.wait().await?;
println!("{}", result.text());
```

[전체 코드](../../examples/handbook/src/bin/quickstart-weather.rs)

**Python**

```python
run = await runtime.run(
    thread, agent=agent.key,
    messages=[Message.user("서울 날씨 어때?")],
)

result = await run.wait()
print(result.text)
```

[전체 코드](../../examples/handbook/python/quickstart-weather.py)

`Runtime`에 `ModelProvider`와 `Agent`를 등록한다. `Agent.model`은 해당 `ModelProvider`가 처리할 모델 이름이다. `run()`이 반환하면 요청이 접수됐고, `wait()`가 반환하면 그 run의 실행 결과를 읽을 수 있다. 자체 모델 서버 또는 Qwen Cloud를 연결하려면 [ModelProvider](../components/model-provider.mdx)를 참고한다.

## 나오는 대로 받기

같은 agent로 새 대화를 시작하면서 도구 호출과 답변 조각을 화면에 표시하려면 **먼저 구독을 연다**. 전체 코드를 실행하면 `[도구: weather]` 다음에 답변이 출력된다.

**Rust**

```rust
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

[전체 코드](../../examples/handbook/src/bin/quickstart-stream.rs)

**Python**

```python
async for frame in frames:
    event = frame.event
    match event["type"]:
        case "TEXT_MESSAGE_CONTENT":
            print(event["delta"], end="", flush=True)
        case "TOOL_CALL_START":
            print(f"\n[도구: {event['toolCallName']}]")
        case "RUN_FINISHED":
            print()
```

[전체 코드](../../examples/handbook/python/quickstart-stream.py)

`until_idle`을 사용하면 실행 중이거나 바로 시작할 run이 없고 완료 알림을 한 번씩 시도한 뒤 구독이 끝난다. 재접속할 때는 마지막으로 적용한 `Frame.seq`를 보관한다. 프레임에 순번이 없으면 이전 값을 유지한다. [스트리밍과 재접속](../components/streaming.mdx)

## 화면의 요청에 답하기

AG-UI 클라이언트를 쓰는 HTTP 서버에서는 `respond()`가 새 사용자 메시지와 응답 run의 예약을 함께 저장하고 구독을 반환한다. 이 예제 서버는 로컬 요청자를 `user:demo`로 고정한다. 전체 코드의 명령으로 서버 하나를 시작하고, 다른 터미널에서 아래 요청을 보낸다.

**Rust**

```rust
let stream = runtime
    .respond(
        &thread,
        "assistant",
        &request,
        &Author::user("demo"),
        cursor.after,
    )
    .await
    .map_err(http_error)?;
Ok(agui::sse(stream))
```

[전체 코드](../../examples/handbook/src/bin/streaming-server.rs)

**Python**

```python
@app.post("/threads/{thread}/runs")
async def start(thread: str, request: Request, after: int | None = None) -> StreamingResponse:
    runtime: Runtime = request.app.state.runtime
    stream = await runtime.respond(thread, "assistant", await request.body(), by="user:demo", after=after)
    return sse_response(stream.as_sse())
```

[전체 코드](../../examples/handbook/python/streaming-server.py)

```sh
curl -sS -N http://127.0.0.1:18086/threads/demo/runs \
  -H 'Content-Type: application/json' \
  -d '{"threadId":"demo","runId":"client-1","messages":[{"id":"m1","role":"user","content":"안녕"}]}'
```

`TEXT_MESSAGE_CONTENT`의 답은 `안녕하세요!`다. `RUN_FINISHED` 뒤에 응답이 닫히면 서버를 Ctrl+C로 종료한다.

[HTTP 서버 예제](server.md)에서 라우팅과 오류 처리를, [컴포넌트별 사용법](../components/index.mdx)에서 승인·도구·저장소를 이어서 살펴볼 수 있다.
