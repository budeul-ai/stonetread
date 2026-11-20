import asyncio

from stonetread import (
    Agent,
    AgentNotFoundError,
    MemoryStore,
    Message,
    RunStart,
    Runtime,
)
from stonetread.testing import ScriptedProvider, Text


async def resolve_writer(start: RunStart) -> Agent:
    if start.agent != "writer":
        raise AgentNotFoundError(start.agent)
    return Agent(
        start.agent,
        model="scripted",
        instructions="결정 사항마다 담당자를 함께 적는다.",
    )


async def main() -> None:
    model = ScriptedProvider([Text("배포 담당자는 지영입니다.")])
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agent_resolver=resolve_writer,
    ) as runtime:
        run = await runtime.run(
            "meeting-42", "writer", messages=[Message.user("배포 담당자는 지영이야.")]
        )
        result = await run.wait()
        assert result.outcome == "succeeded", result.error
        assert "결정 사항마다 담당자를 함께 적는다." in model.requests[0].instructions
        print(result.text)

        unknown = await runtime.run("meeting-42", "unknown", messages=[Message.user("누구지?")])
        result = await unknown.wait()
        assert isinstance(result.error, AgentNotFoundError)
        model.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
