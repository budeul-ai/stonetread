import asyncio
import os
from uuid import uuid4

from stonetread import (
    Agent,
    Compaction,
    ContextPolicy,
    MemoryStore,
    Message,
    ModelSpec,
    MysqlStore,
    OutputSpeed,
    Runtime,
    SummaryPolicy,
)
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
        store=store, worker_name=worker,
        lease_duration=15.0, flush_interval=0.1,
        max_concurrent_runs=200, max_attempts=5,
        shutdown_timeout=20.0, client_tool_timeout=60.0,
        observer_retry_for=24 * 3600.0, handle_signals=True,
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
