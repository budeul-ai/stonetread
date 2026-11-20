import asyncio

from stonetread import Agent, FinishedRun, MemoryStore, Message, RunRef, Runtime
from stonetread.testing import ScriptedProvider, Text, observers_delivered


async def main() -> None:
    entries: dict[RunRef, str] = {}

    async def update_feed(runtime: Runtime, run: FinishedRun) -> None:
        if run.outcome == "succeeded":
            key = RunRef(run.thread_id, run.run_id, root_run_id=run.root_run_id)
            entries.setdefault(key, run.text)

    model = ScriptedProvider([Text("예산 확정"), Text("일정 확정")])
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("writer", model="scripted")],
        observers={"meeting-feed": update_feed},
    ) as runtime:
        for thread in ["meeting-41", "meeting-42"]:
            run = await runtime.run(
                thread,
                "writer",
                run_id="minutes-1",
                messages=[Message.user("결정 사항은?")],
            )
            result = await run.wait()
            assert result.outcome == "succeeded", result.error
        await observers_delivered(runtime)
        assert len(entries) == 2
        for thread, expected in [("meeting-41", "예산 확정"), ("meeting-42", "일정 확정")]:
            entry = entries[RunRef(thread, "minutes-1")]
            assert entry == expected
            print(f"{thread}/minutes-1 → {entry}")


if __name__ == "__main__":
    asyncio.run(main())
