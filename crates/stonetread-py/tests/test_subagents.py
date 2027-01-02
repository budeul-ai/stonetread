"""Subagent declarations, private journals and task controls through the installed wheel."""

from __future__ import annotations

import asyncio
import gc
import weakref
from datetime import UTC, datetime, timedelta

import pytest

from stonetread import (
    agui,
    ExecutionLimits,
    WorkerSettings,
    Agent,
    Collaboration,
    FinishedRun,
    FinishedTask,
    MemoryStore,
    Message,
    RunStart,
    Runtime,
    Subagent,
    SubagentParent,
    TaskHandle,
    TaskSnapshot,
    ToolContext,
    tool,
)
from stonetread.errors import InvalidArgumentError, InvalidIdError, ThreadDeletedError, ShutDownError
from stonetread.store import MysqlStore
from stonetread.task import TaskInputObservation, TaskInputReceipt, TeamLink
from support.wait import wait_until
from stonetread.testing import Call, Pause, Reply, ScriptedProvider, Text, observers_delivered


def test_subagent_declarations_roundtrip_and_are_validated() -> None:
    worker = Subagent("worker", "Check a fact.", timeout=timedelta(minutes=1))
    reviewer = Subagent("reviewer", "Review the draft.", context="conversation")
    agent = Agent("lead", model="scripted", subagents=[worker, reviewer])
    assert agent.subagents == [worker, reviewer]
    assert (worker.key, worker.description, worker.timeout, worker.context) == (
        "worker", "Check a fact.", 60.0, "task",
    )
    assert reviewer.context == "conversation" and reviewer.timeout is None
    with pytest.raises(TypeError, match="Subagent"):
        Agent("lead", model="scripted", subagents=["worker"])  # type: ignore[list-item]
    with pytest.raises(InvalidArgumentError):
        Agent("lead", model="scripted", subagents=[worker, worker])
    with pytest.raises(InvalidArgumentError):
        Agent("lead", model="scripted", subagents=[Subagent("worker", "Search.", timeout=0)])
    with pytest.raises(InvalidArgumentError):
        Subagent("worker", "Search.", context="unknown")  # type: ignore[arg-type]


async def delegate(store: MemoryStore | MysqlStore) -> None:
    started: list[RunStart] = []
    parent: list[SubagentParent | None] = []
    finished: list[FinishedRun] = []

    def observe(runtime: Runtime, run: FinishedRun) -> None:
        finished.append(run)

    def track(start: RunStart) -> None:
        started.append(start)

    @tool
    async def evidence(ctx: ToolContext) -> str:
        """Look up supporting evidence."""
        parent.append(ctx.subagent_parent)
        return "42"

    model = ScriptedProvider().script("lead", [
        Call("delegate_task", {"agent": "worker", "task": "Check fact."}), Text("Checked."),
    ])
    pause = Pause()
    model.script("worker", [Reply(Call("evidence")).pause_after(0, pause), Text("Verified.")])
    async with asyncio.timeout(30), Runtime(
        store=store, model_providers=[model], agents=[
            Agent("lead", model="scripted:lead", subagents=[
                Subagent("worker", "Check facts.", context="conversation"),
            ]),
            Agent("worker", model="scripted:worker", tools=[evidence], context_sources=[track]),
        ],
        observers={"history": observe}, worker=WorkerSettings(flush_interval=0.002),
        limits=ExecutionLimits(subagent_timeout=60, max_subagents_per_step=2),
    ) as rt:
        handle = await rt.run("t", "lead", messages=[Message.user("Check.", author="user:sam")])
        try:
            await pause.entered()
            state = await rt.thread_activity("t")
            assert state.subagents_pending and not state.is_idle()
            [pending] = await rt.subagent_runs("t")
            assert pending.agent == "worker" and pending.status == "running"
            assert pending.parent == handle.run_ref
            assert pending.run.thread_id is None
        finally:
            pause.release()
        assert (await handle.wait()).text == "Checked."
        await observers_delivered(rt)
        [done] = await rt.subagent_runs("t")
        assert done.run == pending.run and done.status == "succeeded"
        assert (await rt.thread_activity("t")).is_idle()
        journal = await rt.run_handle(done.run).messages()
        assert journal[-1].text == "Verified."
        assert journal[0].role == "developer" and "Check." in journal[0].text
        with pytest.raises(InvalidArgumentError):
            await handle.messages()
        [child] = [item for item in finished if item.agent == "worker"]
        [start] = started
        origin = child.subagent_parent
        assert start.team is None
        assert origin and start.subagent_parent == origin and parent == [origin]
        assert origin.run == done.parent and origin.tool_call_id == done.tool_call_id
        assert origin.context == "conversation"
        assert all(item.subagent_parent is None for item in finished if item.agent == "lead")
    model.assert_done()


