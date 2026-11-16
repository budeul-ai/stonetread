"""examples/multi-agent.md: the Python blocks and the page's claims.

Block 1 is `app/db_responders.py`; block 4's `Handoff` class is `app/handoff.py`. Blocks 2, 3 and 5
and block 4's lifespan lines use names the page assumes (`start`, `inst`, `runtime`, `thread`, `me`,
`url`, `db`, `app`); each is the body of a helper below, unchanged. Block 4's lifespan lines need
MySQL and a live model: they are type-checked, not run (brief 5.3 rule 4).

The Rust twins pause the scripted model (`Pause`, Rust only, brief 3.12). Here a run is held in its
`memory_read` tool instead: `HeldDb.memory_doc` waits on a `Hold` until the test releases it. Two
claims of `cancel_thread_stops_running_and_queued_runs` need a pause in the middle of a text and
are not checked here: the partial answer is kept and marked incomplete.
"""

from __future__ import annotations

import asyncio
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from typing import Any

import pytest

from stonetread import (
    Agent,
    Answer,
    Author,
    FinishedRun,
    InvalidArgumentError,
    MemoryStore,
    Message,
    MysqlStore,
    RunHandle,
    RunStart,
    Runtime,
    Tool,
    qwen_cloud,
)
from stonetread.testing import Call, ScriptedProvider, Text, observers_delivered, run_start

from app.db import Db, Instance, MemoryDoc
from app.feed import Feed
from app.handoff import Handoff
from app.instances import Instances
from app.testing import Hold
from app.web import User
from support.wait import wait_idle, wait_until


def multi_agent_block_2(start: RunStart, inst: Instance) -> Agent:
    # ---- examples/multi-agent.md block 2 (lines 110-120) ----
    # 사람의 이름은 글쓴이에 있다. 서버의 me.author가 이것이다. 문자열만 주면 이름이 없다.
    jiyoung = Author("user:jiyoung", name="지영")
    Message.user("@검색봇 @정리봇 지난주 회의록 찾아서 세 줄로 정리해 줘", author=jiyoung)

    # agent의 이름은 Instances.resolve에서 준다. 이 agent가 쓴 메시지에 붙는다.
    return Agent(
        start.agent,        # "instance:search"
        name=inst.name,     # "검색봇"
        model="qwen3.7-plus",   # 모델이 없으면 Agent(..)가 받지 않는다
        # ... 지침, 도구
    )
    # ---- end of examples/multi-agent.md block 2 ----


async def multi_agent_block_3(runtime: Runtime, thread: str) -> None:
    # ---- examples/multi-agent.md block 3 (lines 161-171) ----
    # 지영의 메시지. 지영이 시킨 검색봇의 run이 돌고 있다. 이 run은 줄에 섰다가, 도는 run이 다음 단계에서
    # 메시지를 읽을 때 "merged"가 된다. 시작하지 않고, wait()는 합친 run이 끝날 때 함께 끝난다.
    more = await runtime.run(thread, "instance:search", requested_by="user:jiyoung")

    # 민수의 메시지. 시킨 사람이 다르니 합치지 않는다. 지영의 run이 끝난 뒤에 차례가 온다.
    waiting = await runtime.run(thread, "instance:search", requested_by="user:minsu")
    assert waiting.status == "queued"

    # 민수의 두 번째 메시지. 민수가 시킨 검색봇의 run이 이미 줄 서 있으니 그 handle이 돌아온다.
    again = await runtime.run(thread, "instance:search", requested_by="user:minsu")
    assert again.run_id == waiting.run_id
    # ---- end of examples/multi-agent.md block 3 ----


