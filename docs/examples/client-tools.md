# Client Tools 예제 {#클라이언트-도구}

Agent Navigator에서 Client Tool은 모델이 지정한 페이지나 메시지를 사용자 화면에 표시한다. 클라이언트는 AG-UI 요청에 이름·설명·인자 스키마를 담고, 앱 서버는 허용한 정의를 모델에 전달한다. 화면을 변경하는 코드는 브라우저에서 실행한다.

| 도구 | 인자 | 하는 일 |
| --- | --- | --- |
| `open_page` | `path` | 그 주소의 화면을 연다 |
| `show_message` | `threadId`, `messageId` | 그 thread를 열고, 메시지로 내려가 잠깐 표시해 보여 준다 |

이 도구들은 화면 이동에 사용한다. 브라우저는 탐색할 경로와 대상의 접근 권한을 자체적으로 확인한다.

## 흐름

두 언어의 서버 예제는 `private-1` 대화에서 브라우저의 요청과 후속 응답을 재현한다.

1. 사용자 `user:1`이 “프로젝트 열어 줘”를 보낸다. 요청은 `open_page`와 `other` 두 도구를 제시한다.
2. 앱은 `receive`로 요청을 접수하고, 이 대화에서 허용한 이름 중 실제로 제시된 `open_page`만 `budeul`에 전달한다. 전체 코드는 모델이 `other`를 보지 못했는지 확인한다.
3. 모델이 `open_page({"path":"/projects/spring"})`를 요청한다. 호출 ID는 run 결과의 `client_tool_calls`에 있다.
4. 브라우저 handler의 결과 “봄 행사 화면을 열었다”를 같은 호출 ID의 `tool` 메시지로 다음 요청에 싣는다.
5. 두 번째 `receive`가 반환한 `continued` 핸들을 기다리면 “프로젝트를 열었습니다.”가 출력된다.

브라우저가 실행하는 동안 해당 agent의 대기 run은 결과가 올 때까지 시작하지 않는다. 다른 agent의 run은 실행할 수 있다. 서버 도구를 승인하는 답변은 `resume`으로 전달하고 승인된 도구는 서버에서 실행한다. Client Tool의 결과는 화면이 실행한 뒤 `tool` 메시지로 보낸다.

결과 대기 한도는 `limits.client_tool_timeout`이며 기본값은 60초다. 대기 중인 승인·입력·재시도 interrupt가 열리면 만료 시각을 비우고, thread의 마지막 interrupt가 닫히면 대기 시간을 처음부터 잰다. 만료 처리와 뒤늦은 결과의 동작은 아래에 설명한다.

## 서버

개인 대화에 들어온 AG-UI 요청에서 화면 도구만 골라 모델에 제공한다. 실행 예제는 같은 대화에 도착한 두 번째 요청의 `tool` 메시지까지 접수하고, 이어지는 run의 응답을 출력한다. HTTP 라우팅과 인증은 서버 가이드에서 이어서 볼 수 있다. [AG-UI & SSE 서버 예제](server.md)

**Rust**

```rust
use stonetread::agui;

let received = agui::receive(&runtime, &thread, &input, &me).await?;
let screen_tools = received.client_tools.into_iter().filter(|t| {
    thread.as_str() == "private-1" && ["open_page", "show_message"].contains(&t.name.as_str())
});
let first = runtime
    .run(
        RunRequest::new(&thread, "budeul")
            .requested_by(me.clone())
            .client_tools(screen_tools),
    )
    .await?
    .wait()
    .await?;
```

[전체 코드](../../examples/handbook/src/bin/app-screen-tools.rs)

**Python**

```python
from stonetread import agui

received = await agui.receive(runtime, thread, request, by=user)
screen_tools = [
    t
    for t in received.client_tools
    if thread == "private-1" and t["name"] in {"open_page", "show_message"}
]
run = await runtime.run(thread, "budeul", requested_by=user, client_tools=screen_tools)
[call] = (await run.wait()).client_tool_calls
```

[전체 코드](../../examples/handbook/python/app-screen-tools.py)

