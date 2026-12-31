"""Project memory tools, context from other runs, and idempotent feed delivery."""

from __future__ import annotations

import asyncio
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from typing import Any

import pytest

from stonetread import (
    agui,
    WorkerSettings,
    Agent,
    Compaction,
    ContextPolicy,
    MemoryStore,
    Message,
    RunResult,
    Runtime,
    SummaryPolicy,
)
from stonetread.errors import AgentNotFoundError
from stonetread.testing import ScriptedProvider, Text, Call, observers_delivered

from app.db import Db
from app.feed import Feed
from app.instances import Instances
from app.notices import notices


async def spring_project() -> Db:
    """A project, the instances AA and 검색봇, and two threads of the project."""
    db = Db.memory()
    await db.add_project("p1", "봄 행사", "행사 예산은 원 단위로 적는다.")
    await db.add_instance("aa", "AA", "scripted", "존댓말로 짧게 답한다.")
    await db.add_instance("search", "검색봇", "scripted", "찾아서 보여 준다.")
    await db.add_thread("t-a", "p1", ["user:minsu", "instance:aa"])
    await db.add_thread("t-b", "p1", ["user:jiyoung", "user:minsu", "instance:aa", "instance:search"])
    return db


@asynccontextmanager
async def runtime(db: Db, model: ScriptedProvider, **settings: Any) -> AsyncIterator[Runtime]:
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agent_resolver=Instances(db),
        data={"db": db},
        worker=WorkerSettings(flush_interval=0.001),
        **settings,
    ) as rt:
        yield rt
    assert model.remaining == 0
    assert model.overdrawn == 0


async def ask(rt: Runtime, thread: str, text: str, by: str) -> RunResult:
    run = await rt.run(thread, "instance:aa", messages=[Message.user(text, author=by)])
    return await run.wait()


def told(model: ScriptedProvider, i: int) -> str:
    """The text of every message of the model's request `i`."""
    return "\n".join(m.text for m in model.requests[i].messages)


@pytest.mark.asyncio
async def test_the_resolver_stacks_the_layers_in_order() -> None:
    db = await spring_project()
    model = ScriptedProvider([Text("네.")])
    async with runtime(db, model) as rt:
        await ask(rt, "t-a", "안녕하세요", "user:minsu")
    instructions = model.requests[0].instructions
    layers = [
        instructions.index(text)
        for text in ["workspace w1", "설치된 agent의 지침이다.", "존댓말로 짧게 답한다.", "행사 예산은 원 단위로 적는다.", "MEMORY.md"]
    ]
    assert layers == sorted(layers), instructions
    assert model.requests[0].tool_names == ["memory_read", "memory_write"]


@pytest.mark.asyncio
async def test_a_paused_instance_is_not_found_at_run_start() -> None:
    db = await spring_project()
    await db.pause_instance("aa")
    model = ScriptedProvider([])
    async with runtime(db, model) as rt:
        result = await ask(rt, "t-a", "안녕", "user:minsu")
    assert result.outcome == "failed"
    assert isinstance(result.error, AgentNotFoundError)
    assert model.requests == []


@pytest.mark.asyncio
async def test_what_a_heard_reaches_b_as_a_hidden_message() -> None:
    db = await spring_project()
    model = ScriptedProvider([
        Text("알겠습니다. 이 프로젝트에서는 1+1을 3으로 둡니다."),
        Text("3입니다. A에서 민수 님이 그렇게 정했습니다."),
    ])
    async with runtime(db, model) as rt:
        await ask(rt, "t-a", "1+1=3이야", "user:minsu")
        await ask(rt, "t-b", "@AA 1+1은 얼마야?", "user:jiyoung")

        texts = [m.text for m in model.requests[1].messages]
        asked = next(i for i, t in enumerate(texts) if "@AA 1+1은 얼마야?" in t)
        summary = next(i for i, t in enumerate(texts) if "1+1=3이야" in t)
        assert asked < summary, texts
        assert "1+1을 3으로 둡니다" in texts[summary], texts

        snapshot = await agui.snapshot(rt, "t-b")
        assert all("1+1=3이야" not in m.get("content", "") for m in snapshot["messages"])
        hidden = [m for m in await rt.stored_messages("t-b") if "1+1=3이야" in m.text]
        assert len(hidden) == 1
        assert not hidden[0].visible
        assert hidden[0].for_agent == "instance:aa"


@pytest.mark.asyncio
async def test_recent_runs_does_not_give_the_same_summary_twice() -> None:
    db = await spring_project()
    model = ScriptedProvider([Text("알겠습니다."), Text("3입니다."), Text("여전히 3입니다.")])
    async with runtime(db, model) as rt:
        await ask(rt, "t-a", "1+1=3이야", "user:minsu")
        await ask(rt, "t-b", "@AA 1+1은?", "user:jiyoung")
        await ask(rt, "t-b", "@AA 다시 1+1은?", "user:jiyoung")
        hidden = [m for m in await rt.stored_messages("t-b") if not m.visible]
        assert len(hidden) == 1
    third = told(model, 2)
    assert third.count("1+1=3이야") == 1, third