async def multi_agent_block_4_lifespan(url: str, db: Db, app: Any) -> AsyncIterator[None]:
    # ---- examples/multi-agent.md block 4, part (lines 296-307) ----
    # lifespan에서. MysqlStore는 스키마를 올리지 않는다. migrate는 아직 올리지 않은 것만 올린다.
    store = MysqlStore(url)
    await store.migrate()
    async with Runtime(
        store=store,
        model_providers=[qwen_cloud()],
        agent_resolver=Instances(db),
        observers={"feed": Feed(db), "handoff": Handoff(db)},
        data={"db": db},
    ) as runtime:
        app.state.runtime = runtime
        yield
    # ---- end of examples/multi-agent.md block 4 ----


async def multi_agent_block_5(runtime: Runtime, thread: str, me: User) -> None:
    # ---- examples/multi-agent.md block 5 (lines 352-354) ----
    # 서버의 responders 순서대로. 정리봇은 검색봇의 일이 끝난 뒤에 시작한다.
    search = await runtime.run(thread, "instance:search", requested_by=me.author)
    await runtime.run(thread, "instance:summary", requested_by=me.author, starts_after=search.run_id)
    # ---- end of examples/multi-agent.md block 5 ----


THREAD = "t-notes"


class HeldDb(Db):
    """The application's database, whose `memory_doc` waits on a `Hold`: a run calling
    `memory_read` stays in that step until the test releases it."""

    def __init__(self, hold: Hold) -> None:
        super().__init__()
        self.hold = hold

    async def memory_doc(self, project: str, path: str) -> MemoryDoc | None:
        await self.hold.wait()
        return await super().memory_doc(project, path)


async def notes_thread(db: Db | None = None) -> Db:
    """A thread of 지영, 민수, 검색봇 and 정리봇, each instance with its own scripted model."""
    db = db or Db.memory()
    await db.add_project("p1", "봄 행사", "행사 예산은 원 단위로 적는다.")
    await db.add_instance("search", "검색봇", "scripted:search", "회의록을 찾는다.")
    await db.add_instance("summary", "정리봇", "scripted:summary", "회의록을 세 줄로 정리한다.")
    await db.add_thread(THREAD, "p1", ["user:jiyoung", "user:minsu", "instance:search", "instance:summary"])
    return db


class Seen:
    """An observer that keeps every finished run."""

    def __init__(self) -> None:
        self.runs: list[FinishedRun] = []

    async def run_finished(self, runtime: Runtime, run: FinishedRun) -> None:
        self.runs.append(run)


@asynccontextmanager
async def runtime(db: Db, model: ScriptedProvider, seen: Seen | None = None) -> AsyncIterator[Runtime]:
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agent_resolver=Instances(db),
        observers={"feed": Feed(db), "handoff": Handoff(db), "seen": seen or Seen()},
        data={"db": db},
        flush_interval=0.001,
    ) as rt:
        yield rt
    assert model.remaining == 0
    assert model.overdrawn == 0


JIYOUNG = Author("user:jiyoung", name="지영")


async def message(rt: Runtime, db: Db, text: str, by: Author) -> list[RunHandle]:
    """A person's message without a run, then a run of each instance it calls (the server's way)."""
    await rt.append(THREAD, [Message.user(text, author=by)])
    return [await rt.run(THREAD, agent, requested_by=by) for agent in await db.responders(THREAD, [Message.user(text)])]


async def events_until_idle(rt: Runtime) -> list[dict[str, Any]]:
    async def collect() -> list[dict[str, Any]]:
        return [dict(frame.event) async for frame in rt.subscribe(THREAD, until_idle=True)]

    return await asyncio.wait_for(collect(), 5)


def texts(events: list[dict[str, Any]]) -> str:
    """The agents' text in the stream, in order: the deltas, and the assistant messages of a join's
    catch-up snapshot (a run that ended before the stream opened is there, not in deltas)."""
    out = []
    for e in events:
        if e["type"] == "TEXT_MESSAGE_CONTENT":
            out.append(e["delta"])
        elif e["type"] == "MESSAGES_SNAPSHOT":
            out.extend(m.get("content", "") for m in e["messages"] if m.get("role") == "assistant")
    return "".join(out)


