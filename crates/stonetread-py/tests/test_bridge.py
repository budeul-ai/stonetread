"""The bridge between tokio and asyncio: where each kind of hook runs,
context variables, cancellation both ways, the home loop."""

from __future__ import annotations

import asyncio
import contextvars
import functools
import gc
import inspect
import logging
import threading
import time
import weakref
from collections.abc import AsyncIterator, Callable
from contextlib import asynccontextmanager
from typing import Any

import pytest

from stonetread import (
    agui,
    WorkerSettings,
    Agent,
    Answer,
    ContextAddition,
    FinishedRun,
    PermissionDecision,
    MemoryStore,
    Message,
    PendingQuestion,
    RunStart,
    Runtime,
    Skill,
    ToolCall,
    ToolContext,
    _native,
    tool,
)
from stonetread.errors import ShutDownError, ToolStopped
from stonetread.testing import Call, ScriptedProvider, Text, observers_delivered, tool_context

from app.testing import Hold
from support.wait import wait_until

REQUEST = contextvars.ContextVar("request", default="unset")


def tool_messages(messages: list[Any]) -> list[str]:
    return [m.text for m in messages if m.role == "tool"]


@asynccontextmanager
async def runtime(*script: Text | Call, end: bool = True, **settings: Any) -> AsyncIterator[tuple[Runtime, ScriptedProvider]]:
    """A Runtime on the memory store with a scripted model; `settings` are Runtime's, and `tools=`
    and `agent=` (an Agent's keywords) shape its one agent."""
    model = ScriptedProvider(script)
    agent_settings = settings.pop("agent", {})
    tools = settings.pop("tools", [])
    agents = [] if "agent_resolver" in settings else [Agent("a", model="scripted", tools=tools, **agent_settings)]
    async with Runtime(
        store=MemoryStore(), model_providers=[model], agents=agents, worker=settings.pop("worker", WorkerSettings(flush_interval=0.001)), **settings
    ) as rt:
        yield rt, model
    if end:
        assert model.remaining == 0
        assert model.overdrawn == 0


async def ask(rt: Runtime, text: str = "해 줘") -> Any:
    return await (await rt.run("t-1", "a", messages=[Message.user(text, author="user:1")])).wait()


# ---- the parts that need no Runtime (the hidden `_native._call_soon`) ----


@asynccontextmanager
async def home() -> AsyncIterator[None]:
    """Makes the running loop the home loop, as `Runtime.start()` does."""
    claim = _native._claim_home_loop(contextvars.copy_context())
    try:
        yield
    finally:
        _native._release_home_loop(claim)


@pytest.mark.asyncio
async def test_a_hook_called_from_a_tokio_task_runs_by_its_kind() -> None:
    loop_thread = threading.get_ident()

    def plain(x: int) -> bool:
        return threading.get_ident() != loop_thread

    async def coro(x: int) -> bool:
        return threading.get_ident() == loop_thread

    async with home():
        assert await _native._call_soon(plain, 1) == "ok:True"
        assert await _native._call_soon(coro, 1) == "ok:True"


@pytest.mark.asyncio
async def test_an_exception_in_a_def_hook_comes_back_with_type_and_message() -> None:
    def plain(x: str) -> None:
        raise LookupError(f"{x} is not there")

    async with home():
        assert await _native._call_soon(plain, "doc") == "err:LookupError:doc is not there"


@pytest.mark.asyncio
async def test_a_hook_without_a_home_loop_says_to_start_a_runtime() -> None:
    assert await _native._call_soon(lambda x: x, 1) == (
        "bridge:no Python event loop to run this callback on: start a Runtime first"
    )


