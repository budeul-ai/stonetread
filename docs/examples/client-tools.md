# 클라이언트 도구

> Python 바인딩은 2026-11-16에 멈췄다. 이 쪽의 Python 코드와 글은 그날까지의 구현과 결정을 적은 것이고, 그 가운데
> 일부는 아직 코드에 없다. 무엇을 돌려 보았는지는 [상태](../status.md)에 있다.

브라우저가 실행하는 도구. 웹이 요청에 실어 보내고, 모델이 부르면 run이 끝나고, 브라우저가 실행한 결과로 다음 run이 이어 간다.

클라이언트 도구는 사용자의 화면이 실행하는 도구다. Agent Navigator에서는 nodeul이 화면을 움직이는 데
쓴다. 서버에는 이 도구의 실행 코드가 없다. 서버는 도구의 이름과 설명을 모델에게 보여 주고, 모델이
부르면 화면이 실행할 때까지 기다린다.

| 도구 | 인자 | 하는 일 |
| --- | --- | --- |
| `open_page` | `path` | 그 주소의 화면을 연다 |
| `show_message` | `threadId`, `messageId` | 그 thread를 열고, 메시지로 내려가 잠깐 표시해 보여 준다 |

화면을 옮기는 일은 되돌릴 수 있고 밖으로 나가지 않으므로 승인을 거치지 않는다(규칙 9).

## 흐름

사람이 nodeul 창에 "봄 행사 프로젝트 열어 줘"라고 쓴다.

1. 웹이 `POST /threads/{id}/runs`를 보낸다. 요청의 `tools`에 웹이 등록한 `open_page`, `show_message`가
   실려 있다.
2. 서버의 `receive`가 새 메시지를 저장하고, 화면이 내놓은 도구를 `client_tools`로 알려 준다. 앱이
   이 thread가 nodeul과 둘이 하는 thread인지 보고, 맞으면 두 도구를 run에 넘긴다.
3. 모델이 `open_page({"path": "/nodeul/projects/p-spring"})`를 부른다. run은 이 호출에 결과가 없는
   채로 성공(`Succeeded`)으로 끝난다. 도구 호출의 이벤트는 이미 화면에 나갔다. nodeul의 다음 run은
   화면을 기다리므로 지금 시작할 수 있는 run이 없다. observer를 한 번씩 불러 보면 thread가 한가해지고
   응답 스트림이 끝난다(`until_idle`).
4. 웹이 스트림이 끝난 것을 보고 결과 없는 호출을 실행한다. 화면이 프로젝트로 옮겨 가고, 실행 결과가
   `tool` 메시지로 더해진다.
5. 웹이 같은 thread에 다시 요청을 보낸다. 메시지 목록에 그 `tool` 메시지가 있다.
6. 서버의 `receive`가 그 결과를 저장하고, 그 도구를 부른 nodeul의 run을 줄에 세운다. 같은 사람이
   시킨 nodeul의 run이 이미 줄 서 있었다면 그 run이다. handle은 `received.continued`에 있다.
7. 그 run이 결과를 읽고, nodeul이 "봄 행사 프로젝트를 열었습니다."라고 말한다.

run이 3에서 끝나기 때문에 화면이 도구를 실행하는 동안 서버에 붙잡혀 있는 것이 없다. 승인과 같다.
결과가 올 때까지 nodeul의 다음 run은 줄에서 기다린다. 다른 agent의 run은 먼저 돈다. 열린 승인과 같은
규칙이다([결정 H](../design/decisions.md)). `client_tool_timeout`(기본 60초)이 지나도 결과가 없으면 그
호출은 `expired`가 된다. 만료가 run을 새로 줄 세우지는 않는다. 줄에서 기다리던 nodeul의 run이 있으면 그 run이,
없으면 nodeul의 다음 run이 그 호출의 결과로 화면이 제때 결과를 보내지 않았다(실행됐는지는 모른다)는 것을 적고 읽는다. 이 시계는 thread에 열린 interrupt(기다리는
승인, 입력, `retry`)가 없는 동안에만 간다. 표준 클라이언트는 interrupt에 모두 답하기 전에는 아무것도 보내지 않기
때문이다. 그래서 그 질문의 만료 시각은 처음에 비어 있고, 열린 interrupt가 없으면 질문을 만들 때, 있으면 마지막
interrupt를 닫는 답이 정한다. 시계가 가는 중에 기다리는 interrupt가 생기면 시계가 멈추고(`expires_at`이 다시
비워진다), 그 thread의 마지막 열린 interrupt가 닫히면 처음부터 다시 간다.

