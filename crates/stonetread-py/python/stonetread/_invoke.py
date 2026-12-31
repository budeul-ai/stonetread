"""How the engine’s Tokio tasks call the application’s Python hooks.

One rule for every hook: an `async def` hook runs on the event loop; a plain `def` hook runs in a
worker thread of the binding's daemon pool. Every call runs in
its own copy of the context taken at `Runtime.start()`.
"""

from __future__ import annotations

import asyncio
import contextvars
import inspect
import logging
import queue
import threading
import time
from concurrent.futures import Executor, Future
from collections.abc import Awaitable, Callable
from typing import Any, Protocol, TypeVar

from ._errors import StoneTreadError, ToolError
from ._records import FileContext

log = logging.getLogger("stonetread")


T = TypeVar("T")


class _DaemonExecutor(Executor):
    """Fixed-capacity workers independent of asyncio and interpreter shutdown joins."""

    def __init__(self) -> None:
        self._jobs: queue.SimpleQueue[Future[Any]] = queue.SimpleQueue()
        self._work: dict[Future[Any], Callable[[], Any]] = {}
        self._lock = threading.Lock()
        self._workers = 0
        self._busy = 0
        self._last_warning = float("-inf")

    def submit[**P, R](self, fn: Callable[P, R], /, *args: P.args, **kwargs: P.kwargs) -> Future[R]:
        future: Future[R] = Future()
        warn = False
        with self._lock:
            self._work[future] = lambda: fn(*args, **kwargs)
            if self._busy + len(self._work) > self._workers:
                if self._workers < 32:
                    worker = threading.Thread(target=self._worker, daemon=True, name="stonetread-hook",
                                              context=contextvars.Context())
                    worker.start()
                    self._workers += 1
                elif (now := time.monotonic()) - self._last_warning >= 60:
                    self._last_warning = now
                    warn = True
            self._jobs.put(future)
        if warn:
            log.warning("all 32 StoneTread hook workers are busy; synchronous hooks are queued")
        future.add_done_callback(self._forget_cancelled)
        return future

    def _forget_cancelled(self, future: Future[Any]) -> None:
        if future.cancelled():
            with self._lock:
                self._work.pop(future, None)

    def _worker(self) -> None:
        while True:
            self._run(self._jobs.get())

    def _run(self, future: Future[Any]) -> None:
        with self._lock:
            call = self._work.pop(future, None)
            if call is None or not future.set_running_or_notify_cancel():
                return
            self._busy += 1
        try:
            future.set_result(call())
        except BaseException as error:
            future.set_exception(error)
        finally:
            with self._lock:
                self._busy -= 1


_workers = _DaemonExecutor()


def invoke_gate(f: Callable[..., T], args: tuple[Any, ...]) -> T:
    try:
        return f(*args)
    except (SystemExit, KeyboardInterrupt) as error:
        log.error("%s raised %s", hook_name(f), type(error).__name__, exc_info=True)
        raise RuntimeError(f"{type(error).__name__} raised in the hook") from error


def is_async(f: object) -> bool:
    """Whether calling `f` gives an awaitable by its definition: an `async def`, a bound
    `async def` method, an object whose `__call__` is `async def`, a `functools.partial` of an
    `async def`. Decided once, when the hook is given."""
    return inspect.iscoroutinefunction(f) or inspect.iscoroutinefunction(
        getattr(f, "__call__", None)
    )


def hook_name(f: object) -> str:
    """The name a log line gives a hook."""
    name = getattr(f, "__qualname__", None) or getattr(f, "__name__", None)
    return name if isinstance(name, str) else repr(f)


def log_failure(f: object, error: BaseException) -> None:
    """Logs what a hook raised: at DEBUG what an application raises on purpose (`ToolError`,
    `ToolStopped`, a `StoneTreadError` such as a resolver's `AgentNotFoundError`), at WARNING with
    the traceback anything else."""
    if isinstance(error, (ToolError, StoneTreadError)):
        log.debug("%s raised %r", hook_name(f), error, exc_info=error)
    else:
        log.warning("%s raised %s", hook_name(f), type(error).__name__, exc_info=error)


async def awaited(start: Callable[[], Awaitable[T]]) -> T:
    """Start the native operation only when this coroutine first runs."""
    return await start()


class Completion:
    """Keep Future access on its owning loop, including cancellation checks."""

    __slots__ = ("future", "owner")

    def __init__(self, future: asyncio.Future[Any]) -> None:
        self.future = future
        self.owner = threading.get_ident()

    def cancelled(self) -> bool:
        # The converter probes on a worker, then checks again during loop delivery.
        # The worker must never call a loop-specific Future implementation.
        return threading.get_ident() == self.owner and self.future.cancelled()

    def add_done_callback(self, callback: Callable[[asyncio.Future[Any]], object]) -> None:
        self.future.add_done_callback(callback)

    def set_result(self, value: Any) -> None:
        self.future.set_result(value)

    def set_exception(self, error: BaseException) -> None:
        self.future.set_exception(error)


