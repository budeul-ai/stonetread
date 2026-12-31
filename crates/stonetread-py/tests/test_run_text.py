"""One exact run's text through Python, including reattachment from another worker."""

from __future__ import annotations

import asyncio
from dataclasses import replace

import pytest

from stonetread import (
    agui,
    WorkerSettings,
    Agent,
    Answer,
    Author,
    MemoryStore,
    Message,
    Runtime,
    tool,
)
from stonetread.agui import RunTextCursor, RunTextEvent
from stonetread.errors import InvalidArgumentError, ShutDownError, ThreadDeletedError
from stonetread.store import MysqlStore
from stonetread.testing import Call, Pause, Reply, ScriptedProvider, Text

pytestmark = pytest.mark.asyncio


def desk(store: MemoryStore | MysqlStore, model: ScriptedProvider, agent: Agent | None = None) -> Runtime:
    return Runtime(
        store=store, agents=[agent or Agent("desk", model="scripted")],
        model_providers=[model], worker=WorkerSettings(flush_interval=0.003), handle_signals=False,
    )


async def replay(writer: MemoryStore | MysqlStore, reader: MemoryStore | MysqlStore) -> None:
    pause = Pause()
    model = ScriptedProvider([Text("Earlier"), Reply(Text("Draft"), in_pieces=2).pause_after(1, pause)])
    async with asyncio.timeout(30), desk(writer, model) as rt, desk(reader, model) as observer:
        previous = await rt.run("room", "desk", requested_by="ann", messages=[Message.user("one")])
        assert (await previous.wait()).text == "Earlier"
        run = await rt.run("room", "desk", requested_by="ann", messages=[Message.user("two")])
        try:
            await pause.entered()
            await rt.append("room", [Message.user("unrelated", author="other")])
            failures = []
            for thread, key, by in [("room", run.run_id, "other"), ("room", "missing", "ann"), ("other", run.run_id, "ann")]:
                with pytest.raises(InvalidArgumentError) as caught:
                    await agui.subscribe_run_text(observer, thread, key, by=by).open()
                failures.append(str(caught.value))
            assert len(set(failures)) == 1
            current = await agui.subscribe_run_text(observer, "room", run.run_id, by=Author("ann", "Ann")).open()
            start, first = await anext(current), await anext(current)
            assert start.kind == "start" and start.cursor is not None
            assert first.kind == "delta" and first.delta == "Dr" and first.message_id == start.message_id
            cursor = first.cursor
            assert cursor is not None and cursor.seq > start.cursor.seq
            assert (cursor.thread_id, cursor.run_id) == ("room", run.run_id)
            await current.aclose()
            resume = await agui.subscribe_run_text(observer, "room", run.run_id, by="ann", after=cursor).open()
            assert await anext(resume) == RunTextEvent("start", message_id=start.message_id)
            with pytest.raises(TimeoutError):
                await asyncio.wait_for(anext(resume), 0.04)
        finally:
            pause.release()
        tail = [item async for item in resume]
        # A flush between "af" and "t" creates two durable deltas. Check the exact
        # text and replay from every saved position, including that boundary.
        *pieces, end, finished = tail
        assert all(item.kind == "delta" and item.delta for item in pieces)
        assert "".join(item.delta or "" for item in pieces) == "aft"
        assert end.kind == "end" and end.incomplete is False
        assert finished == RunTextEvent("finished", status="succeeded")
        assert (await run.wait()).text == "Draft"
        complete = [item async for item in agui.subscribe_run_text(rt, "room", run.run_id, by="ann")]
        assert complete == [start, first, *tail]
        assert all(item.message_id == start.message_id and item.cursor is not None for item in complete[:-1])
        positions = [item.cursor.seq for item in complete if item.cursor is not None]
        assert positions == sorted(set(positions))
        for i, piece in enumerate(pieces):
            rest = agui.subscribe_run_text(rt, "room", run.run_id, by="ann", after=piece.cursor)
            assert [item async for item in rest] == [
                RunTextEvent("start", message_id=start.message_id), *tail[i + 1:]
            ]
        assert [item async for item in agui.subscribe_run_text(rt, "room", run.run_id, by="ann", after=end.cursor)] == [finished]
        for bad in (replace(cursor, thread_id="other"), replace(cursor, run_id=previous.run_id),
                    replace(cursor, seq=0), replace(cursor, seq=2**64 - 1)):
            with pytest.raises(InvalidArgumentError):
                await agui.subscribe_run_text(rt, "room", run.run_id, by="ann", after=bad).open()
        assert len(model.requests) == 2
    model.assert_done()


