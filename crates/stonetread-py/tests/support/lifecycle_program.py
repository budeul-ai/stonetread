"""Subprocess checks that can stop a loop, fork, raise a signal, or leave daemon workers stuck."""
from __future__ import annotations

import asyncio
import contextvars
import logging
import os
import signal
import sys
import threading
import time
from collections.abc import Callable
from concurrent.futures import ThreadPoolExecutor
from typing import Any
from unittest.mock import patch

from stonetread import Agent, MemoryStore, Message, Runtime, _native, tool, WorkerSettings
from stonetread.errors import ShutDownError
from stonetread.testing import Call, ScriptedProvider, Text, tool_context


def make(**settings: Any) -> Runtime:
    return Runtime(store=MemoryStore(), model_providers=[ScriptedProvider([Text("done")])],
                   agents=[Agent("a", model="scripted")], **settings)


async def execute(rt: Runtime) -> None:
    async with rt:
        assert (await (await rt.run("t", "a", messages=[Message.user("go")])).wait()).text == "done"


def fork(started: bool) -> None:
    rt = make(handle_signals=False) if started else None
    if rt is not None:
        asyncio.run(execute(rt))
    child = os.fork()
    if child == 0:
        signal.alarm(8)
        if rt is None:
            asyncio.run(execute(make(handle_signals=False)))
        else:
            def read() -> None:
                asyncio.run(rt.last_event_seq("t"))

            operations: list[Callable[[], object]] = [MemoryStore, ScriptedProvider, read, lambda: asyncio.run(rt.shutdown())]
            for call in operations:
                try:
                    call()
                except RuntimeError as error:
                    assert "started before this process was forked" in str(error)
                else:
                    raise AssertionError("an inherited runtime was used")
        sys.exit(0)
    _, status = os.waitpid(child, 0)
    assert os.waitstatus_to_exitcode(status) == 0


async def pool() -> None:
    app_pool = ThreadPoolExecutor(max_workers=1)
    loop = asyncio.get_running_loop()
    loop.set_default_executor(app_pool)
    free_app_worker = threading.Event()
    app_wait = loop.run_in_executor(None, free_app_worker.wait)
    entered: list[tuple[str, bool]] = []
    never = threading.Event()
    var = contextvars.ContextVar("value", default="missing")

    @tool
    def stuck() -> str:
        """Block until the process exits."""
        entered.append((var.get(), threading.current_thread().daemon))
        never.wait()
        return ""

    var.set("call")
    jobs = [asyncio.create_task(stuck.call(tool_context("a"), {})) for _ in range(35)]
    try:
        async with asyncio.timeout(5):
            while len(entered) < 32:
                await asyncio.sleep(0.01)
        assert entered == [("call", True)] * 32
    finally:
        free_app_worker.set()
        await app_wait
        for job in jobs:
            job.cancel()
        await asyncio.gather(*jobs, return_exceptions=True)


async def interrupts() -> None:
    ctx = tool_context("a")

    @tool
    async def exit_now() -> str:
        """Exercise SystemExit in the event-loop task."""
        raise SystemExit("private exit detail")

    @tool
    def interrupt() -> str:
        """Exercise KeyboardInterrupt in the daemon worker."""
        raise KeyboardInterrupt("private interrupt detail")

    for action, name in [(exit_now, "SystemExit"), (interrupt, "KeyboardInterrupt")]:
        from stonetread import ToolError
        try:
            await action.call(ctx, {})
        except ToolError as error:
            assert str(error) == f"RuntimeError: {name} raised in the hook"
        else:
            raise AssertionError("the tool should have failed")
    await execute(make(handle_signals=False))


async def signals(signum: int, second: bool) -> None:
    class Checked(Runtime):
        async def shutdown(self) -> None:
            await super().shutdown()
            print("shutdown completed", flush=True)

    signal.signal(signum, signal.SIG_DFL)
    both = [Checked(store=MemoryStore(), model_providers=[ScriptedProvider()], agents=[Agent("a", model="scripted")])
            for _ in range(2)]
    for rt in both:
        await rt.start()
    signal.raise_signal(signum)
    if second:
        signal.raise_signal(signum)
    await asyncio.sleep(8)
    raise AssertionError("signal was lost")


