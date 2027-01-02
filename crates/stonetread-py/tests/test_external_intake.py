"""Stable delivery IDs, public text cursors and plan lookup through the installed wheel."""
from __future__ import annotations

import asyncio
import json
from dataclasses import asdict, replace
from types import MappingProxyType
from typing import Any

import pytest

from stonetread import (
    agui,
    WorkerSettings,
    AcceptedMessage,
    Agent,
    Author,
    ExternalMessage,
    MemoryStore,
    Message,
    RunRef,
    Runtime,
    ToolCall,
)
from stonetread.errors import (
    InvalidArgumentError,
    InvalidIdError,
    RunNotFoundError,
    ThreadDeletedError,
    ThreadNotFoundError,
)
from stonetread.output import MAX_OUTPUT_PAGE_SCAN, OutputCursor, OutputMessage, OutputPage
from stonetread.store import MysqlStore
from stonetread.testing import Pause, Reply, ScriptedProvider, Text


def host(store: MemoryStore | MysqlStore, model: ScriptedProvider) -> Runtime:
    return Runtime(
        store=store, model_providers=[model], handle_signals=False, worker=WorkerSettings(flush_interval=0.001),
        agents=[Agent("assistant", model="scripted"), Agent("reviewer", model="scripted")],
    )


async def deliveries(left: MemoryStore | MysqlStore, right: MemoryStore | MysqlStore) -> None:
    model = ScriptedProvider([Text("first"), Text("source"), Text("thread")])
    event = ExternalMessage("jobs:api", "42", "list my tasks")
    owner = Author("user:sam", name="Original")
    async with asyncio.timeout(25), host(left, model) as first, host(right, model) as second:
        a, b = await asyncio.gather(
            first.accept_message("t", "assistant", event, by=owner),
            second.accept_message("t", "assistant", event, by=owner),
        )
        assert isinstance(a, AcceptedMessage)
        assert a.replayed != b.replayed
        assert a.message_seq == b.message_seq == 1
        assert a.run.run_ref == b.run.run_ref and a.run.run_id != event.request_key
        assert (await a.run.wait()).text == "first"
        assert await b.run.dispatch() is None
        await first.shutdown()
        replay = await second.accept_message("t", "assistant", event, by=Author("user:sam", name="New"))
        assert replay.replayed and replay.message_seq == 1
        assert replay.run.run_ref == a.run.run_ref
        for agent, by, attempted in [
            ("assistant", owner, replace(event, text="list my tasks ")),
            ("reviewer", owner, event), ("assistant", "user:other", event),
        ]:
            with pytest.raises(InvalidArgumentError):
                await second.accept_message("t", agent, attempted, by=by)
        [user, answer] = await second.stored_messages("t")
        assert user.author is not None and user.author.name == "Original"
        assert answer.text == "first"
        another = await second.accept_message(
            "t", "assistant", ExternalMessage("jobs", "api:42", event.text), by=owner,
        )
        assert not another.replayed and (await another.run.wait()).text == "source"
        scoped = await second.accept_message("other", "assistant", event, by=owner)
        assert not scoped.replayed and (await scoped.run.wait()).text == "thread"
    model.assert_done()


