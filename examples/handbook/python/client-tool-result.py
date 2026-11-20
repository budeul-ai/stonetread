import asyncio

from stonetread import Agent, ClientToolResult, MemoryStore, Message, Runtime
from stonetread.testing import Call, ScriptedProvider, Text


async def main() -> None:
    open_page = {
        "name": "open_page",
        "description": "앱의 프로젝트 화면을 엽니다",
        "parameters": {
            "type": "object",
            "properties": {"path": {"type": "string"}},
            "required": ["path"],
        },
    }
    provider = ScriptedProvider([
        Call("open_page", {"path": "/projects/spring"}),
        Text("봄 행사 프로젝트를 열었습니다."),
    ])
    async with Runtime(
        store=MemoryStore(), model_providers=[provider], agents=[Agent("assistant", model="scripted")],
    ) as runtime:
        run = await runtime.run(
            "t-1", "assistant",
            messages=[Message.user("봄 행사 프로젝트 열어 줘", author="user:1")],
            client_tools=[open_page],
        )
        first = await run.wait()
        assert first.outcome == "succeeded"
        [call] = first.client_tool_calls
        assert call.name == "open_page"
        [continued] = await runtime.submit_tool_results(
            "t-1", [ClientToolResult(call.id, "프로젝트 화면을 열었습니다.")],
        )
        result = await continued.wait()
        assert result.text == "봄 행사 프로젝트를 열었습니다."
        print(result.text)
    provider.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
