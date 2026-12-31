"""Measure local Rust-to-Python round trips using an installed StoneTread wheel."""
from __future__ import annotations

import asyncio
import json
import statistics
import sys
from collections.abc import Awaitable, Callable
from time import perf_counter_ns, process_time_ns

from stonetread import Agent, MemoryStore, Message, Runtime, WorkerSettings, _native
from stonetread.testing import ScriptedProvider, Text


async def measure(
    operation: Callable[[], Awaitable[None]], count: int, warmup: int = 30
) -> dict[str, int | float]:
    for _ in range(warmup):
        await operation()
    elapsed: list[int] = []
    cpu_start = process_time_ns()
    for _ in range(count):
        start = perf_counter_ns()
        await operation()
        elapsed.append(perf_counter_ns() - start)
    return {
        "n": count,
        "cpu_us_per_op": (process_time_ns() - cpu_start) / (1000 * count),
        "median_us": statistics.median(elapsed) / 1000,
        "p95_us": statistics.quantiles(elapsed, n=100)[94] / 1000,
    }


async def main() -> None:
    samples, warmup = 100, 10
    model = ScriptedProvider([Text("done")] * (1 + samples + warmup))
    async with Runtime(
        store=MemoryStore(), model_providers=[model], agents=[Agent("a", model="scripted")],
        handle_signals=False, worker=WorkerSettings(flush_interval=0.001),
    ) as runtime:
        run = await runtime.run("status", "a", messages=[Message.user("hi")])
        initial = await run.wait()
        assert initial.text == "done"

        async def callback(value: int) -> int:
            return value

        async def hook() -> None:
            reply = await _native._call_soon(callback, 17)
            assert reply == "ok:17"

        async def status() -> None:
            current = await run.current_status()
            assert current == "succeeded"

        async def status_batch() -> None:
            await asyncio.gather(*(status() for _ in range(16)))

        async def finished() -> None:
            result = await run.wait()
            assert result.text == "done"

        sequence = 0

        async def roundtrip() -> None:
            nonlocal sequence
            sequence += 1
            handle = await runtime.run(f"run-{sequence}", "a", messages=[Message.user("hi")])
            result = await handle.wait()
            assert result.text == "done"

        measurements = {
            "python": sys.version.split()[0],
            "gil": sys._is_gil_enabled(),
            "status": await measure(status, 1000),
            "status_batch_16": await measure(status_batch, 100),
            "wait_finished": await measure(finished, 500),
            "hook": await measure(hook, 500),
            "run_and_wait": await measure(roundtrip, samples, warmup),
        }
    model.assert_done()
    print(json.dumps(measurements))


if __name__ == "__main__":
    asyncio.run(main())
