"""한 Agent의 두 run을 서로 다른 대화와 같은 대화에서 비교한다."""
import asyncio
from collections import defaultdict

from stonetread import (
    WorkerSettings,
    Agent, MemoryStore, Message, ModelParams, Runtime, ToolContext, qwen_cloud, tool,
)


class LookupProbe:
    def __init__(self):
        self.entered = defaultdict(asyncio.Event)
        self.release = asyncio.Event()


@tool
async def room_capacity(ctx: ToolContext, room: str) -> str:
    """회의실의 정원을 조회한다."""
    seats = ctx.data["rooms"][room]
    probe = ctx.data["probe"]
    print(f"  도구 진입  {ctx.run_id}  thread={ctx.thread_id}")
    probe.entered[ctx.run_id].set()
    await probe.release.wait()
    print(f"  도구 반환  {ctx.run_id}  {seats}명")
    return f"{seats}명"


async def submit(runtime, thread, run_id, user, room):
    return await runtime.run(
        thread, agent="office", run_id=run_id, requested_by=user,
        messages=[Message.user(f"{room} 회의실 정원을 조회해 줘.", author=user)],
    )


async def compare(runtime, probe, *, shared_thread):
    case = "shared" if shared_thread else "separate"
    first_thread = f"{case}-chat-a"
    second_thread = first_thread if shared_thread else f"{case}-chat-b"
    print(f"\n[{case}]")
    probe.release.clear()
    try:
        first = await submit(runtime, first_thread, f"{case}-a", "user:min", "소나무")
        await asyncio.wait_for(probe.entered[first.run_id].wait(), 60)

        # 첫 run의 도구가 대기 중인 바로 그때 같은 Agent에 두 번째 요청을 넣는다.
        second = await submit(runtime, second_thread, f"{case}-b", "user:lee", "단풍")
        if not shared_thread:
            await asyncio.wait_for(probe.entered[second.run_id].wait(), 60)

        statuses = await asyncio.gather(first.current_status(), second.current_status())
        print(f"  대기 해제 전  {first.run_id}={statuses[0]}, {second.run_id}={statuses[1]}")
        assert statuses == ["running", "queued" if shared_thread else "running"], statuses
        assert probe.entered[second.run_id].is_set() == (not shared_thread)
    finally:
        probe.release.set()

    results = await asyncio.gather(first.wait(), second.wait())
    for handle, result in zip((first, second), results, strict=True):
        print(f"  실행 결과  {handle.run_id}  {result.outcome}  {result.text}")
        assert result.outcome == "succeeded", result.error
        assert probe.entered[handle.run_id].is_set()


async def main():
    office = Agent(
        "office", model="qwen:qwen4-max", tools=[room_capacity],
        instructions="이번 요청의 회의실에 대해 room_capacity를 한 번 호출하고 정원을 한국어로 답한다.",
        params=ModelParams(thinking=False, max_tokens=192), max_steps=4,
    )
    probe = LookupProbe()
    async with Runtime(
        store=MemoryStore(), model_providers=[qwen_cloud()], agents=[office],
        data={"rooms": {"소나무": 8, "단풍": 12}, "probe": probe},
        worker=WorkerSettings(max_concurrent_runs=2),
    ) as runtime:
        await compare(runtime, probe, shared_thread=False)
        await compare(runtime, probe, shared_thread=True)


if __name__ == "__main__":
    asyncio.run(main())