def abandoned() -> None:
    loop = asyncio.new_event_loop()
    begun = asyncio.Event()
    cancelled = asyncio.Event()

    @tool
    async def wait() -> str:
        """Hold the run until its loop stops."""
        begun.set()
        try:
            await asyncio.Event().wait()
        finally:
            cancelled.set()
        return ""

    store = MemoryStore()
    model = ScriptedProvider([Call("wait", {}), Text("old worker consumed another reply")])
    agent = Agent("a", model="scripted", tools=[wait])
    rt = Runtime(store=store, agents=[agent],
                 model_providers=[model], handle_signals=False, worker=WorkerSettings(flush_interval=0.001))

    async def start() -> Any:
        await rt.start()
        handle = await rt.run("t", "a", messages=[Message.user("go")])
        await asyncio.wait_for(begun.wait(), 3)
        return handle

    handle = loop.run_until_complete(start())

    async def check() -> None:
        # Keeping the stopped loop alive cannot keep its Rust engine alive.
        async with asyncio.timeout(5):
            while _native._live_runtimes():
                await asyncio.sleep(0.02)
        try:
            await handle.wait()
        except ShutDownError:
            pass
        else:
            raise AssertionError("the abandoned engine finished its pending run")
        assert len(model.requests) == 1
        successor = ScriptedProvider([Text("taken over")])
        async with Runtime(store=store, agents=[agent], model_providers=[successor],
                           worker=WorkerSettings(name="successor", flush_interval=0.01), handle_signals=False) as next_rt:
            adopted = await next_rt.run_handle(handle.run_ref)
            result = await asyncio.wait_for(adopted.wait(), 6)
            assert result.text == "taken over", result

    asyncio.run(check())
    loop.run_until_complete(asyncio.wait_for(cancelled.wait(), 3))
    loop.close()


def read_after_loop_close() -> None:
    # Park the monitor immediately before it reads is_running, release the claim on
    # the owner, then let that stale check see the stopped loop.
    rt = make(handle_signals=False)
    loop = asyncio.new_event_loop()
    checking, release, checked = threading.Event(), threading.Event(), threading.Event()
    is_running = loop.is_running
    owner_lost = rt._owner_lost

    def inspect_loop() -> bool:
        if threading.current_thread() is not threading.main_thread():
            checking.set()
            assert release.wait(5)
        return is_running()

    def old_result(generation: int | None) -> None:
        owner_lost(generation)
        checked.set()

    async def shutdown() -> None:
        async with rt:
            async with asyncio.timeout(5):
                while not checking.is_set():
                    await asyncio.sleep(0.01)

    try:
        with patch.object(loop, "is_running", inspect_loop), patch.object(rt, "_owner_lost", old_result):
            loop.run_until_complete(shutdown())
            release.set()
            assert checked.wait(5)
        assert asyncio.run(rt.last_event_seq("t")) == 0
    finally:
        release.set()
        loop.close()


def restore_after_loop_close() -> None:
    previous = {sig: signal.getsignal(sig) for sig in [signal.SIGTERM, signal.SIGINT]}
    rt = make()
    asyncio.run(rt.start())
    deadline = time.monotonic() + 5
    while any(signal.getsignal(sig) != older for sig, older in previous.items()):
        assert time.monotonic() < deadline, "signal handlers were not restored on the main thread"
        time.sleep(0.01)
    assert _native._live_runtimes() == 0


async def cancel_admission() -> None:
    from stonetread import _invoke
    scheduling, release, returned = threading.Event(), threading.Event(), threading.Event()
    calls: list[object] = []
    schedule = _invoke.schedule

    def blocked(*args: Any, **kwargs: Any) -> Any:
        scheduling.set()
        assert release.wait(4)
        try:
            return schedule(*args, **kwargs)
        finally:
            returned.set()

    _invoke.schedule = blocked
    claim = _native._claim_home_loop(contextvars.copy_context())
    try:
        result = _native._call_soon(calls.append, "should never run", timeout=0.25)
        assert await asyncio.to_thread(scheduling.wait, 3)
        assert await asyncio.wait_for(result, 3) == "timed-out"
        release.set()
        assert await asyncio.to_thread(returned.wait, 3)
        # Run all posted starts before checking the effect.
        await asyncio.sleep(0)
        await asyncio.sleep(0)
        assert not calls, calls
    finally:
        release.set()
        _native._release_home_loop(claim)


if __name__ == "__main__":
    case = sys.argv[1]
    if case.startswith("fork"):
        fork(case == "fork-after")
    elif case == "pool":
        asyncio.run(pool())
    elif case == "interrupts":
        asyncio.run(interrupts())
    elif case.startswith("signal"):
        logging.basicConfig(level=logging.INFO)
        asyncio.run(signals(signal.SIGINT if case.endswith("int") else signal.SIGTERM, case == "signal-second"))
    elif case == "cancel-admission":
        asyncio.run(cancel_admission())
    elif case == "read-after-close":
        read_after_loop_close()
    elif case == "restore-after-close":
        restore_after_loop_close()
    elif case == "abandoned":
        abandoned()
    else:
        raise ValueError(case)
