"""Conversation transfers across private tasks and the next ordinary run."""

import asyncio
from dataclasses import replace
from datetime import timedelta

import pytest

from stonetread import (
    WorkerSettings,
    Agent,
    Author,
    Collaboration,
    MemoryStore,
    Message,
    Runtime,
    Subagent,
    TaskHandle,
)
from stonetread.errors import InvalidArgumentError, InvalidIdError, ThreadDeletedError
from stonetread.store import MysqlStore
from stonetread.testing import Call, Pause, Reply, ScriptedProvider, Text
from support.wait import wait_until

OWNER = "user:sam"


@pytest.mark.asyncio
async def test_subtree_limits_apply_to_both_entry_points() -> None:
    lead = Agent("lead", model="scripted:lead", collaboration=Collaboration(max_depth=3),
                 subagents=[Subagent("desk", "Find material.")])
    desk = Agent("desk", model="scripted:desk", subagents=[Subagent("reader", "Read a page.")])
    worker = Agent("reader", model="scripted:reader")
    plan: list[Call | Text] = [
        Call("spawn_agent", {"agent": "desk", "task": "Prepare"}),
        Call("wait_agent", {"tasks": [], "mode": "all", "timeout_ms": 30000}),
        Text("Done"),
    ]
    model = ScriptedProvider().script("lead", plan * 2).script("desk", [Text("A"), Text("B")])
    async with Runtime(store=MemoryStore(), agents=[lead, desk, worker], model_providers=[model]) as rt:
        with pytest.raises(InvalidArgumentError):
            await rt.start_task("a", "lead", "First", by=OWNER, request_id="one",
                                subtree_limits={"desk": Collaboration(max_steps=0)})
        assert await rt.tasks("a") == []
        limits = {"desk": Collaboration(max_tasks=1, max_depth=1, max_steps=1)}
        first = await rt.start_task("a", "lead", "First", by=OWNER, request_id="one", subtree_limits=limits)
        assert (await first.wait()).status == "completed"
        second = await rt.start_task(
            "b", "lead", Message.user("Second", id="two"), by=OWNER, subtree_limits=limits,
        )
        assert (await second.wait()).status == "completed"
        with pytest.raises(InvalidArgumentError):
            await rt.start_task("a", "lead", "First", by=OWNER, request_id="one")
    assert len(model.requests_for("desk")) == 2
    for request in model.requests_for("desk"):
        assert "spawn_agent" not in request.tool_names
        assert "followup_task" not in request.tool_names
        assert "interrupt_agent" not in request.tool_names
        assert "close_agent" not in request.tool_names
        assert "wait_agent" in request.tool_names
    model.assert_done()


def host(store: MemoryStore | MysqlStore, model: ScriptedProvider) -> Runtime:
    agent = Agent("lead", model="scripted", collaboration=Collaboration())
    return Runtime(store=store, agents=[agent], model_providers=[model], worker=WorkerSettings(max_concurrent_runs=2, flush_interval=0.002))


async def lookup_by_request(store: MemoryStore | MysqlStore) -> None:
    model = ScriptedProvider([
        Call("wait_agent", {"tasks": [], "mode": "any", "timeout_ms": 60000}),
        Text("Filed"),
    ])
    async with asyncio.timeout(30), host(store, model) as rt:
        assert await rt.task_for_request("room", "request-1", OWNER) is None
        assert await rt.tasks("room") == []
        for thread, key, by in [("", "key", OWNER), ("room", "", OWNER), ("room", "key", "")]:
            with pytest.raises(InvalidIdError):
                await rt.task_for_request(thread, key, by)
        with pytest.raises(TypeError, match="by"):
            await rt.task_for_request("room", "request-1", None)  # type: ignore[arg-type]
        active = await rt.start_task("room", "lead", "Wait for updates.", by=OWNER, request_id="request-1")

        async def waiting() -> bool:
            return (await active.snapshot()).status == "waiting"

        await wait_until(waiting, timeout=10)
        question = Message.user("File this note", id="note-2", author=OWNER)
        answered = await rt.start_task("room", "lead", question, by=OWNER)
        assert (await answered.wait()).result == "Filed"
        published = await rt.stored_messages("room")

    async with asyncio.timeout(30), host(store, model) as restored:
        assert await restored.task_for_request("room", "missing", OWNER) is None
        assert await restored.task_for_request("another", "request-1", OWNER) is None
        assert await restored.task_for_request("room", "request-1", by="user:other") is None
        a, b = await asyncio.gather(
            restored.task_for_request("room", "request-1", Author(OWNER, "New display name")),
            restored.task_for_request("room", request_id="note-2", by=OWNER),
        )
        assert isinstance(a, TaskHandle) and isinstance(b, TaskHandle)
        assert (a.thread_id, a.id, b.id) == ("room", active.id, answered.id)
        assert (await a.snapshot()).status == "waiting"
        assert (await b.snapshot()).result == "Filed"
        assert len(await restored.tasks("room")) == 2
        assert await restored.stored_messages("room") == published
        assert len(model.requests) == 2
        await a.cancel()
        assert (await a.wait()).status == "cancelled"
        cancelled = await restored.task_for_request("room", "request-1", OWNER)
        assert cancelled is not None and (await cancelled.snapshot()).status == "cancelled"
        await restored.delete_thread("room")
        for key in ("request-1", "missing"):
            with pytest.raises(ThreadDeletedError):
                await restored.task_for_request("room", key, OWNER)
    model.assert_done()


