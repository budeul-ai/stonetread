"""Signals (brief 2.10): `handle_signals=True` installs one handler per process for SIGTERM and
SIGINT, chained to the one before, put back at the last shutdown."""

from __future__ import annotations

import asyncio
import os
import signal
import socket
import subprocess
import sys
import threading
import time
import warnings
from pathlib import Path
from typing import Any

import pytest

from stonetread import Agent, MemoryStore, Runtime
from stonetread.testing import ScriptedProvider


def make(**settings: Any) -> Runtime:
    return Runtime(store=MemoryStore(), model_providers=[ScriptedProvider()], agents=[Agent("a", model="scripted")], **settings)


@pytest.mark.asyncio
async def test_start_installs_handlers_and_shutdown_restores_them() -> None:
    before = {sig: signal.getsignal(sig) for sig in (signal.SIGTERM, signal.SIGINT)}
    first, second = make(), make()
    await first.start()
    ours = signal.getsignal(signal.SIGTERM)
    assert ours is not before[signal.SIGTERM]
    assert signal.getsignal(signal.SIGINT) is ours
    await second.start()
    assert signal.getsignal(signal.SIGTERM) is ours  # one handler for every live Runtime
    await first.shutdown()
    assert signal.getsignal(signal.SIGTERM) is ours  # the second still handles signals
    await second.shutdown()
    assert {sig: signal.getsignal(sig) for sig in before} == before


@pytest.mark.asyncio
async def test_a_runtime_without_handle_signals_installs_nothing() -> None:
    before = signal.getsignal(signal.SIGTERM)
    async with make(handle_signals=False):
        assert signal.getsignal(signal.SIGTERM) is before


@pytest.mark.asyncio
async def test_a_handler_replaced_after_start_warns_at_the_first_sse() -> None:
    before = signal.getsignal(signal.SIGTERM)
    rt = make()
    await rt.start()
    try:
        signal.signal(signal.SIGTERM, signal.SIG_DFL)  # a server that installed its own afterwards
        with pytest.warns(RuntimeWarning, match="handle_signals=True has no effect: the SIGTERM handler was replaced"):
            rt.sse("t-1")
        with warnings.catch_warnings():
            warnings.simplefilter("error")
            rt.sse("t-1")  # once
    finally:
        await rt.shutdown()
        signal.signal(signal.SIGTERM, before)


def test_a_runtime_started_off_the_main_thread_installs_nothing() -> None:
    before = signal.getsignal(signal.SIGTERM)
    seen: dict[str, Any] = {}

    def off_main() -> None:
        async def run() -> None:
            async with make():
                seen["during"] = signal.getsignal(signal.SIGTERM)

        asyncio.run(run())

    thread = threading.Thread(target=off_main)
    thread.start()
    thread.join(10)
    assert seen["during"] is before


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port: int = sock.getsockname()[1]
        return port


def test_sigterm_under_uvicorn_ends_open_streams_and_the_server_stops() -> None:
    port = free_port()
    process = subprocess.Popen(
        [sys.executable, "-m", "uvicorn", "support.sigapp:app", "--port", str(port), "--log-level", "warning"],
        cwd=Path(__file__).parent,
        env={**os.environ, "PYTHONPATH": str(Path(__file__).parent)},
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    try:
        assert process.stdout is not None
        assert process.stdout.readline().strip() == "started"
        for _ in range(200):
            try:
                connection = socket.create_connection(("127.0.0.1", port), timeout=5)
                break
            except OSError:
                time.sleep(0.02)
        else:
            raise AssertionError("the server did not listen")
        with connection:
            connection.sendall(b"GET /events HTTP/1.1\r\nHost: test\r\n\r\n")
            assert connection.recv(200).startswith(b"HTTP/1.1 200")  # the stream is open
            started = time.monotonic()
            process.send_signal(signal.SIGTERM)
            # uvicorn shuts down gracefully, then raises the signal it caught again: the exit is
            # SIGTERM's, after the lifespan ended.
            assert process.wait(timeout=3) in (0, -signal.SIGTERM)
            assert time.monotonic() - started < 3
        assert "stopped" in process.stdout.read()
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()