## 서버

[HTTP 서버에 붙이기](server.md)의 `run` 핸들러와 같다. 다른 것은 한 줄이다. 어느 thread가
이 도구를 받는지는 앱이 정하므로, 웹이 보낸 목록을 그대로 넘기지 않고 앱이 아는 이름만 남긴다.

**Rust**

```rust
/// 브라우저가 실행하는 도구 가운데 이 앱이 받는 것.
const SCREEN_TOOLS: [&str; 2] = ["open_page", "show_message"];

async fn run(
    State(app): State<App>,
    me: User,
    Path(thread): Path<ThreadId>,
    Query(q): Query<After>,
    agui::Input(request): agui::Input, // 본문은 HTTP 서버에 붙이기처럼 agui::Input으로 읽는다
) -> Result<agui::Sse, ApiError> {
    app.db.require_member(&thread, &me).await?;

    // 질문의 답, 브라우저가 실행한 도구의 결과, 새 메시지를 함께 받는다.
    // 결과가 있으면 그 도구를 부른 agent의 run이 줄에 선다(received.continued).
    // 답할 수 없는 사람의 답이면 403, 기억을 내놓지 않은 질문에 기억하게 답했으면 400이다(HTTP 서버에 붙이기의 receive).
    let received = receive(&app, &thread, &request, &me).await?;

    // 화면을 움직이는 도구는 nodeul과 둘이 하는 thread에만 준다(규칙 10).
    let client_tools: Vec<agui::Tool> = if app.db.is_assistant_thread(&thread, &me).await? {
        received.client_tools.iter().filter(|t| SCREEN_TOOLS.contains(&t.name.as_str())).cloned().collect()
    } else {
        Vec::new()
    };

    for agent in app.db.responders(&thread, &received.messages).await? {
        app.runtime
            .run(RunRequest::new(&thread, agent)
                .client_tools(client_tools.clone())
                .requested_by(me.author()))
            .await?;
    }

    // 클라이언트가 가진 위치에서 시작한다. 위치가 없으면 join이다.
    let at = match q.after {
        Some(seq) => Subscribe::after(seq),
        None => Subscribe::join(),
    };
    Ok(agui::sse(app.runtime.subscribe(&thread, at.until_idle()).await?))
}
```

**Python**

```python
SCREEN_TOOLS = {"open_page", "show_message"}  # 브라우저가 실행하는 도구 가운데 이 앱이 받는 것


@app.post("/threads/{thread}/runs")
async def run(thread: str, request: Request, after: int | None = None, me: User = Depends(current_user)):
    db, runtime = app.state.db, app.state.runtime
    await db.require_member(thread, me)

    # 질문의 답, 브라우저가 실행한 도구의 결과, 새 메시지를 함께 받는다.
    # 결과가 있으면 그 도구를 부른 agent의 run이 줄에 선다(received.continued).
    # receive는 HTTP 서버에 붙이기의 것이다. 본문을 바이트로 읽어 넘긴다. 403이나 400이면 아무것도 저장되지 않는다
    received = await receive(runtime, thread, request, me)

    # 화면을 움직이는 도구는 nodeul과 둘이 하는 thread에만 준다(규칙 10).
    client_tools = []
    if await db.is_assistant_thread(thread, me):
        client_tools = [t for t in received.client_tools if t["name"] in SCREEN_TOOLS]

    for agent in await db.responders(thread, received.messages):
        await runtime.run(thread, agent, client_tools=client_tools, requested_by=me.author)

    # 클라이언트가 가진 위치에서 시작한다. 위치가 없으면 join이다.
    return sse(runtime.sse(thread, after=after, until_idle=True))
```

- **목록은 서버가 고른다.** 웹은 등록한 도구를 모든 요청에 싣는다. 서버가 이름으로 걸러야 다른
  thread의 run이나, 요청을 손으로 만든 사람이 도구를 끼워 넣지 못한다.
- **결과는 사람이 쓴 말만큼만 믿는다.** 도구의 결과는 브라우저가 보낸 글이다. 모델에게는 결과로
  가지만, 서버가 확인한 사실이 아니다.
