"""A program that ends with runs in flight and no `shutdown()`, for `test_exit.py`.

`python -m support.exit_program <case>`: `async` (async tools still running), `def` (plain
tools in worker threads), `approval` (runs waiting for an approval), `clean` (runs of plain
tools that end, then `shutdown()`). Prints "returned" after `asyncio.run` returned.
"""

from __future__ import annotations

import asyncio
import sys
import time

from stonetread import Agent, MemoryStore, Message, Runtime, tool, WorkerSettings
from stonetread.testing import Call, ScriptedProvider, Text

RUNS = 20


@tool
async def slow_async() -> str:
    """천천히."""
    await asyncio.sleep(5)
    return "x"


@tool
def slow_def() -> str:
    """천천히, 스레드에서."""
    time.sleep(0.2)
    return "x"


@tool(approval=True)
async def send() -> str:
    """보낸다."""
    return "sent"


async def main(case: str) -> None:
    name = {"async": "slow_async", "clean": "slow_def", "def": "slow_def", "approval": "send"}[case]
    model = ScriptedProvider([Call(name, {}), Text("끝")] * RUNS)
    runtime = Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("a", model="scripted", tools=[slow_async, slow_def, send])],
        worker=WorkerSettings(flush_interval=0.01, shutdown_timeout=0.2),
    )
    await runtime.start()
    runs = [await runtime.run(f"t-{i}", "a", messages=[Message.user("해 줘", author="user:1")]) for i in range(RUNS)]
    if case == "clean":
        for run in runs:
            await run.wait()
        await runtime.shutdown()
    else:
        await asyncio.sleep(0.3)


asyncio.run(main(sys.argv[1]))
print("returned", flush=True)
