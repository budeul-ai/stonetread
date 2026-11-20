import asyncio

from stonetread import Agent, FinishedRun, MemoryStore, Message, Runtime
from stonetread.testing import ScriptedProvider, Text, observers_delivered


class Feed:
    def __init__(self):
        self.entries = {}
        self.delivered = None

    async def run_finished(self, runtime: Runtime, run: FinishedRun) -> None:
        if run.outcome == "succeeded" and run.thread_id and run.requested_by and run.run_summary:
            key = (run.thread_id, run.run_id)
            self.entries.setdefault(key, (run.requested_by, run.run_summary.response))
            self.delivered = run


async def main() -> None:
    feed = Feed()
    provider = ScriptedProvider([Text("예산표를 기록했습니다.")])
    async with Runtime(
        store=MemoryStore(),
        agents=[Agent("aa", model="scripted")],
        model_providers=[provider],
        observers={"feed": feed},
    ) as runtime:
        run = await runtime.run(
            "t-a", "aa", messages=[Message.user("예산 정리", author="user:minsu")]
        )
        await run.wait()
        await observers_delivered(runtime)
        await feed.run_finished(runtime, feed.delivered)
        assert len(feed.entries) == 1
        to, response = feed.entries[("t-a", run.run_id)]
        assert to == "user:minsu"
        print(f"{to}: {response}")
    provider.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
