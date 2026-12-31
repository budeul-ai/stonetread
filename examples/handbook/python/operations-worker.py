import asyncio
import os
from uuid import uuid4

from stonetread import (
    ExecutionLimits,
    WorkerSettings,
    Agent,
    Compaction,
    ContextPolicy,
    MemoryStore,
    Message,
    ModelSpec,
    OutputSpeed,
    Runtime,
    SummaryPolicy,
)
from stonetread.store import MysqlStore
from stonetread.testing import ScriptedProvider, Text


async def main() -> None:
    url = os.environ.get("STONETREAD_HANDBOOK_MYSQL_URL")
    store: MemoryStore | MysqlStore
    if url is None:
        store = MemoryStore()
    else:
        store = MysqlStore(url)
        await store.migrate()

    worker = os.environ.get("POD_NAME", "local")
    model = ScriptedProvider(
        [Text("배포 준비를 마쳤습니다.")],
        spec=ModelSpec(context_window=131_072, output_speed=OutputSpeed.chars_per_sec(60)),
    )
    policy = ContextPolicy(
        compaction=Compaction.auto(
            trigger_at=0.8, keep_recent=20, summary_model="scripted:summary"
        ),
        run_summary=SummaryPolicy.cut(request_chars=400, response_chars=800),
    )
    runtime = Runtime(
        store=store,
        worker=WorkerSettings(name=worker, max_concurrent_runs=200),
        limits=ExecutionLimits(operation_max_model_calls=12, operation_timeout=180),
        model_providers=[model], agents=[Agent("writer", model="scripted")],
        output_speed=OutputSpeed.unlimited(), context_policy=policy,
    )
    async with runtime:
        run = await runtime.run(
            str(uuid4()), "writer", messages=[Message.user("배포 상태를 알려 줘.")]
        )
        result = await run.wait()
        assert result.outcome == "succeeded", result.error
        print(f"{worker} → {result.text}")


if __name__ == "__main__":
    asyncio.run(main())
