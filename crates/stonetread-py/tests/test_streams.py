"""The eager subscription and the handoff from a native read to its Python waiter."""

from __future__ import annotations

import asyncio
import weakref
from collections.abc import Callable
from typing import Any

import pytest

from stonetread import WorkerSettings, Agent, MemoryStore, Message, Runtime, Stream, agui
from stonetread.agui import Frame, ThreadUpdated, last_event_id
from stonetread.errors import ShutDownError, ThreadDeletedError
from stonetread import _invoke
from stonetread.testing import ScriptedProvider, Text

from support import sse


class Delivery:
    """Pause one native outcome after Rust has finished, before asyncio resolves its future."""

    def __init__(self, monkeypatch: pytest.MonkeyPatch, matches: Callable[[Any], bool]) -> None:
        self.arrived = asyncio.Event()
        self._delivery: tuple[Callable[[Any], None], Any] | None = None

        def capture(complete: Callable[[Any], None], value: Any) -> None:
            if not self.arrived.is_set() and matches(value):
                self._delivery = (complete, value)
                self.arrived.set()
            else:
                complete(value)

        class Paused(asyncio.Future[Any]):
            def set_result(self, value: Any) -> None:
                capture(super().set_result, value)

            def set_exception(self, error: Any) -> None:
                capture(super().set_exception, error)

        monkeypatch.setattr(
            _invoke.CompletionLoop, "create_future", lambda target: _invoke.Completion(Paused(loop=target.loop))
        )

    def send(self) -> Any:
        delivery, self._delivery = self._delivery, None
        assert delivery is not None
        complete, value = delivery
        complete(value)
        return value


def runtime(model: ScriptedProvider | None = None) -> Runtime:
    return Runtime(
        store=MemoryStore(),
        model_providers=[model if model is not None else ScriptedProvider()],
        agents=[Agent("assistant", model="scripted")],
        worker=WorkerSettings(flush_interval=0.001),
        handle_signals=False,
    )


@pytest.mark.asyncio
async def test_eager_open_is_shared_by_open_waiters_and_first_read(monkeypatch: pytest.MonkeyPatch) -> None:
    async with runtime() as rt, asyncio.timeout(5):
        opening = Delivery(monkeypatch, lambda value: value is None)
        stream = agui.subscribe(rt, "thread")
        await opening.arrived.wait()  # Nobody has yet called open() or anext().
        cancelled = asyncio.create_task(stream.open())
        opened = asyncio.create_task(stream.open())
        first = asyncio.create_task(anext(stream))
        await asyncio.sleep(0)
        assert not opened.done() and not first.done()
        with pytest.raises(RuntimeError, match="already has a reader"):
            await anext(stream)
        cancelled.cancel()
        with pytest.raises(asyncio.CancelledError):
            await cancelled
        opening.send()
        assert await opened is stream
        assert (await first).event["type"] == "RUN_STARTED"
        assert await stream.open() is stream
        await stream.aclose()


