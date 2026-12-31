"""Requester-scoped token accounting and tracked AG-UI admission via the Python facade."""

from __future__ import annotations

import asyncio
import json
from types import MappingProxyType
from typing import Any

import pytest

from stonetread import (
    agui,
    WorkerSettings,
    Agent,
    Author,
    Collaboration,
    MemoryStore,
    Message,
    OutputSpeed,
    RunUsage,
    RunRef,
    Runtime,
    Skill,
    Subagent,
    TaskUsage,
    ThreadUsage,
    Usage,
)
from stonetread.agui import AguiRunOptions
from stonetread.errors import InvalidArgumentError, InvalidIdError, RunNotFoundError
from stonetread.store import MysqlStore
from stonetread.testing import Call, Pause, Reply, ScriptedProvider, Text


async def tracked_admission(store: MemoryStore | MysqlStore) -> None:
    model = ScriptedProvider([Text("Summary.")])
    agent = Agent("lead", model="scripted", skills=[Skill("brief", "Summarize.", "Always cite the ledger.")])
    request: dict[str, Any] = {
        "protocolVersion": "1.0", "threadId": "t", "runId": "client-run",
        "messages": [{"id": "m1", "role": "user", "content": "Summarize."}],
        "tools": [{"name": "pick_date", "description": "Pick a date.", "parameters": {"type": "object"}}],
        "context": [], "forwardedProps": {}, "state": {},
    }
    owner = Author("user:sam")
    skills = ["brief", "brief"]
    options = AguiRunOptions(skills=skills, output_speed=OutputSpeed.unlimited())
    skills.clear()
    assert options.skills == ("brief",)
    with pytest.raises(TypeError, match="skills"):
        AguiRunOptions(skills="brief")
    async with asyncio.timeout(10), Runtime(
        store=store, model_providers=[model], agents=[agent], worker=WorkerSettings(flush_interval=0.002),
    ) as rt:
        with pytest.raises(InvalidArgumentError):
            await agui.accept_with(rt, "other", "lead", request, by=owner, options=options)
        with pytest.raises(InvalidIdError):
            await agui.accept_with(rt, "t", "lead", request, by=owner, options=AguiRunOptions(starts_after="bad id"))
        assert await rt.stored_messages("t") == []
        ids = await agui.accept_with(rt, "t", "lead", MappingProxyType(request), by=owner, options=options)
        assert ids == ["client-run"]
        for body in (json.dumps(request), json.dumps(request).encode()):
            assert await agui.accept_with(rt, "t", "lead", body, by=owner, options=options) == ids
        result = await rt.run_handle(RunRef("t", ids[0])).wait()
        assert result.text == "Summary."
        for after, body in ((None, json.dumps(request)), (0, json.dumps(request).encode())):
            stream = await agui.respond_with(rt, "t", "lead", body, by=owner, after=after, options=options)
            frames = [frame async for frame in stream]
            assert frames[-1].event["type"] == "RUN_FINISHED"
            assert frames[-1].event["runId"] == ids[0]
            assert (frames[-1].seq is None) == (after is None)
            assert "".join(f.event.get("delta", "") for f in frames) == result.text
            with pytest.raises(InvalidArgumentError):
                await agui.respond_with(rt, "t", "lead", request, by=owner, after=after)
        assert len(model.requests) == 1
        assert model.requests[0].instructions.count("Always cite the ledger.") == 1
        assert "pick_date" in model.requests[0].tool_names
        with pytest.raises(InvalidArgumentError):
            await agui.accept_with(rt, "t", "lead", request, by=owner)
        assert len(await rt.stored_messages("t")) == 2
    model.assert_done()


