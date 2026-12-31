"""Waiting without sleeping for seconds: poll every 10 ms, give up after `timeout`."""

from __future__ import annotations

import asyncio
import inspect
from collections.abc import Callable
from typing import Any

from stonetread import agui


async def wait_until(cond: Callable[[], Any], timeout: float = 5.0) -> Any:
    """Waits until `cond()` (or the awaitable it returns) is truthy, and returns it."""
    loop = asyncio.get_running_loop()
    deadline = loop.time() + timeout
    while True:
        value = cond()
        if inspect.isawaitable(value):
            value = await value
        if value:
            return value
        if loop.time() > deadline:
            raise AssertionError(f"timed out after {timeout} s waiting for {cond}")
        await asyncio.sleep(0.01)


async def wait_idle(runtime: Any, thread: str, timeout: float = 5.0) -> None:
    """Waits until the thread has no running or queued run: a join subscription that ends when the
    thread is idle."""

    async def drain() -> None:
        async for _ in agui.subscribe(runtime, thread, until_idle=True):
            pass

    await asyncio.wait_for(drain(), timeout)
