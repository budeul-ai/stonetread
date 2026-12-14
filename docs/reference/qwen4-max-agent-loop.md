---
sidebar_label: Qwen4-Max 에이전트 루프
---

# Qwen4-Max로 보는 StoneTread 에이전트 루프

“소나무 회의실의 다음 빈 시간은?”이라는 질문에 답하려면 회의실 이름으로 내부 코드를 찾고, 그 코드로 캘린더를 조회해야 한다. 앱은 `runtime.run()`을 한 번 호출한다. StoneTread는 매 단계에서 모델이 볼 메시지와 도구 목록을 구성하고, 모델이 요청한 도구를 실행한 뒤 결과를 다음 모델 요청에 넣는다.

2026년 11월 21일 실행에서는 **Qwen Cloud에 네 번, 로컬 MCP 서버에 세 번** HTTP 요청을 보냈다. Qwen 요청 네 건의 HTTP 상태는 모두 200이었고 요청 본문과 응답 스트림의 모델명은 모두 `qwen4-max`였다. 모델 응답은 실제 Qwen이 생성했다. 회의실 코드와 빈 시간은 로컬 예제 데이터다. [캡처 JSON](/examples/qwen4-max-room/trace.json)

## 앱이 선언한 것

Python 도구는 서버에 등록한 회의실 목록을 읽는다. MCP 연결은 별도 캘린더 서버가 제공하는 조회 도구 하나를 가져온다. Skill 본문에는 두 도구를 어떤 순서로 쓸지 적는다. 아래는 실행한 Agent 코드의 발췌다. [전체 Python 코드](/examples/qwen4-max-room/room_agent.py)

```python
@tool(idempotent=True)
async def room_code(ctx: ToolContext, name: str) -> str:
    """회의실 이름으로 사내 회의실 코드를 조회한다."""
    return ctx.data["rooms"][name]


calendar = McpToolset(
    "calendar", mcp_url, tools=["next_slot"], idempotent=["next_slot"],
    gate=lambda tool, _arguments, ctx: PermissionDecision.open(),
)
skill = Skill(
    "room-check", "회의실의 다음 빈 시간을 확인한다.",
    "먼저 room_code로 회의실 코드를 조회한다. 그 코드로 calendar__next_slot을 "
    "호출한다. 조회한 빈 시간을 한국어 한 문장으로 답한다.",
)
office = Agent(
    "office", model="qwen:qwen4-max",
    instructions="회의실 안내 담당자다. 빈 시간 질문은 room-check 스킬을 읽고 따른다.",
    toolsets=[SkillToolset(skill, tools=[room_code], toolsets=[calendar])],
    params=ModelParams(thinking=False, temperature=0, max_tokens=256), max_steps=7,
)
```

Runtime에는 `agents=[office]`와 `data={"rooms": {"소나무": "R-17"}}`를 등록했다. 모델에 공개되는 `room_code`의 입력은 `name` 하나다. StoneTread가 함수를 실행할 때 `ctx`를 채워 주므로 회의실 목록은 앱에 두고, 함수가 반환한 코드만 다음 모델 요청에 보낼 수 있다.

## 한 번의 run에서 오간 요청

모델 요청 네 건의 주소는 모두 `POST https://token-plan.maas.qwencloudapi.com/compatible-mode/v1/chat/completions`였다. Agent에 쓴 `qwen:qwen4-max`에서 `qwen`은 제공자를 고르는 이름이고, HTTP 본문에는 `"model": "qwen4-max"`가 들어갔다. 캘린더 조회는 별도 로컬 주소의 `POST /mcp`로 전송됐다.

| 순서 | 수신자 | 전송 내용 | 실제 응답 |
| --- | --- | --- | --- |
| 1–2 | 로컬 MCP | `server/discover`, 이어서 `tools/list` | 서버가 지원하는 기능과 `next_slot(code)`의 입력 스키마 |
| 3 | Qwen ① | 시스템 지침, 스킬 이름·요약, 사용자 질문. 도구는 `read_skill`, `read_skill_file` | `read_skill({"name":"room-check"})` 요청 |
| 4 | Qwen ② | 직전 호출과 스킬 본문을 메시지에 추가. `room_code`와 `calendar__next_slot`도 도구 목록에 추가 | `room_code({"name":"소나무"})` 요청. StoneTread가 Python 함수를 실행해 `R-17`을 얻음 |
| 5 | Qwen ③ | `room_code` 호출과 결과 `R-17`을 메시지에 추가 | `calendar__next_slot({"code":"R-17"})` 요청 |
| 6 | 로컬 MCP | `tools/call`에 서버 측 이름 `next_slot`과 인자 `{"code":"R-17"}` 전달 | `14:30–15:00` |
| 7 | Qwen ④ | 캘린더 도구 호출과 결과 `14:30–15:00`을 메시지에 추가 | “소나무 회의실의 다음 빈 시간은 14:30–15:00입니다.” |