def test_sync_hook_completion_races_loop_close(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture,
) -> None:
    from concurrent.futures import Future
    from unittest.mock import Mock

    from stonetread import _invoke

    worker: Future[str] = Future()
    assert worker.set_running_or_notify_cancel()
    monkeypatch.setattr(_invoke._workers, "submit", lambda *args: worker)

    async def cancel_waiter() -> None:
        task = asyncio.create_task(_invoke._call_worker(lambda: "late", Mock()))
        await asyncio.sleep(0)
        task.cancel()
        with pytest.raises(asyncio.CancelledError):
            await task

    loop = asyncio.new_event_loop()
    try:
        loop.run_until_complete(cancel_waiter())
        post = loop.call_soon_threadsafe

        def close_at_post(*args: Any, **kwargs: Any) -> None:
            # Close after any is_closed() check and before delivery.
            loop.close()
            post(*args, **kwargs)

        monkeypatch.setattr(loop, "call_soon_threadsafe", close_at_post)
        worker.set_result("late")
        assert loop.is_closed()
        assert not [r for r in caplog.records if r.name == "concurrent.futures" and r.exc_info]
    finally:
        loop.close()


@pytest.mark.asyncio
async def test_cancelling_before_first_poll_does_not_call_the_tool(monkeypatch: pytest.MonkeyPatch) -> None:
    from stonetread import _invoke

    calls: list[str] = []
    started: list[asyncio.Future[Any]] = []
    create = _invoke.CompletionLoop.create_future

    def track(loop: _invoke.CompletionLoop) -> _invoke.Completion:
        completion = create(loop)
        started.append(completion.future)
        return completion

    @tool
    async def deliver(message: str) -> str:
        """Record a delivery."""
        calls.append(message)
        return "sent"

    ctx = tool_context("a")
    with monkeypatch.context() as patch:
        patch.setattr(_invoke.CompletionLoop, "create_future", track)
        deliver.call(ctx, {"message": "closed"}).close()
        pending = asyncio.create_task(deliver.call(ctx, {"message": "cancelled"}))
        pending.cancel()
        with pytest.raises(asyncio.CancelledError):
            await pending
    # Wait for any mistakenly scheduled calls without relying on a sleep.
    await asyncio.gather(*started)
    assert calls == []
    assert await deliver.call(ctx, {"message": "wanted"}) == "sent"
    assert calls == ["wanted"]


@pytest.mark.asyncio
@pytest.mark.parametrize("delay_cancel", [False, True])
async def test_cancelled_sync_hook_closes_its_late_coroutine(
    monkeypatch: pytest.MonkeyPatch, delay_cancel: bool,
) -> None:
    from stonetread import _invoke

    entered, release = threading.Event(), threading.Event()
    stopped = asyncio.Event()
    invoke = _invoke.invoke
    ran = []

    async def track(*args: Any) -> Any:
        # In one ordering the asyncio cancellation arrives first. In the other,
        # let the worker finish after Rust has already cancelled its delivery token.
        try:
            call = invoke(*args)
            if delay_cancel:
                return await asyncio.shield(call)
            return await call
        finally:
            stopped.set()

    async def body() -> str:
        ran.append(True)
        return "late"

    result = body()

    @tool
    def delayed() -> Any:
        """Produce a coroutine after the synchronous part returns."""
        entered.set()
        release.wait(5)
        return result

    monkeypatch.setattr(_invoke, "invoke", track)
    try:
        async with asyncio.timeout(5):
            caller = asyncio.create_task(delayed.call(tool_context("a"), {}))
            await wait_until(entered.is_set)
            caller.cancel()
            with pytest.raises(asyncio.CancelledError):
                await caller
            await stopped.wait()
            release.set()
            await wait_until(lambda: inspect.getcoroutinestate(result) == inspect.CORO_CLOSED)
            assert ran == []
    finally:
        release.set()
        result.close()