async def test_replay_and_resume() -> None:
    store = MemoryStore()
    await replay(store, store)


@pytest.mark.mysql
async def test_replay_and_resume_mysql(mysql_url: str) -> None:
    writer = MysqlStore(mysql_url)
    await writer.migrate()
    await replay(writer, MysqlStore(mysql_url))


async def test_cursor_conversion() -> None:
    async with desk(MemoryStore(), ScriptedProvider()) as rt:
        with pytest.raises(TypeError, match="RunTextCursor"):
            agui.subscribe_run_text(rt, "room", "a", by="ann", after=1)  # type: ignore[arg-type]
        with pytest.raises(TypeError, match="seq"):
            agui.subscribe_run_text(rt, "room", "a", by="ann", after=RunTextCursor("room", "a", True))
        for seq in (-1, 2**64):
            with pytest.raises(InvalidArgumentError):
                agui.subscribe_run_text(rt, "room", "a", by="ann", after=RunTextCursor("room", "a", seq))


async def test_questions_end_the_run() -> None:
    calls: list[str] = []

    @tool(approval=True)
    async def lookup(item: str) -> str:
        """Look up a shelf."""
        calls.append(item)
        return "internal-result"

    model = ScriptedProvider([
        Reply(Call("lookup", {"item": "internal-input"}), reasoning="internal-reasoning"),
        Text("Ready"),
    ])
    agent = Agent("desk", model="scripted", tools=[lookup])
    async with asyncio.timeout(10), desk(MemoryStore(), model, agent) as rt:
        run = await rt.run("room", "desk", requested_by="ann", messages=[Message.user("Check")])
        question = (await run.wait()).interrupts[0]
        stopped = [RunTextEvent("finished", status="interrupted")]
        assert [item async for item in agui.subscribe_run_text(rt, "room", run.run_id, by="ann")] == stopped
        resumed = await run.answer([Answer.approve(question.id)], by="ann")
        assert resumed.run_id != run.run_id
        new = [item async for item in agui.subscribe_run_text(rt, "room", resumed.run_id, by="ann")]
        assert [item.delta for item in new if item.kind == "delta"] == ["Ready"]
        assert "internal-" not in repr(new)
        assert [item async for item in agui.subscribe_run_text(rt, "room", run.run_id, by="ann")] == stopped
        assert calls == ["internal-input"]
    model.assert_done()


async def test_aclose_ends_the_pending_read_without_stopping_the_run() -> None:
    pause = Pause()
    model = ScriptedProvider([Reply.text("Done").pause_after(0, pause)])
    async with asyncio.timeout(10), desk(MemoryStore(), model) as rt:
        run = await rt.run("room", "desk", requested_by="ann", messages=[Message.user("Check")])
        try:
            await pause.entered()
            stream = await agui.subscribe_run_text(rt, "room", run.run_id, by="ann").open()
            pending = asyncio.create_task(anext(stream))
            await asyncio.sleep(0)
            assert not pending.done()
            await asyncio.gather(stream.aclose(), stream.aclose())
            with pytest.raises(StopAsyncIteration):
                await pending
        finally:
            pause.release()
        assert (await run.wait()).text == "Done"
    model.assert_done()


async def test_deleted_and_shutdown() -> None:
    model = ScriptedProvider([Text("Complete"), Text("Also complete")])
    async with asyncio.timeout(10), desk(MemoryStore(), model) as rt:
        deleted = await rt.run("room", "desk", requested_by="ann", messages=[Message.user("Check")])
        await deleted.wait()
        open_stream = await agui.subscribe_run_text(rt, "room", deleted.run_id, by="ann").open()
        first = await anext(open_stream)
        resumed = await agui.subscribe_run_text(rt, "room", deleted.run_id, by="ann", after=first.cursor).open()
        await rt.delete_thread("room")
        with pytest.raises(ThreadDeletedError):
            await agui.subscribe_run_text(rt, "room", deleted.run_id, by="ann").open()
        for pending in (open_stream, resumed):
            with pytest.raises(ThreadDeletedError):
                await anext(pending)
            with pytest.raises(StopAsyncIteration):
                await anext(pending)
        run = await rt.run("next", "desk", requested_by="ann", messages=[Message.user("Check")])
        await run.wait()
        stream = await agui.subscribe_run_text(rt, "next", run.run_id, by="ann").open()
        await rt.shutdown()
        with pytest.raises(ShutDownError):
            await anext(stream)
        with pytest.raises(StopAsyncIteration):
            await anext(stream)
    model.assert_done()


