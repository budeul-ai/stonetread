"""The twins of the facade's `observer.rs`."""

from __future__ import annotations

import asyncio

import pytest

from stonetread import Agent, FinishedRun, MemoryStore, Message, ObserverFailedError, RunHandle, Runtime, ShutDownError, StoneTreadError
from stonetread.testing import ScriptedProvider, Text, observers_delivered

from support.wait import wait_until


@pytest.mark.asyncio
async def test_an_observer_gets_the_runtime_and_can_start_a_run() -> None:
    started: list[RunHandle] = []
    received: list[Runtime] = []

    class Chain:
        async def run_finished(self, runtime: Runtime, run: FinishedRun) -> None:
            received.append(runtime)
            if run.agent == "first":
                started.append(await runtime.run(run.thread_id, "second", requested_by=run.requested_by))

    model = ScriptedProvider()
    model.script("first", [Text("첫째")]).script("second", [Text("둘째")])
    agents = [Agent("first", model="scripted:first"), Agent("second", model="scripted:second")]
    rt = Runtime(store=MemoryStore(), model_providers=[model], agents=agents, observers={"chain": Chain()}, flush_interval=0.001)
    async with rt:
        await (await rt.run("t-1", "first", messages=[Message.user("시작", author="user:1")])).wait()
        await observers_delivered(rt)
        assert received[0] is rt  # the application's own Runtime object
        result = await started[0].wait()
        assert result.text == "둘째"
        await observers_delivered(rt)
    assert model.remaining == 0
    assert model.overdrawn == 0


@pytest.mark.asyncio
async def test_an_observer_error_is_retried_by_the_engine() -> None:
    calls: list[str] = []

    def flaky(runtime: Runtime, run: FinishedRun) -> None:
        calls.append(run.run_id)
        if len(calls) == 1:
            raise ConnectionError("the feed is down")

    model = ScriptedProvider([Text("끝")])
    rt = Runtime(
        store=MemoryStore(), model_providers=[model], agents=[Agent("a", model="scripted")],
        observers={"feed": flaky}, flush_interval=0.001,
    )
    async with rt:
        await (await rt.run("t-1", "a", messages=[Message.user("해 줘", author="user:1")])).wait()
        # The engine tries again after a second (its sweep runs every two): the Rust twin moves
        # the clock; Python waits for it.
        await wait_until(lambda: len(calls) == 2, timeout=8)

        async def delivered() -> bool:
            # It raises while a delivery has failed and is still to be tried again.
            try:
                await observers_delivered(rt)
            except StoneTreadError:
                return False
            return True

        await wait_until(delivered, timeout=8)
    assert calls[0] == calls[1]
    assert model.remaining == 0


@pytest.mark.asyncio
async def test_observers_delivered_fails_naming_an_observer_that_failed() -> None:
    def broken(runtime: Runtime, run: FinishedRun) -> None:
        raise ConnectionError("the feed is down")

    model = ScriptedProvider([Text("끝")])
    rt = Runtime(
        store=MemoryStore(), model_providers=[model], agents=[Agent("a", model="scripted")],
        observers={"feed": broken}, flush_interval=0.001,
    )
    async with rt:
        await (await rt.run("t-1", "a", messages=[Message.user("해 줘", author="user:1")])).wait()
        with pytest.raises(ObserverFailedError) as caught:
            await asyncio.wait_for(observers_delivered(rt), 5)
    assert "`feed`" in caught.value.message
    assert "ConnectionError raised in the hook" in caught.value.message
    assert "the feed is down" not in caught.value.message
    model.assert_done()


@pytest.mark.asyncio
async def test_observers_delivered_returns_at_once_after_shutdown() -> None:
    async def stuck(runtime: Runtime, run: FinishedRun) -> None:
        await asyncio.Event().wait()  # never delivered

    model = ScriptedProvider([Text("끝")])
    rt = Runtime(
        store=MemoryStore(), model_providers=[model], agents=[Agent("a", model="scripted")],
        observers={"stuck": stuck}, shutdown_timeout=0.05, flush_interval=0.001,
    )
    await rt.start()
    await (await rt.run("t-1", "a", messages=[Message.user("해 줘", author="user:1")])).wait()
    await rt.shutdown()
    with pytest.raises(ShutDownError) as caught:
        await asyncio.wait_for(observers_delivered(rt), 1)
    assert caught.value.message == (
        "this runtime has been shut down with 1 observer deliveries left; another process, or "
        "this one after a restart, delivers them"
    )
    model.assert_done()


@pytest.mark.asyncio
async def test_observers_delivered_after_shutdown_with_nothing_left_is_ok() -> None:
    seen: list[str] = []
    model = ScriptedProvider([Text("끝")])
    rt = Runtime(
        store=MemoryStore(), model_providers=[model], agents=[Agent("a", model="scripted")],
        observers={"count": lambda runtime, run: seen.append(run.run_id)}, flush_interval=0.001,
    )
    await rt.start()
    await (await rt.run("t-1", "a", messages=[Message.user("해 줘", author="user:1")])).wait()
    await observers_delivered(rt)
    await rt.shutdown()
    await asyncio.wait_for(observers_delivered(rt), 1)  # returns at once, raising nothing
    assert len(seen) == 1
    model.assert_done()