class CompletionLoop:
    """Deliver to the caller's loop, tolerating a close racing native completion."""

    __slots__ = ("loop",)

    def __init__(self, loop: asyncio.AbstractEventLoop) -> None:
        self.loop = loop

    def create_future(self) -> Completion:
        return Completion(self.loop.create_future())

    def call_soon_threadsafe(
        self, callback: Callable[..., Any], *args: Any, context: contextvars.Context | None = None
    ) -> None:
        try:
            self.loop.call_soon_threadsafe(callback, *args, context=context)
        except RuntimeError:
            if not self.loop.is_closed():
                raise


def log_wrong_result(f: object, message: str) -> None:
    """Logs a hook that returned something it may not return (the call is refused or failed)."""
    log.warning("%s: %s", hook_name(f), message)


class _Delivery(Protocol):
    def __call__(self, task: asyncio.Task[Any], /) -> object: ...
    def cancelled(self) -> bool: ...


def _discard_worker_result(worker: Future[Any]) -> None:
    # A running def hook can return a new coroutine after its waiter has left.
    # Only close an unstarted coroutine. A Task or Future can have other owners.
    if not worker.cancelled() and worker.exception() is None:
        result = worker.result()
        if inspect.iscoroutine(result) and inspect.getcoroutinestate(result) == inspect.CORO_CREATED:
            result.close()


async def _call_worker(call: Callable[[], Any], done: _Delivery) -> Any:
    loop = asyncio.get_running_loop()
    ready: asyncio.Future[None] = loop.create_future()
    delivery = CompletionLoop(loop)

    def wake() -> None:
        if not ready.done():
            ready.set_result(None)

    worker = _workers.submit(contextvars.copy_context().run, call)
    # Cancellation can race loop.close() while a sync hook returns. Post only
    # a wakeup through the close-aware bridge. Read the result on the loop.
    worker.add_done_callback(lambda _: delivery.call_soon_threadsafe(wake))
    try:
        await ready
        result = worker.result()
        # The Rust caller can retire while the worker is running, before
        # Task.cancel() reaches this loop. Do not start the returned coroutine.
        if done.cancelled():
            raise asyncio.CancelledError
        return result
    except asyncio.CancelledError:
        if not worker.cancel():
            worker.add_done_callback(_discard_worker_result)
        raise


async def invoke(f: Callable[..., Any], is_async: bool, args: tuple[Any, ...], done: _Delivery) -> Any:
    """An async hook runs here, on the loop; a plain one in the binding's daemon pool. What a
    plain hook returns, if awaitable, is awaited here, on the loop."""
    def call() -> Any:
        if done.cancelled():
            raise asyncio.CancelledError
        return f(*args)

    try:
        if is_async:
            result = call()
        else:
            result = await _call_worker(call, done)
        if inspect.isawaitable(result):
            result = await result
        return result
    except asyncio.CancelledError:
        raise
    except BaseException as error:
        if args and isinstance(args[0], FileContext):
            # Store errors can contain raw bytes, provider IDs and signed URLs.
            raise RuntimeError("file store operation failed") from None
        if isinstance(error, (SystemExit, KeyboardInterrupt)):
            log.error("%s raised %s", hook_name(f), type(error).__name__, exc_info=True)
            raise RuntimeError(f"{type(error).__name__} raised in the hook") from error
        log_failure(f, error)
        raise


def schedule(
    loop: asyncio.AbstractEventLoop,
    context: contextvars.Context,
    f: Callable[..., Any],
    is_async: bool,
    args: tuple[Any, ...],
    done: _Delivery,
) -> Callable[[], None]:
    """Starts `invoke(f, is_async, args)` as a task of `loop`, in a copy of `context`, and calls
    `done(task)` when it ends. Thread safe. Returns a thread-safe function that cancels the task.
    """
    holder: list[asyncio.Task[Any]] = []

    def start() -> None:
        if done.cancelled():
            return
        task = loop.create_task(invoke(f, is_async, args, done), context=context.copy())
        task.add_done_callback(done)
        holder.append(task)

    loop.call_soon_threadsafe(start, context=context.copy())

    def cancel_now() -> None:
        if holder:
            holder[0].cancel()

    def cancel() -> None:
        # call_soon_threadsafe runs callbacks in order, so this runs after `start`.
        loop.call_soon_threadsafe(cancel_now)

    return cancel
