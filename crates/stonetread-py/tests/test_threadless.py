"""Independent wiki jobs through the public Python API and both built-in stores."""

from __future__ import annotations

import asyncio
import os
import signal
import subprocess
import sys
from collections.abc import Sequence
from pathlib import Path
from urllib.parse import urlsplit

import pytest

from stonetread import (
    agui,
    WorkerSettings,
    Agent,
    Answer,
    FinishedRun,
    MemoryStore,
    Message,
    RecentRuns,
    RunRef,
    RunResult,
    RunStart,
    Runtime,
    ToolContext,
    tool,
)
from stonetread.errors import InvalidArgumentError, RunNotFoundError
from stonetread.store import MysqlStore
from stonetread.testing import Call, Pause, Reply, ScriptedProvider, Text, observers_delivered


async def draft_wiki(
    runtime: Runtime, wiki_writer: Agent, source_messages: Sequence[Message], revision_id: str
) -> RunResult:
    run = await runtime.run(
        agent=wiki_writer.key,
        threadless=True,
        messages=source_messages,
        run_id=revision_id,
    )
    result = await run.wait()
    return result


def runtime(store: MemoryStore | MysqlStore, model: ScriptedProvider, agent: Agent) -> Runtime:
    return Runtime(store=store, model_providers=[model], agents=[agent], handle_signals=False,
                   worker=WorkerSettings(flush_interval=0.001))


@pytest.mark.asyncio
async def test_explicit_scope_and_conversation_only_options() -> None:
    model = ScriptedProvider()
    async with runtime(MemoryStore(), model, Agent("a", model="scripted")) as rt:
        with pytest.raises(TypeError, match="thread"):
            await rt.run(agent="a")
        with pytest.raises(TypeError, match="thread"):
            await rt.run("chat", "a", threadless=True)
        with pytest.raises(InvalidArgumentError):
            await rt.run(agent="a", threadless=True, starts_after="other")
        with pytest.raises(InvalidArgumentError):
            await rt.run(agent="a", threadless=True, client_tools=[
                {"name": "display", "description": "Display text.", "parameters": {"type": "object"}}
            ])
    model.assert_done()


async def reconnect_and_retry(first: MemoryStore | MysqlStore, second: MemoryStore | MysqlStore) -> None:
    writer = Agent("wiki", model="scripted", context_sources=[RecentRuns(threads=["revision-1"], limit=10)])
    model = ScriptedProvider([Text("conversation response"), Text("wiki draft")])
    async with runtime(first, model, writer) as a:
        # Thread IDs and run IDs belong to separate namespaces, even with identical text.
        conversational = await a.run("revision-1", "wiki", messages=[Message.user("chat transcript")],
                                     run_id="revision-1")
        assert (await conversational.wait()).text == "conversation response"
        assert (await draft_wiki(a, writer, [Message.user("private sources")], "revision-1")).text == "wiki draft"
        assert "private sources" in model.requests[-1].messages[-1].text
        assert all("chat transcript" not in m.text and "conversation response" not in m.text
                   for m in model.requests[-1].messages)
        transcripts = [m.content for m in await a.stored_messages("revision-1")]
        assert "wiki draft" not in transcripts and "private sources" not in transcripts
        assert [summary.thread_id for summary in await a.run_summaries()] == ["revision-1"]
    model.assert_done()

    idle = ScriptedProvider()
    async with runtime(second, idle, writer) as b:
        handle = b.run_handle(RunRef(None, "revision-1"))
        assert handle.thread_id is None and handle.run_ref == RunRef(None, "revision-1")
        assert "thread_id=None" in repr(handle)
        assert await handle.dispatch() is None
        assert await handle.current_status() == "succeeded"
        assert (await handle.wait()).text == "wiki draft"
        # A fresh Message.user() generates a fresh delivery ID on retransmission.
        assert (await draft_wiki(b, writer, [Message.user("private sources")], "revision-1")).text == "wiki draft"
        with pytest.raises(InvalidArgumentError):
            await draft_wiki(b, writer, [Message.user("changed sources")], "revision-1")
        named = b.run_handle(RunRef("revision-1", "revision-1"))
        assert named.thread_id == "revision-1" and (await named.wait()).text == "conversation response"
        with pytest.raises(RunNotFoundError):
            await b.run_handle(RunRef(None, "unknown")).current_status()
        assert await b.last_event_seq("unknown") == 0
    idle.assert_done()


@pytest.mark.asyncio
async def test_memory_reconnects_and_deduplicates_after_worker_replacement() -> None:
    store = MemoryStore()
    await reconnect_and_retry(store, store)


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_mysql_reconnects_and_deduplicates_after_worker_replacement(mysql_url: str) -> None:
    first = MysqlStore(mysql_url)
    await first.migrate()
    await reconnect_and_retry(first, MysqlStore(mysql_url))
    assert conversation_count(mysql_url) == 1  # The explicitly created conversation.


def conversation_count(mysql_url: str) -> int:
    import pymysql  # type: ignore[import-untyped]

    parts = urlsplit(mysql_url)
    with pymysql.connect(host=parts.hostname, port=parts.port or 3306, user=parts.username,
                         password=parts.password, database=parts.path.lstrip("/")) as connection:
        with connection.cursor() as cursor:
            cursor.execute("SELECT COUNT(*) FROM st_threads")
            return int(cursor.fetchone()[0])