- **이어 가는 run이 받는 것.** 줄 선 run이 없어 새로 생기면, 그 run은 도구를 부른 run의 시킨 사람(`requested_by`)을
  가져가고, 자기가 이어 가는 run으로 그 run을 적는다. 클라이언트 도구는 도구를 부른 run이 내놓은 것 안에서만 정해진다.
  결과나 답을 실은 `/runs` 요청이 만든 run은 그 가운데 그 요청의 `tools`가 아직 대는 것만 받는다(정의는 도구를 부른
  run의 것이다). 도구를 부른 run이 `[a, b]`를 내놓았고 요청이 `[b, c]`를 대면 `b`이고, `tools: []`이면 하나도 없다.
  `answer()`, `append`, `submit_tool_results`나 주기적인 점검이 만든 run은 목록을 받지 않으므로 그것을 모두 지킨다. 같은
  사람이 시킨 run이 이미 줄 서 있다가 이어 가는 run이 되거나 그런 run에 `run()`이나 `/runs` 요청이 합쳐질 때도, 그
  목록은 좁히기만 한다. 도구를 부른 run이 내놓지 않은 도구는 어떤 길로도 더해지지 않는다. 이미 도는 run의 클라이언트
  도구는 바뀌지 않는다. 이 예제에서는 이어 가는 run에 `open_page`가 그대로 있어서, 결과를 넘기는 요청에서 앱이 다시
  고를 것이 없다. 승인 뒤에 이어 가는 run도 같다.
- **그래서 `run()`에서 거르는 것으로 충분하다.** 이어 가는 run은 도구를 부른 run의 것을 넘지 못하므로, handler가
  `run()`에 클라이언트 도구를 넘기지 않은 thread에서는 그 일을 이어 가는 어떤 run도 클라이언트 도구를 받지 않는다. 답과
  함께 화면이 무엇을 보내든 그렇다. 앱이 `receive` 앞에서 요청의 `tools`를 따로 지울 필요가 없다(규칙 10).
- **빈 목록은 "없다"이다.** 받은 클라이언트 도구는 비어 있어도 그 run의 것이다. 빈 목록이면 클라이언트 도구를
  하나도 내놓지 않고, 물려받지도 않는다. 그래서 위의 handler가 nodeul과 둘이 하는 thread가 아닐 때 넘기는
  `Vec::new()`(Python `client_tools = []`)는 "이 thread에는 화면의 도구가 없다"는 뜻이다(규칙 10). 목록을 아예
  받지 않은 것(`.client_tools(..)`를 부르지 않은 `RunRequest`, Python `client_tools=None`이나 뺀 것)은 다르다. 그 run이
  멈춘 단계를 이어 가면 물은 run의 클라이언트 도구를 모두 지키고, 이어 가는 것이 없으면 클라이언트 도구가 없다.
  목록을 받은 run은 아무것도 이어 가지 않으면 그 목록을 그대로 쓰고, 이어 가면 위처럼 그 목록으로 좁힌다.
- **결과와 새 메시지가 함께 와도 된다.** 사람이 도구가 도는 사이에 쓴 메시지는 `received.messages`에,
  결과로 줄에 선 run은 `received.continued`에 있다. 하나도 버리지 않는다.
- **`receive`는 기다리던 호출의 결과만 받는다.** 클라이언트가 함께 보낸 나머지 메시지(서버가 쓴
  assistant 메시지 같은 것)는 버린다.

## 웹

웹은 도구를 CopilotKit에 등록해 둔다. 웹의 `src/store/thread-agents.ts`가 지금 하는 것을 줄여
옮겼다.

```ts
// nodeul과 둘이 하는 thread에만 등록한다. 서버도 같은 규칙으로 한 번 더 거른다.
if (withAssistant(thread)) {
  copilotkit.addTool({
    name: "open_page",
    description: "Shows the person a page of this app ...",
    parameters: z.object({ path: z.string() }),
    agentId: thread.id,
    // 돌려준 글이 tool 메시지의 내용이 된다. 다음 요청에 실려 서버로 간다.
    handler: async ({ path }) => onShow(path) ?? "그런 곳이 없습니다.",
  });
  copilotkit.addTool({
    name: "show_message",
    description: "Opens the thread a message is in, scrolls to the message and marks it ...",
    parameters: z.object({ threadId: z.string(), messageId: z.string() }),
    agentId: thread.id,
    handler: async ({ threadId, messageId }) => show(threadId, messageId),
  });
}
```

나머지는 CopilotKit 1.88(`@copilotkit/core`)이 한다. 코드에서 확인한 동작이다.