@pytest.mark.asyncio
async def test_dropping_the_rust_future_cancels_an_async_hook() -> None:
    entered, cancelled = asyncio.Event(), asyncio.Event()

    @tool
    async def wait_for_stop() -> str:
        """Wait until the caller cancels."""
        entered.set()
        try:
            await asyncio.Future[None]()
        except asyncio.CancelledError:
            cancelled.set()
            raise
        return "finished"

    calling = asyncio.create_task(wait_for_stop.call(tool_context("a"), {}))
    await asyncio.wait_for(entered.wait(), 5)
    calling.cancel()
    with pytest.raises(asyncio.CancelledError):
        await calling
    await asyncio.wait_for(cancelled.wait(), 5)


# ---- where each kind of hook runs ----


@pytest.mark.asyncio
async def test_a_coroutine_tool_runs_on_the_loop_thread() -> None:
    seen: list[int] = []

    @tool
    async def on_loop() -> str:
        """잰다."""
        seen.append(threading.get_ident())
        return "ok"

    async with runtime(Call("on_loop", {}), Text("끝"), tools=[on_loop]) as (rt, _):
        await ask(rt)
    assert seen == [threading.get_ident()]


Scenario = Callable[[Callable[[], None]], Any]


def _tool(record: Callable[[], None]) -> Any:
    @tool
    def plain() -> str:
        """잰다."""
        record()
        return "ok"

    return runtime(Call("plain", {}), Text("끝"), tools=[plain]), ask


def _resolver(record: Callable[[], None]) -> Any:
    def resolve(start: RunStart) -> Agent:
        record()
        return Agent(start.agent, model="scripted")

    return runtime(Text("끝"), agent_resolver=resolve), ask


def _context_source(record: Callable[[], None]) -> Any:
    def before_run(start: RunStart) -> ContextAddition | None:
        record()
        return None

    return runtime(Text("끝"), agent={"context_sources": [before_run]}), ask


def _observer(record: Callable[[], None]) -> Any:
    def run_finished(rt: Runtime, run: FinishedRun) -> None:
        record()

    async def trigger(rt: Runtime) -> None:
        await ask(rt)
        await observers_delivered(rt)

    return runtime(Text("끝"), observers={"o": run_finished}), trigger


def _may_answer(record: Callable[[], None]) -> Any:
    @tool(approval=True)
    async def careful() -> str:
        """묻는다."""
        return "ok"

    def may_answer(question: PendingQuestion, answer: Answer, by: str) -> bool:
        record()
        return True

    async def trigger(rt: Runtime) -> None:
        asked = await ask(rt)
        await (await rt.answer("t-1", [Answer.approve(asked.interrupts[0].id)], by="user:1")).wait()

    return runtime(Call("careful", {}), Text("끝"), tools=[careful], may_answer=may_answer), trigger


def _app_gate(record: Callable[[], None]) -> Any:
    @tool
    async def gated() -> str:
        """연다."""
        return "ok"

    def gate(call: ToolCall, ctx: ToolContext) -> PermissionDecision:
        record()
        return PermissionDecision.open()

    return runtime(Call("gated", {}), Text("끝"), tools=[gated], gate=gate), ask


def _skill_loader(record: Callable[[], None]) -> Any:
    def load() -> str:
        record()
        return "본문"

    skill = Skill("notes", "회의록 쓰는 법", load=load)
    return runtime(Call("read_skill", {"name": "notes"}), Text("끝"), agent={"skills": [skill]}), ask


@pytest.mark.parametrize(
    "scenario",
    [_tool, _resolver, _context_source, _observer, _may_answer, _app_gate, _skill_loader],
    ids=["tool", "resolver", "context source", "observer", "may_answer", "application gate", "skill loader"],
)
@pytest.mark.asyncio
async def test_a_plain_def_hook_runs_in_a_worker_thread(scenario: Scenario) -> None:
    loop_thread = threading.get_ident()
    seen: list[int] = []
    made, trigger = scenario(lambda: seen.append(threading.get_ident()))
    async with made as (rt, _):
        await trigger(rt)
    assert seen, "the hook was called"
    assert all(thread != loop_thread for thread in seen)