- **앱이 제공할 도구를 고른다.** 허용 목록은 `open_page`와 `show_message`다. 이번 요청에는 전자만 들어 있다. 도구 결과는 브라우저가 보낸 입력이므로 서버 확인이 필요한 사실에는 앱의 검증을 적용한다.
- **이어가기 run은 원래 정의를 유지한다.** 도구를 호출한 run이 `[a, b]`를 제시했고 결과를 보낸 화면이 `[b, c]`를 제시하면, 이어가는 run은 기존 `b` 정의만 사용한다. 같은 원리가 질문의 답이나 새 요청을 대기 중인 이어가기 run에 합칠 때도 적용된다.
- **빈 목록은 도구를 제거한다.** Rust의 `Vec::new()`나 Python의 `client_tools=[]`를 전달하면 Client Tool을 제공하지 않는다. `RunRequest.client_tools(..)`를 생략하거나 Python에서 `client_tools=None`을 쓰면, 이어가는 run은 원래 도구를 물려받을 수 있다.
- **결과와 새 메시지는 한 요청에 담을 수 있다.** `received.messages`에는 새 일반 사용자 메시지가 있고, `received.continued`에는 답이나 결과로 이어가는 run의 핸들이 있다. `receive`는 아직 결과를 기다리는 호출과 맞는 `tool` 메시지만 결과로 읽는다.

## 웹

Agent Navigator는 CopilotKit의 `addTool`로 개인 대화에 두 handler를 등록한다. `open_page`는 앱이 허용한 경로를 열고, `show_message`는 대화와 메시지 ID를 확인해 해당 위치로 이동한다. handler가 끝나면 클라이언트가 도구 호출 ID와 실행 결과를 다음 요청의 `tool` 메시지에 담는다.

아래 두 프로그램은 화면이 보낼 두 번째 AG-UI 요청을 만들어 같은 요청자의 서버에 전달한다. 서버가 보내 준 호출 ID를 그대로 돌려줘야 올바른 run이 재개된다.

**Rust**

```rust
use stonetread::agui;

request["runId"] = json!("web-2");
request["messages"].as_array_mut().unwrap().push(json!({
    "role": "tool", "id": "m2", "toolCallId": call.id.as_str(), "content": "봄 행사 화면을 열었다"
}));
let input = agui::decode(request.to_string().as_bytes())?;
let received = agui::receive(&runtime, &thread, &input, &me).await?;
println!("{}", received.continued[0].wait().await?.text());
```

[전체 코드](../../examples/handbook/src/bin/app-screen-tools.rs)

**Python**

```python
request["runId"] = "web-2"
request["messages"].append(
    {"role": "tool", "id": "m2", "toolCallId": call.id, "content": "봄 행사 화면을 열었다"}
)
received = await agui.receive(runtime, thread, request, by=user)
print((await received.continued[0].wait()).text)
```

[전체 코드](../../examples/handbook/python/app-screen-tools.py)

아래 동작은 `@copilotkit/core` 1.88.0에서 확인했다. [AG-UI Client Probes](../reference/agui-client-probes.md)

- 등록한 도구를 요청마다 `RunAgentInput.tools`에 싣는다.
- `runAgent`로 받은 run이 끝나면 결과 없는 호출의 handler를 실행하고, 결과를 `tool` 메시지로 더한 뒤
  다시 `runAgent`를 부른다. 도구에 `followUp: false`를 주면 다시 부르지 않는다.
- `connectAgent`로 붙어서 받은 run에서는 handler를 실행하지 않는다. 도구에
  `reconnectBehavior: "resume-pending"`을 주었을 때만 실행한다.

예제는 run을 요청한 화면이 도구 실행을 맡도록 기본 설정을 사용한다. 같은 thread를 구독하는 다른 화면에는 호출과 결과가 표시된다. 서버에서 결과 제출자를 제한하려면 thread 접근 검사와 함께 `may_answer`를 설정한다.

## 브라우저 없이