@pytest.mark.asyncio
async def test_delegate_memory() -> None:
    await delegate(MemoryStore())


@pytest.mark.asyncio
@pytest.mark.mysql
async def test_delegate_mysql(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    await delegate(store)


def test_collaboration_is_opt_in_with_tree_limits() -> None:
    assert Agent("lead", model="scripted").collaboration is None
    policy = Collaboration(peer_messaging=True, shared_tasks=True, max_tasks=4, max_depth=2,
                           max_messages=10, max_steps=30)
    agent = Agent("lead", model="scripted", collaboration=policy)
    assert agent.collaboration == policy
    assert policy.peer_messaging and policy.shared_tasks
    assert (policy.max_tasks, policy.max_depth, policy.max_messages, policy.max_steps) == (4, 2, 10, 30)
    with pytest.raises(TypeError):
        Collaboration(max_depth=True)
    with pytest.raises(InvalidArgumentError):
        Agent("lead", model="scripted", collaboration=Collaboration(max_tasks=0))


async def collaborate(store: MemoryStore | MysqlStore) -> None:
    links: list[TeamLink | None] = []
    starts: list[RunStart] = []
    finished: list[FinishedTask] = []

    def prepare(start: RunStart) -> None:
        starts.append(start)

    @tool
    async def outline(ctx: ToolContext) -> str:
        """Make the outline while the researcher checks the sources."""
        links.append(ctx.team)
        return "outline ready"

    pause = Pause()
    model = ScriptedProvider().script("lead", [
        Call("spawn_agent", {"agent": "researcher", "task": "Check figures."}),
        Call("outline"),
        Call("wait_agent", {"tasks": [], "mode": "all", "timeout_ms": 30000}),
        Text("Report done."),
    ]).script("researcher", [
        Reply.text("Figures verified.").pause_after(0, pause),
    ]).script("calendar", [Text("Monday.")])
    lead = Agent("lead", model="scripted:lead", tools=[outline], collaboration=Collaboration(),
                 context_sources=[prepare], subagents=[Subagent("researcher", "Check sources.")])

    def host() -> Runtime:
        return Runtime(
            store=store, model_providers=[model], worker=WorkerSettings(flush_interval=0.002), agents=[
                lead, Agent("researcher", model="scripted:researcher", context_sources=[prepare]),
                Agent("calendar", model="scripted:calendar", collaboration=Collaboration()),
            ],
            task_observers={"report": lambda _, event: finished.append(event)},
        )

    async with asyncio.timeout(40), host() as rt:
        report = await rt.start_task("thread", "lead", "Annual report.", by="user:sam", request_id="r1")
        assert isinstance(report, TaskHandle) and report.thread_id == "thread"
        try:
            await pause.entered()
            await wait_until(lambda: links, timeout=10)
            [link] = links
            assert link and link.thread_id == "thread" and link.task_id == link.root_id == report.id
            assert link.instance_id == (await report.snapshot()).instance_id
            assert any(s.agent == "lead" and s.team == link for s in starts)
            child_start = next(s for s in starts if s.agent == "researcher")
            assert child_start.team and child_start.team.thread_id == link.thread_id
            assert child_start.team.root_id == report.id and child_start.team.task_id != report.id
            assert child_start.thread_id is None
            # The first standalone run omits root_run_id when it equals run_id.
            assert (child_start.root_run_id or child_start.run_id) == child_start.team.instance_id
            another = await rt.start_task("thread", "calendar", "Meeting?", by="user:sam", request_id="r2")
            assert another.id != report.id
            assert (await another.wait()).result == "Monday."
            await rt.cancel_foreground("thread")
            assert (await report.snapshot()).status in ("running", "waiting")
            with pytest.raises(InvalidArgumentError):
                await rt.task_handle("different", report.id)
            [child] = [task for task in await rt.tasks("thread") if task.parent_id == report.id]
            watch = rt.watch_tasks("thread", by="user:sam", task_id=child.id)
            try:
                current = await anext(watch)
                assert [entry.id for entry in current] == [child.id]
            finally:
                await watch.aclose()
            assert child.root_id == report.id and child.agent == "researcher"
            assert child.instruction == "Check figures."
        finally:
            pause.release()
        result = await report.wait()
        assert isinstance(result, TaskSnapshot) and result.status == "completed"
        assert result.result == "Report done." and result.error is None
        assert result.requested_by == "user:sam" and result.parent_id is None
        assert result.is_terminal() and result.input_tokens >= 0 and result.output_tokens >= 0
        assert any("Figures verified." in m.text for m in model.requests_for("lead")[-1].messages)

    async with host() as restored:
        handle, snapshot = await restored.open_task("thread", report.id)
        assert snapshot == result and (await handle.snapshot()) == result
        selected = await restored.tasks_for_requests("thread", ["r1", "absent", "r1"])
        assert {entry.id for entry in selected} == {report.id, child.id}
        assert selected == await handle.family(by="user:sam")
        with pytest.raises(InvalidArgumentError):
            await handle.family(by="user:other")
        await wait_until(lambda: any(n.task.id == report.id for n in finished))
        notice = next(n for n in finished if n.task.id == report.id)
        assert notice.origin is None
        [member] = notice.descendants
        assert member.id == child.id and member.agent == "researcher" and member.status == "completed"
        assert list(notice.context_agents) == await handle.context_agents(by="user:sam")
        replay = await restored.start_task("thread", "lead", "Annual report.", by="user:sam", request_id="r1")
        assert replay.id == report.id and (await replay.wait()) == result
    model.assert_done()


@pytest.mark.asyncio
async def test_independent_tasks_memory() -> None:
    await collaborate(MemoryStore())


@pytest.mark.asyncio
@pytest.mark.mysql
async def test_independent_tasks_mysql(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    await collaborate(store)


@pytest.mark.asyncio
async def test_cancelled_wait_does_not_stop_task_and_steering_is_addressed() -> None:
    pause = Pause()
    model = ScriptedProvider([Reply(Call("list_agents")).pause_after(0, pause), Text("Revised.")])
    async with asyncio.timeout(20), Runtime(
        store=MemoryStore(), model_providers=[model], worker=WorkerSettings(flush_interval=0.002),
        agents=[Agent("lead", model="scripted", collaboration=Collaboration())],
    ) as rt:
        task = await rt.start_task("thread", "lead", "Review.", by="user:sam", request_id="req-1")
        try:
            await pause.entered()
            waiter = asyncio.create_task(task.wait())
            await asyncio.sleep(0)
            waiter.cancel()
            with pytest.raises(asyncio.CancelledError):
                await waiter
            assert not (await task.snapshot()).is_terminal()
            with pytest.raises(InvalidArgumentError):
                await task.steer("Only 2025.", by="user:other", message_id="m2")
            await task.steer("Only 2025.", by="user:sam", message_id="m2")
            await task.steer("Only 2025.", by="user:sam", message_id="m2")
            with pytest.raises(InvalidArgumentError):
                await task.steer("Only 2024.", by="user:sam", message_id="m2")
        finally:
            pause.release()
        assert (await task.wait()).result == "Revised."
        assert sum(m.text.count("Only 2025.") for m in model.requests[-1].messages) == 1
        stopped = Pause()
        model.queue(Reply.text("unused").pause_after(0, stopped))
        other = await rt.start_task("thread", "lead", "Stop me.", by="user:sam", request_id="req-2")
        try:
            await stopped.entered()
            await other.cancel()
            assert (await other.wait()).status == "cancelled"
        finally:
            stopped.release()
        assert (await task.snapshot()).status == "completed"
    model.assert_done()


@pytest.mark.asyncio
async def test_chat_launch_and_task_watch() -> None:
    model = ScriptedProvider().script("chat", [
        Call("start_task", {"instruction": "Collect the notes."}), Text("Started."),
    ]).script("research", [Text("Private result.")])
    agent = Agent("chat", model="scripted:chat", background_agent="research")
    assert agent.background_agent == "research"
    async with asyncio.timeout(25), Runtime(
        store=MemoryStore(), model_providers=[model], worker=WorkerSettings(flush_interval=0.002),
        agents=[agent, Agent("research", model="scripted:research", collaboration=Collaboration())],
    ) as rt:
        updates = rt.watch_tasks("room", by="user:sam")
        try:
            assert await anext(updates) == []
            answer = await rt.run("room", "chat", requested_by="user:sam",
                                  messages=[Message.user("Help me", author="user:sam")])
            assert (await answer.wait()).text == "Started."
            async for jobs in updates:
                assert len(jobs) == 1
                if jobs[0].is_terminal():
                    assert jobs[0].result == "Private result."
                    break
            else:
                pytest.fail("the watch closed before completion")
        finally:
            await updates.aclose()
        other = rt.watch_tasks("room", by="user:other")
        try:
            assert await anext(other) == []
        finally:
            await other.aclose()
    model.assert_done()


@pytest.mark.asyncio
async def test_task_watch_checks_owner_and_reports_deletion_once() -> None:
    async with asyncio.timeout(10), Runtime(
        store=MemoryStore(), model_providers=[ScriptedProvider()], worker=WorkerSettings(flush_interval=0.002),
        agents=[Agent("lead", model="scripted", collaboration=Collaboration())],
    ) as rt:
        with pytest.raises(InvalidIdError):
            await anext(rt.watch_tasks("room", by=""))

        await rt.append("room", [Message.user("Hello", author="user:sam")])
        updates = rt.watch_tasks("room", by="user:sam")
        assert await anext(updates) == []
        await rt.delete_thread("room")
        with pytest.raises(ThreadDeletedError):
            await anext(updates)
        with pytest.raises(StopAsyncIteration):
            await anext(updates)
        with pytest.raises(ThreadDeletedError):
            await anext(rt.watch_tasks("room", by="user:sam"))


@pytest.mark.asyncio
@pytest.mark.parametrize("shutdown", [False, True])
async def test_a_pending_task_watch_does_not_keep_the_runtime_alive(shutdown: bool) -> None:
    rt = Runtime(
        store=MemoryStore(), model_providers=[ScriptedProvider()], handle_signals=False,
        agents=[Agent("lead", model="scripted", collaboration=Collaboration())],
    )
    await rt.start()
    updates = rt.watch_tasks("room", by="user:sam")
    assert await anext(updates) == []
    reader = asyncio.create_task(anext(updates))
    await asyncio.sleep(0)
    assert not reader.done()
    if shutdown:
        await rt.shutdown()
    owner = weakref.ref(rt)
    del rt
    gc.collect()
    try:
        assert owner() is None
        with pytest.raises(ShutDownError):
            await asyncio.wait_for(reader, 5)
        with pytest.raises(StopAsyncIteration):
            await anext(updates)
    finally:
        if remaining := owner():
            await remaining.shutdown()
        await asyncio.gather(reader, return_exceptions=True)
        await updates.aclose()


@pytest.mark.asyncio
async def test_cancelling_task_watch_closes_only_the_generator() -> None:
    pause = Pause()
    model = ScriptedProvider([Reply.text("Done.").pause_after(0, pause)])
    async with asyncio.timeout(15), Runtime(
        store=MemoryStore(), model_providers=[model], worker=WorkerSettings(flush_interval=0.002),
        agents=[Agent("lead", model="scripted", collaboration=Collaboration())],
    ) as rt:
        task = await rt.start_task("room", "lead", "Review.", by="user:sam", request_id="r1")
        try:
            await pause.entered()
            updates = rt.watch_tasks("room", by="user:sam")
            [first] = await anext(updates)
            assert first.id == task.id and not first.is_terminal()
            reader = asyncio.create_task(anext(updates))
            await asyncio.sleep(0)
            assert not reader.done()
            reader.cancel()
            with pytest.raises(asyncio.CancelledError):
                await reader
            with pytest.raises(StopAsyncIteration):
                await anext(updates)
        finally:
            pause.release()
        assert (await task.wait()).result == "Done."
    model.assert_done()


async def task_events(writer: MemoryStore | MysqlStore, reader: MemoryStore | MysqlStore) -> None:
    pause = Pause()
    model = ScriptedProvider([Reply(Text("Draft"), in_pieces=2).pause_after(1, pause), Text("Revised")])

    def runtime(store: MemoryStore | MysqlStore) -> Runtime:
        return Runtime(
            store=store, agents=[Agent("lead", model="scripted", collaboration=Collaboration())],
            model_providers=[model], worker=WorkerSettings(flush_interval=0.003), handle_signals=False,
        )

    async with asyncio.timeout(30), runtime(writer) as rt, runtime(reader) as observer:
        task = await rt.start_task("room", "lead", "Review.", by="user:sam", request_id="one")
        try:
            await pause.entered()
            for thread, task_id, owner in [
                ("room", task.id, "user:pat"), ("other", task.id, "user:sam"), ("room", "unknown", "user:sam"),
            ]:
                with pytest.raises(InvalidArgumentError, match="unknown task"):
                    await agui.subscribe_task(observer, thread, task_id, by=owner).open()
            stream = await agui.subscribe_task(observer, "room", task.id, by="user:sam").open()
            seen = []
            async for part in stream:
                seen.append(part)
                if part.event["type"] == "TEXT_MESSAGE_CONTENT":
                    break
            assert seen[-1].event["delta"] == "Dr"
            await stream.aclose()
            resume = await agui.subscribe_task(observer, "room", task.id, by="user:sam", after=seen[-1].seq).open()
            with pytest.raises(TimeoutError):
                await asyncio.wait_for(anext(resume), 0.04)
            await task.steer("Revise.", by="user:sam", message_id="edit")
        finally:
            pause.release()
        seen.extend([f async for f in resume])
        assert "".join(f.event["delta"] for f in seen if f.event["type"] == "TEXT_MESSAGE_CONTENT") == "DraftRevised"
        assert (await task.wait()).status == "completed"
        assert [f async for f in agui.subscribe_task(rt, "room", task.id, by="user:sam")] == seen
        assert [f async for f in agui.subscribe_task(rt, "room", task.id, by="user:sam", after=seen[-1].seq)] == []
        with pytest.raises(InvalidArgumentError, match="invalid task cursor"):
            await agui.subscribe_task(rt, "room", task.id, by="user:sam", after=2**64-1).open()
        await rt.delete_thread("room")
        with pytest.raises(ThreadDeletedError):
            await agui.subscribe_task(rt, "room", task.id, by="user:sam").open()
    model.assert_done()


@pytest.mark.asyncio
async def test_private_replay_and_steering() -> None:
    store = MemoryStore()
    await task_events(store, store)


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_private_replay_and_steering_mysql(mysql_url: str) -> None:
    writer = MysqlStore(mysql_url)
    await writer.migrate()
    await task_events(writer, MysqlStore(mysql_url))


async def input_receipts(writer: MemoryStore | MysqlStore, reader: MemoryStore | MysqlStore) -> None:
    pause = Pause()
    model = ScriptedProvider([Reply.text("Draft").pause_after(0, pause), Text("Reviewed")])
    by = "user:sam"

    def runtime(store: MemoryStore | MysqlStore) -> Runtime:
        return Runtime(
            store=store, agents=[Agent("lead", model="scripted", collaboration=Collaboration(max_messages=2))],
            model_providers=[model], worker=WorkerSettings(flush_interval=0.003), handle_signals=False,
        )

    async with asyncio.timeout(30), runtime(writer) as rt, runtime(reader) as other:
        task = await rt.start_task("room", "lead", "Review", by=by, request_id="job")
        try:
            await pause.entered()
            peer = await other.task_handle("room", task.id)
            assert await peer.input_receipt(by=by, source="checks", event_id="e1") is None
            assert await peer.input_observation(by=by, source="checks", event_id="e1") is None
            with pytest.raises(InvalidArgumentError):
                await task.input_observation(by=by, message_id="m", event_id="e1")  # type: ignore[call-overload]
            with pytest.raises(InvalidArgumentError):
                await task.input_receipt(by=by, source="checks")  # type: ignore[call-overload]
            with pytest.raises(InvalidArgumentError):
                await task.input_receipt(by=by, source="checks", event_id="e1", message_id="m")  # type: ignore[call-overload]
            with pytest.raises(InvalidArgumentError):
                await task.deliver_event(by=by, source="checks", event_id="e1", reference="not an ID")
            with pytest.raises(InvalidArgumentError):
                await task.deliver_event(by="other", source="checks", event_id="e1", reference="report")
            # Creating the coroutine alone cannot send anything.
            unsent = task.deliver_event(by=by, source="checks", event_id="discard", reference="unused")
            unsent.close()
            assert await task.input_receipt(by=by, source="checks", event_id="discard") is None
            one, two = await asyncio.gather(
                task.deliver_event(by=by, source="checks", event_id="e1", reference="report_1"),
                peer.deliver_event(by=by, source="checks", event_id="e1", reference="report_1"),
            )
            assert one == two == TaskInputReceipt("queued", 1, None)
            observed = await task.input_observation(by=by, source="checks", event_id="e1")
            assert observed == TaskInputObservation(one, None, False)
            with pytest.raises(InvalidArgumentError):
                await peer.input_observation(by="other", source="checks", event_id="e1")
            with pytest.raises(InvalidArgumentError):
                await peer.input_receipt(by="other", source="checks", event_id="e1")
            with pytest.raises(InvalidArgumentError):
                await task.deliver_event(by=by, source="checks", event_id="e1", reference="report_2")
            await peer.steer("Check date", by=by, message_id="e1")
            assert await task.input_receipt(by=by, message_id="e1") == TaskInputReceipt("queued", 2, None)
            with pytest.raises(InvalidArgumentError):
                await task.deliver_event(by=by, source="more", event_id="e1", reference="over_quota")
        finally:
            pause.release()
        assert (await peer.wait()).status == "completed"
        usage = await task.usage(by=by)
        assert len(usage.run_ids) == 2
        event = await peer.deliver_event(by=by, source="checks", event_id="e1", reference="report_1")
        assert event == TaskInputReceipt("scheduled", 1, usage.run_ids[1])
        observed = await peer.input_observation(by=by, source="checks", event_id="e1")
        assert observed == TaskInputObservation(event, "succeeded", True)
        assert "report_1" not in repr(observed) and "Reviewed" not in repr(observed)
        note = await task.input_observation(by=by, message_id="e1")
        assert note == TaskInputObservation(TaskInputReceipt("scheduled", 2, usage.run_ids[1]), "succeeded", True)
        assert await task.input_receipt(by=by, message_id="e1") == TaskInputReceipt("scheduled", 2, usage.run_ids[1])
        assert sum(m.text.count("report_1") for m in model.requests[-1].messages) == 1
        assert sum(m.text.count("Check date") for m in model.requests[-1].messages) == 1

        stopped = Pause()
        model.queue(Reply.text("unused").pause_after(0, stopped))
        cancelled = await rt.start_task("room", "lead", "Stop", by=by, request_id="stop")
        try:
            await stopped.entered()
            await cancelled.deliver_event(by=by, source="checks", event_id="e1", reference="stop")
            await cancelled.cancel()
            assert (await cancelled.wait()).status == "cancelled"
            receipt = await cancelled.input_receipt(by=by, source="checks", event_id="e1")
            assert receipt == TaskInputReceipt("closed_unused", 1, None)
            closed = await cancelled.input_observation(by=by, source="checks", event_id="e1")
            assert closed == TaskInputObservation(receipt, None, False)
        finally:
            stopped.release()
    async with runtime(writer) as restored:
        reopened = await restored.task_handle("room", task.id)
        assert await reopened.input_observation(by=by, message_id="e1") == note
        instance = (await reopened.snapshot()).instance_id
        cutoff = datetime.now(UTC) + timedelta(minutes=1)
        while await restored.purge_standalone(instance, finished_before=cutoff, max_rows=1):
            pass
        assert await reopened.input_observation(by=by, source="checks", event_id="e1") == TaskInputObservation(event, None, False)
        await restored.delete_thread("room")
        with pytest.raises(ThreadDeletedError):
            await reopened.input_observation(by=by, source="checks", event_id="e1")
    model.assert_done()


@pytest.mark.asyncio
async def test_task_input_receipts() -> None:
    store = MemoryStore()
    await input_receipts(store, store)


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_task_input_receipts_mysql(mysql_url: str) -> None:
    writer = MysqlStore(mysql_url)
    await writer.migrate()
    await input_receipts(writer, MysqlStore(mysql_url))
