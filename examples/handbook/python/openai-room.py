"""OpenAI에 회의실을 물어보고 모델이 실제 도구의 결과로 답했는지 확인한다."""
import asyncio
from uuid import uuid4

from stonetread import Agent, MemoryStore, Message, ModelParams, Runtime, ToolContext, ToolError, openai, tool


@tool(idempotent=True)
def lookup_room(ctx: ToolContext, room: str) -> str:
    """회의실 이름으로 현재 정원과 조회 코드를 읽는다."""
    if room.strip().removesuffix("회의실").rstrip() != "노들":
        raise ToolError("등록되지 않은 회의실입니다.")
    return f"정원 17명, 조회 코드 {ctx.data['lookup_code']}"


async def main() -> None:
    # 매번 새로 만드는 코드는 오직 도구 결과를 통해서만 모델에 전달된다.
    lookup_code = uuid4().hex[:12].upper()
    agent = Agent(
        "office", model="openai:gpt-6-luna", tools=[lookup_room],
        instructions="회의실 정보는 lookup_room으로 한 번 조회하고, 정원과 조회 코드를 그대로 답한다.",
        params=ModelParams(max_tokens=512, extra={"reasoning_effort": "none"}),
        max_steps=2,
    )
    async with Runtime(
        store=MemoryStore(), model_providers=[openai()], agents=[agent],
        data={"lookup_code": lookup_code},
    ) as runtime:
        run = await runtime.run(
            "room-demo", agent.key, messages=[Message.user("노들 회의실 정원과 조회 코드는?")]
        )
        result = await run.wait()
        if result.error is not None:
            raise result.error
        assert result.outcome == "succeeded", result.outcome
        history = await runtime.stored_messages("room-demo")
        [call] = [call for msg in history for call in msg.tool_calls]
        assert call.name == "lookup_room"
        [reply] = [msg for msg in history if msg.role == "tool"]
        assert reply.tool_call_id == call.id and reply.text == f"정원 17명, 조회 코드 {lookup_code}"
        assert lookup_code in result.text and "17" in result.text, result.text
        print(f"도구 {call.name}({call.arguments_json()['room']}) → {reply.text}")
        print(f"답변 {result.text}")
        print(f"{result.outcome} · 입력 {result.usage.input_tokens}토큰 · 출력 {result.usage.output_tokens}토큰")


if __name__ == "__main__":
    asyncio.run(main())
