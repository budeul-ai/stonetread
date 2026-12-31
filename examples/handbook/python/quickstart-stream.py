import asyncio

from stonetread import Agent, MemoryStore, Message, Runtime, tool, agui
from stonetread.testing import Call, ScriptedProvider, Text


@tool
async def weather(city: str) -> str:
    """예제 도시의 날씨를 반환한다."""
    return f"{city}: 맑음, 12도"


async def main() -> None:
    provider = ScriptedProvider([
        Call("weather", {"city": "서울"}),
        Text("서울은 맑고 12도입니다."),
    ])
    agent = Agent(
        "assistant",
        model="scripted",
        tools=[weather],
    )

    async with Runtime(
        store=MemoryStore(),
        model_providers=[provider],
        agents=[agent],
    ) as runtime:
        thread = "thread-1"
        frames = await agui.subscribe(runtime, thread, beginning=True, until_idle=True).open()
        await runtime.run(thread, "assistant", messages=[Message.user("서울 날씨 어때?")])

        async for frame in frames:
            event = frame.event
            match event["type"]:
                case "TEXT_MESSAGE_CONTENT":
                    print(event["delta"], end="", flush=True)
                case "TOOL_CALL_START":
                    print(f"\n[도구: {event['toolCallName']}]")
                case "RUN_FINISHED":
                    print()

    provider.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
