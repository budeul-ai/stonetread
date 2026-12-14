import asyncio

from stonetread import Agent, PermissionDecision, MemoryStore, Message, Runtime
from stonetread.testing import Call, Pause, Reply, ScriptedProvider, ScriptedToolset, Text


async def main() -> None:
    pause = Pause()
    provider = ScriptedProvider([
        Call("notes__search", {"query": "회의록"}),
        Reply(Text("회의록을 찾았습니다.")).pause_after(0, pause),
    ])
    tools = ScriptedToolset(
        "notes",
        tools={"search": "회의록을 찾습니다"},
        results={"search": {"path": "/notes/42"}},
        gate=lambda _tool, _arguments, _ctx: PermissionDecision.open(),
    )
    agent = Agent("assistant", model="scripted", toolsets=[tools])

    async with Runtime(store=MemoryStore(), model_providers=[provider], agents=[agent]) as runtime:
        run = await runtime.run(
            "t-1", "assistant", messages=[Message.user("회의록 찾아 줘", author="user:1")],
        )
        try:
            await asyncio.wait_for(pause.entered(), timeout=5)
            calls = tools.calls
        finally:
            pause.release()

        assert [(call.tool, call.arguments) for call in calls] == [("search", {"query": "회의록"})]
        result = await run.wait()
        assert result.text == "회의록을 찾았습니다."
        print(result.text)
    provider.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