- 등록한 도구를 요청마다 `RunAgentInput.tools`에 싣는다.
- `runAgent`로 받은 run이 끝나면 결과 없는 호출의 handler를 실행하고, 결과를 `tool` 메시지로 더한 뒤
  다시 `runAgent`를 부른다. 도구에 `followUp: false`를 주면 다시 부르지 않는다.
- `connectAgent`로 붙어서 받은 run에서는 handler를 실행하지 않는다. 도구에
  `reconnectBehavior: "resume-pending"`을 주었을 때만 실행한다.

그래서 같은 thread를 화면 둘이 열고 있으면, 그 run을 시작한 요청을 보낸 화면만 도구를 실행한다.
다른 화면에는 도구 카드와, 나중에 그 결과가 보인다. 화면은 옮겨 가지 않는다. 웹은
[HTTP 서버에 붙이기](server.md)의 `ThreadAgent` 말고는 바꿀 것이 없다.

## 브라우저 없이

테스트나 스크립트에서는 앱이 브라우저 대신 도구를 실행한다. 끝난 run의 `client_tool_calls`가 화면이
실행할 호출(`id`, `name`, `arguments`)을 알려 주고, `ClientToolResult`로 결과를 만들어 넘긴다.

**Rust**

```rust
let open_page = agui::Tool {
    name: "open_page".into(),
    description: "앱의 화면을 연다".into(),
    parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
};

let run = runtime
    .run(RunRequest::new(&thread, "instance:nodeul")
        .message(Message::user("봄 행사 프로젝트 열어 줘").author("user:1"))
        .client_tools(vec![open_page])
        .requested_by(Author::user("1")))
    .await?;

// run은 성공으로 끝나고, 결과를 기다리는 호출이 남는다.
let result = run.wait().await?;
assert!(matches!(result.outcome, Outcome::Succeeded));
let call = &result.client_tool_calls[0];
assert_eq!(call.name, "open_page");

// 브라우저 대신 결과를 넘긴다. nodeul의 run이 줄에 서고, 그 handle이 돌아온다.
let next = runtime
    .submit_tool_results(&thread, vec![ClientToolResult::new(&call.id, "봄 행사 프로젝트 화면을 열었다")])
    .await?;
let result = next[0].wait().await?;
println!("{}", result.text());   // "봄 행사 프로젝트를 열었습니다."
```

**Python**

```python
open_page = {
    "name": "open_page",
    "description": "앱의 화면을 연다",
    "parameters": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]},
}

run = await runtime.run(
    thread,
    "instance:nodeul",
    messages=[Message.user("봄 행사 프로젝트 열어 줘", author="user:1")],
    client_tools=[open_page],
    requested_by="user:1",
)

# run은 성공으로 끝나고, 결과를 기다리는 호출이 남는다.
result = await run.wait()
assert result.outcome == "succeeded"
call = result.client_tool_calls[0]
assert call.name == "open_page"

# 브라우저 대신 결과를 넘긴다. nodeul의 run이 줄에 서고, 그 handle이 돌아온다.
[next_run] = await runtime.submit_tool_results(thread, [ClientToolResult(call.id, "봄 행사 프로젝트 화면을 열었다")])
result = await next_run.wait()
print(result.text)   # "봄 행사 프로젝트를 열었습니다."
```

## 그 밖의 경우

- **승인과 클라이언트 도구를 한 단계에서 부를 때.** 모델이 `send_mail`(승인 필요)과 `open_page`를 함께
  부르면 run은 interrupt로 끝난다. CopilotKit은 `open_page`를 실행하지만 승인이 열려 있어서 다시
  요청하지 않는다. 사람이 승인하면 그 요청에 승인의 답(`resume`)과 `open_page`의 결과가 함께 온다.
  `receive`가 둘을 함께 저장하고 그 agent의 run 하나를 줄에 세운다. 그 run이 승인된 `send_mail`부터
  실행하고, `open_page`의 결과와 함께 읽는다.
  승인이 열려 있는 동안에는 `open_page`의 시계가 가지 않는다. 승인에 답한 뒤부터 간다.
- **화면의 요청으로 시작하지 않은 run.** 클라이언트 도구는 `run()`에 넘긴 run만 받고, 그 run을 이어
  가는 run이 물려받는다. 앱은 화면의 요청에서 받은 `received.client_tools`만 걸러서 넘긴다. observer가 다른
  agent를 불러 시작한 run에는 넘기지 않는다. 그런 run은 멈춘 단계를 이어 가는 run이 되었을 때만 물은 run의 것을
  물려받고, 이어 가는 것이 없으면 클라이언트 도구가 없다. 그래서 실행할 화면이 없는 호출이 생기지 않는다.
