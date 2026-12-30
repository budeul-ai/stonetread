"""Python runtime, run handles, and event subscriptions.

Run operations are coroutines, so `asyncio.create_task(runtime.run(..))` works.
`subscribe`, `subscribe_run_text`, `subscribe_task`, `sse` and `watch` schedule registration
and return async iterators.
"""

from __future__ import annotations

import asyncio
import atexit
import contextvars
import logging
import functools
import signal
import sys
import threading
import types
import warnings
import weakref
from collections.abc import AsyncGenerator, Awaitable, Callable, Iterable, Mapping, Sequence
from datetime import datetime, timedelta
from enum import StrEnum
from types import FrameType, MappingProxyType
from typing import TYPE_CHECKING, Any, Protocol, Self

from . import _native
from ._native import (
    MAX_OUTPUT_PAGE_SCAN, Answer, DispatchHandle, NativeRuntime, OutputSpeed, RunHandle, TaskHandle,
)
from ._records import AguiRunOptions, Author, DispatchPlan, RunSnapshot, ThreadSnapshot

if TYPE_CHECKING:
    from ._definitions import AgentSource, AgentLayer
    from ._native import AgentSpec, StoredAgent, CheckedAgent, AgentCatalog
    from ._native import Agent, ContextPolicy, MemoryStore, MysqlStore, ToolContext, ToolConnection, ToolTarget
    from ._records import (
        AcceptedMessage,
        ClientToolResult,
        ExternalMessage,
        OutputCursor,
        OutputPage,
        FinishedRun,
        FinishedTask,
        RunStart,
        Frame,
        Grant,
        Message,
        PendingQuestion,
        Received,
        RunRef,
        RunSummary,
        RunTextCursor,
        RunTextEvent,
        StoredMessage,
        SubagentRun,
        TaskSnapshot,
        TaskUsage,
        ThreadActivity,
        ThreadUpdated,
        ThreadUsage,
        WorkerStatus,
        ToolCall,
    )
    from ._native import Collaboration, Gemini, PermissionDecision, OpenAiCompatible, ScriptedProvider

__all__ = ["SSE_HEADERS", "Runtime", "Stream"]

log = logging.getLogger("stonetread")

SSE_HEADERS: Mapping[str, str] = MappingProxyType(
    {"cache-control": "no-cache, no-store, no-transform", "x-accel-buffering": "no"}
)
"""The headers the Rust SSE response sends besides the media type, for
`StreamingResponse(await runtime.sse(..).open(), media_type="text/event-stream", headers=SSE_HEADERS)`: they keep
proxies from buffering the stream."""

Seconds = int | float | timedelta

_SIGNALS = (signal.SIGTERM, signal.SIGINT)


class _Lifecycle(StrEnum):
    NEW = "new"
    STARTING = "starting"
    STARTED = "started"
    CLOSING = "closing"
    CLOSED = "shut down"


class _Signals:
    """One SIGTERM/SIGINT handler per process, for every live Runtime that handles signals: it
    begins each one's shutdown, then calls the handler that was there before. The
    first Runtime installs it; the last one's `shutdown()` puts back what was there."""

    def __init__(self) -> None:
        self.runtimes: weakref.WeakSet[Runtime] = weakref.WeakSet()
        self.previous: dict[int, Any] = {}
        self.installed = False
        self.signalled = False
        self.draining: asyncio.Task[None] | None = None
        self.handler = self._handler()

    def _handler(self) -> Callable[[int, FrameType | None], None]:
        def handler(signum: int, frame: FrameType | None) -> None:
            if self.signalled:
                signal.signal(signum, signal.SIG_DFL)
                signal.raise_signal(signum)
                return
            self.signalled = True
            runtimes = list(self.runtimes)
            previous = self.previous.get(signum, signal.SIG_DFL)
            log.info("received %s; shutting down %d Runtime(s)", signal.Signals(signum).name, len(runtimes))
            for runtime in runtimes:
                if runtime._native is not None:
                    runtime._native._begin_shutdown()
            # asyncio.run installs its own SIGINT handler which cancels the main task.
            # Give it the same ordering as Python's default KeyboardInterrupt handler.
            runner_interrupt = isinstance(previous, functools.partial) and isinstance(
                getattr(previous.func, "__self__", None), asyncio.Runner
            )
            redeliver = previous in (signal.SIG_DFL, signal.default_int_handler) or runner_interrupt

            async def drain() -> None:
                try:
                    await asyncio.gather(*(runtime.shutdown() for runtime in runtimes))
                finally:
                    self.draining = None
                    if redeliver:
                        signal.raise_signal(signum)

            def start_drain() -> None:
                self.draining = asyncio.create_task(drain())

            owner = next((rt._owner for rt in runtimes if rt._owner and rt._owner.is_running()), None)
            if owner is not None:
                owner.call_soon_threadsafe(start_drain)
            else:
                for runtime in runtimes:
                    runtime._close()
                self.restore_if_empty()
                if redeliver:
                    signal.raise_signal(signum)
            if callable(previous) and not redeliver:
                previous(signum, frame)

        return handler

    def add(self, runtime: Runtime) -> None:
        self.runtimes.add(runtime)
        if not self.installed:
            for sig in _SIGNALS:
                previous = signal.getsignal(sig)
                if previous == signal.SIG_IGN:
                    continue
                self.previous[sig] = previous
                signal.signal(sig, self.handler)
            self.installed = True

    def remove(self, runtime: Runtime) -> None:
        self.runtimes.discard(runtime)
        if threading.current_thread() is threading.main_thread():
            self.restore_if_empty()
        elif not self.runtimes:
            # Only the main interpreter thread can restore a signal handler. It may no
            # longer be running an asyncio loop (e.g. run_until_complete followed by close).
            _request_signal_restore()

    def restore_if_empty(self) -> None:
        if self.runtimes or not self.installed:
            return
        for sig, previous in self.previous.items():
            # Another handler there now (a server's): leave it.
            if signal.getsignal(sig) is self.handler:
                # Runner installs its temporary interrupt handler only over the Python
                # default. If its main task ended under our handler, Runner already left.
                if isinstance(previous, functools.partial) and isinstance(
                    getattr(previous.func, "__self__", None), asyncio.Runner
                ):
                    main_task = previous.keywords.get("main_task")
                    if isinstance(main_task, asyncio.Task) and main_task.done():
                        previous = signal.default_int_handler
                signal.signal(sig, previous if previous is not None else signal.SIG_DFL)
        self.previous.clear()
        self.installed = False
        self.signalled = False

    def replaced(self) -> bool:
        return self.installed and signal.getsignal(signal.SIGTERM) is not self.handler