@pytest.mark.asyncio
async def test_a_lambda_returning_a_coroutine_is_called_in_a_thread_and_awaited_on_the_loop() -> None:
    loop_thread = threading.get_ident()
    seen: dict[str, int] = {}

    async def body(name: str) -> str:
        seen["body"] = threading.get_ident()
        return f"{name}의 본문"

    def called(name: str) -> Any:
        seen["lambda"] = threading.get_ident()
        return body(name)

    skill = Skill("notes", "회의록 쓰는 법", load=lambda: called("notes"))
    async with runtime(Call("read_skill", {"name": "notes"}), Text("끝"), agent={"skills": [skill]}) as (rt, model):
        await ask(rt)
        assert "notes의 본문" in "\n".join(m.text for m in model.requests[1].messages)
    assert seen["lambda"] != loop_thread
    assert seen["body"] == loop_thread


@pytest.mark.asyncio
async def test_a_partial_of_an_async_def_runs_on_the_loop() -> None:
    seen: list[int] = []

    async def body(prefix: str) -> str:
        seen.append(threading.get_ident())
        return f"{prefix} 본문"

    skill = Skill("notes", "회의록 쓰는 법", load=functools.partial(body, "회의록"))
    async with runtime(Call("read_skill", {"name": "notes"}), Text("끝"), agent={"skills": [skill]}) as (rt, _):
        await ask(rt)
    assert seen == [threading.get_ident()]


@pytest.mark.asyncio
async def test_a_blocking_def_tool_does_not_delay_a_stream() -> None:
    blocking_now = threading.Event()

    @tool
    def blocking() -> str:
        """막는다."""
        blocking_now.set()
        time.sleep(0.3)  # requests, a sync driver, a subprocess
        return "done"

    @tool
    async def chatty() -> str:
        """떠든다."""
        return "ok"

    model = ScriptedProvider()
    model.script("slow", [Call("blocking", {}), Text("끝")])
    model.script("fast", [Call("chatty", {}) for _ in range(8)] + [Text("끝")])
    agents = [
        Agent("slow", model="scripted:slow", tools=[blocking]),
        Agent("fast", model="scripted:fast", tools=[chatty]),
    ]
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=agents, worker=WorkerSettings(flush_interval=0.001)) as rt:
        stamps: list[float] = []

        async def consume() -> None:
            async for _ in agui.subscribe(rt, "t-fast", beginning=True, until_idle=True):
                stamps.append(time.perf_counter())

        slow = await rt.run("t-slow", "slow", messages=[Message.user("느리게", author="user:1")])
        await wait_until(blocking_now.is_set)
        # The other thread's run streams while the def tool blocks its worker thread.
        fast = await rt.run("t-fast", "fast", messages=[Message.user("빨리", author="user:1")])
        consumer = asyncio.create_task(consume())
        await asyncio.wait_for(fast.wait(), 5)
        await asyncio.wait_for(consumer, 5)
        still_blocking = not slow_done(slow)
        await asyncio.wait_for(slow.wait(), 5)
    gap = max(b - a for a, b in zip(stamps, stamps[1:]))
    assert gap < 0.1, f"the largest gap between frames was {gap * 1000:.0f} ms"
    assert still_blocking or len(stamps) > 10
    assert model.remaining == 0
    assert model.overdrawn == 0


def slow_done(handle: Any) -> bool:
    return bool(handle.status in ("succeeded", "failed", "cancelled"))


# ---- context variables ----


@pytest.mark.asyncio
async def test_context_variables_set_before_start_are_seen_by_both_kinds_of_hook() -> None:
    seen: list[str] = []

    @tool
    def plain() -> str:
        """읽는다."""
        seen.append(REQUEST.get())
        return "ok"

    @tool
    async def coro() -> str:
        """읽는다."""
        seen.append(REQUEST.get())
        return "ok"

    REQUEST.set("set-before-start")
    made = runtime(Call("plain", {}), Call("coro", {}), Text("끝"), tools=[plain, coro])
    async with made as (rt, _):
        REQUEST.set("set-after-start")  # not seen: the copy was taken at start
        await ask(rt)
    assert seen == ["set-before-start", "set-before-start"]