def test_the_fragments_of_the_page_build() -> None:
    start = run_start("instance:search", THREAD)
    inst = Instance("search", "assistant", "검색봇", None, "")
    # The block builds as written: its agent has a model, and its instructions and tools are
    # elided (`# ... 지침, 도구`).
    agent = multi_agent_block_2(start, inst)
    assert (agent.key, agent.name, agent.model) == ("instance:search", "검색봇", "qwen3.7-plus")
    message = Message.user("@검색봇 @정리봇 지난주 회의록 찾아서 세 줄로 정리해 줘", author=JIYOUNG)
    assert isinstance(message.author, Author)
    assert (message.author.id, message.author.name) == ("user:jiyoung", "지영")


@pytest.mark.asyncio
async def test_one_message_calling_two_agents_runs_them_in_turn_in_one_stream() -> None:
    db = await notes_thread()
    model = ScriptedProvider().script("search", [Text("회의록은 세 건입니다.")]).script("summary", [Text("하나, 둘, 셋.")])
    async with runtime(db, model) as rt:
        handles = await message(rt, db, "@검색봇 @정리봇 지난주 회의록 찾아서 세 줄로 정리해 줘", JIYOUNG)
        assert len(handles) == 2
        assert handles[1].status == "queued"  # one run at a time in a thread
        text = texts(await events_until_idle(rt))
        assert text.index("회의록은 세 건") < text.index("하나, 둘, 셋."), text


@pytest.mark.asyncio
async def test_the_second_agent_reads_the_firsts_answer_as_a_named_user_message() -> None:
    db = await notes_thread()
    model = (
        ScriptedProvider()
        .script("search", [Call("memory_read", {"path": "notes.md"}), Text("회의록은 세 건입니다.")])
        .script("summary", [Text("하나, 둘, 셋.")])
    )
    async with runtime(db, model) as rt:
        handles = await message(rt, db, "@검색봇 @정리봇 지난주 회의록 정리해 줘", JIYOUNG)
        await handles[1].wait()
        told = [m.text for m in model.requests_for("summary")[0].messages]
        assert "[지영] @검색봇 @정리봇 지난주 회의록 정리해 줘" in told, told
        assert "[검색봇] 회의록은 세 건입니다." in told, told
        assert all("notes.md" not in t for t in told), "no tool call of the first"


@pytest.mark.asyncio
async def test_a_running_agent_merges_the_same_persons_message() -> None:
    hold = Hold()
    db = await notes_thread(HeldDb(hold))
    model = ScriptedProvider().script(
        "search",
        [Call("memory_read", {"path": "notes.md"}), Text("지영 님, 찾았습니다."), Text("민수 님, 찾았습니다.")],
    )
    async with runtime(db, model) as rt:
        running = await rt.run(THREAD, "instance:search", messages=[Message.user("@검색봇 회의록", author=JIYOUNG)])
        await hold.entered()

        more_runs: list[RunHandle] = []
        original_run = rt.run

        async def keep(*args: Any, **kwargs: Any) -> RunHandle:
            handle = await original_run(*args, **kwargs)
            more_runs.append(handle)
            return handle

        rt.run = keep  # type: ignore[method-assign]  # to read the handles block 3 makes
        await multi_agent_block_3(rt, THREAD)
        rt.run = original_run  # type: ignore[method-assign]
        more, waiting, _again = more_runs
        hold.release()

        first = await running.wait()
        assert first.text == "지영 님, 찾았습니다."
        # 지영's second request joined the running run: its handle follows it to that run's result.
        merged = await more.wait()
        assert merged.text == first.text
        assert more.run_id != running.run_id
        assert (await waiting.wait()).text == "민수 님, 찾았습니다."
        await wait_idle(rt, THREAD)