_HANDLERS = _Signals()
_RESTORE_LOCK = threading.Lock()
_EXITING = False


@functools.cache
def _pending_restore() -> Callable[[], int]:
    import ctypes

    # CPython Stable ABI. The closure keeps the C callback alive while a pending
    # call is queued. No callback data or borrowed interpreter pointers cross threads.
    callback_type = ctypes.CFUNCTYPE(ctypes.c_int, ctypes.c_void_p)

    def restore(_: int | None) -> int:
        _HANDLERS.restore_if_empty()
        return 0

    callback = callback_type(restore)
    enqueue = ctypes.PYFUNCTYPE(ctypes.c_int, callback_type, ctypes.c_void_p)(
        ("Py_AddPendingCall", ctypes.pythonapi)
    )
    return lambda: int(enqueue(callback, None))


def _request_signal_restore() -> None:
    with _RESTORE_LOCK:
        if _EXITING or sys.is_finalizing():
            return
        queued = _pending_restore()() == 0
    if not queued:
        # CPython's pending-call queue was full. Retrying cannot hold up shutdown.
        retry = threading.Timer(0.05, _request_signal_restore)
        retry.daemon = True
        retry.start()

# The Runtimes started and not shut down, for the exit.
_LIVE: weakref.WeakSet[Runtime] = weakref.WeakSet()


def _before_exit() -> None:
    """Runs before the interpreter is torn down: every Runtime still started stops
    its engine at once (the engine logs one warning naming the runs it lets go), then the
    bindings' tokio runtime stops within a short bound, so that none of its threads enters Python
    while the interpreter finalizes."""
    try:
        _native._check_process()
    except RuntimeError:
        return
    global _EXITING
    with _RESTORE_LOCK:
        _EXITING = True
    for runtime in list(_LIVE):
        runtime._close()
    _native._finalize()
    if _pending_restore.cache_info().currsize:
        # Admission is closed. Drain queued callbacks while their cached C function
        # pointer and module globals are still alive.
        import ctypes
        ctypes.pythonapi.Py_MakePendingCalls()


atexit.register(_before_exit)


def _task_ids(tasks: Sequence[TaskHandle | str]) -> list[str]:
    if isinstance(tasks, (str, bytes)):
        raise TypeError("pass a sequence of task handles or IDs")
    return [t.id if isinstance(t, TaskHandle) else t for t in tasks]


def _check_answers(answers: Sequence[Answer]) -> None:
    if isinstance(answers, Answer):
        raise TypeError("answers is a list: write [Answer.approve(..)]")
    _list(answers, "answers", "Answer.approve")


def _list(value: object, what: str, item: str) -> None:
    """A single item where a list goes is the commonest slip; say so plainly."""
    if isinstance(value, (str, bytes)) or not isinstance(value, Iterable):
        raise TypeError(f"{what} is a list of {item}, not {type(value).__name__}: write [{item}(..)]")


def _observe_failure[T](future: asyncio.Future[T]) -> None:
    # The waiter can leave before the native operation completes. Awaiters still see the error.
    if not future.cancelled():
        future.exception()


async def _stream_result[T](future: asyncio.Future[T]) -> T:
    # The stream owns this operation, even when the current waiter is cancelled.
    # shield() can report its later exception to the loop as well as the next reader.
    if not future.done():
        await asyncio.wait((future,))
    return future.result()


class Stream[_Item]:
    """An async iterator with shared registration and explicit cleanup.

    Await `open()` before sending response headers or starting work whose events you need to see.
    Cancelling one read leaves its item available to the next read. Use `aclose()` to release
    the subscription when you stop reading early.
    """

    def __init__(
        self,
        read: Callable[[], Awaitable[_Item]],
        close: Callable[[], Awaitable[None]],
        opening: asyncio.Future[None] | None = None,
    ) -> None:
        self._owner = asyncio.get_running_loop()
        self._read: Callable[[], Awaitable[_Item]] | None = read
        self._close_native: Callable[[], Awaitable[None]] | None = close
        self._opening = opening
        self._pending: asyncio.Future[_Item] | None = None
        self._closing: asyncio.Future[None] | None = None
        self._reading = False
        self._started = False
        self._closed = False
        if opening is not None:
            opening.add_done_callback(_observe_failure)

    def _check_owner(self) -> None:
        if asyncio.get_running_loop() is not self._owner:
            raise RuntimeError("use the stream on its original event loop")

    async def _wait_until_open(self) -> None:
        if self._opening is not None:
            await _stream_result(self._opening)
            self._opening = None

    async def open(self) -> Self:
        """Wait for the subscription to be registered and return this stream."""
        self._check_owner()
        if self._closed:
            raise RuntimeError("the stream is closed")
        try:
            await self._wait_until_open()
        except StopAsyncIteration:
            raise RuntimeError("the stream is closed") from None
        if self._closed:
            raise RuntimeError("the stream is closed")
        return self

    def __aiter__(self) -> Self:
        return self

    async def __anext__(self) -> _Item:
        self._check_owner()
        read = self._read
        if read is None:
            raise StopAsyncIteration
        if self._reading:
            raise RuntimeError("the stream already has a reader")
        self._reading = self._started = True
        try:
            await self._wait_until_open()
            if self._closed:
                raise StopAsyncIteration
            if self._pending is None:
                self._pending = asyncio.ensure_future(read())
                self._pending.add_done_callback(_observe_failure)
            item = await _stream_result(self._pending)
        except asyncio.CancelledError:
            raise
        except BaseException:
            self._pending = self._read = None
            if self._closed:
                raise StopAsyncIteration from None
            raise
        finally:
            self._reading = False
        self._pending = None
        if self._closed:
            raise StopAsyncIteration
        return item

    async def aclose(self) -> None:
        """Release the subscription and end any pending read."""
        self._check_owner()
        if not self._closed:
            self._closed = True
            self._opening = None
            self._read = None
            self._pending = None
            close, self._close_native = self._close_native, None
            if close is not None:
                self._closing = asyncio.ensure_future(close())
                self._closing.add_done_callback(_observe_failure)
        if self._closing is not None:
            await _stream_result(self._closing)