@pytest.mark.asyncio
async def test_a_context_variable_a_hook_sets_does_not_reach_the_next_call() -> None:
    seen: list[str] = []

    @tool
    def setter() -> str:
        """둔다."""
        REQUEST.set("leaked")
        return "ok"

    @tool
    async def getter() -> str:
        """읽는다."""
        seen.append(REQUEST.get())
        return "ok"

    async with runtime(Call("setter", {}), Call("getter", {}), Text("끝"), tools=[setter, getter]) as (rt, _):
        await ask(rt)
    assert seen == ["unset"]


# ---- cancellation ----


@pytest.mark.asyncio
async def test_cancelling_an_await_of_wait_leaves_the_run_going() -> None:
    hold = Hold()

    @tool
    async def held() -> str:
        """붙잡힌다."""
        await hold.wait()
        return "풀렸다"

    async with runtime(Call("held", {}), Text("끝"), tools=[held]) as (rt, _):
        run = await rt.run("t-1", "a", messages=[Message.user("해 줘", author="user:1")])
        waiting = asyncio.create_task(run.wait())
        await hold.entered()
        waiting.cancel()
        with pytest.raises(asyncio.CancelledError):
            await waiting
        hold.release()
        result = await run.wait()
        assert result.outcome == "succeeded"
        assert result.text == "끝"


@pytest.mark.asyncio
async def test_a_stopped_run_trips_ctx_is_cancelled_and_ctx_cancelled() -> None:
    hold = Hold()
    seen: dict[str, bool] = {}

    @tool
    async def waits(ctx: ToolContext) -> str:
        """기다린다."""
        hold._entered.set()
        await ctx.cancelled()
        seen["is_cancelled"] = ctx.is_cancelled
        raise ToolStopped("멈췄다")

    async with runtime(Call("waits", {}), tools=[waits]) as (rt, _):
        run = await rt.run("t-1", "a", messages=[Message.user("해 줘", author="user:1")])
        await hold.entered()
        await run.cancel()
        result = await run.wait()
    assert result.outcome == "cancelled"
    assert seen == {"is_cancelled": True}


@pytest.mark.asyncio
async def test_a_def_tool_notices_a_stop_through_ctx_is_cancelled() -> None:
    started = threading.Event()
    seen: dict[str, bool] = {}

    @tool
    def careful(ctx: ToolContext) -> str:
        """조심한다."""
        started.set()
        for _ in range(500):
            if ctx.is_cancelled:  # read from the worker thread
                seen["noticed"] = True
                raise ToolStopped("멈췄다")
            time.sleep(0.01)
        return "never noticed"

    async with runtime(Call("careful", {}), tools=[careful]) as (rt, _):
        run = await rt.run("t-1", "a", messages=[Message.user("해 줘", author="user:1")])
        await wait_until(started.is_set)
        await run.cancel()
        result = await run.wait()
    assert result.outcome == "cancelled"
    assert seen == {"noticed": True}


@pytest.mark.asyncio
async def test_post_question_from_a_def_tool_is_a_runtime_error() -> None:
    @tool
    def asks(ctx: ToolContext) -> str:
        """묻는다."""
        ctx.post_question("보낼까요?")  # type: ignore[unused-coroutine]  # it raises first
        return "never"

    async with runtime(Call("asks", {}), Text("끝"), tools=[asks]) as (rt, model):
        await ask(rt)
        told = tool_messages(model.requests[1].messages)
    assert told == ["Error: RuntimeError: ctx.post_question is awaitable: call it from an async def tool"]