@pytest.mark.asyncio
async def test_tracked_admission_retries_the_same_skills_and_returns_the_reserved_run() -> None:
    await tracked_admission(MemoryStore())


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_tracked_admission_mysql(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    await tracked_admission(store)


def total(usages: list[Usage]) -> Usage:
    # The scripted provider emits a usage event for every reply.
    assert all(u.source == "provider" for u in usages)
    return Usage(
        source="provider" if usages else "unknown",
        input_tokens=sum(u.input_tokens for u in usages),
        output_tokens=sum(u.output_tokens for u in usages),
        reasoning_tokens=sum(u.reasoning_tokens for u in usages),
        cached_tokens=sum(u.cached_tokens for u in usages),
    )


async def usage_report(store: MemoryStore | MysqlStore) -> None:
    owner = Author("user:sam")
    pause = Pause()
    args = {"agent": "worker", "task": "Private assignment"}
    model = ScriptedProvider().script("lead", [
        Call("delegate_task", args), Text("Private answer"),
        Call("spawn_agent", args), Call("wait_agent", {"tasks": [], "mode": "all", "timeout_ms": 30000}),
        Text("Private report"),
    ]).script("worker", [Text("Private evidence"), Reply.text("Private result").pause_after(0, pause)])
    lead = Agent("lead", model="scripted:lead", collaboration=Collaboration(),
                 subagents=[Subagent("worker", "Collect evidence.")])
    async with asyncio.timeout(30), Runtime(
        store=store, model_providers=[model], worker=WorkerSettings(flush_interval=0.002),
        agents=[lead, Agent("worker", model="scripted:worker")],
    ) as rt:
        run = await rt.run("t", "lead", messages=[Message.user("Private question", author=owner)])
        assert (await run.wait()).text == "Private answer"
        first = await rt.thread_usage("t", by=owner)
        assert isinstance(first, ThreadUsage) and not first.active
        assert isinstance(first.runs, tuple) and all(isinstance(r, RunUsage) for r in first.runs)
        assert [r.kind for r in first.runs] == ["thread", "subagent", "thread"]
        child = first.runs[1]
        assert child.parent_run_id == run.run_id and child.task_id is None
        assert child.status == "succeeded" and child.steps == 1 and isinstance(child.usage, Usage)
        parent = await run.progress(by=owner)
        assert parent.origin == run.run_ref and parent.current.run_id == first.runs[-1].run_id
        assert parent.usage == total([r.usage for r in first.runs if r.kind == "thread" and r.usage is not None])
        with pytest.raises(RunNotFoundError):
            await rt.run_handle(RunRef("t", child.run_id)).progress(by=owner)
        root = await rt.start_task("t", "lead", "Private research", by=owner, request_id="r1")
        try:
            await pause.entered()
            pending = await rt.thread_usage("t", by=owner)
            assert pending.active
            [worker] = [r for r in pending.runs if r.kind == "team" and r.agent == "worker"]
            assert worker.status == "running" and worker.usage is None
            with pytest.raises(RunNotFoundError):
                await rt.run_handle(RunRef("t", worker.run_id)).progress(by=owner)
            assert (await rt.thread_usage("t", by="user:lee")) == ThreadUsage("t", Usage(), False, (), ())
            for by, task_id in [("user:lee", root.id), (owner, "missing")]:
                with pytest.raises(InvalidArgumentError):
                    await (await rt.task_handle("t", task_id)).usage(by=by)
        finally:
            pause.release()
        assert (await root.wait()).status == "completed"
        view = await rt.thread_usage("t", by=owner)
        assert not view.active and "Private" not in repr(view)
        assert view.usage == total([r.usage for r in view.runs if r.usage is not None])
        report = await root.usage(by=owner)
        assert isinstance(report, TaskUsage) and report in view.tasks
        [subtask] = [task for task in view.tasks if task.parent_id == root.id]
        assert worker.task_id == subtask.task_id and subtask.root_id == root.id
        assert subtask.run_ids == (worker.run_id,)
        assert report.run_ids == tuple(r.run_id for r in view.runs if r.task_id == root.id)
        assert report.subtree_usage == total([report.usage, subtask.usage])
        assert view.usage == total([first.usage, report.subtree_usage])
    model.assert_done()


@pytest.mark.asyncio
async def test_execution_usage_memory() -> None:
    await usage_report(MemoryStore())


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_execution_usage_mysql(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    await usage_report(store)