async def parallel_and_cancel(first: MemoryStore | MysqlStore, second: MemoryStore | MysqlStore) -> None:
    pause = Pause()
    model = ScriptedProvider([Reply.text("held").pause_after(0, pause), Text("independent result")])
    agent = Agent("wiki", model="scripted")
    async with runtime(first, model, agent) as a, runtime(second, model, agent) as b:
        async with asyncio.timeout(15):
            held = await a.run(agent="wiki", threadless=True, messages=[Message.user("first")])
            try:
                await pause.entered()
                other = await a.run(agent="wiki", threadless=True, messages=[Message.user("second")])
                assert other.run_id != held.run_id and other.thread_id is None
                assert (await other.wait()).text == "independent result"
                assert all("first" not in m.text for m in model.requests[-1].messages)
                remote = b.run_handle(held.run_ref)
                assert await remote.current_status() == "running"
                replay = await b.run(agent="wiki", threadless=True, run_id=held.run_id,
                                     messages=[Message.user("first")])
                assert replay.run_ref == held.run_ref
                await remote.cancel()
                assert (await remote.wait()).outcome == "cancelled"
            finally:
                pause.release()
    model.assert_done()


@pytest.mark.asyncio
async def test_memory_runs_in_parallel_and_cancels_from_another_runtime() -> None:
    store = MemoryStore()
    await parallel_and_cancel(store, store)


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_mysql_runs_in_parallel_and_cancels_from_another_runtime(mysql_url: str) -> None:
    first = MysqlStore(mysql_url)
    await first.migrate()
    await parallel_and_cancel(first, MysqlStore(mysql_url))
    assert conversation_count(mysql_url) == 0


async def approve_after_shutdown(first: MemoryStore | MysqlStore, second: MemoryStore | MysqlStore) -> None:
    starts: list[RunStart] = []
    finished: list[FinishedRun] = []
    calls: list[str] = []

    @tool(approval=True)
    async def publish(ctx: ToolContext) -> str:
        """Publish a wiki revision."""
        assert ctx.thread_id is None
        assert "thread_id=None" in repr(ctx)
        calls.append(ctx.run_id)
        return "published once"

    async def resolver(start: RunStart) -> Agent:
        starts.append(start)
        return Agent(start.agent, model="scripted", tools=[publish])

    async def observer(rt: Runtime, run: FinishedRun) -> None:
        finished.append(run)

    def worker(store: MemoryStore | MysqlStore, model: ScriptedProvider) -> Runtime:
        return Runtime(store=store, model_providers=[model], agent_resolver=resolver,
                       observers={"audit": observer}, handle_signals=False, worker=WorkerSettings(flush_interval=0.001))

    initial = ScriptedProvider([Call("publish", {})])
    async with worker(first, initial) as a:
        root = await a.run(agent="writer", threadless=True, messages=[Message.user("wiki sources")],
                           run_id="publication", requested_by="editor")
        interrupted = await root.wait()
        assert interrupted.outcome == "interrupted" and not calls
        await observers_delivered(a)
    initial.assert_done()

    resumed = ScriptedProvider([Text("wiki is ready")])
    async with worker(second, resumed) as b:
        reopened = b.run_handle(root.run_ref)
        replay = await b.run(agent="writer", threadless=True, messages=[Message.user("wiki sources")],
                             run_id=root.run_id, requested_by="editor")
        assert replay.run_ref == reopened.run_ref and (await replay.wait()).outcome == "interrupted"
        child = await reopened.answer([Answer.approve(interrupted.interrupts[0].id)], by="editor")
        assert child.thread_id is None
        assert child.run_ref == RunRef(None, child.run_id, root.run_id)
        assert (await child.wait()).text == "wiki is ready"
        durable = b.run_handle(child.run_ref)
        assert durable.run_ref == child.run_ref and (await durable.wait()).text == "wiki is ready"
        progress = await reopened.progress(by="editor")
        assert progress.origin == root.run_ref and progress.current.run_ref == durable.run_ref
        await observers_delivered(b)
        assert len(calls) == 1 and all(s.thread_id is None for s in starts)
        assert {r.run_id for r in finished} == {root.run_id, child.run_id}
        for r in finished:
            assert r.thread_id is None and (r.run_summary is None or r.run_summary.thread_id is None)
            assert r.root_run_id == (root.run_id if r.run_id == child.run_id else None)
        assert "published once" in [m.text for m in resumed.requests[0].messages if m.role == "tool"]
        assert (await agui.snapshot(b, root.run_id))["messages"] == []
        assert await b.last_event_seq(root.run_id) == 0
    resumed.assert_done()


@pytest.mark.asyncio
async def test_memory_reconnects_approval_and_continuation() -> None:
    store = MemoryStore()
    await approve_after_shutdown(store, store)


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_mysql_reconnects_approval_and_continuation(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    await approve_after_shutdown(store, MysqlStore(mysql_url))
    assert conversation_count(mysql_url) == 0


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_mysql_reclaims_a_dead_process_without_repeating_a_finished_tool(
    mysql_url: str, tmp_path: Path
) -> None:
    await MysqlStore(mysql_url).migrate()
    publications = tmp_path / "publications"
    for mode in ("original", "successor"):
        worker = await asyncio.to_thread(
            subprocess.run, [sys.executable, "-m", "support.threadless_worker", mode, str(publications)],
            cwd=Path(__file__).parent, env={**os.environ, "TEST_DATABASE": mysql_url},
            capture_output=True, text=True, timeout=55,
        )
        if mode == "original":
            assert worker.returncode == -signal.SIGKILL, worker.stdout + worker.stderr
            assert "tool result committed" in worker.stdout
        else:
            assert worker.returncode == 0, worker.stdout + worker.stderr
    assert publications.read_text().splitlines() == ["revision-4"]
    assert conversation_count(mysql_url) == 0
