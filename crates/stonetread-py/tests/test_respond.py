"""The atomic single-agent path returns one open subscription, including on replay."""
import asyncio
import datetime
from collections import UserDict
from collections.abc import Callable, Mapping
from types import MappingProxyType
from typing import Any

import pytest

from stonetread import ExecutionLimits, WorkerSettings, Agent, MemoryStore, Runtime, tool, agui
from stonetread.agui import AguiRunOptions, ThreadSnapshot
from stonetread.errors import InvalidArgumentError, InvalidIdError
from stonetread.testing import Call, Pause, Reply, ScriptedProvider, Text
from support.sse import events as sse_events


@pytest.mark.asyncio
async def test_respond_replay_reads_the_same_committed_response() -> None:
    provider = ScriptedProvider([Text("hello")])
    request = {
        "threadId": "t", "runId": "client", "messages": [{"id": "m", "role": "user", "content": "hi"}],
        "tools": [], "context": [], "forwardedProps": {}, "state": {},
    }
    async with Runtime(store=MemoryStore(), model_providers=[provider], agents=[Agent("a", model="scripted")]) as rt:
        stream = await agui.respond(rt, "t", "a", request, by="user:1", after=0)
        assert [f.event["type"] async for f in stream][-1] == "RUN_FINISHED"
        replay = await agui.respond(rt, "t", "a", request, by="user:1", after=0)
        chunks = replay.as_sse()
        with pytest.raises(RuntimeError):
            replay.as_sse()
        assert b"RUN_FINISHED" in b"".join([chunk async for chunk in chunks])
        await chunks.aclose()
        stored = await rt.stored_messages("t")
        assert [m.content for m in stored] == ["hi", "hello"]
        assert all(m.created_at.tzinfo is datetime.timezone.utc for m in stored)
    provider.assert_done()


@pytest.mark.asyncio
async def test_respond_with_tracks_a_cursor_request_across_disconnect() -> None:
    pause = Pause()
    provider = ScriptedProvider([Reply.text("hello").pause_after(0, pause)])
    request = MappingProxyType({
        "threadId": "t", "runId": "client", "messages": [{"id": "m", "role": "user", "content": "hi"}],
        "tools": [], "context": [], "forwardedProps": {}, "state": {},
    })
    async with asyncio.timeout(10), Runtime(
        store=MemoryStore(), model_providers=[provider], agents=[Agent("a", model="scripted")],
    ) as rt:
        with pytest.raises(TypeError, match="AguiRunOptions"):
            await agui.respond_with(rt, "t", "a", request, by="user:1", options={})  # type: ignore[arg-type]
        with pytest.raises(TypeError, match="boolean"):
            await agui.respond_with(rt, "t", "a", request, by="user:1", after=True)
        with pytest.raises(InvalidArgumentError, match="threadId"):
            await agui.respond_with(rt, "other", "a", request, by="user:1", after=0)
        with pytest.raises(InvalidIdError):
            await agui.respond_with(rt, "t", "a", request, by="user:1", options=AguiRunOptions(starts_after="bad id"))
        assert not await rt.stored_messages("t") and not await rt.stored_messages("other")

        try:
            stream = await agui.respond_with(rt, "t", "a", request, by="user:1", after=0)
            await pause.entered()
            async for frame in stream:
                if frame.event.get("runId") == "client":
                    break
            else:
                pytest.fail("the reserved run never started")
            assert frame.event["type"] == "RUN_STARTED" and frame.seq is not None
            await stream.aclose()
            assert await agui.accept_with(rt, "t", "a", request, by="user:1") == ["client"]
            replay = await agui.respond_with(rt, "t", "a", request, by="user:1", after=frame.seq)
        finally:
            pause.release()
        events = sse_events(b"".join([chunk async for chunk in replay.as_sse()]).decode())
        assert events[0][1]["runId"] == events[-1][1]["runId"] == "client"
        assert events[-1][1]["type"] == "RUN_FINISHED"
        assert "".join(event.get("delta", "") for _, event in events) == "hello"
        assert len(provider.requests) == 1
    provider.assert_done()