이 절의 별도 프로그램은 `assistant`에 `open_page`를 제시하고, 브라우저 대신 “프로젝트 화면을 열었습니다.”라는 결과를 제출한다. 이어지는 답은 “봄 행사 프로젝트를 열었습니다.”다. 끝난 run의 `client_tool_calls`가 화면이
실행할 호출(`id`, `name`, `arguments`)을 알려 주고, `ClientToolResult`로 결과를 만들어 넘긴다.

**Rust**

```rust
let call = &first.client_tool_calls[0];
assert_eq!(call.name, "open_page");
let next = runtime
    .submit_tool_results(
        &thread,
        vec![ClientToolResult::new(
            &call.id,
            "프로젝트 화면을 열었습니다.",
        )],
    )
    .await?;
let result = next[0].wait().await?;
```

[전체 코드](../../examples/handbook/src/bin/client-tool-result.rs)

**Python**

```python
[call] = first.client_tool_calls
assert call.name == "open_page"
[continued] = await runtime.submit_tool_results(
    "t-1", [ClientToolResult(call.id, "프로젝트 화면을 열었습니다.")],
)
result = await continued.wait()
```

[전체 코드](../../examples/handbook/python/client-tool-result.py)

## 그 밖의 경우

- **승인과 Client Tool을 한 단계에서 부를 때.** 모델이 `send_mail`(승인 필요)과 `open_page`를 함께
  부르면 run은 interrupt로 끝난다. CopilotKit은 `open_page`를 실행하지만 승인이 열려 있어서 다시
  요청하지 않는다. 사람이 승인하면 그 요청에 승인의 답(`resume`)과 `open_page`의 결과가 함께 온다.
  `receive`가 둘을 함께 저장하고 그 agent의 run 하나를 줄에 세운다. 그 run이 승인된 `send_mail`부터
  실행하고, `open_page`의 결과와 함께 읽는다.
  승인이 열려 있는 동안에는 `open_page`의 시계가 가지 않는다. 승인에 답한 뒤부터 간다.
- **결과가 두 번 올 때.** 먼저 접수한 결과만 저장한다. AG-UI 요청에서는 현재 결과 대기 중인 호출에 해당하는 `tool` 메시지만 읽는다. 신뢰된 앱 코드의 `submit_tool_results`에 없는 호출 ID를 넘기면 `TOOL_CALL_NOT_FOUND`다.
- **결과가 오지 않을 때.** 브라우저가 닫혔다면 budeul의 다음 run은 결과를 기다리며 줄에 남고, 다른
  agent의 run은 먼저 돈다. `limits.client_tool_timeout`이 지나면 pod들이 몇 초마다 도는
  점검(`RunQueue`)에서 그 호출을 찾아 `expired`로 둔다. 결과는 그때 적지 않고 run도 줄 세우지 않는다. 기다리던
  budeul의 run이 시작하거나 budeul의 다음 run이 오면 그 run이 화면이 제때 결과를 보내지 않았다(실행됐는지는
  모른다)는 결과를 적는다. 만료된 뒤에 온 결과는 버린다.
- **멈출 때.** `cancel(run)`이나 `cancel_thread`는 결과를 기다리던 호출(`awaiting_client`)을 `cancelled`로 두고
  그 질문을 닫는다. 결과 없는 호출을 남기고 `succeeded`로 끝난 run도 `cancel(run)`할 수 있고, run의 상태는 그대로다.
- **이름이 겹칠 때.** Client Tool과 서버에 등록한 도구의 이름이 같으면 서버 쪽 도구를 쓴다. 이
  예제는 앱이 이름으로 걸러서 겹칠 일이 없다.
- **이름의 규칙.** Client Tool의 이름도 서버 도구와 같다: 1~64자의 영문자, 숫자, `_`, `-`이고 첫 글자는 영문자나 `_`다. 맞지 않는 이름이
  든 `client_tools`를 넘기면 `run()`이 받지 않는다(`INVALID_ARGUMENT`). `open_page`, `show_message`는 맞는다.

`submit_tool_results`는 신뢰된 앱 코드에서 사용할 수 있다. 화면의 요청은 인증된 요청자와 함께 `receive` 또는 `respond`에 전달한다. [Client Tools](../components/client-tools.mdx)
