"""examples/operations.md: the Python blocks and the page's claims.

Block 4 (`send_mail`) is `app/operations.py`. Blocks 1, 2, 3, 5 and 6 use names the page assumes
(`db`, `app`, `start`, `runtime`, `thread`) or `await` at their top level; each is the body of a
helper below, unchanged. Blocks 1 to 3 need MySQL and a live model, and block 5 starts a run on
the page's Runtime: they are type-checked, not run (brief 5.3 rule 4). Block 6 runs as written in
`the_policies_of_the_fragments_build`.
`the_settings_of_the_page` runs block 1's `Runtime(..)` (lines changed are marked there).
"""

from __future__ import annotations

import asyncio
import os
from collections.abc import AsyncIterator
from typing import Any

import pytest

from stonetread import (
    Agent,
    Compaction,
    ContextPolicy,
    InvalidArgumentError,
    MemoryStore,
    Message,
    ModelSpec,
    MysqlStore,
    OpenAiCompatible,
    OutputSpeed,
    RunStart,
    Runtime,
    SummaryPolicy,
    Tool,
    ToolContext,
)
from stonetread.testing import Call, ScriptedProvider, run_start

from app.db import Db
from app.feed import Feed
from app.instances import Instances
from app.testing import Hold


async def operations_block_1(db: Db) -> None:
    # ---- examples/operations.md block 1 (lines 67-100) ----
    import os

    from stonetread import Compaction, ContextPolicy, ModelSpec, MysqlStore, OutputSpeed, Runtime, SummaryPolicy, qwen_cloud

    # 모든 pod가 같은 데이터베이스를 쓴다. MysqlStore는 스키마를 올리지 않는다. 배포할 때 migrate가 올린다.
    store = MysqlStore(os.environ["DATABASE_URL"])
    await store.migrate()  # 아직 올리지 않은 것만 올린다. 여러 pod가 함께 불러도 차례로 돈다
    runtime = Runtime(
        store=store,
        # run을 맡은 pod로 적히는 이름. Kubernetes라면 pod 이름을 준다.
        worker_name=os.environ.get("POD_NAME", "local"),
        lease_duration=15.0,
        flush_interval=0.1,
        max_concurrent_runs=200,
        max_attempts=5,  # 이 run 때문에 pod가 거듭 죽으면 여기서 멈춘다
        shutdown_timeout=20.0,
        client_tool_timeout=60.0,
        handle_signals=True,  # SIGTERM을 받으면 바로 shutdown을 시작한다. 아래 "내릴 때"
        model_providers=[
            qwen_cloud(models={
                # Qwen Cloud는 context window를 알려 주지 않는다. 압축 시점을 정하려면 넣어야 한다.
                "qwen3.7-plus": ModelSpec(context_window=131_072, output_speed=OutputSpeed.chars_per_sec(60)),
                "qwen3.6-flash": ModelSpec(context_window=131_072),
            }),
        ],
        output_speed=OutputSpeed.unlimited(),
        context_policy=ContextPolicy(
            compaction=Compaction.auto(trigger_at=0.8, keep_recent=20, summary_model="qwen3.6-flash"),
            run_summary=SummaryPolicy.cut(request_chars=400, response_chars=800),
        ),
        agent_resolver=Instances(db),
        observers={"feed": Feed(db)},
        data={"db": db},
    )
    # ---- end of examples/operations.md block 1 ----


async def operations_block_2() -> None:
    # ---- examples/operations.md block 2 (lines 158-169) ----
    import os

    from stonetread import MemoryStore, MysqlStore

    # DATABASE_URL이 있으면 MySQL, 없으면 메모리. 메모리의 것은 프로세스가 끝나면 없어진다.
    url = os.environ.get("DATABASE_URL")
    store: MysqlStore | MemoryStore
    if url:
        store = MysqlStore(url)
        await store.migrate()
    else:
        store = MemoryStore()
    # ---- end of examples/operations.md block 2 ----