class ResponseStream(Stream["Frame"]):
    """The open frame subscription returned by Runtime.respond."""

    def __init__(self, native: _native.ResponseSubscription) -> None:
        super().__init__(native.next_frame, native.close)
        self._sse: Callable[[], Awaitable[bytes]] | None = native.next_sse

    def as_sse(self) -> Stream[bytes]:
        """Transfer this subscription to an SSE reader before the first frame is read."""
        self._check_owner()
        if self._started or self._closed or self._close_native is None or self._sse is None:
            raise RuntimeError("choose SSE before reading or closing the response")
        reader = Stream(self._sse, self._close_native)
        self._read = self._sse = self._close_native = None
        self._closed = True
        return reader

    async def __anext__(self) -> Frame:
        self._check_owner()
        self._sse = None
        return await super().__anext__()

    async def aclose(self) -> None:
        self._check_owner()
        self._sse = None
        await super().aclose()


class _Resolver(Protocol):
    def resolve(self, start: RunStart, /) -> Agent | Awaitable[Agent]: ...


class _Observer(Protocol):
    def run_finished(self, runtime: Runtime, run: FinishedRun, /) -> None | Awaitable[None]: ...


class _TaskObserver(Protocol):
    def task_finished(self, runtime: Runtime, event: FinishedTask, /) -> None | Awaitable[None]: ...


