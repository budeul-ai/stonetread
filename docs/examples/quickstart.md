# 빠른 시작

API 키 없이 agent가 도구를 호출하고 답하는 과정을 실행한다. 예제의 `ScriptedProvider`는 첫 번째 모델 요청에서 `weather`를 호출하고, 도구 결과를 받은 다음 요청에서 최종 답을 반환한다. 날씨와 답변은 확인하기 쉽도록 고정했다.

## 프로젝트 준비

Rust는 1.100 이상, Python은 일반 또는 free-threaded CPython 3.14 이상을 사용한다.
새 프로젝트라면 아래 명령으로 시작한다. SDK를 수정하고 있다면 **저장소에서 실행하기**를 따른다.

**Rust**

```sh
cargo new hello-stonetread-rs
cd hello-stonetread-rs
cargo add stonetread@0.4.5
cargo add tokio@1 --features macros,rt-multi-thread
cargo add serde_json@1
```

**Python**

```sh
uv init --python 3.14 hello-stonetread-py
cd hello-stonetread-py
uv add "stonetread==0.4.5"
```

Python wheel 대상은 Linux x86_64(glibc 2.28 이상)와 macOS 11 이상 arm64다.
소스에서 확장 모듈을 빌드할 때는 Rust와 시스템 빌드 도구가 필요하다.

### 저장소에서 실행하기

각 언어 탭의 **전체 코드**를 펼치고 실행 명령을 복사해 저장소 루트에서 실행한다.
예제의 코드를 바꿔 보려면 Rust 코드는 `examples/handbook/src/bin/my-example.rs`에 저장하고
`--bin` 값을 `my-example`로 바꾼다. Python 코드는 `my_example.py`로 저장하고
`uv run --locked --project examples/handbook python ./my_example.py`로 실행한다.

별도 프로젝트가 로컬 SDK를 사용하려면 `stonetread/`와 같은 상위 디렉터리에 프로젝트를 만들고
위의 StoneTread 설치 명령을 각각 `cargo add stonetread --path ../stonetread/crates/stonetread` 또는
`uv add ../stonetread/crates/stonetread-py`로 바꾼다.

## 코딩 에이전트에 StoneTread 스킬 설치하기 {#coding-skill}

Codex, Claude Code, Cursor 등으로 작업한다면 앱 프로젝트 디렉터리에서 다음 명령을 실행한다.
설치할 에이전트를 선택하고 프로젝트에 추가한다.

```sh
npx skills add budeul-ai/stonetread
```

- 특정 스킬만 지정할 때는 `--skill stonetread`를 붙인다. Codex만 선택하려면 `-a codex`를 붙인다.
- `GH_HOST`가 다른 호스트를 가리킬 때는 `npx skills add https://github.com/budeul-ai/stonetread --skill stonetread`를 사용한다.
- 로컬 체크아웃에서 설치하려면 `npx skills add ../stonetread/skills/stonetread`를 사용한다.
- 이 명령은 개발 지침과 예제를 제공한다. 앱의 Rust·Python 의존성은 위의 프로젝트 준비 단계에서 추가한다.

예를 들어 Codex에서 다음과 같이 요청해 본다.

> $stonetread Rust로 노트 저장 도구를 추가하고, 승인을 거절하면 저장되지 않는지 테스트해 줘.

스킬에 포함된 Rust와 Python 예제는 외부 API 호출 없이 사용자의 선택에 따라 도구의 실제 실행 횟수와 저장된 동의 수를 확인한다.
앱의 Agent가 업무 중에 읽을 지침을 등록하려면 [Skill과 SkillToolset](../components/skills.mdx)을 참고한다.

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
    let Some(event) = frame.event()? else { continue };
    match event {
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
use stonetread::agui;

let stream = agui::respond(
    &runtime,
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
from stonetread import agui

@app.post("/threads/{thread}/runs")
async def start(thread: str, request: Request, after: int | None = None) -> StreamingResponse:
    runtime: Runtime = request.app.state.runtime
    stream = await agui.respond_thread(runtime, thread, "assistant", await request.body(), by="user:demo", after=after)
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