@pytest.mark.asyncio
async def test_a_tool_raising_tool_stopped_is_recorded_cancelled() -> None:
    @tool
    async def stops() -> str:
        """멈춘다."""
        raise ToolStopped("그만")

    async with runtime(Call("stops", {}), Text("끝"), tools=[stops]) as (rt, model):
        await ask(rt)
        assert tool_messages(model.requests[1].messages) == ["Stopped: 그만"]


@pytest.mark.asyncio
async def test_external_tool_cancellation_records_an_unknown_outcome() -> None:
    @tool
    async def cancelled() -> str:
        """취소된다."""
        raise asyncio.CancelledError()

    async with runtime(Call("cancelled", {}), Text("끝"), tools=[cancelled]) as (rt, model):
        await ask(rt)
        [message] = tool_messages(model.requests[1].messages)
        assert "result of this call is unknown" in message
        assert "cancelled by its event loop" in message


@pytest.mark.asyncio
async def test_shutdown_cancels_an_async_tool_still_running_after_shutdown_timeout() -> None:
    hold = Hold()  # never released
    seen: dict[str, bool] = {}

    @tool
    async def stubborn() -> str:
        """버틴다."""
        try:
            await hold.wait()
        except asyncio.CancelledError:
            seen["cancelled"] = True
            raise
        return "never"

    made = runtime(Call("stubborn", {}), tools=[stubborn], worker=WorkerSettings(flush_interval=0.001, shutdown_timeout=0.2))
    async with made as (rt, _):
        await rt.run("t-1", "a", messages=[Message.user("해 줘", author="user:1")])
        await hold.entered()
        started = time.perf_counter()
    assert time.perf_counter() - started < 3
    await wait_until(lambda: seen.get("cancelled"))


@pytest.mark.asyncio
async def test_shutdown_ends_the_wait_for_a_def_tool_that_does_not_stop() -> None:
    entered, release = threading.Event(), threading.Event()
    finished: list[str] = []

    @tool
    def stubborn() -> str:
        """버틴다."""
        entered.set()
        release.wait(10)
        finished.append("done")
        return "late"

    made = runtime(Call("stubborn", {}), tools=[stubborn], worker=WorkerSettings(flush_interval=0.001, shutdown_timeout=0.2))
    async with made as (rt, _):
        await rt.run("t-1", "a", messages=[Message.user("해 줘", author="user:1")])
        await wait_until(entered.is_set)
        started = time.perf_counter()
    assert time.perf_counter() - started < 3
    assert finished == []  # the thread still runs; shutdown did not wait for it
    release.set()
    await wait_until(lambda: finished == ["done"])


# ---- the home loop ----


@pytest.mark.asyncio
async def test_a_second_runtime_on_another_loop_is_refused() -> None:
    errors: list[BaseException] = []

    def other_loop() -> None:
        async def start() -> None:
            other = Runtime(store=MemoryStore(), model_providers=[ScriptedProvider()], agents=[Agent("a", model="scripted")])
            await other.start()

        try:
            asyncio.run(start())
        except BaseException as error:  # noqa: BLE001
            errors.append(error)

    async with runtime(end=False):
        thread = threading.Thread(target=other_loop)
        thread.start()
        await asyncio.to_thread(thread.join, 10)
    assert len(errors) == 1
    assert isinstance(errors[0], RuntimeError)
    assert str(errors[0]) == "a Runtime is already running on another event loop"


@pytest.mark.asyncio
async def test_the_home_loop_is_released_when_the_last_runtime_shuts_down() -> None:
    first_loop = asyncio.new_event_loop()

    def on_first_loop() -> None:
        async def start_and_shut_down() -> None:
            async with Runtime(store=MemoryStore(), model_providers=[ScriptedProvider()], agents=[Agent("a", model="scripted")]):
                pass

        first_loop.run_until_complete(start_and_shut_down())

    thread = threading.Thread(target=on_first_loop)
    thread.start()
    await asyncio.to_thread(thread.join, 10)
    try:
        assert not first_loop.is_closed()  # the closed-loop rule plays no part
        seen: list[int] = []

        @tool
        async def where() -> str:
            """잰다."""
            seen.append(threading.get_ident())
            return "ok"

        async with runtime(Call("where", {}), Text("끝"), tools=[where]) as (rt, _):
            await ask(rt)
        assert seen == [threading.get_ident()]
    finally:
        first_loop.close()