@pytest.mark.asyncio
async def test_another_persons_request_waits_its_turn() -> None:
    hold = Hold()
    db = await notes_thread(HeldDb(hold))
    model = ScriptedProvider().script(
        "search", [Call("memory_read", {"path": "notes.md"}), Text("지영 님께"), Text("민수 님께")]
    )
    async with runtime(db, model) as rt:
        first = await rt.run(THREAD, "instance:search", messages=[Message.user("@검색봇 하나", author=JIYOUNG)])
        await hold.entered()
        second = await rt.run(THREAD, "instance:search", messages=[Message.user("@검색봇 둘", author="user:minsu")])
        assert second.status == "queued"
        hold.release()
        assert (await first.wait()).text == "지영 님께"
        assert (await second.wait()).text == "민수 님께"
        assert first.run_id != second.run_id


@pytest.mark.asyncio
async def test_handoff_starts_the_called_instance_once_even_if_told_twice() -> None:
    db = await notes_thread()
    model = (
        ScriptedProvider()
        .script("search", [Text("세 건입니다. @정리봇 정리해 주세요.")])
        .script("summary", [Text("하나, 둘, 셋.")])
    )
    seen = Seen()
    async with runtime(db, model, seen) as rt:
        run = await rt.run(THREAD, "instance:search", messages=[Message.user("@검색봇 찾아 줘", author=JIYOUNG)])
        await run.wait()
        await wait_until(lambda: model.remaining == 0)
        await wait_until(lambda: any(r.agent == "instance:summary" for r in seen.runs))
        await asyncio.wait_for(observers_delivered(rt), 5)
        searched = next(r for r in seen.runs if r.agent == "instance:search")

        # The same observer called again, as after a process died: the run id makes it one run.
        await Handoff(db).run_finished(rt, searched)
        await asyncio.wait_for(observers_delivered(rt), 5)
        summaries = [r for r in seen.runs if r.agent == "instance:summary"]
        assert len(summaries) == 1
        assert len(model.requests_for("summary")) == 1
        assert summaries[0].run_id == f"{searched.run_id}-instance:summary"
        assert summaries[0].requested_by == "user:jiyoung"


@pytest.mark.asyncio
async def test_the_run_request_stream_includes_the_run_a_handoff_started() -> None:
    db = await notes_thread()
    model = (
        ScriptedProvider()
        .script("search", [Text("세 건입니다. @정리봇 정리해 주세요.")])
        .script("summary", [Text("하나, 둘, 셋.")])
    )
    async with runtime(db, model) as rt:
        frames = rt.subscribe(THREAD, beginning=True, until_idle=True)
        await rt.run(THREAD, "instance:search", messages=[Message.user("@검색봇 찾아 줘", author=JIYOUNG)])

        async def collect() -> list[dict[str, Any]]:
            return [dict(frame.event) async for frame in frames]

        text = texts(await asyncio.wait_for(collect(), 5))
        assert "세 건입니다" in text and "하나, 둘, 셋." in text, text


def approval_tool(name: str) -> Tool:
    """A tool that asks for approval on every call and returns "done"."""
    return Tool.function(
        name, "Does something that needs approval.", {"type": "object"}, lambda ctx, arguments: "done", approval=True
    )


@pytest.mark.asyncio
async def test_starts_after_lets_the_summary_wait_for_the_search_and_its_approval() -> None:
    model = (
        ScriptedProvider()
        .script("search", [Call("publish", {}), Text("회의록을 올렸습니다.")])
        .script("summary", [Text("올린 회의록을 정리했습니다.")])
    )
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[
            Agent("instance:search", name="검색봇", model="scripted:search", tools=[approval_tool("publish")]),
            Agent("instance:summary", name="정리봇", model="scripted:summary"),
        ],
        flush_interval=0.001,
    ) as rt:
        me = User("user:jiyoung", "지영")
        await multi_agent_block_5(rt, THREAD, me)

        async def asked() -> list[Any]:
            return list((await rt.snapshot(THREAD))["pending_questions"])

        await wait_until(asked)
        await asyncio.sleep(0.03)  # a few write cycles: the summary has not started
        assert model.requests_for("summary") == []

        ask = (await asked())[0]
        await (await rt.answer(THREAD, [Answer.approve(ask["id"])], by=me.author)).wait()
        await wait_until(lambda: len(model.requests_for("summary")) == 1)
        read = any("회의록을 올렸습니다." in m.text for m in model.requests_for("summary")[0].messages)
        assert read, "the summary read the search's last answer"
        await wait_until(lambda: model.remaining == 0)
        await wait_idle(rt, THREAD)
    assert model.remaining == 0
    assert model.overdrawn == 0


