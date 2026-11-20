import asyncio

from stonetread import Agent, MemoryStore, Message, Runtime
from stonetread.testing import ScriptedProvider, Text


async def main() -> None:
    writer = Agent(
        "writer",
        name="회의록 작성자",
        model="scripted",
        instructions="회의에서 결정한 사항만 정리한다.",
    )
    model = ScriptedProvider([Text("금요일에 배포합니다.")])
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=[writer]) as runtime:
        run = await runtime.run("meeting-42", "writer", messages=[Message.user("회의 결론은?")])
        result = await run.wait()
        assert result.outcome == "succeeded", result.error
        assert "회의에서 결정한 사항만 정리한다." in model.requests[0].instructions
        print(result.text)


if __name__ == "__main__":
    asyncio.run(main())