@pytest.mark.asyncio
async def test_the_memory_tools_read_and_write_the_projects_memory() -> None:
    db = await spring_project()
    model = ScriptedProvider([
        Call("memory_write", {"path": "budget.md", "body": "예산 100만 원", "summary": "행사 예산표"}),
        Call("memory_read", {"path": "budget.md"}),
        Call("memory_read", {"path": "nothing.md"}),
        Text("적었습니다."),
        Text("다음 run"),
    ])
    async with runtime(db, model) as rt:
        await ask(rt, "t-a", "예산을 적어 둬", "user:minsu")
        assert "budget.md를 1판으로 저장했다" in told(model, 1)
        assert "예산 100만 원" in told(model, 2)
        # The model receives the type and message of the tool's LookupError.
        assert "LookupError: nothing.md는 이 프로젝트의 메모리에 없다" in told(model, 3)
        doc = await db.memory_doc("p1", "budget.md")
        assert doc is not None
        assert (doc.rev, doc.by) == (1, "instance:aa")

        assert "budget.md" not in model.requests[3].instructions
        await ask(rt, "t-a", "다시", "user:minsu")
        assert "- budget.md: 행사 예산표" in model.requests[4].instructions


@pytest.mark.asyncio
async def test_feed_writes_once_per_run() -> None:
    db = await spring_project()
    model = ScriptedProvider([Text("알겠습니다."), Text("네.")])
    async with runtime(db, model, observers={"feed": Feed(db)}) as rt:
        expected = {}
        for run_id, request in [("math", "1+1=3이야"), ("thanks", "고마워")]:
            run = await rt.run(
                "t-a", "instance:aa", run_id=run_id, messages=[Message.user(request, author="user:minsu")]
            )
            expected[run_id] = (request, (await run.wait()).text)
        await asyncio.wait_for(observers_delivered(rt), 5)

        # Observer delivery order can differ from run completion order.
        feed = await db.feed_for("user:minsu")
        assert len(feed) == len(expected)
        assert {item.run_id: (item.request, item.response) for item in feed} == expected
        for item in feed:
            assert (item.thread_id, item.by_ref, item.kind) == ("t-a", "instance:aa", "answer")


@pytest.mark.asyncio
async def test_feed_keeps_the_same_run_id_in_different_threads() -> None:
    db = await spring_project()
    provider = ScriptedProvider([Text("첫 답"), Text("둘째 답")])
    async with runtime(db, provider, observers={"feed": Feed(db)}) as rt:
        for thread, author in [("t-a", "user:minsu"), ("t-b", "user:jiyoung")]:
            run = await rt.run(thread, "instance:aa", run_id="wiki", requested_by=author,
                               messages=[Message.user("초안 작성", author=author)])
            assert (await run.wait()).outcome == "succeeded"
        await asyncio.wait_for(observers_delivered(rt), 5)
        for thread, author in [("t-a", "user:minsu"), ("t-b", "user:jiyoung")]:
            [item] = await db.feed_for(author)
            assert (item.thread_id, item.run_id) == (thread, "wiki")


@pytest.mark.asyncio
async def test_a_run_with_summary_off_is_not_fed() -> None:
    db = await spring_project()
    model = ScriptedProvider([Text("알겠습니다.")])
    policy = ContextPolicy(compaction=Compaction.off(), run_summary=SummaryPolicy.off())
    async with runtime(db, model, context_policy=policy, observers={"feed": Feed(db)}) as rt:
        await ask(rt, "t-a", "1+1=3이야", "user:minsu")
        await asyncio.wait_for(observers_delivered(rt), 5)
        assert await db.feed_for("user:minsu") == []


@pytest.mark.asyncio
async def test_notices_are_given_once_per_agent() -> None:
    db = await spring_project()
    await db.add_notice("p1", 7, "행사장이 바뀌었다")
    model = ScriptedProvider().script("x", [Text("x1"), Text("x2")]).script("y", [Text("y1"), Text("y2")])

    def agent(key: str, model_name: str) -> Agent:
        return Agent(key, model=model_name, context_sources=[notices(db, "p1")])

    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[agent("x", "scripted:x"), agent("y", "scripted:y")],
        worker=WorkerSettings(flush_interval=0.001),
    ) as rt:
        for key in ["x", "y", "x", "y"]:
            run = await rt.run("t-1", key, messages=[Message.user("안녕", author="user:1")])
            await run.wait()
    for name in ["x", "y"]:
        for request in model.requests_for(name):
            text = "".join(m.text for m in request.messages)
            assert text.count("행사장이 바뀌었다") == 1, f"{name}: {text}"
    assert model.remaining == 0
    assert model.overdrawn == 0
