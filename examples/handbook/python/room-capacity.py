import asyncio

from stonetread import Agent, MemoryStore, Message, Runtime, ToolContext, ToolError, tool
from stonetread.testing import Call, ScriptedProvider, Text


@tool(idempotent=True)
def room_capacity(ctx: ToolContext, room: str) -> str:
    """회의실 이름으로 수용 인원을 조회한다."""
    seats = ctx.data["rooms"].get(room)
    if seats is None:
        raise ToolError("등록되지 않은 회의실입니다")
    return f"{room} 회의실은 {seats}명까지 이용할 수 있습니다."


async def main() -> None:
    model = ScriptedProvider([Call("room_capacity", {"room": "소나무"}), Text("8명입니다.")])
    agent = Agent("office", model="scripted", tools=[room_capacity])
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=[agent],
                       data={"rooms": {"소나무": 8}}) as runtime:
        run = await runtime.run("office-chat", "office",
                                messages=[Message.user("소나무 회의실에 몇 명까지 들어가?")])
        result = await run.wait()
        assert any("8명까지" in m.text for m in model.requests[1].messages)
        model.assert_done()
        print(result.text)


if __name__ == "__main__":
    asyncio.run(main())