- **결과가 두 번 올 때.** 화면 둘이 같은 호출을 실행하면 결과가 둘이다. 먼저 온 것이 이기고 뒤의 것은
  버린다. 오류가 아니다. thread에 없는 호출을 가리키는 결과는 `TOOL_CALL_NOT_FOUND` 오류다.
- **결과가 오지 않을 때.** 브라우저가 닫혔다면 nodeul의 다음 run은 결과를 기다리며 줄에 남고, 다른
  agent의 run은 먼저 돈다. `client_tool_timeout`이 지나면 pod들이 몇 초마다 도는
  점검(`RunQueue`)에서 그 호출을 찾아 `expired`로 둔다. 결과는 그때 적지 않고 run도 줄 세우지 않는다. 기다리던
  nodeul의 run이 시작하거나 nodeul의 다음 run이 오면 그 run이 화면이 제때 결과를 보내지 않았다(실행됐는지는
  모른다)는 결과를 적는다. 만료된 뒤에 온 결과는 버린다.
- **멈출 때.** `cancel(run)`이나 `cancel_thread`는 결과를 기다리던 호출(`awaiting_client`)을 `cancelled`로 두고
  그 질문을 닫는다. 결과 없는 호출을 남기고 `succeeded`로 끝난 run도 `cancel(run)`할 수 있고, run의 상태는 그대로다.
- **이름이 겹칠 때.** 웹이 서버 도구와 같은 이름의 클라이언트 도구를 보내면 서버 도구를 쓴다. 이
  예제는 앱이 이름으로 걸러서 겹칠 일이 없다.
- **이름의 규칙.** 클라이언트 도구의 이름도 서버 도구와 같다: 1~64자의 영문자, 숫자, `_`, `-`이고 첫 글자는 영문자나 `_`다. 맞지 않는 이름이
  든 `client_tools`를 넘기면 `run()`이 받지 않는다(`INVALID_ARGUMENT`). `open_page`, `show_message`는 맞는다.

AG-UI 1.0에는 다른 길도 있다. run을 `success`가 아니라 `reason: "tool_call"`인 interrupt로 끝내고,
화면이 도구 결과로 그 interrupt에 답하는 것이다. CopilotKit 1.88은 이 모양을 "화면이 실행할 도구를
기다린다"로 다루고, 웹의 mock은 서버 도구의 승인을 이미 이 모양으로 낸다. 이 길은 쓰지 않기로 했다.
웹을 바꾸지 않는 지금의 방식(결과 없는 호출을 남기고 끝나기)이다([결정 K](../design/decisions.md)).

## 이 예제가 설계에 요구하는 것

- **이어 가는 run은 물려받는다.** 새로 생긴 run은 도구를 부른 run의 요청을, 이미 줄 서 있던 run은
  자기 요청을 쓰되 클라이언트 도구가 없으면 받아 온다. 결과를 넘기는 요청에서 앱이 다시 정할 것이 없다.
- **한 요청에 여러 종류가 온다.** 질문의 답, 도구 결과, 새 메시지가 함께 온다. `receive`가 요청을
  통째로 받아 하나도 버리지 않는다.
- **결과는 먼저 온 하나만 받는다.** 늦은 쪽은 버리고, thread에 없는 호출이면 `TOOL_CALL_NOT_FOUND`다.
- **화면을 기다리는 시간은 `client_tool_timeout`이다.** 시계는 열린 interrupt가 없는 동안에만 간다. 결과 없는
  호출이 있는 agent의 run은 줄에서 기다리고, 다른 agent의 run은 먼저 돈다([결정 H](../design/decisions.md)).
- **클라이언트 도구는 `run()`에 넘긴 것만 받는다.** 어느 thread에 줄지는 앱이 정한다.
- **화면을 기다리면 응답 스트림이 끝난다.** CopilotKit은 스트림이 끝난 뒤에야 도구를 실행한다. 화면을
  기다리는 run은 지금 시작할 수 없으므로, `until_idle`은 그 thread를 한가한 것으로 본다.
- **브라우저 없이 돌리려면** 끝난 run에서 결과를 기다리는 호출을 꺼내고(`client_tool_calls`), 결과를
  만들어 넘긴다(`ClientToolResult`).
- **클라이언트 도구 호출은 결과 없는 호출을 남기고 run을 끝내는 것으로 나타낸다**([결정 K](../design/decisions.md)).