async def operations_block_3(app: Any) -> AsyncIterator[None]:
    # ---- examples/operations.md block 3 (lines 193-204) ----
    # FastAPI의 lifespan 안에서.
    # uvicorn은 열린 연결이 닫힌 뒤에야 lifespan을 나간다. async with Runtime(...)을 나갈 때 부르는
    # shutdown으로는 열린 SSE 응답을 끝내기에 늦다. 그래서 Runtime이 신호를 직접 받는다.
    store = MysqlStore(os.environ["DATABASE_URL"])
    await store.migrate()  # 위의 설정과 같다
    async with Runtime(
        store=store,
        # ...
        handle_signals=True,  # SIGTERM, SIGINT: 구독을 끝내고 run을 내려놓은 뒤 원래의 처리기를 부른다
    ) as runtime:
        app.state.runtime = runtime
        yield
    # ---- end of examples/operations.md block 3 ----


async def operations_block_5(start: RunStart, runtime: Runtime, thread: str) -> None:
    # ---- examples/operations.md block 5 (lines 354-363) ----
    # agent: Instances가 nodeul을 조립할 때. 화면에서 읽히는 속도로 쓴다.
    Agent(
        start.agent,
        model="qwen3.7-plus",   # 모델이 없으면 Agent(..)가 받지 않는다
        output_speed=OutputSpeed.chars_per_sec(40, max_lag=2.0),
        # ...
    )

    # run: 위젯의 버튼이 시작한 run. 사람이 글자가 나오는 것을 지켜보지 않는다.
    await runtime.run(thread, "instance:nodeul", output_speed=OutputSpeed.unlimited())
    # ---- end of examples/operations.md block 5 ----


def operations_block_6(start: RunStart) -> None:
    # ---- examples/operations.md block 6 (lines 418-424) ----
    # 대화가 짧고 답이 긴 agent. 압축은 끄고, 다른 thread에 전할 응답은 짧게 자른다.
    Agent(
        start.agent,
        model="qwen3.7-plus",
        context_policy=ContextPolicy(compaction=Compaction.off(), run_summary=SummaryPolicy.cut(request_chars=200, response_chars=300)),
        # ...
    )
    # ---- end of examples/operations.md block 6 ----


def the_settings_of_the_page(store: MemoryStore | MysqlStore, db: Db) -> Runtime:
    """Block 1's `Runtime(..)`. Changed: the store is given (block 1 makes a `MysqlStore` and
    migrates it), and `qwen_cloud(models=..)` is `OpenAiCompatible("qwen", <an address nothing
    listens on>, "not-a-key", models=..)`, so the page's `models=` lines stay as written and no key
    is needed; nothing calls the model."""
    runtime = Runtime(
        store=store,  # changed
        # run을 맡은 pod로 적히는 이름. Kubernetes라면 pod 이름을 준다.
        worker_name=os.environ.get("POD_NAME", "local"),
        lease_duration=15.0,
        flush_interval=0.1,
        max_concurrent_runs=200,
        max_attempts=5,  # 이 run 때문에 pod가 거듭 죽으면 여기서 멈춘다
        shutdown_timeout=20.0,
        client_tool_timeout=60.0,
        handle_signals=True,  # SIGTERM을 받으면 바로 shutdown을 시작한다. 아래 "내릴 때"
        model_providers=[
            OpenAiCompatible("qwen", "http://127.0.0.1:9/v1", "not-a-key", models={  # changed
                # Qwen Cloud는 context window를 알려 주지 않는다. 압축 시점을 정하려면 넣어야 한다.
                "qwen3.7-plus": ModelSpec(context_window=131_072, output_speed=OutputSpeed.chars_per_sec(60)),
                "qwen3.6-flash": ModelSpec(context_window=131_072),
            }),
        ],
        output_speed=OutputSpeed.unlimited(),
        context_policy=ContextPolicy(
            compaction=Compaction.auto(trigger_at=0.8, keep_recent=20, summary_model="qwen3.6-flash"),
            run_summary=SummaryPolicy.cut(request_chars=400, response_chars=800),
        ),
        agent_resolver=Instances(db),
        observers={"feed": Feed(db)},
        data={"db": db},
    )
    return runtime