@pytest.mark.asyncio
async def test_respond_run_replays_only_the_requested_unversioned_post() -> None:
    provider = ScriptedProvider([Text("one"), Text("two")])
    async with Runtime(store=MemoryStore(), model_providers=[provider], agents=[Agent("a", model="scripted")]) as rt:
        for run_id, expected in [("r1", "one"), ("r2", "two"), ("r1", "one")]:
            request = UserDict({
                "threadId": "t", "runId": run_id, "state": {}, "tools": [], "context": [], "forwardedProps": {},
                "messages": [{"id": f"m-{run_id}", "role": "user", "content": run_id}],
            })
            stream = await agui.respond_run(rt, "t", "a", request, by="user:1")
            events = [frame.event async for frame in stream]
            assert events[0]["type"] == "RUN_STARTED" and events[-1]["type"] == "RUN_FINISHED"
            assert events[0]["runId"] == events[-1]["runId"] == run_id
            assert "".join(e["delta"] for e in events if e["type"] == "TEXT_MESSAGE_CONTENT") == expected

        with pytest.raises(InvalidArgumentError, match="threadId"):
            await agui.respond_run(rt, "other", "a", request, by="user:1")
        with pytest.raises(InvalidArgumentError):
            await agui.respond_run(rt, "t", "a", {**request, "messages": [
                {"id": "extra", "role": "user", "content": "changed"},
            ]}, by="user:1")
        assert not await rt.stored_messages("other")
        assert [m.content for m in await rt.stored_messages("t")] == ["r1", "one", "r2", "two"]
    provider.assert_done()


@pytest.mark.asyncio
@pytest.mark.parametrize("mapping", [dict, UserDict, MappingProxyType])
async def test_public_agui_input_accepts_mappings(
    mapping: Callable[[dict[str, Any]], Mapping[str, Any]],
) -> None:
    provider = ScriptedProvider([Text("first"), Text("second")])
    body = {
        "threadId": "received", "runId": "client", "messages": [{"id": "m", "role": "user", "content": "hi"}],
        "tools": [], "context": [], "forwardedProps": {}, "state": MappingProxyType({"values": UserDict({"n": 1})}),
    }
    spec = {"name": "client", "description": "Runs on the client", "parameters": MappingProxyType({"type": "object"})}
    async with Runtime(store=MemoryStore(), model_providers=[provider], agents=[Agent("a", model="scripted")]) as rt:
        received = await agui.receive(rt, "received", mapping(body), by="user:1")
        assert [message.id for message in received.messages] == ["m"]
        run = await rt.run("received", "a", client_tools=[mapping(spec)])
        assert (await run.wait()).text == "first"
        assert "client" in provider.requests[0].tool_names

        response = await agui.respond(rt, "responded", "a", mapping({**body, "threadId": "responded"}), by="user:1", after=0)
        assert [frame.event["type"] async for frame in response][-1] == "RUN_FINISHED"
        snapshot: ThreadSnapshot = await agui.snapshot(rt, "responded")
        assert isinstance(snapshot, dict)
        assert snapshot["threadId"] == "responded"
        assert snapshot["pendingQuestions"] == []
        assert [message["content"] for message in snapshot["messages"]] == ["hi", "second"]

        with pytest.raises(TypeError, match=r"request\['state'\]"):
            await agui.receive(rt, "received", mapping({**body, "state": MappingProxyType({"invalid": object()})}), by="user:1")
        with pytest.raises(TypeError, match=r"client_tools\[0\]\['parameters'\]"):
            await rt.run("received", "a", client_tools=[mapping({**spec, "parameters": MappingProxyType({"invalid": object()})})])
    provider.assert_done()


@pytest.mark.asyncio
async def test_cancelled_frame_read_resumes_at_the_same_frame_and_close_releases_it() -> None:
    import asyncio

    from stonetread import Stream

    loop = asyncio.get_running_loop()
    first: asyncio.Future[int] = loop.create_future()
    second: asyncio.Future[int] = loop.create_future()
    started = asyncio.Event()
    reads = iter((first, second))

    def native_read() -> asyncio.Future[int]:
        started.set()
        return next(reads)

    async def native_close() -> None:
        second.set_exception(StopAsyncIteration())

    stream = Stream(native_read, native_close)
    waiter = asyncio.ensure_future(anext(stream))
    await started.wait()
    with pytest.raises(RuntimeError, match="already has a reader"):
        await anext(stream)
    first.set_result(1)
    waiter.cancel()
    with pytest.raises(asyncio.CancelledError):
        await waiter
    assert await anext(stream) == 1

    started.clear()
    waiter = asyncio.ensure_future(anext(stream))
    await started.wait()
    await stream.aclose()
    with pytest.raises(StopAsyncIteration):
        await waiter
    assert second.done()
    with pytest.raises(StopAsyncIteration):
        await anext(stream)


@pytest.mark.asyncio
async def test_foreign_loop_cannot_take_or_close_an_open_response() -> None:
    import asyncio

    provider = ScriptedProvider([Text("ok")])
    request = {
        "threadId": "t", "runId": "r", "messages": [{"id": "m", "role": "user", "content": "hi"}],
        "context": [], "tools": [], "state": {}, "forwardedProps": {},
    }
    async with Runtime(store=MemoryStore(), model_providers=[provider], agents=[Agent("a", model="scripted")]) as rt:
        stream = await agui.respond(rt, "t", "a", request, by="user:1", after=0)

        async def use_foreign_loop() -> None:
            with pytest.raises(RuntimeError, match="original event loop"):
                await anext(stream)
            with pytest.raises(RuntimeError, match="original event loop"):
                await stream.aclose()
            with pytest.raises(RuntimeError, match="original event loop"):
                stream.as_sse()

        await asyncio.to_thread(asyncio.run, use_foreign_loop())
        assert b"RUN_FINISHED" in b"".join([part async for part in stream.as_sse()])
    provider.assert_done()


