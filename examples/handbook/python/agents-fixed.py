import asyncio

from stonetread import Agent, Approval, MemoryStore, Message, Runtime, tool
from stonetread.testing import ScriptedProvider, Text


@tool(approval=Approval(remember="publish:{team}"))
async def publish(team: str) -> str:
    """팀별로 회의록을 공개한다."""
    return f"{team} 팀에 공유했습니다."


async def main() -> None:
    writer = Agent(
        "writer",
        name="회의록 작성자",
        model="scripted",
        tools=[publish],
        max_tool_calls=4,
        tool_call_limits={"publish": 1},
        instructions="회의에서 결정한 사항만 정리한다.",
    )
    [entry] = writer.permissions()
    assert entry.name == "publish" and entry.mode == "approval"
    assert entry.remember is not None and entry.remember.matches_key("publish:dev")
    model = ScriptedProvider([Text("금요일에 배포합니다.")])
    async with Runtime(
        store=MemoryStore(), model_providers=[model], agents=[writer], require_declared_permissions=True
    ) as runtime:
        run = await runtime.run("meeting-42", "writer", messages=[Message.user("회의 결론은?")])
        result = await run.wait()
        assert result.outcome == "succeeded", result.error
        assert "회의에서 결정한 사항만 정리한다." in model.requests[0].instructions
        print(result.text)


if __name__ == "__main__":
    asyncio.run(main())