@pytest.mark.asyncio
async def test_the_settings_of_the_page_build_on_memory(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("POD_NAME", raising=False)
    async with the_settings_of_the_page(MemoryStore(), Db.memory()) as runtime:
        assert "local" in repr(runtime._rt()), repr(runtime._rt())


@pytest.mark.asyncio
async def test_settings_out_of_range_are_invalid_argument() -> None:
    def runtime(**settings: Any) -> Runtime:
        return Runtime(
            store=MemoryStore(),
            model_providers=[ScriptedProvider()],
            agents=[Agent("assistant", model="scripted")],
            **settings,
        )

    for setting, wrong in [
        ("lease_duration", runtime(flush_interval=0.1, lease_duration=0.25)),
        ("max_attempts", runtime(max_attempts=0)),
        ("worker_name", runtime(worker_name="")),
        ("max_concurrent_runs", runtime(max_concurrent_runs=0)),
        ("flush_interval", runtime(flush_interval=0)),
    ]:
        with pytest.raises(InvalidArgumentError) as refused:
            await wrong.start()
        assert setting in refused.value.message, f"{setting}: {refused.value.message}"


def held_tool() -> Tool:
    async def wait(ctx: ToolContext, arguments: dict[str, Any]) -> str:
        await ctx.data["hold"].wait()
        return "done"

    return Tool.function("wait", "Waits.", {"type": "object"}, wait)


@pytest.mark.asyncio
async def test_shutdown_ends_subscriptions_first_then_releases_runs() -> None:
    hold = Hold()
    model = ScriptedProvider([Call("wait", {})])
    runtime = Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("assistant", model="scripted", tools=[held_tool()])],
        data={"hold": hold},
        shutdown_timeout=0.3,
        flush_interval=0.001,
    )
    await runtime.start()
    try:
        await runtime.run("t-1", "assistant", messages=[Message.user("기다려", author="user:1")])
        await hold.entered()
        watching = runtime.subscribe("t-1")
        await asyncio.wait_for(anext(watching), 5)  # the subscription is open

        shutting = asyncio.create_task(runtime.shutdown())

        async def drain() -> None:
            async for _ in watching:
                pass

        await asyncio.wait_for(drain(), 5)
        assert not shutting.done(), "shutdown waits for the tool"
        await asyncio.wait_for(shutting, 5)
    finally:
        hold.release()
        await runtime.shutdown()
    assert model.remaining == 0
    assert model.overdrawn == 0


@pytest.mark.asyncio
async def test_shutdown_twice_is_fine() -> None:
    async with Runtime(
        store=MemoryStore(),
        model_providers=[ScriptedProvider()],
        agents=[Agent("assistant", model="scripted")],
        flush_interval=0.001,
    ) as runtime:
        await runtime.shutdown()
        await asyncio.wait_for(runtime.shutdown(), 5)
    # and once more by `async with`


def test_the_policies_of_the_fragments_build() -> None:
    start = run_start("instance:nodeul", "t-1")
    operations_block_6(start)  # builds as written
    # Block 5's agent and block 6's, read back.
    agent = Agent(start.agent, model="scripted", output_speed=OutputSpeed.chars_per_sec(40, max_lag=2.0))
    assert agent.output_speed == OutputSpeed.chars_per_sec(40, max_lag=2.0)
    assert agent.output_speed is not None and agent.output_speed.max_lag == 2.0
    agent = Agent(
        start.agent,
        model="scripted",
        context_policy=ContextPolicy(compaction=Compaction.off(), run_summary=SummaryPolicy.cut(request_chars=200, response_chars=300)),
    )
    assert agent.context_policy is not None
    assert agent.context_policy.compaction == Compaction.off()
    assert agent.context_policy.run_summary.request_chars == 200


@pytest.mark.asyncio
async def test_the_store_is_chosen_at_run_time(monkeypatch: pytest.MonkeyPatch) -> None:
    # Block 2 as written, without DATABASE_URL: it takes the store in memory.
    monkeypatch.delenv("DATABASE_URL", raising=False)
    await operations_block_2()