@pytest.mark.asyncio
async def test_cancel_thread_stops_running_and_queued_runs() -> None:
    hold = Hold()
    db = await notes_thread(HeldDb(hold))
    model = ScriptedProvider().script("search", [Call("memory_read", {"path": "notes.md"})])
    seen = Seen()
    async with runtime(db, model, seen) as rt:
        running = await rt.run(THREAD, "instance:search", messages=[Message.user("@검색봇 찾아 줘", author=JIYOUNG)])
        queued = await rt.run(THREAD, "instance:summary", requested_by=JIYOUNG)
        await hold.entered()

        await rt.cancel_thread(THREAD)
        hold.release()
        assert (await running.wait()).outcome == "cancelled"
        assert (await queued.wait()).outcome == "cancelled"
        assert model.requests_for("summary") == [], "the queued run never started"

        await asyncio.wait_for(observers_delivered(rt), 5)
        assert [(r.agent, r.outcome) for r in seen.runs] == [("instance:search", "cancelled")]


@pytest.mark.asyncio
async def test_a_message_without_a_run_reaches_another_screen_in_a_wrapping_run() -> None:
    db = await notes_thread()
    model = ScriptedProvider()
    async with runtime(db, model) as rt:
        screen = rt.subscribe(THREAD)
        first = await asyncio.wait_for(anext(screen), 5)  # the join's catch-up: the screen is on
        await rt.append(THREAD, [Message.user("내일은 쉽니다", author="user:minsu")])

        async def wrapping_run() -> list[dict[str, Any]]:
            events: list[dict[str, Any]] = []
            caught_up = first.seq is not None
            async for frame in screen:
                if not caught_up:
                    caught_up = frame.seq is not None
                    continue
                events.append(dict(frame.event))
                if frame.event["type"] == "RUN_FINISHED":
                    break
            return events

        events = await asyncio.wait_for(wrapping_run(), 5)
        await screen.aclose()  # type: ignore[attr-defined]
        assert "내일은 쉽니다" in repr(events), events
        assert events[0]["type"] == "RUN_STARTED", events


@pytest.mark.asyncio
async def test_a_message_during_a_run_reaches_another_screen_as_custom_stonetread_message() -> None:
    hold = Hold()
    db = await notes_thread(HeldDb(hold))
    model = ScriptedProvider().script("search", [Call("memory_read", {"path": "notes.md"}), Text("찾는 중")])
    async with runtime(db, model) as rt:
        running = await rt.run(THREAD, "instance:search", messages=[Message.user("@검색봇 찾아 줘", author=JIYOUNG)])
        await hold.entered()
        screen = rt.subscribe(THREAD)
        await asyncio.wait_for(anext(screen), 5)  # the screen is on
        await rt.append(THREAD, [Message.user("저도 궁금해요", author="user:minsu")])

        async def news() -> dict[str, Any]:
            async for frame in screen:
                if frame.event["type"] == "CUSTOM" and frame.event["name"] == "stonetread.message":
                    return dict(frame.event)
            raise AssertionError("the stream ended")

        custom = await asyncio.wait_for(news(), 5)
        await screen.aclose()  # type: ignore[attr-defined]
        assert "저도 궁금해요" in repr(custom), custom
        hold.release()
        await running.wait()
