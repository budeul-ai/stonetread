"""Lifecycle invariants across event loops and CPython worker threads."""
from __future__ import annotations

import asyncio
import contextvars
import os
import sys
import sysconfig
import threading
from concurrent.futures import ThreadPoolExecutor
from typing import Any

import pytest

from stonetread import Agent, MemoryStore, Message, Runtime, ToolContext, _native, tool, WorkerSettings
from stonetread.testing import Call, ScriptedProvider, Text


def runtime(provider: ScriptedProvider, agent: Agent | None = None) -> Runtime:
    return Runtime(
        store=MemoryStore(), model_providers=[provider], handle_signals=False,
        agents=[agent if agent is not None else Agent("a", model="scripted")],
    )


@pytest.mark.asyncio
async def test_a_released_claim_cannot_release_another_runtime_on_the_same_loop() -> None:
    async with runtime(ScriptedProvider()):
        claim = _native._claim_home_loop(contextvars.copy_context())
        assert _native._live_runtimes() == 2
        _native._release_home_loop(claim)
        _native._release_home_loop(claim)
        assert _native._live_runtimes() == 1


@pytest.mark.asyncio
async def test_shutdown_from_two_worker_loops_preserves_the_other_runtime() -> None:
    rt = runtime(ScriptedProvider())
    other_provider = ScriptedProvider([Text("still here")])
    async with runtime(other_provider) as other:
        await rt.start()
        both = threading.Barrier(2)

        def end_it() -> None:
            both.wait(timeout=5)
            asyncio.run(rt.shutdown())

        with ThreadPoolExecutor(max_workers=2) as workers:
            results = [asyncio.wrap_future(workers.submit(end_it)) for _ in range(2)]
            await asyncio.wait_for(asyncio.gather(*results), timeout=10)
        assert _native._live_runtimes() == 1
        result = await (await other.run("thread", "a", messages=[Message.user("hi")])).wait()
        assert result.text == "still here"


@pytest.mark.asyncio
async def test_cancelling_shutdown_waiter_still_releases_the_registration(monkeypatch: pytest.MonkeyPatch) -> None:
    rt = runtime(ScriptedProvider())
    await rt.start()
    entered = asyncio.Event()
    unblock = asyncio.Event()
    original = rt._finish_shutdown

    async def paused(starting: asyncio.Future[_native.NativeRuntime | None] | None, native: _native.NativeRuntime | None) -> None:
        entered.set()
        await unblock.wait()
        await original(starting, native)

    monkeypatch.setattr(rt, "_finish_shutdown", paused)
    waiter = asyncio.create_task(rt.shutdown())
    await entered.wait()
    waiter.cancel()
    with pytest.raises(asyncio.CancelledError):
        await waiter
    unblock.set()
    async with asyncio.timeout(5):
        while _native._live_runtimes():
            await asyncio.sleep(0)


@pytest.mark.asyncio
async def test_shutdown_during_start_survives_waiter_cancellation(monkeypatch: pytest.MonkeyPatch) -> None:
    entered = asyncio.Event()
    allow_start = asyncio.Event()
    original = _native.start

    async def delayed(*args: Any) -> _native.NativeRuntime:
        entered.set()
        await allow_start.wait()
        return await original(*args)

    monkeypatch.setattr(_native, "start", delayed)
    rt = runtime(ScriptedProvider())
    starting = asyncio.create_task(rt.start())
    await entered.wait()
    closing = asyncio.create_task(rt.shutdown())
    await asyncio.sleep(0)
    assert not closing.done()
    closing.cancel()
    with pytest.raises(asyncio.CancelledError):
        await closing
    allow_start.set()
    await starting
    async with asyncio.timeout(5):
        while _native._live_runtimes():
            await asyncio.sleep(0)
    await rt.shutdown()


@pytest.mark.asyncio
async def test_parallel_sync_tools_run_with_the_interpreters_requested_gil_mode() -> None:
    ft = bool(sysconfig.get_config_var("Py_GIL_DISABLED"))
    expected_gil = not ft or sys._xoptions.get("gil") == "1"
    # An explicitly enabled GIL is also a supported mode on the free-threaded build.
    if ft and "gil" not in sys._xoptions and not sys.flags.ignore_environment:
        expected_gil = os.getenv("PYTHON_GIL") == "1"
    assert sys._is_gil_enabled() == expected_gil
    barrier = threading.Barrier(2)

    @tool
    def on_worker(ctx: ToolContext) -> str:
        """Return the thread's answer after both tools have started."""
        barrier.wait(timeout=5)
        assert sys._is_gil_enabled() == expected_gil
        assert ctx.thread_id is not None
        return ctx.thread_id

    agent = Agent("a", model="scripted", tools=[on_worker])
    first = ScriptedProvider([Call("on_worker", {}), Text("done")])
    second = ScriptedProvider([Call("on_worker", {}), Text("done")])
    async with runtime(first, agent) as a, runtime(second, agent) as b:
        handles = await asyncio.gather(
            a.run("first", "a", messages=[Message.user("hi")]),
            b.run("second", "a", messages=[Message.user("hi")]),
        )
        assert [r.text for r in await asyncio.gather(*(h.wait() for h in handles))] == ["done", "done"]
        assert [[m.text for m in p.requests[1].messages if m.role == "tool"] for p in (first, second)] == [["first"], ["second"]]


