"""Plans keep a stable identity across requests and runtime restarts."""
import asyncio

import pytest

from stonetread import Agent, Answer, MemoryStore, Message, RunRef, Runtime, tool
from stonetread.dispatch import DispatchPlan
from stonetread.errors import InvalidArgumentError
from stonetread.store import MysqlStore
from stonetread.testing import Call, Pause, Reply, ScriptedProvider, Text


@tool(approval=True)
async def publish() -> str:
    """Publish the minutes."""
    return "published"


async def exercise(store: MemoryStore | MysqlStore) -> None:
    model = ScriptedProvider([Call("publish"), Text("found"), Text("summarized")])
    msg = Message.user("minutes", author="user:sam", id="m1")
    plan = DispatchPlan.start("search").then_on_success("summary")

    def host() -> Runtime:
        return Runtime(store=store, model_providers=[model], agents=[
            Agent("search", model="scripted", tools=[publish]),
            Agent("summary", model="scripted"),
        ])

    async with host() as rt:
        job = await rt.dispatch("thread", msg, plan=plan)
        assert not job.replayed
        waiting = await job.wait()
        assert waiting.status == "waiting_input"
        assert waiting.steps[1].status == "pending" and waiting.final_message is None
        assert job.message_id == "m1" and job.thread_id == "thread"
        first = waiting.steps[0].run_id
        assert first is not None
        with pytest.raises(InvalidArgumentError):
            await rt.dispatch("thread", msg, plan=DispatchPlan.start("other"))
    async with host() as rt:
        job = await rt.dispatch_handle("thread", "m1")
        question = (await (await rt.run_handle(RunRef("thread", first))).wait()).interrupts[0]
        continued = await rt.answer("thread", [Answer.approve(question.id)], by="user:sam")
        done = await job.wait()
        assert done.status == "succeeded"
        assert done.steps[0].first_run_id == first
        assert done.steps[0].run_id == continued.run_id
        for run in (continued, await rt.run_handle(continued.run_ref), await rt.run_handle(RunRef("thread", first))):
            owning = await run.dispatch()
            assert owning is not None and (await owning.snapshot()) == done
        assert done.final_message and done.final_message.text == "summarized"
        replay = await rt.dispatch("thread", msg, plan=plan)
        assert replay.replayed and (await replay.snapshot()) == done
        failure = await rt.dispatch("thread", Message.user("fail", author="user:sam"),
                                    plan=DispatchPlan.start("missing").then_on_success("summary"))
        result = await failure.wait()
        assert result.status == "failed" and result.steps[1].status == "skipped"
        pause = Pause()
        model.queue(Reply.text("pending").pause_after(0, pause))
        live = await rt.dispatch("thread", Message.user("new", author="user:sam"), plan=plan)
        try:
            await pause.entered()
            task = asyncio.create_task(live.wait())
            await asyncio.sleep(0)
            task.cancel()
            with pytest.raises(asyncio.CancelledError):
                await task
            assert (await live.snapshot()).status == "running"
            await live.cancel()
        finally:
            pause.release()
        assert (await live.wait()).status == "cancelled"
    model.assert_done()


@pytest.mark.asyncio
async def test_dispatch_memory() -> None:
    await asyncio.wait_for(exercise(MemoryStore()), 20)


@pytest.mark.asyncio
@pytest.mark.mysql
async def test_dispatch_mysql(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    await asyncio.wait_for(exercise(store), 45)



@pytest.mark.asyncio
async def test_agui_dispatch_new_messages_only_and_rolls_back() -> None:
    model = ScriptedProvider([Text("search"), Text("summary"), Text("follow-up")])
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("search", model="scripted"), Agent("summary", model="scripted")],
    ) as rt:
        body = {
            "threadId": "t", "runId": "req", "state": {}, "context": [],
            "tools": [], "forwardedProps": {},
            "messages": [{"id": "m1", "role": "user", "content": "minutes"}],
        }
        first = DispatchPlan.start("search").then_on_success("summary")
        [job] = await rt.dispatch_agui("t", body, by="user:sam", plans={"m1": first})
        assert (await job.wait()).status == "succeeded"
        assert await rt.dispatch_agui("t", body, by="user:sam", plans={}) == []
        body["messages"] = [
            {"id": "m1", "role": "user", "content": "minutes"},
            {"id": "m2", "role": "user", "content": "next"},
        ]
        with pytest.raises(InvalidArgumentError):
            await rt.dispatch_agui("t", body, by="user:sam", plans={})
        [job] = await rt.dispatch_agui(
            "t", body, by="user:sam",
            plans={"m2": DispatchPlan.start("summary").client_tools([])},
        )
        result = await job.wait()
        assert result.message_id == "m2"
        assert result.final_message and result.final_message.text == "follow-up"
    model.assert_done()


async def check_queued_turns(store: MemoryStore | MysqlStore) -> None:
    pause = Pause()
    model = ScriptedProvider([
        Reply.text("answer-A").pause_after(0, pause), Text("answer-B"), Text("answer-C")
    ])
    plan = DispatchPlan.start("helper")
    async with Runtime(
        store=store, model_providers=[model], agents=[Agent("helper", model="scripted")]
    ) as rt:
        jobs = []
        try:
            for key in ("A", "B", "C"):
                question = Message.user(f"question-{key}", author="user:sam", id=key)
                jobs.append(await rt.dispatch("waiting", question, plan=plan))
                if key == "A":
                    await pause.entered()
        finally:
            pause.release()
        for job in jobs:
            assert (await job.wait()).status == "succeeded"
        for i in (1, 2):
            turns = [m.text.split()[-1] for m in model.requests[i].messages if m.role != "system"]
            assert turns == ["question-A", "answer-A", "question-B", "answer-B", "question-C"][:2*i+1]
    model.assert_done()


@pytest.mark.asyncio
async def test_dispatch_separates_queued_inputs() -> None:
    await asyncio.wait_for(check_queued_turns(MemoryStore()), 15)


@pytest.mark.asyncio
@pytest.mark.mysql
async def test_dispatch_separates_queued_mysql_inputs(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    await asyncio.wait_for(check_queued_turns(store), 30)