async def test_cancelled_and_failed() -> None:
    pause = Pause()
    model = ScriptedProvider([Reply(Text("Pending"), in_pieces=2).pause_after(1, pause)])
    async with asyncio.timeout(15), desk(MemoryStore(), model) as rt:
        run = await rt.run("room", "desk", requested_by="ann", messages=[Message.user("Check")])
        try:
            await pause.entered()
            stream = agui.subscribe_run_text(rt, "room", run.run_id, by="ann")
            assert (await anext(stream)).kind == "start"
            assert (await anext(stream)).kind == "delta"
            await run.cancel()
        finally:
            pause.release()
        tail = [item async for item in stream]
        assert tail[0].kind == "end" and tail[0].incomplete is True
        assert tail[-1] == RunTextEvent("finished", status="cancelled")
        # An exhausted script fails the next run. Its internal error must stay private.
        failed = await rt.run("room", "desk", requested_by="ann", messages=[Message.user("Again")])
        assert [item async for item in agui.subscribe_run_text(rt, "room", failed.run_id, by="ann")] == [
            RunTextEvent("finished", status="failed")
        ]


async def test_merged() -> None:
    @tool
    def fetch() -> str:
        """Look up a catalogue entry."""
        return "internal"

    pause = Pause()
    model = ScriptedProvider([Reply(Call("fetch", {})).pause_after(0, pause), Text("Combined")])
    agent = Agent("desk", model="scripted", tools=[fetch])
    async with asyncio.timeout(15), desk(MemoryStore(), model, agent) as rt:
        first = await rt.run("room", "desk", requested_by="ann", messages=[Message.user("Check", author="ann")])
        try:
            await pause.entered()
            merged = await rt.run("room", "desk", requested_by="ann", messages=[Message.user("And summarize", author="ann")])
            events = await agui.subscribe_run_text(rt, "room", merged.run_id, by="ann").open()
        finally:
            pause.release()
        assert first.run_id != merged.run_id
        assert [item async for item in events] == [RunTextEvent("finished", status="merged")]
        assert (await merged.wait()).text == "Combined"
    model.assert_done()


async def test_no_requester() -> None:
    model = ScriptedProvider([Text("Private")])
    async with desk(MemoryStore(), model) as rt:
        run = await rt.run("room", "desk", messages=[Message.user("Read")])
        assert (await run.wait()).text == "Private"
        with pytest.raises(InvalidArgumentError):
            await agui.subscribe_run_text(rt, "room", run.run_id, by="ann").open()
    model.assert_done()


async def test_queued_cancellation() -> None:
    pause = Pause()
    model = ScriptedProvider([Reply.text("First").pause_after(0, pause)])
    async with asyncio.timeout(15), desk(MemoryStore(), model) as rt:
        first = await rt.run("room", "desk", requested_by="ann", messages=[Message.user("First")])
        try:
            await pause.entered()
            second = await rt.run("room", "desk", requested_by="ben", messages=[Message.user("Second")])
            stream = await agui.subscribe_run_text(rt, "room", second.run_id, by="ben").open()
            await second.cancel()
            assert [item async for item in stream] == [RunTextEvent("finished", status="cancelled")]
        finally:
            pause.release()
        assert (await first.wait()).text == "First"
    model.assert_done()


@pytest.mark.mysql
async def test_remote_deletion(mysql_url: str) -> None:
    writer = MysqlStore(mysql_url)
    await writer.migrate()
    model = ScriptedProvider([Text("Withdrawn")])
    async with asyncio.timeout(30), desk(writer, model) as rt, desk(MysqlStore(mysql_url), model) as reader:
        run = await rt.run("room", "desk", requested_by="ann", messages=[Message.user("Check")])
        await run.wait()
        original = await agui.subscribe_run_text(reader, "room", run.run_id, by="ann").open()
        start = await anext(original)
        assert start.cursor is not None
        resumed = await agui.subscribe_run_text(reader, "room", run.run_id, by="ann", after=start.cursor).open()
        pending = await agui.subscribe_run_text(reader, "room", run.run_id, by="ann").open()
        await rt.delete_thread("room")
        for stream in (resumed, pending):
            with pytest.raises(ThreadDeletedError):
                await anext(stream)
            with pytest.raises(StopAsyncIteration):
                await anext(stream)
        await original.aclose()
    model.assert_done()