@pytest.mark.asyncio
async def test_versioned_post_keeps_the_sdk_run_identity_and_readiness() -> None:
    runtime = Runtime(
        store=MemoryStore(), model_providers=[ScriptedProvider([Text("hello")])],
        agents=[Agent("a", model="scripted")], worker=WorkerSettings(store_write_timeout=5, store_retry_for=2),
        limits=ExecutionLimits(max_parallel_tools=2), retired_observers=["old-feed"],
    )
    assert not runtime.is_ready()
    async with runtime:
        assert runtime.is_ready()
        status = await runtime.worker_status()
        assert status.ready and status.held_runs == 0 and status.tail_read_retries == 0
        assert await runtime.prune_history(max_rows=1) == 0
        body = {"threadId": "t", "runId": "sdk-1", "protocolVersion": "1.0",
                "messages": [{"id": "user-1", "role": "user", "content": "hi"}],
                "tools": [], "context": [], "forwardedProps": {}, "state": {}}
        for wire_id in ("sdk-1", "sdk-1", "sdk-2"):
            body["runId"] = wire_id
            stream = await agui.respond(runtime, "t", "a", body, by="user:1")
            frames = [frame.event async for frame in stream]
            assert frames[0]["runId"] == frames[-1]["runId"] == wire_id
            assert frames[-1]["type"] == "RUN_FINISHED"
    assert not runtime.is_ready()


@pytest.mark.asyncio
async def test_queued_post_replays_the_open_card_even_after_approval() -> None:
    @tool(approval=True)
    async def send() -> str:
        """Send after approval."""
        return "done"

    provider = ScriptedProvider([Call("send"), Text("sent")])
    async with Runtime(store=MemoryStore(), model_providers=[provider], agents=[
        Agent("a", model="scripted", tools=[send])
    ]) as rt:
        async def post(run: str, count: int, resume: list[dict[str, Any]]) -> list[dict[str, Any]]:
            stream = await agui.respond_run(rt, "t", "a", {
                "threadId": "t", "runId": run, "protocolVersion": "1.0", "resume": resume,
                "state": {}, "tools": [], "context": [], "forwardedProps": {},
                "messages": [{"role": "user", "id": str(n), "content": f"action {n}"} for n in range(count)],
            }, by="user:1")
            return [f.event async for f in stream]

        async with asyncio.timeout(10):
            first = await post("first", 1, [])
            card = first[-1]["outcome"]["interrupts"][0]["id"]
            skip = [{"interruptId": card, "status": "cancelled"}]
            blocked = await post("waiting", 2, skip)
            assert blocked[-1]["outcome"]["interrupts"][0]["id"] == card
            answered = await post("answer", 2, [
                {"interruptId": card, "status": "resolved", "payload": {"approved": True}}
            ])
            assert any(e.get("delta") == "sent" for e in answered)
            assert await post("waiting", 2, skip) == blocked
    provider.assert_done()


@pytest.mark.asyncio
async def test_reconnecting_after_a_client_result_replays_the_answer_once() -> None:
    provider = ScriptedProvider([Call("screen"), Text("continued")])
    async with asyncio.timeout(10), Runtime(
        store=MemoryStore(), model_providers=[provider], agents=[Agent("a", model="scripted")]
    ) as rt:
        async def post(run: str, message: dict[str, str]) -> list[dict[str, Any]]:
            stream = await agui.respond_run(rt, "t", "a", {
                "threadId": "t", "runId": run, "protocolVersion": "1.0", "messages": [message],
                "tools": [{"name": "screen", "description": "Read the screen.", "parameters": {"type": "object"}}],
                "context": [], "forwardedProps": {}, "state": {},
            }, by="user:1")
            return [f.event async for f in stream]

        question = {"role": "user", "id": "m", "content": "read"}
        first = await post("initial", question)
        [call_id] = first[-1]["outcome"]["pendingToolCallIds"]
        await post("result", {"role": "tool", "id": "answer", "toolCallId": call_id, "content": "blue"})
        replay = await post("reconnect", question)
        assert "".join(e["delta"] for e in replay if e["type"] == "TEXT_MESSAGE_CONTENT") == "continued"
        assert replay[-1]["outcome"] == {"type": "success"}
        assert await post("initial", question) == first
        assert await post("reconnect", question) == replay
    provider.assert_done()