MCP의 도구 목록은 첫 모델 호출 전에 이미 도착했다. 모델이 그 도구를 처음 본 시점은 두 번째 호출이다. `SkillToolset`으로 묶은 도구는 모델이 `read_skill`로 스킬을 읽은 뒤 공개되기 때문이다. 이번 실행에서 첫 세 모델 응답은 모두 텍스트가 비어 있었고 종료 사유가 `tool_calls`였다. 네 번째 응답에서 최종 문장과 `stop`이 도착했다.

## 선언이 HTTP 본문으로 바뀌는 지점

**Python 함수 → 모델의 함수 스키마.** 두 번째 요청의 `tools` 배열에는 다음 객체가 들어갔다. 함수 이름, docstring, 매개변수 타입이 각각 모델에 공개할 이름, 설명, JSON Schema가 됐다.

```json
{
  "type": "function",
  "function": {
    "name": "room_code",
    "description": "회의실 이름으로 사내 회의실 코드를 조회한다.",
    "parameters": {
      "type": "object",
      "properties": {"name": {"type": "string"}},
      "required": ["name"],
      "additionalProperties": false
    }
  }
}
```

**Python 반환값 → 다음 모델 요청의 메시지.** 다음은 세 번째 요청의 `messages` 배열 끝에 실제로 들어간 두 항목이다. 첫 메시지는 모델이 선택한 함수와 인자를 담고, 둘째 메시지는 앱에서 실행한 결과를 담는다. StoneTread는 두 메시지에 같은 호출 ID를 사용한다.

```json
[
  {
    "role": "assistant",
    "content": "",
    "tool_calls": [{
      "id": "01a1fbb1-3418-7226-b7cd-0c9afcf5dd3a",
      "type": "function",
      "function": {"name": "room_code", "arguments": "{\"name\": \"소나무\"}"}
    }]
  },
  {
    "role": "tool",
    "tool_call_id": "01a1fbb1-3418-7226-b7cd-0c9afcf5dd3a",
    "content": "R-17"
  }
]
```

**모델의 함수 선택 → MCP 호출.** Qwen이 고른 이름은 `calendar__next_slot`이다. StoneTread는 `calendar` 연결로 JSON-RPC 요청을 보내며 `params.name`에 `next_slot`을 넣었다. MCP 응답의 텍스트 `14:30–15:00`은 네 번째 Qwen 요청에 `role: "tool"` 메시지로 들어갔다. 모델이 보는 Python 도구와 MCP 도구는 모두 함수 스키마이고, 어느 쪽에서 실행할지는 앱의 도구 등록이 결정한다.

## 같은 예제 재실행하기

`QWEN_API_KEY`를 설정한 셸에서 저장소 루트 기준으로 다음 명령을 실행한다. 스크립트가 로컬 캘린더 서버와 요청을 기록하는 중계 서버를 시작하고, Qwen Cloud에 실제 모델 요청을 보낸다. 예제 Agent의 모델은 `qwen:qwen4-max`로 고정되어 있다. [캡처 스크립트](/examples/qwen4-max-room/capture.py)

```sh
uv run --locked --project examples/handbook python docs/static/examples/qwen4-max-room/capture.py
```

새 기록은 스크립트 옆의 `trace.qwen4-max.latest.json`에 생성된다. 각 Qwen 항목의 `request`는 전송한 JSON 본문이며, `response`는 SSE 조각을 합친 도구 호출·응답 텍스트·종료 사유·사용량이다. 호출 ID와 모델의 답변 문구는 실행마다 달라질 수 있다. [ModelProvider](../components/model-provider.mdx) · [SkillToolset](../components/skills.mdx) · [McpToolset](../components/mcp.mdx)
