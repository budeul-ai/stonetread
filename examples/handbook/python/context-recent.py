import asyncio

from stonetread import Agent, Instruction, MemoryStore, Message, RecentRuns, Runtime
from stonetread.testing import ScriptedProvider, Text


async def main() -> None:
    writer = Agent(
        "writer",
        model="scripted",
        instructions=[Instruction("team", "결정, 담당자, 마감일 순서로 적는다.")],
        context_sources=[RecentRuns(threads=["meeting-41"], limit=3)],
    )
    model = ScriptedProvider(
        [Text("예산을 확정했습니다."), Text("지난 회의에서 예산을 확정했습니다.")]
    )
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=[writer]) as runtime:
        for thread, prompt in [
            ("meeting-41", "오늘 예산을 확정합니다."),
            ("meeting-42", "지난 회의의 결론은?"),
        ]:
            run = await runtime.run(thread, "writer", messages=[Message.user(prompt)])
            result = await run.wait()
            assert result.outcome == "succeeded", result.error
        stored = await runtime.stored_messages("meeting-42")
        hidden = next(m for m in stored if not m.visible and m.for_agent == "writer")
        assert "예산을 확정했습니다." in hidden.text
        assert any("오늘 예산을 확정합니다." in m.text for m in model.requests[1].messages)
        print(hidden.text)


if __name__ == "__main__":
    asyncio.run(main())