@pytest.mark.asyncio
async def test_memory_deliveries_replay_across_runtimes() -> None:
    store = MemoryStore()
    await deliveries(store, store)


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_mysql_deliveries_replay_across_pools(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    await deliveries(store, MysqlStore(mysql_url))


@pytest.mark.asyncio
async def test_invalid_external_keys_do_not_create_messages_or_call_the_model() -> None:
    model = ScriptedProvider()
    async with host(MemoryStore(), model) as rt:
        for source, key in [("", "42"), ("jobs", ""), ("jobs", "two words")]:
            with pytest.raises(InvalidIdError):
                await rt.accept_message("t", "assistant", ExternalMessage(source, key, "go"), by="user:sam")
        with pytest.raises(TypeError, match="ExternalMessage"):
            await rt.accept_message("t", "assistant", Message.user("go"), by="user:sam")  # type: ignore[arg-type]
        assert not await rt.stored_messages("t")
    model.assert_done()


async def absorption(store: MemoryStore | MysqlStore) -> None:
    pause = Pause()
    model = ScriptedProvider([Reply.text("busy").pause_after(0, pause), Text("shared")])
    async with asyncio.timeout(20), host(store, model) as rt:
        busy = await rt.run("t", "assistant", messages=[Message.user("hold", author="user:other")])
        try:
            await pause.entered()
            event = ExternalMessage("jobs", "1", "first")
            one = await rt.accept_message("t", "assistant", event, by="user:sam")
            two = await rt.accept_message("t", "assistant", replace(event, request_key="2", text="next"), by="user:sam")
            assert one.run.run_ref == two.run.run_ref
            assert one.message_seq < two.message_seq
        finally:
            pause.release()
        assert (await busy.wait()).text == "busy"
        assert (await two.run.wait()).text == "shared"
        replay = await rt.accept_message("t", "assistant", event, by="user:sam")
        assert replay.replayed and replay.run.run_ref == two.run.run_ref
    model.assert_done()


@pytest.mark.asyncio
async def test_memory_intake_tracks_the_absorbing_run() -> None:
    await absorption(MemoryStore())


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_mysql_intake_tracks_the_absorbing_run(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    await absorption(store)


async def output_pages(store: MemoryStore | MysqlStore) -> None:
    async with host(store, ScriptedProvider()) as rt:
        with pytest.raises(ThreadNotFoundError):
            await rt.read_output_page("missing")
        await rt.append("t", [
            Message.user("question"), replace(Message.assistant("hidden", id="hidden"), visible=False),
            replace(Message.assistant("partial"), incomplete=True), Message.reasoning("thought"),
            Message.assistant("  first\n", id="first"),
            replace(Message.assistant("second", id="second"), tool_calls=[ToolCall("c", "lookup", "{}")]),
        ])
        await rt.append("other", [Message.user("other room", id="first")])
        keys = [("t", "first"), ("other", "first"), ("t", "hidden"), ("t", "first"), ("other", "no")]
        [one, two, hidden, duplicate, missing] = await rt.public_messages(keys)
        assert one and one == duplicate and one.content == "  first\n"
        assert two and two.content == "other room"
        assert hidden is None and missing is None
        assert await rt.public_messages([]) == []
        with pytest.raises(InvalidArgumentError):
            await rt.public_messages([("t", "first")] * 101)
        empty = await rt.read_output_page("t", None, scan_limit=4)
        assert empty == OutputPage([], OutputCursor("t", 4, 6))
        assert empty.cursor.has_more()
        saved = OutputCursor(**json.loads(json.dumps(asdict(empty.cursor))))
        await rt.append("t", [Message.assistant("later", id="later")])
        first = await rt.read_output_page("t", saved)
        assert first.messages == [OutputMessage(5, "first", "  first\n"), OutputMessage(6, "second", "second")]
        assert not first.cursor.has_more() and first.cursor.through_seq == 6
        assert await rt.read_output_page("t", saved) == first
        fresh = await rt.read_output_page("t", first.cursor, 1)
        assert fresh == OutputPage([OutputMessage(7, "later", "later")], OutputCursor("t", 7, 7))
        assert await rt.read_output_page("t", fresh.cursor) == OutputPage([], fresh.cursor)
        for limit in [-1, 0, MAX_OUTPUT_PAGE_SCAN + 1]:
            with pytest.raises(InvalidArgumentError):
                await rt.read_output_page("t", scan_limit=limit)
        for cursor in [OutputCursor("other", 0, 1), OutputCursor("t", 6, 5), OutputCursor("t", 0, 8),
                       OutputCursor("t", -1, 0), OutputCursor("t", 0, 2 ** 64)]:
            with pytest.raises(InvalidArgumentError):
                await rt.read_output_page("t", cursor)
        with pytest.raises(TypeError):
            await rt.read_output_page("t", scan_limit=True)
        with pytest.raises(TypeError):
            await rt.read_output_page("t", OutputCursor("t", False, 2))
        with pytest.raises(TypeError):
            await rt.read_output_page("t", asdict(saved))  # type: ignore[arg-type]
        await rt.delete_thread("t")
        with pytest.raises(ThreadDeletedError):
            await rt.public_messages(keys)
        with pytest.raises(ThreadDeletedError):
            await rt.read_output_page("t", saved)


@pytest.mark.asyncio
async def test_durable_output_cursor_on_memory() -> None:
    await output_pages(MemoryStore())


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_durable_output_cursor_on_mysql(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    await output_pages(store)


@pytest.mark.asyncio
async def test_accept_agui_commits_once_without_a_stream() -> None:
    model = ScriptedProvider([Text("response")])
    body: dict[str, Any] = {
        "threadId": "t", "runId": "client", "messages": [{"id": "m", "role": "user", "content": "hi"}],
        "tools": [], "context": [], "forwardedProps": {}, "state": {},
    }
    async with asyncio.timeout(5), host(MemoryStore(), model) as rt:
        await agui.accept(rt, "t", "assistant", MappingProxyType(body), by="user:sam")
        await agui.accept(rt, "t", "assistant", json.dumps(body), by="user:sam")
        await agui.accept(rt, "t", "assistant", json.dumps(body).encode(), by="user:sam")
        async for event in agui.subscribe(rt, "t", beginning=True, until_idle=True):
            if event.event["type"] == "RUN_FINISHED" and (await rt.read_output_page("t")).messages:
                break
        [message] = (await rt.read_output_page("t")).messages
        assert message.text == "response"
        with pytest.raises(RunNotFoundError):
            await rt.run_handle(RunRef(None, "independent")).current_status()
        with pytest.raises(RunNotFoundError):
            await rt.run_handle(RunRef("t", "missing")).current_status()
        with pytest.raises(TypeError):
            rt.run_handle("bad-ref")  # type: ignore[arg-type]
    model.assert_done()