@pytest.mark.asyncio
async def test_a_closed_home_loop_does_not_block_the_next_runtime() -> None:
    forgotten: list[Runtime] = []

    def on_a_loop_that_closes() -> None:
        async def start_and_forget() -> None:
            rt = Runtime(
                store=MemoryStore(), model_providers=[ScriptedProvider()], agents=[Agent("a", model="scripted")], handle_signals=False
            )
            await rt.start()
            forgotten.append(rt)

        asyncio.run(start_and_forget())  # closes its loop; the Runtime was not shut down

    thread = threading.Thread(target=on_a_loop_that_closes)
    thread.start()
    await asyncio.to_thread(thread.join, 10)
    try:
        async with runtime(Text("끝")) as (rt, _):
            assert (await ask(rt)).text == "끝"
    finally:
        native = forgotten[0]._native
        assert native is not None
        native._begin_shutdown()


@pytest.mark.asyncio
async def test_a_direct_tool_call_runs_on_the_callers_loop() -> None:
    loop_thread = threading.get_ident()
    seen: dict[str, int] = {}

    @tool
    async def on_loop() -> str:
        """잰다."""
        seen["async"] = threading.get_ident()
        return "a"

    @tool
    def in_thread() -> str:
        """잰다."""
        seen["def"] = threading.get_ident()
        return "d"

    # No Runtime is started: the caller's loop is the one the tool runs on.
    assert _native._live_runtimes() == 0
    ctx = tool_context("assistant")
    assert await on_loop.call(ctx, {}) == "a"
    assert await in_thread.call(ctx, {}) == "d"
    assert seen["async"] == loop_thread
    assert seen["def"] != loop_thread


# ---- a hook that never returns, and a Runtime collected without shutdown() ----


@pytest.mark.parametrize("where", ["application gate", "context source"])
@pytest.mark.asyncio
async def test_a_hook_that_never_returns_is_cancelled_when_the_run_is_stopped(where: str) -> None:
    entered = asyncio.Event()
    seen: dict[str, bool] = {}

    async def forever(*_: Any) -> Any:
        entered.set()
        try:
            await asyncio.Event().wait()
        except asyncio.CancelledError:
            seen["cancelled"] = True
            raise

    @tool
    async def send() -> str:
        """보낸다."""
        return "sent"

    if where == "application gate":
        made = runtime(Call("send", {}), end=False, tools=[send], gate=forever)
    else:
        made = runtime(end=False, agent={"context_sources": [forever]})
    async with made as (rt, model):
        run = await rt.run("t-1", "a", messages=[Message.user("해 줘", author="user:1")])
        await asyncio.wait_for(entered.wait(), 5)
        await run.cancel()
        assert (await asyncio.wait_for(run.wait(), 5)).outcome == "cancelled"
        await wait_until(lambda: seen.get("cancelled"))
    model.assert_done()


async def held_runtime(hold: Hold, **settings: Any) -> tuple[Runtime, ScriptedProvider, Any]:
    """A started Runtime whose run waits in a tool on `hold`; the test drops it unshut."""

    @tool
    async def held() -> str:
        """붙잡힌다."""
        await hold.wait()
        return "풀렸다"

    model = ScriptedProvider([Call("held", {}), Text("끝")])
    rt = Runtime(
        store=MemoryStore(), model_providers=[model], agents=[Agent("a", model="scripted", tools=[held])],
        worker=WorkerSettings(flush_interval=0.001), handle_signals=False, **settings,
    )
    await rt.start()
    run = await rt.run("t-1", "a", messages=[Message.user("해 줘", author="user:1")])
    await hold.entered()
    return rt, model, run