class Runtime:
    """The store, the model providers, the agents, and the work in the background (writing
    events, renewing leases, taking over abandoned runs).

    Start it with `await runtime.start()` or `async with Runtime(..) as runtime:`; end it with
    `await runtime.shutdown()`. Every setting is keyword-only; one left out takes the framework's
    default. Durations are seconds (`int` or `float`) or a `datetime.timedelta`.

    Set `delegated_approvals=True` to let tasks and subagents ask for permission.
    `may_view_question(question, by)` controls access to an approval card.
    `may_answer(question, answer, by)` decides if the submitted answer is allowed.

    `task_lead_policy(thread, agent, by)` can admit independent tasks for keys
    supplied by an agent source or resolver. Return Collaboration to allow the
    request, or None to deny it. Fixed agents and task_leads take precedence.

    Set `observe_stops = True` on an observer in `observers` to also receive
    explicit cancellation before execution or during a blocking question.
    Deduplicate by scope, run ID and outcome. The default is False.

    Async hooks run on the event loop that started this Runtime. Regular functions use a
    shared pool of up to 32 daemon threads. Each callback receives a fresh copy of the
    context variables captured by this Runtime at startup. A tool's synchronous gate runs
    immediately on the calling thread. An observer that awaits Runtime methods uses `async def`.
    When a tool closure retains its Runtime, use `async with` or explicit shutdown to break
    the reference cycle through the native Agent and its tools.

    `handle_signals=True` (the default): on the main thread, `start()` installs handlers for
    SIGTERM and SIGINT that begin the shutdown (open streams end, runs are handed over) and then
    call the handler that was there before. Start the Runtime in the application's lifespan, after
    the server installed its own handlers.
    """

    def __init__(
        self,
        *,
        store: MemoryStore | MysqlStore | None = None,
        model_providers: Sequence[Gemini | OpenAiCompatible | ScriptedProvider] = (),
        agents: Sequence[Agent] = (),
        task_leads: Mapping[str, Collaboration] | None = None,
        task_lead_policy: Callable[
            [str, str, Author], Collaboration | None | Awaitable[Collaboration | None]
        ] | None = None,
        catalog: AgentCatalog | None = None,
        agent_source: AgentSource | None = None,
        agent_layer: Callable[[RunStart, StoredAgent], AgentLayer | Awaitable[AgentLayer]] | None = None,
        agent_policy: Callable[[RunStart, dict[str, Any]], bool | Awaitable[bool]] | None = None,
        agent_resolver: Callable[[RunStart], Agent | Awaitable[Agent]] | _Resolver | None = None,
        observers: Mapping[str, Callable[[Runtime, FinishedRun], None | Awaitable[None]] | _Observer] | None = None,
        task_observers: Mapping[
            str, Callable[[Runtime, FinishedTask], None | Awaitable[None]] | _TaskObserver
        ] | None = None,
        data: Mapping[str, Any] | None = None,
        gate: Callable[[ToolCall, ToolContext], PermissionDecision | Awaitable[PermissionDecision]] | None = None,
        may_answer: Callable[[PendingQuestion, Answer, Author], bool | Awaitable[bool]] | None = None,
        may_view_question: Callable[[PendingQuestion, Author], bool | Awaitable[bool]] | None = None,
        delegated_approvals: bool = False,
        require_declared_permissions: bool = False,
        context_policy: ContextPolicy | None = None,
        output_speed: OutputSpeed | None = None,
        lease_duration: Seconds | None = None,
        flush_interval: Seconds | None = None,
        client_tool_timeout: Seconds | None = None,
        subagent_timeout: Seconds | None = None,
        max_subagents_per_step: int | None = None,
        question_timeout: Seconds | None = None,
        store_write_timeout: Seconds | None = None,
        store_retry_for: Seconds | None = None,
        hook_timeout: Seconds | None = None,
        tool_timeout: Seconds | None = None,
        max_parallel_tools: int | None = None,
        operation_max_model_calls: int | None = None,
        operation_max_tokens: int | None = None,
        operation_timeout: Seconds | None = None,
        retired_observers: Sequence[str] = (),
        shutdown_timeout: Seconds | None = None,
        observer_retry_for: Seconds | None = None,
        worker_name: str | None = None,
        max_concurrent_runs: int | None = None,
        max_attempts: int | None = None,
        handle_signals: bool = True,
    ) -> None:
        _native._check_process()
        _list(model_providers, "model_providers", "a provider")
        _list(agents, "agents", "Agent")
        _list(retired_observers, "retired_observers", "an observer name")
        if observers is not None and not isinstance(observers, Mapping):
            raise TypeError(
                "observers= is a dict of name to observer: observers={\"feed\": Feed(db)}"
            )
        if task_observers is not None and not isinstance(task_observers, Mapping):
            raise TypeError("task_observers= must map observer names to callables or observer objects")
        if data is not None and not isinstance(data, Mapping):
            raise TypeError(f"data= is a dict, not {type(data).__name__}: data={{\"db\": db}}")
        if not isinstance(delegated_approvals, bool):
            raise TypeError("delegated_approvals must be a bool")
        if not isinstance(require_declared_permissions, bool):
            raise TypeError("require_declared_permissions must be a bool")
        if not isinstance(handle_signals, bool):
            raise TypeError(f"handle_signals is a bool, not {type(handle_signals).__name__}")
        self._config: dict[str, Any] = {
            "store": store,
            "model_providers": list(model_providers),
            "agents": list(agents),
            "task_leads": dict(task_leads) if task_leads is not None else None,
            "task_lead_policy": task_lead_policy,
            "catalog": catalog,
            "agent_source": agent_source,
            "agent_layer": agent_layer,
            "agent_policy": agent_policy,
            "agent_resolver": agent_resolver,
            "observers": dict(observers) if observers is not None else None,
            "task_observers": dict(task_observers) if task_observers is not None else None,
            # Tools read `ctx.data[..]`: a read-only view of a shallow copy taken here.
            "data": MappingProxyType(dict(data)) if data is not None else None,
            "gate": gate,
            "may_answer": may_answer,
            "may_view_question": may_view_question,
            "delegated_approvals": delegated_approvals,
            "require_declared_permissions": require_declared_permissions,
            "context_policy": context_policy,
            "output_speed": output_speed,
            "lease_duration": lease_duration,
            "flush_interval": flush_interval,
            "client_tool_timeout": client_tool_timeout,
            "subagent_timeout": subagent_timeout,
            "max_subagents_per_step": max_subagents_per_step,
            "question_timeout": question_timeout,
            "store_write_timeout": store_write_timeout,
            "store_retry_for": store_retry_for,
            "hook_timeout": hook_timeout,
            "tool_timeout": tool_timeout,
            "max_parallel_tools": max_parallel_tools,
            "operation_max_model_calls": operation_max_model_calls,
            "operation_max_tokens": operation_max_tokens,
            "operation_timeout": operation_timeout,
            "retired_observers": list(retired_observers),
            "shutdown_timeout": shutdown_timeout,
            "observer_retry_for": observer_retry_for,
            "worker_name": worker_name,
            "max_concurrent_runs": max_concurrent_runs,
            "max_attempts": max_attempts,
        }
        self._handle_signals = handle_signals
        self._native: NativeRuntime | None = None
        self._state = _Lifecycle.NEW
        self._lifecycle = threading.Lock()
        self._owner: asyncio.AbstractEventLoop | None = None
        self._starting: asyncio.Future[NativeRuntime | None] | None = None
        self._shutdown_task: asyncio.Task[None] | None = None
        self._claim: int | None = None
        self._signals = False
        self._warned = False
        self._streams_checked = False

    # ---- lifecycle ----

    async def start(self) -> None:
        """Builds the runtime and starts its background work. A setting the framework refuses is
        an `InvalidArgumentError` here; a store is required."""
        _native._check_process()
        owner = asyncio.get_running_loop()
        started: asyncio.Future[NativeRuntime | None] = owner.create_future()
        with self._lifecycle:
            if self._state != _Lifecycle.NEW:
                raise RuntimeError(
                    "the Runtime was started already" if self._state != _Lifecycle.CLOSED
                    else "a Runtime that was shut down cannot start again: make a new one"
                )
            self._state = _Lifecycle.STARTING
            self._owner = owner
            self._starting = started
        claim = None
        try:
            weak = weakref.ref(self)
            claim = _native._claim_home_loop(contextvars.copy_context(), weak)
            self._claim = claim
            native = await _native.start(self._config, weak, claim)
        except BaseException:
            if claim is not None:
                _native._release_home_loop(claim)
            with self._lifecycle:
                if self._state == _Lifecycle.STARTING:
                    self._state = _Lifecycle.NEW
                self._claim = None
                self._owner = None
                self._starting = None
                self._shutdown_task = None
            started.set_result(None)
            raise
        with self._lifecycle:
            abandoned = self._state != _Lifecycle.STARTING or self._claim != claim
            if not abandoned:
                self._native = native
                self._state = _Lifecycle.STARTED
        if abandoned:
            native._close_now()
            started.set_result(None)
            raise RuntimeError("the Runtime's event loop stopped during startup")
        _LIVE.add(self)
        try:
            if self._handle_signals:
                self._install_signals()
        except BaseException:
            self._close()
            started.set_result(None)
            raise
        else:
            started.set_result(native)
        finally:
            self._starting = None

    async def shutdown(self) -> None:
        """End subscriptions, hand over runs, and stop background work. Concurrent calls
        share one shutdown on the start loop, including calls from another running loop."""
        _native._check_process()
        with self._lifecycle:
            owner = self._owner
            generation = self._claim
            if owner is None or self._state == _Lifecycle.CLOSED:
                return
        loop = asyncio.get_running_loop()
        if owner is loop:
            await self._shutdown_on_owner()
        elif owner.is_running():
            work = self._shutdown_on_owner()
            try:
                shutdown = asyncio.run_coroutine_threadsafe(work, owner)
            except RuntimeError:
                work.close()
                if owner.is_running():
                    raise
                self._owner_lost(generation)
                return
            joined = asyncio.wrap_future(shutdown)
            while not joined.done():
                await asyncio.wait((joined,), timeout=0.25)
                if not owner.is_running() and not joined.done():
                    self._owner_lost(generation)
                    return
            await joined
        else:
            self._owner_lost(generation)

    async def _shutdown_on_owner(self) -> None:
        if self._state == _Lifecycle.CLOSED:
            return
        if self._shutdown_task is None:
            self._shutdown_task = asyncio.create_task(
                self._finish_shutdown(self._starting, self._native)
            )
        await asyncio.shield(self._shutdown_task)

    async def _finish_shutdown(
        self, starting: asyncio.Future[NativeRuntime | None] | None, native: NativeRuntime | None
    ) -> None:
        if starting is not None:
            native = await asyncio.shield(starting)
        if native is None:
            return
        try:
            if self._handle_signals:
                self._warn_if_replaced(stacklevel=3)
            await native.shutdown()
        except BaseException:
            self._close()
            raise
        self._release_registration()

    def _release_registration(self) -> None:
        with self._lifecycle:
            claim, self._claim = self._claim, None
        if claim is None:
            return
        try:
            self._config.clear()
            if self._native is not None:
                self._native._release_callbacks()
            self._restore_signals()
        finally:
            _native._release_home_loop(claim)
            _LIVE.discard(self)
            with self._lifecycle:
                self._state = _Lifecycle.CLOSED
                self._owner = None
                self._starting = None
                self._shutdown_task = None

    def _owner_lost(self, generation: int | None) -> None:
        with self._lifecycle:
            if self._claim != generation or self._state not in (_Lifecycle.STARTING, _Lifecycle.STARTED):
                return
            self._state = _Lifecycle.CLOSING
        log.error("the Runtime's event loop stopped; handing its runs over")
        try:
            if self._native is not None:
                self._native._close_now()
        finally:
            self._release_registration()

    def _close(self) -> None:
        """Immediately release a collected Runtime or one whose owner loop stopped."""
        native = self._native
        if native is None or self._state != _Lifecycle.STARTED:
            return
        try:
            native._close_now()
        finally:
            self._release_registration()

    def __del__(self) -> None:
        # A Runtime collected without shutdown() must not leave its engine running.
        # A constructor that raised leaves no attributes.
        if getattr(self, "_state", None) != _Lifecycle.STARTED or self._native is None:
            return
        try:
            _native._check_process()
            log.warning(
                "a Runtime was garbage-collected without shutdown(); its engine stops now "
                "without waiting for its runs: call await runtime.shutdown()"
            )
            self._close()
        except Exception:  # noqa: BLE001 - at interpreter exit the modules may be gone
            pass

    async def __aenter__(self) -> Runtime:
        await self.start()
        return self

    async def __aexit__(
        self,
        exc_type: type[BaseException] | None,
        exc: BaseException | None,
        traceback: types.TracebackType | None,
    ) -> None:
        await self.shutdown()

    def _rt(self) -> NativeRuntime:
        _native._check_process()
        native = self._native
        if native is None:
            raise RuntimeError(
                "the Runtime is not started: await runtime.start(), or use "
                "async with Runtime(..) as runtime:"
            )
        if self._state == _Lifecycle.STARTED and asyncio.get_running_loop() is not self._owner:
            raise RuntimeError("call the Runtime on the event loop that started it")
        # After shutdown the facade answers: reads still work, anything that would start work is
        # `ShutDownError`, as it is for a call that races the shutdown.
        return native

    # ---- signals ----

    def _install_signals(self) -> None:
        if threading.current_thread() is not threading.main_thread():
            log.info("signals are handled only on the main thread")
            return
        _HANDLERS.add(self)
        self._signals = True

    def _restore_signals(self) -> None:
        if self._signals:
            self._signals = False
            _HANDLERS.remove(self)

    def _warn_if_replaced(self, stacklevel: int) -> None:
        if self._warned or not self._signals:
            return
        if _HANDLERS.replaced():
            self._warned = True
            warnings.warn(
                RuntimeWarning(
                    "handle_signals=True has no effect: the SIGTERM handler was replaced after "
                    "the Runtime started. Start the Runtime in the application's lifespan."
                ),
                stacklevel=stacklevel,
            )

    def _check_streams(self) -> None:
        if self._handle_signals and not self._streams_checked:
            self._streams_checked = True
            self._warn_if_replaced(stacklevel=4)

    # ---- methods ----

    async def respond(self, thread: str, agent: str, request: Mapping[str, Any] | bytes | str, *, by: str, after: int | None = None) -> ResponseStream:
        """Use the request stream for AG-UI 1.0 without a cursor and the thread stream otherwise."""
        body = dict(request) if isinstance(request, Mapping) else request
        native = await self._rt().respond(thread, agent, body, by, after)
        return ResponseStream(native)

    async def respond_with(
        self, thread: str, agent: str, request: Mapping[str, Any] | bytes | str, *,
        by: str, after: int | None = None, options: AguiRunOptions = AguiRunOptions(),
    ) -> ResponseStream:
        """Track the submission as in accept_agui_with and open the stream selected by respond.

        Reuse the same threadId, runId, input and options on retry, even when
        resuming the conversation from the last applied event sequence in after.
        """
        if not isinstance(options, AguiRunOptions):
            raise TypeError("options must be an AguiRunOptions")
        body = dict(request) if isinstance(request, Mapping) else request
        native = await self._rt().respond_with(
            thread, agent, body, by, after, skills=options.skills,
            output_speed=options.output_speed, starts_after=options.starts_after,
        )
        return ResponseStream(native)

    async def respond_run(self, thread: str, agent: str, request: Mapping[str, Any] | bytes | str, *, by: str) -> ResponseStream:
        """Stream this request's runId. Reuse the same IDs and body to replay a committed request."""
        body = dict(request) if isinstance(request, Mapping) else request
        native = await self._rt().respond(thread, agent, body, by, stream="run")
        return ResponseStream(native)

    async def worker_status(self) -> WorkerStatus:
        """Read ownership, write progress and the undelivered observer count."""
        return await self._rt().worker_status()

    def is_ready(self) -> bool:
        """True while the worker can execute runs and deliver events."""
        return self._state == _Lifecycle.STARTED and self._native is not None and self._native.is_ready()

    async def respond_thread(self, thread: str, agent: str, request: Mapping[str, Any] | bytes | str, *, by: str, after: int | None = None) -> ResponseStream:
        """Accept the request and stream the whole conversation through idle."""
        body = dict(request) if isinstance(request, Mapping) else request
        native = await self._rt().respond(thread, agent, body, by, after, stream="thread")
        return ResponseStream(native)

    async def prune_history(self, *, inactive_grants_before: datetime | None = None, completed_model_calls_before: datetime | None = None, max_rows: int = 1000) -> int:
        """Remove up to max_rows unreferenced grants and settled model calls, returning their count."""
        return await self._rt().prune_history(inactive_grants_before, completed_model_calls_before, max_rows)

    async def purge_standalone(self, root: str, *, finished_before: datetime, max_rows: int = 1000) -> bool:
        """Remove one batch from a completed standalone execution; True means more rows remain."""
        return await self._rt().purge_standalone(root, finished_before, max_rows)

    async def receive(self, thread: str, request: Mapping[str, Any] | bytes | str, *, by: str) -> Received:
        """Takes one AG-UI request whole: the answers of `resume`, client tool results and the
        person's new messages, with `by` as their author, all or nothing; queues the runs the
        answers and results carry on. `request` is the request as a dict, or the body as
        `bytes` or `str` (`await request.body()`, which also reads a body sent without a JSON
        `Content-Type`). Which agent answers the new messages is the application's choice
        (`received.messages`)."""
        body = dict(request) if isinstance(request, Mapping) else request
        result: Received = await self._rt().receive(thread, body, by)
        return result

    async def accept_agui(
        self, thread: str, agent: str, request: Mapping[str, Any] | bytes | str, *, by: str,
    ) -> None:
        """Accept AG-UI input and reserve a single response atomically without opening a stream."""
        body = dict(request) if isinstance(request, Mapping) else request
        await self._rt().accept_agui(thread, agent, body, by)

    async def accept_agui_with(
        self, thread: str, agent: str, request: Mapping[str, Any] | bytes | str, *,
        by: str, options: AguiRunOptions = AguiRunOptions(),
    ) -> list[str]:
        """Commit AG-UI input and return its reserved run IDs without opening a stream.

        The request threadId must match thread. Reuse the same runId, input IDs and
        options on a retry. Options apply to new ordinary messages. An answer alone
        continues the original run with its own settings.
        """
        if not isinstance(options, AguiRunOptions):
            raise TypeError("options must be an AguiRunOptions")
        body = dict(request) if isinstance(request, Mapping) else request
        return await self._rt().accept_agui_with(
            thread, agent, body, by, skills=options.skills,
            output_speed=options.output_speed, starts_after=options.starts_after,
        )

    async def accept_message(
        self, thread: str, agent: str, message: ExternalMessage, *, by: str,
    ) -> AcceptedMessage:
        """Atomically accept a delivery. A replay returns the original sequence and effective run."""
        return await self._rt().accept_message(thread, agent, message, by)

    async def read_output_page(
        self, thread: str, cursor: OutputCursor | None = None, scan_limit: int = MAX_OUTPUT_PAGE_SCAN,
    ) -> OutputPage:
        """Scan at most scan_limit message positions, returning visible, complete assistant text.

        Pass back the returned cursor even on empty pages. When cursor.has_more() is false,
        the next read starts another snapshot. This does not indicate run completion.
        """
        return await self._rt().read_output_page(thread, cursor, scan_limit)

    async def start_task(
        self, thread: str, agent: str, instruction: str, *, by: str, request_id: str,
        inherit_context: bool = False, publish_result: bool = False, reply_to: int | None = None,
        refuse_questions: bool = False, reuse_thread_grants: bool = False,
        skills: Sequence[str] = (), task_timeout: Seconds | None = None,
        subtree_limits: Mapping[str, Collaboration] | None = None,
    ) -> TaskHandle:
        """Start a private task. Retry with the same request_id, instruction and options.

        inherit_context copies recent public text once. reply_to is the sequence of
        the original question and bounds the history before it. publish_result
        authorizes sharing the root's final answer with all conversation members.
        refuse_questions prevents prompts in this tree. reuse_thread_grants
        independently permits use of approvals remembered in this conversation.
        skills selects instructions the app authorizes this root to read.
        These choices never authorize tool execution or grant access to children.
        subtree_limits adds per-delegation task, relative depth and model-step
        ceilings by agent key. All enclosing limits continue to apply.
        task_timeout sets an elapsed time limit including queueing, message
        waits and approvals. operation_timeout still bounds actual execution.
        """
        return await self._rt().start_task(
            thread, agent, instruction, by, request_id,
            inherit_context=inherit_context, publish_result=publish_result, reply_to=reply_to,
            refuse_questions=refuse_questions, reuse_thread_grants=reuse_thread_grants,
            skills=skills, task_timeout=task_timeout,
            subtree_limits=None if subtree_limits is None else dict(subtree_limits),
        )

    async def start_task_for_message(
        self, thread: str, agent: str, message: Message, *, by: str,
        inherit_context: bool = False, publish_result: bool = False,
        refuse_questions: bool = False, reuse_thread_grants: bool = False,
        skills: Sequence[str] = (), task_timeout: Seconds | None = None,
        subtree_limits: Mapping[str, Collaboration] | None = None,
    ) -> TaskHandle:
        """Atomically admit a public question with its private task.

        Retry with the original message, selected skills and subtree_limits.
        The same task tree limits as in start_task apply.
        """
        return await self._rt().start_task_for_message(
            thread, agent, message, by, inherit_context=inherit_context, publish_result=publish_result,
            refuse_questions=refuse_questions, reuse_thread_grants=reuse_thread_grants,
            skills=skills, task_timeout=task_timeout,
            subtree_limits=None if subtree_limits is None else dict(subtree_limits),
        )

    async def wait_tasks(
        self, thread: str, tasks: Sequence[TaskHandle | str], *, by: str,
    ) -> list[TaskSnapshot]:
        """Wait for this requester's tasks and return terminal snapshots in input order."""
        return await self._rt().wait_tasks(thread, _task_ids(tasks), by)

    async def task_for_request(self, thread: str, request_id: str, by: str) -> TaskHandle | None:
        """Find the root task for a request ID, including a finished task.

        Authorize access to the conversation first and pass the authenticated
        requester as by. For start_task_for_message, use the original message ID.
        Missing requests and requests by another author return None. A deleted
        conversation raises ThreadDeletedError. This read never starts or
        resumes a task. A concurrent submission may still commit afterwards.
        """
        return await self._rt().task_for_request(thread, request_id, by)

    async def task_handle(self, thread: str, task_id: str) -> TaskHandle:
        """Reconnect to an existing task without starting it again."""
        return await self._rt().task_handle(thread, task_id)

    async def recheck_waiting_tasks(self) -> None:
        """Prompt this worker's task observers to recheck known input waits after a policy change."""
        await self._rt().recheck_waiting_tasks()

    async def tasks(self, thread: str) -> list[TaskSnapshot]:
        """Read the tasks and subtasks in a conversation the application has authorized."""
        return await self._rt().tasks(thread)

    def subscribe_run_text(
        self, thread: str, run_id: str, *, by: str, after: RunTextCursor | None = None,
    ) -> Stream[RunTextEvent]:
        """Read text from one existing run, including work in progress.

        Authenticate the requester and check access to the conversation before opening.
        A draft can precede a tool call. Check disclosure before forwarding it.
        Resume with the last applied cursor for this run. An unknown run or an
        expired cursor raises InvalidArgumentError on open. A finished event ends
        the stream, including on interruption or merge. A continuation has its own ID.
        Cancelling a read keeps the next item. Closing the stream leaves the run active.
        """
        native = self._rt()
        self._check_streams()
        source, opening = native.subscribe_run_text(thread, run_id, by, after)
        return Stream(source.next_event, source.close, opening)

    def subscribe_task(
        self, thread: str, task_id: str, *, by: str, after: int | None = None,
    ) -> Stream[Frame]:
        """Follow one requester's private task events across turns.

        Authenticate by and authorize the conversation first. Replays retained frames by
        default. Resume with the last applied frame's seq for that task. An expired or
        future cursor raises InvalidArgumentError. Inspect task_usage for the final status.
        Frames can contain private reasoning and tool payloads. Filter before displaying.
        Closing this stream leaves the task running.
        """
        native = self._rt()
        self._check_streams()
        source, opening = native.subscribe_task(thread, task_id, by, after)
        return Stream(source.next_frame, source.close, opening)

    async def watch_tasks(self, thread: str, *, by: str) -> AsyncGenerator[list[TaskSnapshot], None]:
        """Yield the requester's current tasks, then changed snapshots.

        Authenticate by and authorize thread access first. Deletion raises ThreadDeletedError.
        Closing the iterator or cancelling a read ends the watch and leaves the tasks running.
        """
        native = self._rt()
        self._check_streams()
        source, opening = native.watch_tasks(thread, by)
        updates = Stream(source.next_tasks, source.close, opening)
        try:
            await updates.open()
            # A suspended generator retains its locals. Once registered, the
            # subscription can outlive the runtime and report its shutdown.
            del self, native
            async for tasks in updates:
                yield tasks
        finally:
            await updates.aclose()

    async def dispatch_for_run(self, run: RunHandle | RunRef) -> DispatchHandle | None:
        """Return the plan owning a run or its continuation, or None for unrelated jobs."""
        return await self._rt().dispatch_for_run(run)

    async def dispatch(
        self, thread: str, message: Message, *, plan: DispatchPlan
    ) -> DispatchHandle:
        """Admit one authored user message and all success-dependent steps atomically."""
        if not isinstance(plan, DispatchPlan):
            raise TypeError("plan must be a DispatchPlan")
        return await self._rt().dispatch(thread, message, plan)

    async def dispatch_agui(
        self, thread: str, request: Mapping[str, Any] | bytes | str, *, by: str,
        plans: Mapping[str, DispatchPlan],
    ) -> list[DispatchHandle]:
        """Reserve one plan per new message ID and continue replies in the same commit."""
        body = dict(request) if isinstance(request, Mapping) else request
        if not all(isinstance(plan, DispatchPlan) for plan in plans.values()):
            raise TypeError("plans must map message IDs to DispatchPlan objects")
        return await self._rt().dispatch_agui(thread, body, by, dict(plans))

    async def dispatch_handle(self, thread: str, message_id: str) -> DispatchHandle:
        """Read the existing plan without adding messages or scheduling any work."""
        return await self._rt().dispatch_handle(thread, message_id)

    @property
    def agent_source(self) -> AgentSource | None:
        """The same source used for dynamic agent resolution, if configured."""
        source: AgentSource | None = self._config.get("agent_source")
        return source

    @property
    def catalog(self) -> AgentCatalog | None:
        value: AgentCatalog | None = self._config.get("catalog")
        return value

    async def lookup_agent(self, key: str) -> StoredAgent | None:
        """Read a definition under the runtime hook timeout. The host authorizes this read."""
        return await self._rt().lookup_agent(key)

    async def check_agent(self, spec: AgentSpec) -> CheckedAgent:
        """Resolve and check the static definition without connecting to remote tools."""
        return await self._rt().check_agent(spec)

    async def run(
        self,
        thread: str | None = None,
        agent: str | None = None,
        *,
        threadless: bool = False,
        messages: Sequence[Message] = (),
        client_tools: Sequence[Mapping[str, Any]] | None = None,
        requested_by: str | None = None,
        run_id: str | None = None,
        starts_after: str | None = None,
        wait_for: Sequence[TaskHandle | str] = (),
        skills: Sequence[str] = (),
        output_speed: OutputSpeed | None = None,
    ) -> RunHandle:
        """Start a run in a conversation, or use `threadless=True` for an independent run.

        A conversation run can queue or merge with an active run. An independent run reads
        the supplied messages, agent instructions, and custom context sources. Independent runs
        skip the built-in `RecentRuns` conversation history. Supply a stable `run_id` to retry
        the same request or reconnect later. The handle can be dropped in either mode.

        wait_for delays admission until the selected tasks of the requester complete
        successfully. Cancelling this wait leaves the tasks running. Private results
        remain private unless published explicitly.
        """
        if agent is None:
            raise TypeError("run() requires an agent")
        if not isinstance(threadless, bool):
            raise TypeError("threadless must be a bool")
        if (thread is None) != threadless:
            raise TypeError("run() requires exactly one of thread or threadless=True")
        tool_specs = None
        if client_tools is not None:
            _list(client_tools, "client_tools", "dict")
            tool_specs = [
                dict(spec) if isinstance(spec, Mapping) else spec for spec in client_tools
            ]
        handle: RunHandle = await self._rt().run(
            thread,
            agent,
            messages=messages,
            client_tools=tool_specs,
            requested_by=requested_by,
            run_id=run_id,
            starts_after=starts_after,
            wait_for=_task_ids(wait_for),
            skills=skills,
            output_speed=output_speed,
        )
        return handle

    async def append(self, thread: str, messages: Sequence[Message]) -> int:
        """Adds messages without a run. Returns the thread's last message sequence number."""
        seq: int = await self._rt().append(thread, messages)
        return seq

    async def questions_for(self, thread: str, *, by: str) -> list[PendingQuestion]:
        """Return blocking tool questions visible to this authenticated user.

        Check access to the thread before calling. The runtime checks the submitted
        answer separately, including the user's current permission to answer.
        """
        return await self._rt().questions_for(thread, by)

    async def answer(self, thread: str | RunHandle | RunRef, answers: Sequence[Answer], *, by: str) -> RunHandle:
        """Answer questions in a conversation or on the run named by a handle or reference.
        For delegated work, group answers by the run that asked. A subagent
        answer returns the waiting parent handle. A task answer returns the
        private continuation. A closed question raises QuestionNotPendingError.
        If by cannot answer, AnswerNotAllowedError is raised before writing.
        """
        _check_answers(answers)
        handle: RunHandle = await self._rt().answer(thread, answers, by)
        return handle

    async def answer_once(
        self, thread: str | RunHandle | RunRef, answers: Sequence[Answer], *, by: str | Author, request_id: str,
    ) -> None:
        """Accept a decision once per caller and conversation or standalone run.
        Repeat the exact answer batch after a lost response. Reusing this ID for
        different input, including task.steer_once, raises InvalidArgumentError.
        This only acknowledges acceptance. Use the task handle or a run
        observer for completion. The original interrupted run stays final.
        """
        _check_answers(answers)
        await self._rt().answer_once(thread, answers, by, request_id)

    async def submit_tool_results(self, thread: str, results: Sequence[ClientToolResult]) -> list[RunHandle]:
        """Hands in client tool results. Returns one handle per run that carries on. A second
        result for the same call is ignored."""
        _list(results, "results", "ClientToolResult")
        handles: list[RunHandle] = await self._rt().submit_tool_results(thread, results)
        return handles

    async def cancel(self, run: RunHandle | RunRef) -> None:
        """Stops a run (a `RunHandle`, or a `RunRef(thread_id, run_id)`), closes its open
        questions and its calls that wait."""
        await self._rt().cancel(run)

    async def run_handle(
        self, thread: str | None = None, run_id: str | None = None, *, root_run_id: str | None = None
    ) -> RunHandle:
        """Read an existing run from this Runtime's store, including a completed run.

        Pass `thread, run_id` for a conversation run and `run_id=...` for an independent run.
        For an independent continuation, also pass its reference's `root_run_id`.
        """
        if run_id is None:
            raise TypeError("run_handle() requires a run_id")
        handle: RunHandle = await self._rt().run_handle(thread, run_id, root_run_id)
        return handle

    async def cancel_foreground(self, thread: str) -> None:
        """Stop conversation runs while independent background tasks keep working."""
        await self._rt().cancel_foreground(thread)

    async def cancel_thread(self, thread: str) -> None:
        """Stops every running and queued run of the thread."""
        await self._rt().cancel_thread(thread)

    def subscribe(
        self,
        thread: str,
        *,
        after: int | None = None,
        beginning: bool = False,
        until_idle: bool = False,
    ) -> Stream[Frame]:
        """The thread's events, as `Frame`s, from the current state (the default), from after the
        event `after`, or from the beginning. `until_idle=True` ends it when the thread is idle.
        Registration starts at this call. Await `stream.open()` to wait for it, or use `async for`.
        Closing or dropping the stream releases the subscription."""
        if after is not None and beginning:
            raise TypeError("subscribe() takes after= or beginning=True, not both")
        native = self._rt()
        self._check_streams()
        source, opening = native.subscribe(thread, after, beginning, until_idle)
        return Stream(source.next_frame, source.close, opening)

    def sse(
        self,
        thread: str,
        *,
        after: int | None = None,
        beginning: bool = False,
        until_idle: bool = False,
    ) -> Stream[bytes]:
        """The same events as SSE bytes, with a keep-alive comment after 15 s of silence.
        Await `runtime.sse(...).open()` to surface registration errors before sending headers."""
        if after is not None and beginning:
            raise TypeError("sse() takes after= or beginning=True, not both")
        native = self._rt()
        self._check_streams()
        source, opening = native.subscribe(thread, after, beginning, until_idle)
        return Stream(source.next_sse, source.close, opening)

    def watch(self, threads: Sequence[str]) -> Stream[ThreadUpdated]:
        """Watch each thread from its current head. A deletion is its final update.
        The watch stays open until closed, dropped, or the runtime shuts down."""
        _list(threads, "threads", "str")
        native = self._rt()
        self._check_streams()
        source, opening = native.watch(threads)
        return Stream(source.next_update, source.close, opening)

    async def thread_exists(self, thread: str) -> bool:
        """Return whether this conversation exists and has not been deleted."""
        return await self._rt().thread_exists(thread)

    async def run_snapshot(self, thread: str, run_id: str) -> RunSnapshot:
        """Read a conversation run and its pending questions without waiting."""
        return await self._rt().run_snapshot(thread, run_id)

    async def snapshot(self, thread: str) -> ThreadSnapshot:
        """The visible conversation with AG-UI keys `threadId`, `messages`, `pendingQuestions`
        and optional `state`."""
        return await self._rt().snapshot(thread)

    async def subagent_runs(self, thread: str) -> list[SubagentRun]:
        """Return all delegate_task assignments in this conversation, oldest first."""
        return await self._rt().subagent_runs(thread)

    async def thread_usage(self, thread: str, *, by: str) -> ThreadUsage:
        """Return retained runs and task totals for the authenticated requester.

        Check access to the conversation before calling. Active includes independent
        tasks, which can outlive an until_idle conversation subscription.
        """
        return await self._rt().thread_usage(thread, by)

    async def task_usage(self, thread: str, task_id: str, *, by: str) -> TaskUsage:
        """Return this requester's task and subtree totals after checking thread access."""
        return await self._rt().task_usage(thread, task_id, by)

    async def thread_activity(self, thread: str) -> ThreadActivity:
        """Read activity including outstanding delegate_task calls."""
        return await self._rt().thread_activity(thread)

    async def run_messages(self, run: RunHandle | RunRef) -> list[StoredMessage]:
        """Read a standalone journal, including private input and tool outputs."""
        return await self._rt().run_messages(run)

    async def stored_messages(self, thread: str) -> list[StoredMessage]:
        """Every stored message of the thread, hidden ones too."""
        messages: list[StoredMessage] = await self._rt().stored_messages(thread)
        return messages

    async def last_event_seq(self, thread: str) -> int:
        """The thread's last event sequence number; 0 for a thread that does not exist."""
        seq: int = await self._rt().last_event_seq(thread)
        return seq

    async def run_summaries(
        self, *, agent: str | None = None, threads: Sequence[str] | None = None, limit: int | None = None
    ) -> list[RunSummary]:
        """The run summaries that match. `threads=None` is any thread; a list given is the scope,
        and an empty one matches nothing."""
        if threads is not None:
            _list(threads, "threads", "str")
        summaries: list[RunSummary] = await self._rt().run_summaries(
            agent=agent, threads=threads, limit=limit
        )
        return summaries

    async def grants(
        self,
        *,
        granted_by: str | None = None,
        agent: str | None = None,
        thread: str | None = None,
        include_revoked: bool = False,
    ) -> list[Grant]:
        """List matching live approvals. Set include_revoked to also see expired and revoked rows."""
        grants: list[Grant] = await self._rt().grants(
            granted_by=granted_by, agent=agent, thread=thread, include_revoked=include_revoked
        )
        return grants

    async def grant(
        self,
        agent: str,
        key: str,
        *,
        granted_by: str,
        account: str | None = None,
        connection: ToolConnection | None = None,
        target: ToolTarget | None = None,
        requested_by: str | None = None,
        any_requester: bool = False,
        thread: str | None = None,
        every_thread: bool = False,
        expires_in: Seconds | None = None,
    ) -> Grant:
        """Puts in a remembered approval without a question. `expires_in`: seconds or a
        `timedelta` (`timedelta(days=30)`)."""
        grant: Grant = await self._rt().grant(
            agent,
            key,
            granted_by=granted_by,
            account=account,
            connection=connection,
            target=target,
            requested_by=requested_by,
            any_requester=any_requester,
            thread=thread,
            every_thread=every_thread,
            expires_in=expires_in,
        )
        return grant

    async def revoke_grant(self, grant_id: int, *, by: str) -> None:
        """Revokes a remembered approval; one that is revoked or unknown is fine."""
        await self._rt().revoke_grant(grant_id, by)

    async def archive_thread(self, thread: str) -> None:
        """Archives the thread: no run, message or answer is taken any more."""
        await self._rt().archive_thread(thread)

    async def delete_thread(self, thread: str) -> None:
        """Deletes the thread; its id cannot be used again."""
        await self._rt().delete_thread(thread)

    def __repr__(self) -> str:
        return f"<stonetread.Runtime {self._state}>"
