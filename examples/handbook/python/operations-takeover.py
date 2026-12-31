import asyncio
import os
import sys
from uuid import uuid4

from stonetread import Agent, Message, RunRef, Runtime, WorkerSettings, agui
from stonetread.store import MysqlStore
from stonetread.testing import Pause, Reply, ScriptedProvider, Text


async def worker(name: str, model: ScriptedProvider) -> Runtime:
    store = MysqlStore(os.environ["STONETREAD_HANDBOOK_MYSQL_URL"])
    await store.migrate()
    return Runtime(
        store=store,
        worker=WorkerSettings(name=name, lease_duration=3.0, flush_interval=0.05),
        agents=[Agent("writer", model="scripted")],
        model_providers=[model],
    )


async def first_pod(thread: str) -> None:
    model = ScriptedProvider(
        [Reply(Text("작성 중인 첫 번째 초안"), in_pieces=2).pause_after(1, Pause())]
    )
    async with await worker("handbook-first", model) as runtime:
        events = await agui.subscribe(runtime, thread, beginning=True).open()
        await runtime.run(
            thread, "writer", run_id="minutes", messages=[Message.user("배포 회의를 정리해 줘.")]
        )
        async for frame in events:
            if frame.event["type"] == "TEXT_MESSAGE_CONTENT":
                # 이 자식 프로세스만 shutdown 없이 종료해 pod의 갑작스러운 소실을 재현한다.
                os._exit(0)
        raise RuntimeError("첫 글 조각을 기록하기 전에 구독이 끝났습니다.")


async def main() -> None:
    if len(sys.argv) == 2:
        await asyncio.wait_for(first_pod(sys.argv[1]), 30)
        return

    thread = str(uuid4())
    process = await asyncio.create_subprocess_exec(sys.executable, __file__, thread)
    if await process.wait():
        raise RuntimeError("첫 번째 워커가 예제를 준비하지 못했습니다.")
    model = ScriptedProvider([Text("두 번째 워커가 회의록을 마쳤습니다.")])
    async with await worker("handbook-second", model) as runtime:
        run = runtime.run_handle(RunRef(thread, "minutes"))
        result = await asyncio.wait_for(run.wait(), 40)
        assert result.outcome == "succeeded", result.error
        stored = await runtime.stored_messages(thread)
        assert any(m.incomplete and m.text == "작성" for m in stored)
        model.assert_done()
        print(result.text)


if __name__ == "__main__":
    asyncio.run(main())
