"""`Hold`: a test holds a tool at a point and lets it go."""

from __future__ import annotations

import asyncio


class Hold:
    """A tool calls `await hold.wait()`; the test awaits `hold.entered()` and calls `release()`."""

    def __init__(self) -> None:
        self._entered = asyncio.Event()
        self._released = asyncio.Event()
        self.times_entered = 0

    async def wait(self) -> None:
        self.times_entered += 1
        self._entered.set()
        await self._released.wait()

    async def entered(self) -> None:
        await asyncio.wait_for(self._entered.wait(), 5)

    def release(self) -> None:
        self._released.set()
