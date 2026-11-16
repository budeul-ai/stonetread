"""How the engine's tokio tasks call the application's Python hooks (phase 9 brief 2.3, 2.5).

One rule for every hook: an `async def` hook runs on the event loop; a plain `def` hook runs in a
worker thread of the loop's default executor, as `asyncio.to_thread` runs it. Every call runs in
its own copy of the context taken at `Runtime.start()`.
"""

from __future__ import annotations

import asyncio
import contextvars
import inspect
import logging
from collections.abc import Callable
from typing import Any

from ._errors import StoneTreadError, ToolError

log = logging.getLogger("stonetread")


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


async def awaited(awaitable: Any) -> Any:
    """A native future as a coroutine, so that `asyncio.create_task(run.wait())` works."""
    return await awaitable


def resolve(loop: asyncio.AbstractEventLoop, future: asyncio.Future[Any], ok: bool, value: Any) -> None:
    """Hands a native awaitable's outcome to its loop, from a thread of the bindings' runtime. A
    closed loop drops it: the program left the loop without waiting for the outcome."""
    try:
        loop.call_soon_threadsafe(_settle, future, ok, value)
    except RuntimeError:
        pass


def _settle(future: asyncio.Future[Any], ok: bool, value: Any) -> None:
    if future.done():
        return  # cancelled meanwhile
    if ok:
        future.set_result(value)
    else:
        future.set_exception(value)


def log_wrong_result(f: object, message: str) -> None:
    """Logs a hook that returned something it may not return (the call is refused or failed)."""
    log.warning("%s: %s", hook_name(f), message)


async def invoke(f: Callable[..., Any], is_async: bool, args: tuple[Any, ...]) -> Any:
    """An async hook runs here, on the loop; a plain one in the loop's default executor. What a
    plain hook returns, if awaitable, is awaited here, on the loop."""
    try:
        if is_async:
            result = f(*args)
        else:
            result = await asyncio.to_thread(f, *args)
        if inspect.isawaitable(result):
            result = await result
        return result
    except asyncio.CancelledError:
        raise
    except BaseException as error:
        log_failure(f, error)
        raise


def schedule(
    loop: asyncio.AbstractEventLoop,
    context: contextvars.Context,
    f: Callable[..., Any],
    is_async: bool,
    args: tuple[Any, ...],
    done: Callable[[asyncio.Task[Any]], object],
) -> Callable[[], None]:
    """Starts `invoke(f, is_async, args)` as a task of `loop`, in a copy of `context`, and calls
    `done(task)` when it ends. Thread safe. Returns a thread-safe function that cancels the task.
    """
    holder: list[asyncio.Task[Any]] = []

    def start() -> None:
        task = loop.create_task(invoke(f, is_async, args), context=context.copy())
        task.add_done_callback(done)
        holder.append(task)

    loop.call_soon_threadsafe(start, context=context)

    def cancel_now() -> None:
        if holder:
            holder[0].cancel()

    def cancel() -> None:
        # call_soon_threadsafe runs callbacks in order, so this runs after `start`.
        loop.call_soon_threadsafe(cancel_now)

    return cancel
