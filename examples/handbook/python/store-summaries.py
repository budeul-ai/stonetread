import asyncio

from stonetread import Agent, MemoryStore, Message, Runtime
from stonetread.testing import ScriptedProvider, Text


async def main() -> None:
    model = ScriptedProvider([Text("예산 확정"), Text("금요일 배포")])
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("writer", model="scripted")],
    ) as runtime:
        for thread, question in [("meeting-41", "예산 결정은?"), ("meeting-42", "배포 결정은?")]:
            run = await runtime.run(thread, "writer", messages=[Message.user(question)])
            result = await run.wait()
            assert result.outcome == "succeeded", result.error
        summaries = await runtime.run_summaries(agent="writer", threads=["meeting-42"], limit=5)
        assert len(summaries) == 1
        for item in summaries:
            print(f"{item.request} → {item.response}")


if __name__ == "__main__":
    asyncio.run(main())