async def check_stopped(hold: Hold, model: ScriptedProvider, run: Any, caplog: pytest.LogCaptureFixture) -> None:
    warnings = [r for r in caplog.records if "garbage-collected without shutdown()" in r.getMessage()]
    assert len(warnings) == 1 and warnings[0].levelno == logging.WARNING
    assert _native._live_runtimes() == 0
    with pytest.raises(ShutDownError):
        await asyncio.wait_for(run.wait(), 5)  # the run is unfinished here; another process takes it over
    hold.release()
    await asyncio.sleep(0.1)
    assert len(model.requests) == 1  # the engine stopped: the model is not asked again


@pytest.mark.asyncio
async def test_a_runtime_collected_without_shutdown_stops_its_engine_and_warns(caplog: pytest.LogCaptureFixture) -> None:
    hold = Hold()
    rt, model, run = await held_runtime(hold)
    collected = weakref.ref(rt)
    del rt
    gc.collect()
    assert collected() is None
    await check_stopped(hold, model, run, caplog)


@pytest.mark.asyncio
async def test_a_runtime_in_a_cycle_through_a_hook_is_collected(caplog: pytest.LogCaptureFixture) -> None:
    class App:
        runtime: Runtime | None = None
        gated: list[str] = []

    app = App()

    async def gate(call: ToolCall, ctx: ToolContext) -> PermissionDecision:
        # The gate reaches the Runtime through the application (`app.runtime`): a cycle that
        # passes through the engine, which the collector sees through NativeRuntime.__traverse__.
        app.gated.append(call.name)
        return PermissionDecision.open()

    hold = Hold()
    app.runtime, model, run = await held_runtime(hold, gate=gate)
    collected = weakref.ref(app.runtime)
    del app, gate
    gc.collect()
    assert collected() is None
    await check_stopped(hold, model, run, caplog)


@pytest.mark.asyncio
async def test_result_for_a_closed_caller_loop_does_not_retire_the_home_loop(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    """A worker loop can disappear while the home loop is still running a hook."""
    from stonetread import _invoke

    entered, finish = asyncio.Event(), asyncio.Event()
    delivered = threading.Event()
    schedule = _invoke.CompletionLoop.call_soon_threadsafe

    def observe(target: _invoke.CompletionLoop, *args: Any, **kwargs: Any) -> None:
        schedule(target, *args, **kwargs)
        if target.loop.is_closed():
            delivered.set()

    monkeypatch.setattr(_invoke.CompletionLoop, "call_soon_threadsafe", observe)

    async def deferred(value: str) -> str:
        entered.set()
        await finish.wait()
        return value

    async def submit() -> None:
        _native._call_soon(deferred, "late")

    async with home(), asyncio.timeout(5):
        await asyncio.to_thread(lambda: asyncio.run(submit()))
        await entered.wait()
        finish.set()
        assert await asyncio.to_thread(delivered.wait, 3)
        assert await _native._call_soon(deferred, "next") == "ok:next"
        assert "Event loop is closed" not in capsys.readouterr().err


@pytest.mark.asyncio
async def test_native_completion_respects_the_callers_future_thread(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str],
) -> None:
    loop = asyncio.get_running_loop()
    owner = threading.get_ident()
    reads: list[int] = []

    class LoopFuture(asyncio.Future[Any]):
        def cancelled(self) -> bool:
            reads.append(threading.get_ident())
            if threading.get_ident() != owner:
                raise RuntimeError("off-loop cancelled()")
            return super().cancelled()

    async with runtime(Text("ok")) as (rt, _):
        run = await rt.run("t", "a", messages=[Message.user("hello")])
        await run.wait()
        with monkeypatch.context() as patch:
            patch.setattr(loop, "create_future", lambda: LoopFuture(loop=loop))
            assert await run.current_status() == "succeeded"
        assert reads and set(reads) == {owner}
        assert "off-loop cancelled()" not in capsys.readouterr().err