@pytest.mark.asyncio
async def test_close_releases_a_stream_before_registration_is_delivered(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    async with runtime() as rt, asyncio.timeout(5):
        opening = Delivery(monkeypatch, lambda value: value is None)
        stream = agui.watch(rt, ["thread"])
        await opening.arrived.wait()
        waiter = asyncio.create_task(stream.open())
        await asyncio.sleep(0)
        await asyncio.gather(stream.aclose(), stream.aclose())
        opening.send()
        with pytest.raises(RuntimeError, match="closed"):
            await waiter
        with pytest.raises(StopAsyncIteration):
            await anext(stream)


@pytest.mark.asyncio
async def test_aclose_ends_an_active_watch_read() -> None:
    async with runtime() as rt, asyncio.timeout(5):
        watch = await agui.watch(rt, []).open()
        reader = asyncio.create_task(anext(watch))
        await asyncio.sleep(0)
        assert not reader.done()
        await watch.aclose()
        with pytest.raises(StopAsyncIteration):
            await reader
        with pytest.raises(StopAsyncIteration):
            await anext(watch)


@pytest.mark.asyncio
@pytest.mark.parametrize("end", ["close", "shutdown", "deleted"])
async def test_cancelled_waiter_does_not_report_the_stream_outcome_to_the_loop(
    monkeypatch: pytest.MonkeyPatch, end: str,
) -> None:
    waiter: asyncio.Task[Any]
    loop = asyncio.get_running_loop()
    errors: list[dict[str, Any]] = []
    previous = loop.get_exception_handler()
    loop.set_exception_handler(lambda _loop, context: errors.append(context))
    try:
        async with runtime() as rt, asyncio.timeout(5):
            if end == "deleted":
                await rt.append("thread", [Message.user("hello")])
                await rt.delete_thread("thread")
                delivery = Delivery(monkeypatch, lambda value: isinstance(value, ThreadDeletedError))
                stream = agui.sse(rt, "thread")
                waiter = asyncio.create_task(stream.open())
                await delivery.arrived.wait()
            else:
                watch = await agui.watch(rt, []).open()
                delivery = Delivery(monkeypatch, lambda value: isinstance(value, (ShutDownError, StopAsyncIteration)))
                waiter = asyncio.create_task(anext(watch))
            await asyncio.sleep(0)
            assert not waiter.done()
            waiter.cancel()
            with pytest.raises(asyncio.CancelledError):
                await waiter
            if end == "shutdown":
                await rt.shutdown()
            elif end == "close":
                await watch.aclose()
            await delivery.arrived.wait()
            delivery.send()
            await asyncio.sleep(0)
            if end == "deleted":
                with pytest.raises(ThreadDeletedError):
                    await stream.open()
                await stream.aclose()
            else:
                if end == "shutdown":
                    with pytest.raises(ShutDownError):
                        await anext(watch)
                with pytest.raises(StopAsyncIteration):
                    await anext(watch)
            assert errors == []
    finally:
        loop.set_exception_handler(previous)


@pytest.mark.asyncio
async def test_dropping_an_eager_stream_does_not_leave_an_unhandled_open_error(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    async with runtime() as rt, asyncio.timeout(5):
        await rt.append("thread", [Message.user("hello")])
        await rt.delete_thread("thread")
        loop = asyncio.get_running_loop()
        errors: list[dict[str, Any]] = []
        previous = loop.get_exception_handler()
        loop.set_exception_handler(lambda _loop, context: errors.append(context))
        try:
            opening = Delivery(monkeypatch, lambda value: isinstance(value, ThreadDeletedError))
            stream = agui.sse(rt, "thread")
            await opening.arrived.wait()
            ref = weakref.ref(stream)
            del stream
            assert ref() is None
            opening.send()
            await asyncio.sleep(0)
            assert errors == []
        finally:
            loop.set_exception_handler(previous)


@pytest.mark.asyncio
@pytest.mark.parametrize("wire", ["frames", "sse"])
async def test_cancel_after_native_read_keeps_the_frame_and_shutdown_cursor(
    monkeypatch: pytest.MonkeyPatch, wire: str,
) -> None:
    async with runtime(ScriptedProvider([Text("hello")])) as rt, asyncio.timeout(5):
        stream: Stream[Frame] | Stream[bytes] = (
            agui.subscribe(rt, "thread", beginning=True) if wire == "frames"
            else agui.sse(rt, "thread", beginning=True)
        )
        await stream.open()
        run = await rt.run("thread", "assistant")
        await run.wait()

        def frame(item: Frame | bytes) -> tuple[int | None, dict[str, Any]]:
            if isinstance(item, Frame):
                return item.seq, item.event
            decoded = sse.events(item.decode())
            assert len(decoded) == 1, "one native read must hand over exactly one SSE item"
            return decoded[0]

        delivery = Delivery(monkeypatch, lambda value: isinstance(value, (Frame, bytes)))
        waiter = asyncio.create_task(anext(stream))
        await delivery.arrived.wait()
        waiter.cancel()
        with pytest.raises(asyncio.CancelledError):
            await waiter
        await rt.shutdown()
        delivered = delivery.send()
        item = await stream.__anext__()
        assert item == delivered
        seq, started = frame(item)
        assert started["type"] == "RUN_STARTED"
        assert seq is not None and seq < await rt.last_event_seq("thread")
        closing_seq, closing = frame(await stream.__anext__())
        assert closing_seq == seq
        assert closing["name"] == "stonetread.closing"
        assert closing["value"] == {"reason": "shutdown", "lastEventSeq": seq}
        with pytest.raises(StopAsyncIteration):
            await anext(stream)


@pytest.mark.asyncio
async def test_shutdown_during_catch_up_uses_the_registered_cursor(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    async with runtime() as rt, asyncio.timeout(5):
        await rt.append("thread", [Message.user("before opening")])
        before = await rt.last_event_seq("thread")
        stream = await agui.subscribe(rt, "thread").open()
        await rt.append("thread", [Message.user("after opening")])
        assert await rt.last_event_seq("thread") > before

        delivery = Delivery(monkeypatch, lambda value: isinstance(value, Frame))
        waiter = asyncio.create_task(anext(stream))
        await delivery.arrived.wait()
        waiter.cancel()
        with pytest.raises(asyncio.CancelledError):
            await waiter
        await rt.shutdown()
        first = delivery.send()
        assert first == await anext(stream)
        assert first.event["type"] == "RUN_STARTED" and first.seq is None
        rest = [frame async for frame in stream]
        assert [frame.event["type"] for frame in rest] == [
            "MESSAGES_SNAPSHOT", "STATE_SNAPSHOT", "RUN_FINISHED",
            "RUN_STARTED", "CUSTOM", "RUN_FINISHED",
        ]
        assert [message["content"] for message in rest[0].event["messages"]] == ["before opening"]
        assert [frame.seq for frame in rest] == [None, None, before, None, None, before]
        closing = rest[-2]
        assert closing.event["name"] == "stonetread.closing"
        assert closing.event["value"] == {"reason": "shutdown", "lastEventSeq": before}


@pytest.mark.asyncio
async def test_deleted_frame_preserves_the_pending_item_and_last_cursor(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    async with runtime(ScriptedProvider([Text("hello")])) as rt, asyncio.timeout(5):
        stream = await agui.subscribe(rt, "thread", beginning=True).open()
        run = await rt.run("thread", "assistant")
        await run.wait()
        delivery = Delivery(monkeypatch, lambda value: isinstance(value, Frame))
        waiter = asyncio.create_task(anext(stream))
        await delivery.arrived.wait()
        waiter.cancel()
        with pytest.raises(asyncio.CancelledError):
            await waiter
        await rt.delete_thread("thread")
        first = delivery.send()
        assert await anext(stream) == first

        last = first.seq
        assert last is not None
        closing = []
        async for item in stream:
            if item.event.get("name") == "stonetread.closing":
                closing.append(item.event["value"])
                assert item.seq is None or item.seq == last
            elif item.seq is not None and not closing:
                assert item.seq == last + 1
                last = item.seq
        assert closing == [{"reason": "thread_deleted", "lastEventSeq": last}]


@pytest.mark.asyncio
async def test_cancelled_watch_read_precedes_one_final_deletion(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    async with runtime() as rt, asyncio.timeout(5):
        watch = await agui.watch(rt, ["one", "one", "two"]).open()
        await rt.append("one", [Message.user("hello")])
        delivery = Delivery(monkeypatch, lambda value: isinstance(value, ThreadUpdated))
        waiter = asyncio.create_task(anext(watch))
        await delivery.arrived.wait()
        waiter.cancel()
        with pytest.raises(asyncio.CancelledError):
            await waiter
        await rt.delete_thread("one")
        delivered = delivery.send()
        updated = await anext(watch)
        assert updated == delivered and updated.thread_id == "one" and not updated.deleted
        deleted = await anext(watch)
        assert deleted.thread_id == "one" and deleted.deleted
        assert deleted.last_event_seq >= updated.last_event_seq
        await rt.append("two", [Message.user("hello again")])
        assert (await anext(watch)).thread_id == "two"
        await rt.shutdown()
        with pytest.raises(ShutDownError):
            await anext(watch)
        with pytest.raises(StopAsyncIteration):
            await anext(watch)


@pytest.mark.asyncio
async def test_sse_sends_a_keep_alive_comment_then_resumes_reading() -> None:
    async with runtime() as rt, asyncio.timeout(25):
        stream = await agui.sse(rt, "thread", beginning=True).open()
        assert await anext(stream) == b": keep-alive\n\n"
        await rt.append("thread", [Message.user("hello")])
        assert sse.events((await anext(stream)).decode())[0][0] == 1
        await stream.aclose()


@pytest.mark.parametrize(("header", "expected"), [
    (None, None),
    ("", None),
    ("\t 0 \t", 0),
    (b"0017", 17),
    ("18446744073709551615", 2**64 - 1),
    ("18446744073709551616", None),
    ("+1", None),
    ("-1", None),
    ("1 2", None),
    ("\n1", None),
    ("１", None),
    ("\ud800", None),
    (b"\xff", None),
    ("0" * 5000 + "3", 3),
    ("9" * 5000, None),
])
def test_last_event_id_matches_rust_header_rules(header: str | bytes | None, expected: int | None) -> None:
    assert last_event_id(header) == expected