@pytest.mark.asyncio
async def test_lookup_by_request_memory() -> None:
    await lookup_by_request(MemoryStore())


@pytest.mark.asyncio
@pytest.mark.mysql
async def test_lookup_by_request_mysql(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    await lookup_by_request(store)


@pytest.mark.asyncio
async def test_task_timeout_is_optional_and_bound_to_the_original_request() -> None:
    model = ScriptedProvider([Text("First"), Text("Second")])
    async with asyncio.timeout(20), host(MemoryStore(), model) as rt:
        for timeout in (0, 0.00001, timedelta(days=367)):
            with pytest.raises(InvalidArgumentError, match="task_timeout"):
                await rt.start_task("t", "lead", "Read", by=OWNER, request_id="r", task_timeout=timeout)
        task = await rt.start_task("t", "lead", "Read", by=OWNER, request_id="r", task_timeout=3600)
        assert (await task.wait()).result == "First"
        same = await rt.start_task("t", "lead", "Read", by=OWNER, request_id="r", task_timeout=timedelta(hours=1))
        assert same.id == task.id
        with pytest.raises(InvalidArgumentError):
            await rt.start_task("t", "lead", "Read", by=OWNER, request_id="r")
        q = Message.user("Review", id="q", author=OWNER)
        second = await rt.start_task("t", "lead", q, by=OWNER, task_timeout=900.5)
        assert (await second.wait()).result == "Second"
        with pytest.raises(InvalidArgumentError):
            await rt.start_task("t", "lead", q, by=OWNER, task_timeout=901)
    model.assert_done()


async def parallel(store: MemoryStore | MysqlStore) -> None:
    pause = Pause()
    model = ScriptedProvider([
        Reply.text("Private draft").pause_after(0, pause),
        Text("Result B"), Text("Result A"), Text("Combined"),
    ])
    thread = "parallel"
    async with asyncio.timeout(30), host(store, model) as rt:
        await rt.append(thread, [Message.user("Context", author="user:lee")])
        a = await rt.start_task(thread, "lead", "Private A", by=OWNER, request_id="a",
                                inherit_context=True, publish_result=True)
        try:
            await pause.entered()
            await rt.append(thread, [Message.user("Later", author=OWNER)])
            b = await rt.start_task(thread, "lead", "Private B", by=OWNER, request_id="b",
                                    inherit_context=True, publish_result=True)
            assert (await b.wait()).result == "Result B"
            assert not (await a.snapshot()).is_terminal()
            assert "Context" in model.requests[0].messages[0].text
            assert "Later" in model.requests[1].messages[-2].text
            assert not any("Private A" in m.text for m in model.requests[1].messages)
            pending = asyncio.create_task(rt.run(
                thread, "lead", run_id="c", messages=[Message.user("Combine", author=OWNER)],
                wait_for=[a, b.id],
            ))
            assert not (await asyncio.wait([pending], timeout=0.05))[0]
            assert len(await rt.stored_messages(thread)) == 3
            await a.steer("Edit", by=OWNER, message_id="change")
        finally:
            pause.release()
        run = await pending
        assert (await run.wait()).text == "Combined"
        first, second = await rt.wait_tasks(thread, [a.id, b], by=OWNER)
        assert (first.id, second.id) == (a.id, b.id)
        assert first.instance_id != second.instance_id
        assert first.result == "Result A"
        assert not any("Later" in m.text or "Result B" in m.text for m in model.requests[2].messages)
        texts = [m.text for m in model.requests[-1].messages]
        assert texts[-3:-1] == ["Result B", "Result A"]
        assert not any("Private" in text or "Edit" in text for text in texts)

    async with host(store, model) as restored:
        again = await restored.start_task(thread, "lead", "Private A", by=OWNER, request_id="a",
                                          inherit_context=True, publish_result=True)
        assert again.id == a.id
        with pytest.raises(InvalidArgumentError):
            await restored.start_task(thread, "lead", "Private A", by=OWNER, request_id="a")
        assert await again.publish_result(by=OWNER) == a.result_message_id
        assert len(await restored.stored_messages(thread)) == 6
        assert len((await again.usage(by=OWNER)).run_ids) == 2
    model.assert_done()


@pytest.mark.asyncio
async def test_parallel_tasks_keep_their_own_turns() -> None:
    await parallel(MemoryStore())


@pytest.mark.asyncio
@pytest.mark.mysql
async def test_parallel_tasks_keep_their_own_turns_mysql(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    await parallel(store)


@pytest.mark.asyncio
async def test_share_only_selected_results() -> None:
    model = ScriptedProvider([Text("Public"), Text("Sensitive"), Text("Answer")])
    async with asyncio.timeout(15), host(MemoryStore(), model) as rt:
        seq = await rt.append("t", [
            Message.user("Public history", author="user:lee"),
            replace(Message.user("Secret"), visible=False),
            replace(Message.user("Excluded"), in_context=False),
            replace(Message.user("Scoped"), for_agent="lead"),
            replace(Message.assistant("Incomplete"), incomplete=True),
            Message.user("Question", author=OWNER, id="source"),
        ])
        await rt.append("t", [Message.user("Late", author=OWNER)])
        with pytest.raises(InvalidArgumentError):
            await rt.start_task("t", "lead", "Question", by="user:lee", request_id="x", reply_to=seq)
        a = await rt.start_task("t", "lead", "Question", by=OWNER, request_id="a",
                                inherit_context=True, reply_to=seq)
        await a.wait()
        assert [m.text for m in model.requests[0].messages] == ["[user:lee] Public history", "[user:sam] Question"]
        b = await rt.start_task("t", "lead", "Second", by=OWNER, request_id="b")
        assert (await b.wait()).result == "Sensitive"
        assert [m.text for m in model.requests[1].messages] == ["[user:sam] Second"]
        with pytest.raises(InvalidArgumentError):
            await a.publish_result(by="user:lee")
        with pytest.raises(InvalidArgumentError):
            await rt.wait_tasks("other", [a], by=OWNER)
        with pytest.raises(InvalidArgumentError):
            await rt.wait_tasks("t", [a], by="user:lee")
        with pytest.raises(InvalidArgumentError):
            await rt.wait_tasks("t", [a, a.id], by=OWNER)
        with pytest.raises(TypeError):
            await rt.wait_tasks("t", a.id, by=OWNER)
        one, two = await asyncio.gather(a.publish_result(by=OWNER), a.publish_result(by=OWNER))
        assert one == two == a.result_message_id
        [published] = [m for m in await rt.stored_messages("t") if m.id == one]
        assert published.text == "Public"
        assert published.metadata["replyTo"] == "source"
        assert published.metadata["taskId"] == a.id
        run = await rt.run("t", "lead", requested_by=OWNER, messages=[Message.user("Next")], wait_for=[b, a])
        await run.wait()
        assert not any("Sensitive" in m.text for m in model.requests[-1].messages)
    model.assert_done()


@pytest.mark.asyncio
async def test_unsuccessful_task_never_admits_dependent_input() -> None:
    pause = Pause()
    model = ScriptedProvider([Reply.text("Late").pause_after(0, pause)])
    async with asyncio.timeout(15), host(MemoryStore(), model) as rt:
        task = await rt.start_task("t", "lead", "Private", by=OWNER, request_id="r", publish_result=True)
        try:
            await pause.entered()
            with pytest.raises(InvalidArgumentError):
                await task.publish_result(by=OWNER)
            with pytest.raises(InvalidArgumentError):
                await rt.run("t", "lead", wait_for=[task])
            with pytest.raises(InvalidArgumentError):
                await rt.run(agent="lead", threadless=True, requested_by=OWNER, wait_for=[task])
            with pytest.raises(TimeoutError):
                await asyncio.wait_for(rt.run("t", "lead", requested_by=OWNER, wait_for=[task],
                                              messages=[Message.user("Abandoned")]), 0.05)
            assert not (await task.snapshot()).is_terminal()
            await task.cancel()
        finally:
            pause.release()
        assert (await rt.wait_tasks("t", [task.id], by=OWNER))[0].status == "cancelled"
        with pytest.raises(InvalidArgumentError):
            await rt.run("t", "lead", requested_by=OWNER, messages=[Message.user("Never")], wait_for=[task])
        with pytest.raises(InvalidArgumentError):
            await task.publish_result(by=OWNER)
        assert not await rt.stored_messages("t")
    model.assert_done()


@pytest.mark.asyncio
async def test_tool_uses_verified_source_and_cancelling_a_wait_cannot_launch_a_run() -> None:
    from stonetread import ToolContext, tool
    from stonetread.task import TaskSource
    from stonetread.testing import Call

    seen: list[TaskSource | None] = []

    @tool
    async def lookup(ctx: ToolContext) -> str:
        """Read the question ID from the application."""
        seen.append(ctx.task_source)
        return "done"

    pause = Pause()
    model = ScriptedProvider([Reply(Call("lookup")).pause_after(0, pause), Text("Result")])
    lead = Agent("lead", model="scripted", collaboration=Collaboration(), tools=[lookup])
    async with asyncio.timeout(15), Runtime(store=MemoryStore(), agents=[lead], model_providers=[model]) as rt:
        seq = await rt.append("room", [Message.user("Question", author=OWNER, id="q")])
        task = await rt.start_task("room", "lead", "Question", by=OWNER, request_id="r", reply_to=seq)
        try:
            await pause.entered()
            with pytest.raises(TimeoutError):
                await asyncio.wait_for(rt.run("room", "lead", requested_by=OWNER, wait_for=[task],
                                              messages=[Message.user("Do not post")]), 0.05)
        finally:
            pause.release()
        assert (await task.wait()).status == "completed"
        assert seen == [TaskSource(message_id="q", seq=seq)]
        assert [msg.text for msg in await rt.stored_messages("room")] == ["Question"]
    model.assert_done()


@pytest.mark.asyncio
async def test_public_question_retry_never_duplicates_the_message_or_exposes_a_private_task() -> None:
    owner = OWNER
    model = ScriptedProvider([Text("Public answer")])
    async with asyncio.timeout(20), host(MemoryStore(), model) as rt:
        question = Message.user("Question", author=owner, id="question")

        with pytest.raises(TypeError, match="request_id"):
            await rt.start_task("room", "lead", "Missing ID", by=owner)  # type: ignore[call-overload]
        with pytest.raises(TypeError, match="request_id"):
            await rt.start_task("room", "lead", question, by=owner, request_id="other")  # type: ignore[call-overload]
        with pytest.raises(TypeError, match="reply_to"):
            await rt.start_task("room", "lead", question, by=owner, reply_to=1)  # type: ignore[call-overload]

        with pytest.raises(TypeError, match="publish_results"):
            await rt.start_task("room", "lead", question, by=owner, publish_results=True)  # type: ignore[call-overload]
        assert not await rt.tasks("room")
        assert not await rt.stored_messages("room")

        async def submit() -> str:
            task = await rt.start_task(
                "room", "lead", question, by=owner, inherit_context=True, publish_result=True,
            )
            return task.id

        one, two = await asyncio.gather(submit(), submit())
        assert one == two
        [task] = await rt.wait_tasks("room", [one], by=owner)
        assert task.result == "Public answer"
        assert await submit() == one
        with pytest.raises(InvalidArgumentError):
            await rt.start_task("room", "lead", question, by="user:other")
        with pytest.raises(InvalidArgumentError):
            await rt.start_task("room", "lead", replace(question, content="Other"),
                                            by=owner, inherit_context=True, publish_result=True)
        with pytest.raises(InvalidArgumentError):
            await rt.start_task("room", "lead", "Question", by=owner, request_id="question",
                                inherit_context=True, publish_result=True)
        [asked, answered] = await rt.stored_messages("room")
        assert asked.id == answered.metadata["replyTo"] == "question"
        assert answered.metadata["taskId"] == task.id
        assert [m.text for m in model.requests[0].messages] == ["[user:sam] Question"]
    model.assert_done()


@pytest.mark.asyncio
async def test_wait_reports_failed_tasks_and_does_not_publish_or_reserve_the_next_run() -> None:
    # Exhaust the model script on the second task to force a provider failure.
    model = ScriptedProvider([Text("Ready")])
    async with asyncio.timeout(15), host(MemoryStore(), model) as rt:
        good = await rt.start_task("room", "lead", "First", by=OWNER, request_id="ok")
        await good.wait()
        failed = await rt.start_task("room", "lead", "Second", by=OWNER, request_id="bad", publish_result=True)
        snapshots = await rt.wait_tasks("room", [failed, good], by=OWNER)
        assert [item.status for item in snapshots] == ["failed", "completed"]
        with pytest.raises(InvalidArgumentError):
            await rt.run("room", "lead", requested_by=OWNER, run_id="blocked", wait_for=[good, failed],
                         messages=[Message.user("Do not post")])
        with pytest.raises(InvalidArgumentError):
            await failed.publish_result(by=OWNER)
        assert [r.kind for r in (await rt.thread_usage("room", by=OWNER)).runs] == ["team", "team"]
        assert not await rt.stored_messages("room")
        assert model.overdrawn == 1
