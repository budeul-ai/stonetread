"""The twins of the facade's `observer.rs`."""

from __future__ import annotations

import asyncio

import pytest

from stonetread import (
    Agent,
    FinishedRun,
    MemoryStore,
    Message,
    RunHandle,
    Runtime,
    StoneTreadError,
    WorkerSettings,
)
from stonetread.errors import ObserverFailedError, ShutDownError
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
    rt = Runtime(store=MemoryStore(), model_providers=[model], agents=agents, observers={"chain": Chain()}, worker=WorkerSettings(flush_interval=0.001))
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
        observers={"feed": flaky}, worker=WorkerSettings(flush_interval=0.001),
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
        observers={"feed": broken}, worker=WorkerSettings(flush_interval=0.001),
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
        observers={"stuck": stuck}, worker=WorkerSettings(shutdown_timeout=0.05, flush_interval=0.001),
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
        observers={"count": lambda runtime, run: seen.append(run.run_id)}, worker=WorkerSettings(flush_interval=0.001),
    )
    await rt.start()
    await (await rt.run("t-1", "a", messages=[Message.user("해 줘", author="user:1")])).wait()
    await observers_delivered(rt)
    await rt.shutdown()
    await asyncio.wait_for(observers_delivered(rt), 1)  # returns at once, raising nothing
    assert len(seen) == 1
    model.assert_done()

@pytest.mark.asyncio
async def test_waiting_task_observer_rechecks_policy_and_receives_cancellation() -> None:
    from stonetread import Collaboration, FinishedTask, WaitingTask, tool
    from stonetread.testing import Call

    @tool(approval=True)
    def send() -> str:
        """Deliver the proof to the printer."""
        raise AssertionError("never approved")

    waiting: asyncio.Queue[WaitingTask] = asyncio.Queue()
    finished: list[FinishedTask] = []

    class Desk:
        async def task_waiting_input(self, runtime: Runtime, event: WaitingTask) -> None:
            assert runtime is rt
            await waiting.put(event)

        def task_finished(self, runtime: Runtime, event: FinishedTask) -> None:
            assert runtime is rt
            finished.append(event)

    model = ScriptedProvider([Call("send", {})])
    agent = Agent("mail", model="scripted", tools=[send], collaboration=Collaboration())
    async with asyncio.timeout(20), Runtime(
        store=MemoryStore(), agents=[agent], model_providers=[model], delegated_approvals=True,
        task_observers={"desk": Desk()}, worker=WorkerSettings(flush_interval=0.002),
    ) as rt:
        root = await rt.start_task("paper", "mail", "Send proof", by="user:sam", request_id="one")
        first = await waiting.get()
        assert first.thread == "paper" and first.task.id == root.id and first.task.status == "waiting_input"
        questions = await root.wait_for_questions(by="user:sam")
        assert questions and questions[0].run_id == first.run_id
        assert not finished
        await rt.recheck_waiting_tasks()
        assert await waiting.get() == first
        await root.cancel()
        await observers_delivered(rt)
        await wait_until(lambda: len(finished) == 1)
        assert finished[0].thread == "paper" and finished[0].task.id == root.id
        assert finished[0].task.status == "cancelled"


@pytest.mark.asyncio
async def test_task_observer_retries_only_the_failed_delivery() -> None:
    from stonetread import Collaboration, FinishedTask

    called: list[str] = []

    async def flaky(runtime: Runtime, event: FinishedTask) -> None:
        called.append(event.task.id)
        if len(called) == 1:
            raise ConnectionError("try again")

    saved: list[FinishedTask] = []

    def save(runtime: Runtime, event: FinishedTask) -> None:
        saved.append(event)

    provider = ScriptedProvider([Text("done")])
    async with asyncio.timeout(20), Runtime(
        store=MemoryStore(), agents=[Agent("mail", model="scripted", collaboration=Collaboration())],
        model_providers=[provider], task_observers={"flaky": flaky, "save": save}, worker=WorkerSettings(flush_interval=0.002),
    ) as rt:
        root = await rt.start_task("a", "mail", "Estimate", by="user:sam", request_id="one")
        result = await root.wait()
        await wait_until(lambda: len(called) == 2, timeout=8)
        assert called == [root.id, root.id]
        assert saved == [FinishedTask(thread="a", task=result, context_agents=("mail",))]


@pytest.mark.asyncio
async def test_only_opted_in_run_observers_see_explicit_stops() -> None:
    from stonetread.testing import Pause, Reply

    events: list[FinishedRun] = []
    ordinary: list[FinishedRun] = []

    class Feed:
        observe_stops = True

        async def run_finished(self, runtime: Runtime, run: FinishedRun) -> None:
            events.append(run)

    def count(runtime: Runtime, run: FinishedRun) -> None:
        ordinary.append(run)

    pause = Pause()
    model = ScriptedProvider([Reply.text("First").pause_after(0, pause)])
    async with asyncio.timeout(20), Runtime(
        store=MemoryStore(), model_providers=[model], agents=[Agent("desk", model="scripted")],
        observers={"feed": Feed(), "counter": count}, worker=WorkerSettings(flush_interval=0.002),
    ) as rt:
        first = await rt.run("room", "desk", requested_by="ann", messages=[Message.user("First")])
        try:
            await pause.entered()
            second = await rt.run("room", "desk", requested_by="ben", messages=[Message.user("Second")])
            await second.cancel()
            await second.cancel()
        finally:
            pause.release()
        assert (await first.wait()).text == "First"
        await observers_delivered(rt)
    assert [e.run_id for e in ordinary] == [first.run_id]
    assert len(events) == 2
    stopped, = [e for e in events if e.outcome == "cancelled"]
    assert stopped.run_id == second.run_id
    assert stopped.requested_by and stopped.requested_by.id == "ben"
    assert stopped.messages == [] and stopped.text == ""
    model.assert_done()


@pytest.mark.asyncio
async def test_observe_stops_requires_boolean() -> None:
    class Feed:
        observe_stops = "yes"

        def run_finished(self, runtime: Runtime, run: FinishedRun) -> None:
            pass

    with pytest.raises(TypeError, match="observe_stops"):
        await Runtime(store=MemoryStore(), observers={"feed": Feed()}).start()
