"""The tests that need MySQL, marked `mysql`: skipped without
`STONETREAD_TEST_MYSQL_URL`. Each gets a fresh database of its own (`mysql_url`, conftest.py)."""

from __future__ import annotations

import asyncio
from typing import Any

import pytest

from stonetread import Agent, Message, Runtime, WorkerSettings, agui
from stonetread.agui import Frame
from stonetread.errors import StoreFailedError
from stonetread.store import MysqlStore
from stonetread.testing import Call, ScriptedProvider, Text

from app.db import Db
from app.testing import Hold
from support.wait import wait_until
from test_example_operations import held_tool, the_settings_of_the_page
from test_example_quickstart import ANSWER, scripted, weather


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_quickstart_runs_on_mysql(mysql_url: str) -> None:
    model = scripted()
    store = MysqlStore(mysql_url)
    await store.migrate()
    agent = Agent("assistant", model="qwen3.7-plus", instructions="너는 짧고 정확하게 답하는 조수다.", tools=[weather])
    async with Runtime(store=store, model_providers=[model], agents=[agent], worker=WorkerSettings(flush_interval=0.001)) as runtime:
        run = await runtime.run("thread-1", "assistant", messages=[Message.user("서울 날씨 어때?")])
        result = await run.wait()
    assert result.text == ANSWER
    assert any("서울: 맑음, 12도" in m.text for m in model.requests[1].messages)
    assert model.remaining == 0
    assert model.overdrawn == 0


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_a_subscriber_on_another_runtime_gets_the_same_events(mysql_url: str) -> None:
    """The Python twin of `example_server::a_screen_on_another_pod_gets_the_events`, without HTTP:
    two Runtimes on one database; a run on A; a subscription on B sees its events with the same
    `seq` as A's own."""
    hold = Hold()
    model = ScriptedProvider([Call("wait", {}), Text("A가 답한다")])
    idle = ScriptedProvider()
    store_a = MysqlStore(mysql_url)
    await store_a.migrate()

    def runtime(store: MysqlStore, provider: ScriptedProvider) -> Runtime:
        return Runtime(
            store=store,
            model_providers=[provider],
            agents=[Agent("assistant", model="scripted", tools=[held_tool()])],
            data={"hold": hold},
            worker=WorkerSettings(flush_interval=0.001),
            # Two Runtimes of one process: the second's handler would replace the first's, and the
            # first would warn at its next stream (usability note in the phase report).
            handle_signals=False,
        )

    async with runtime(store_a, model) as a, runtime(MysqlStore(mysql_url), idle) as b:
        run = await a.run("t1", "assistant", messages=[Message.user("안녕", author="user:1")])
        await hold.entered()

        seen_on_b: list[Frame] = []

        async def watch_b() -> None:
            async for frame in agui.subscribe(b, "t1", until_idle=True):
                seen_on_b.append(frame)

        watching = asyncio.create_task(watch_b())
        await wait_until(lambda: seen_on_b)  # B's join has caught up
        hold.release()
        await run.wait()
        await asyncio.wait_for(watching, 10)

        async def all_on_a() -> list[Frame]:
            return [frame async for frame in agui.subscribe(a, "t1", beginning=True, until_idle=True)]

        seen_on_a = {frame.seq: frame.event for frame in await asyncio.wait_for(all_on_a(), 10) if frame.seq is not None}

    caught_up = next(i for i, frame in enumerate(seen_on_b) if frame.seq is not None)
    stored_on_b = seen_on_b[caught_up + 1:]
    assert stored_on_b, [f.event["type"] for f in seen_on_b]
    assert all(frame.seq is not None for frame in stored_on_b)
    for frame in stored_on_b:
        assert frame.seq in seen_on_a, f"{frame.seq} not on A"
        assert seen_on_a[frame.seq] == frame.event
    assert any(f.event["type"] == "TEXT_MESSAGE_CONTENT" and f.event["delta"] == "A가 답한다" for f in stored_on_b)
    assert model.remaining == 0
    assert model.overdrawn == 0
    assert idle.requests == []


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_the_settings_of_the_page_build_on_mysql(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    async with the_settings_of_the_page(store, Db.memory()):
        pass


def migrations(url: str) -> int:
    """How many migrations the database records as applied (sqlx's `st_migrations`)."""
    from urllib.parse import urlsplit

    import pymysql  # type: ignore[import-untyped]

    parts = urlsplit(url)
    connection = pymysql.connect(
        host=parts.hostname, port=parts.port, user=parts.username, password=parts.password,
        database=parts.path.lstrip("/"),
    )
    try:
        with connection.cursor() as cursor:
            cursor.execute("SELECT COUNT(*) FROM st_migrations")
            (count,) = cursor.fetchone()
            return int(count)
    finally:
        connection.close()


def one_agent(store: MysqlStore, model: ScriptedProvider) -> Runtime:
    return Runtime(
        store=store, model_providers=[model], agents=[Agent("assistant", model="scripted")],
        worker=WorkerSettings(flush_interval=0.001), handle_signals=False,
    )


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_migrate_applies_the_schema_and_a_second_call_applies_nothing(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    applied = migrations(mysql_url)
    assert applied > 0
    await store.migrate()
    assert migrations(mysql_url) == applied
    model = ScriptedProvider([Text("끝")])
    async with one_agent(store, model) as runtime:
        assert (await (await runtime.run("t-1", "assistant", messages=[Message.user("안녕", author="user:1")])).wait()).text == "끝"
    model.assert_done()


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_a_runtime_on_a_database_without_the_schema_says_to_migrate(mysql_url: str) -> None:
    # No migrate(): the store answers at start() or at the first run, whichever reads it first.
    runtime = one_agent(MysqlStore(mysql_url), ScriptedProvider())
    met = "start()"
    with pytest.raises(StoreFailedError) as caught:
        await runtime.start()
        met = "the first run"
        try:
            await runtime.run("t-1", "assistant", messages=[Message.user("안녕", author="user:1")])
        finally:
            await runtime.shutdown()
    print(f"the missing schema was met at {met}: {caught.value.message}")
    assert "migrate" in caught.value.message


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_migrate_after_start_changes_nothing_and_the_runtime_goes_on(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    applied = migrations(mysql_url)
    model = ScriptedProvider([Text("하나"), Text("둘")])
    async with one_agent(store, model) as runtime:
        first = await (await runtime.run("t-1", "assistant", messages=[Message.user("1", author="user:1")])).wait()
        await store.migrate()
        second = await (await runtime.run("t-1", "assistant", messages=[Message.user("2", author="user:1")])).wait()
    assert (first.text, second.text) == ("하나", "둘")
    assert migrations(mysql_url) == applied
    model.assert_done()