@pytest.mark.asyncio
@pytest.mark.parametrize("dynamic", [False, True], ids=["fixed-agent", "resolved-agent"])
async def test_reused_agent_reads_its_runtime_context_in_every_callback(dynamic: bool) -> None:
    from stonetread import PermissionDecision, RunStart, Skill

    request = contextvars.ContextVar("request", default="unset")
    seen: dict[str, list[str]] = {"left": [], "right": []}

    def record(hook: str) -> None:
        seen[request.get()].append(hook)
        request.set("mutated")

    def gate(arguments: dict[str, Any], ctx: ToolContext) -> PermissionDecision:
        record("gate")
        return PermissionDecision.open()

    @tool(gate=gate)
    def plain() -> str:
        """Read the startup context in a daemon worker."""
        record("plain")
        return "ok"

    @tool
    async def coro() -> str:
        """Read the startup context in an asyncio task."""
        record("coro")
        return "ok"

    def load() -> str:
        record("skill")
        return "contents"

    async def source(start: RunStart) -> None:
        record("source")

    agent = Agent("a", model="scripted", tools=[plain, coro], context_sources=[source],
                  skills=[Skill("notes", "Notes", load=load)])

    def resolve(start: RunStart) -> Agent:
        record("resolver")
        return agent

    def make() -> Runtime:
        model = ScriptedProvider([Call("plain", {}), Call("coro", {}), Call("read_skill", {"name": "notes"}), Text("done")])
        return Runtime(store=MemoryStore(), model_providers=[model], agents=[] if dynamic else [agent],
                       agent_resolver=resolve if dynamic else None, handle_signals=False, worker=WorkerSettings(flush_interval=0.001))

    left, right = make(), make()
    request.set("left")
    async with left:
        request.set("right")
        async with right:
            request.set("outside")
            handles = await asyncio.gather(*(rt.run("same", "a", messages=[Message.user("go")]) for rt in [left, right]))
            assert [result.text for result in await asyncio.gather(*(h.wait() for h in handles))] == ["done", "done"]
    expected = (["resolver"] if dynamic else []) + ["source", "gate", "plain", "coro", "skill"]
    assert seen == {"left": expected, "right": expected}
    assert request.get() == "outside"


@pytest.mark.asyncio
async def test_shutdown_releases_application_objects_while_runtime_and_handle_survive() -> None:
    import gc
    import weakref
    from stonetread import FinishedRun, PermissionDecision, ToolCall
    from stonetread.testing import observers_delivered

    class Application:
        def gate(self, call: ToolCall, ctx: ToolContext) -> PermissionDecision:
            return PermissionDecision.open()

        def finished(self, rt: Runtime, run: FinishedRun) -> None:
            pass

        def may_answer(self, *args: object) -> bool:
            return True

    class Payload:
        pass

    def make() -> tuple[Runtime, list[weakref.ReferenceType[Any]]]:
        app = Application()
        data = Payload()
        retained = Payload()

        @tool
        def work() -> str:
            """Use application state retained by a tool closure."""
            return type(retained).__name__

        return Runtime(store=MemoryStore(), model_providers=[ScriptedProvider([Call("work", {}), Text("done")])],
                       agents=[Agent("a", model="scripted", tools=[work])], gate=app.gate, may_answer=app.may_answer,
                       data={"payload": data}, observers={"app": app.finished}, handle_signals=False,
                       worker=WorkerSettings(flush_interval=0.001)), [weakref.ref(x) for x in [app, data, retained]]

    rt, refs = make()
    async with rt:
        handle = await rt.run("t", "a", messages=[Message.user("go")])
        assert (await handle.wait()).text == "done"
        await observers_delivered(rt)
    for _ in range(5):
        gc.collect()
        if all(ref() is None for ref in refs):
            break
        await asyncio.sleep(0.01)
    assert all(ref() is None for ref in refs)
    assert (await handle.wait()).text == "done"
    assert await rt.last_event_seq("t") > 0


@pytest.mark.asyncio
async def test_delayed_loop_loss_notification_cannot_close_a_new_generation() -> None:
    rt = runtime(ScriptedProvider([Text("done")]))
    old = _native._claim_home_loop(contextvars.copy_context())
    _native._release_home_loop(old)
    async with rt:
        rt._owner_lost(old)
        assert (await (await rt.run("t", "a", messages=[Message.user("go")])).wait()).text == "done"
