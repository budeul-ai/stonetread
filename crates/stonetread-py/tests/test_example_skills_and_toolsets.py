"""examples/skills-and-toolsets.md: the Python blocks and the page's claims.

Block 1 is `app/skills.py`, blocks 3 and 4 are `app/toolsets.py`; block 5 (the answer endpoint) is
`app/server_answer.py`, with the server page's tests. Block 2 uses names the page assumes
(`runtime`, `thread`, `request`, `me`, `db`) and is the body of `skills_block_2`, unchanged. Block 6
is the page's own two tests, placed as written and collected (brief 5.3 rule 5).

The page's two `class Instances` blocks are parts of one class: `PageInstances` below joins them
with the `__init__` the page assumes (`self.db`).
"""

from __future__ import annotations

from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from pathlib import Path
from typing import Any

import pytest

from stonetread import Agent, MemoryStore, Message, RunResult, Runtime, SkillNotFoundError
from stonetread import Skill as _Skill
from stonetread.mcp import McpToolset
from stonetread.testing import Call, ScriptedProvider, Text, run_start

from app import skills, toolsets
from app.db import ConnectorRow, Db, Instance, SkillRow
from app.web import User
from support.wait import wait_idle, wait_until


async def skills_block_2(runtime: Runtime, thread: str, request: Any, me: User, db: Db) -> None:
    # ---- examples/skills-and-toolsets.md block 2 (lines 267-280) ----
    # HTTP 서버에 붙이기의 run 핸들러 안에서.
    received = await runtime.receive(thread, request, by=me.author)

    # "/이름"으로 시작하는 메시지는 그 스킬을 고른 것이다. 메시지는 그대로 저장되어 있다.
    first = received.messages[0].text if received.messages else ""
    picked = first[1:].split()[0] if first.startswith("/") and len(first) > 1 else None

    for agent in await db.responders(thread, received.messages):
        await runtime.run(
            thread, agent,
            client_tools=received.client_tools,
            requested_by=me.author,
            skills=[picked] if picked else [],   # 그 run의 지침에 본문이 든다
        )
    # ---- end of examples/skills-and-toolsets.md block 2 ----


# ---- examples/skills-and-toolsets.md block 6 (lines 717-781) ----
import pytest
from stonetread import Agent, Answer, AnswerNotAllowedError, MemoryStore, Message, Runtime, Skill
from stonetread.testing import Call, ScriptedToolset, ScriptedProvider, Text


@pytest.mark.asyncio
async def test_toolset_tool_waits_for_approval():
    # gate를 주지 않았으니 모든 호출이 승인을 거친다. 계정은 지영의 것이고, 승인은 지영만 한다.
    notion = ScriptedToolset(
        "notion",
        tools={"create_page": "Notion에 페이지를 만든다"},
        results={"create_page": {"url": "https://notion.example/p/1"}},
        account="jiyoung@example.com",
        account_owner="user:jiyoung",
    )
    model = ScriptedProvider([
        Call("notion__create_page", {"title": "11월 15일 회의록"}),
        Text("페이지를 만들었습니다"),
    ])
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("notes", model="scripted", toolsets=[notion])],
        flush_interval=0.001,
    ) as runtime:
        # 1. 승인 질문을 남기고 끝난다. toolset은 아직 불리지 않았다.
        run = await runtime.run("t-1", "notes", messages=[Message.user("회의록을 Notion에 올려 줘", author="user:minsu")])
        result = await run.wait()
        assert result.outcome == "interrupted"
        ask = result.interrupts[0]
        assert ask.toolset == "notion"
        assert notion.calls == []

        # 2. 시킨 사람(민수)이 승인하려 하면 받지 않는다. 계정의 주인이 아니다. 아무것도 저장되지 않는다.
        with pytest.raises(AnswerNotAllowedError):
            await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:minsu")
        assert notion.calls == []

        # 3. 계정의 주인(지영)이 승인하면 이어 가는 run이 toolset을 부르고 답한다.
        resumed = await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:jiyoung")
        result = await resumed.wait()
        assert result.text == "페이지를 만들었습니다"
        assert len(notion.calls) == 1
        model.assert_done()  # 남은 답도, 모자란 답도, 내놓지 않은 도구를 부른 답도 없다


@pytest.mark.asyncio
async def test_model_reads_a_skill():
    model = ScriptedProvider([Call("read_skill", {"name": "meeting-notes"}), Text("회의록을 정리했습니다")])
    skill = Skill("meeting-notes", "회의록을 쓰는 방법", "결정, 할 일, 다음 회의 셋으로 나눠 쓴다.")
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("notes", model="scripted", skills=[skill])],
        flush_interval=0.001,
    ) as runtime:
        run = await runtime.run("t-1", "notes", messages=[Message.user("방금 회의 정리해 줘", author="user:minsu")])
        await run.wait()

        # 첫 요청의 지침에는 목록만 있고, 본문은 도구 결과로 두 번째 요청에 온다.
        first, second = model.requests[0], model.requests[1]
        assert "meeting-notes" in first.instructions
        assert "다음 회의 셋으로" not in first.instructions
        assert any("다음 회의 셋으로" in m.text for m in second.messages)
        model.assert_done()
# ---- end of examples/skills-and-toolsets.md block 6 ----


class PageInstances(skills.Instances, toolsets.Instances):  # type: ignore[misc]
    """The page's `Instances`: its skills (block 1) and toolsets (block 3)."""

    def __init__(self, db: Db) -> None:
        self.db = db


FIXTURE = Path(__file__).parent / "fixtures" / "skills" / "meeting-notes"
THREAD = "t-n"


async def notes_bot() -> tuple[Db, Instance]:
    db = Db.memory()
    await db.add_project("p1", "봄 행사", "행사 예산은 원 단위로 적는다.")
    await db.add_instance("notes", "노트봇", "scripted", "회의록을 남긴다.")
    await db.add_thread(THREAD, "p1", ["user:minsu", "instance:notes"])
    await db.add_agent_skill_dir("assistant", FIXTURE)
    await db.add_instance_skill(
        "notes",
        SkillRow("skill-7", "glossary", "회사에서 쓰는 말과 줄임말. 낯선 말이 나오면 쓴다."),
        "# 용어\n\n- AN: Agent Navigator",
    )
    inst = await db.active_instance("instance:notes")
    assert inst is not None
    return db, inst


async def notes_agent(db: Db, inst: Instance) -> Agent:
    return Agent(inst.key, name=inst.name, model="scripted", skills=await PageInstances(db).skills(inst))


@asynccontextmanager
async def notes_runtime(agent: Agent, model: ScriptedProvider) -> AsyncIterator[Runtime]:
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=[agent], flush_interval=0.001) as rt:
        yield rt
    assert model.remaining == 0
    assert model.overdrawn == 0


async def ask(rt: Runtime, text: str, skills: list[str] | None = None) -> RunResult:
    run = await rt.run(THREAD, "instance:notes", messages=[Message.user(text, author="user:minsu")], skills=skills or [])
    return await run.wait()


def told(model: ScriptedProvider, i: int) -> str:
    return "\n".join(m.text for m in model.requests[i].messages)


@pytest.mark.asyncio
async def test_skills_from_a_directory_a_lazy_loader_and_a_preloaded_rule_reach_the_agent() -> None:
    db, inst = await notes_bot()
    found = await PageInstances(db).skills(inst)
    assert all(isinstance(s, _Skill) for s in found)
    assert sorted(s.name for s in found) == ["glossary", "house-rules", "meeting-notes"]  # one list, by name

    # Block 1's resolve puts them in the agent, with the instance's model (the Rust twin checks the
    # Rust page's fragment, which leaves the model out and is refused).
    agent = await PageInstances(db).resolve(run_start("instance:notes", THREAD))
    assert (agent.key, agent.name, agent.model) == ("instance:notes", "노트봇", "scripted")
    assert sorted(agent.skills) == ["glossary", "house-rules", "meeting-notes"]
    assert agent.toolsets == []

    model = ScriptedProvider([Call("read_skill", {"name": "glossary"}), Text("용어를 읽었습니다")])
    async with notes_runtime(await notes_agent(db, inst), model) as rt:
        await ask(rt, "AN이 뭐야?")
    instructions = model.requests[0].instructions
    assert "meeting-notes" in instructions and "glossary" in instructions, instructions
    assert "사람의 연락처와 계좌 번호는 적지 않는다." in instructions, "house-rules is preloaded"
    assert "AN: Agent Navigator" in told(model, 1)  # the lazy loader (a partial of an async method)


@pytest.mark.asyncio
async def test_a_picked_skill_puts_its_body_in_that_runs_instructions() -> None:
    db, inst = await notes_bot()
    model = ScriptedProvider([Text("회의록을 정리했습니다")])
    async with notes_runtime(await notes_agent(db, inst), model) as rt:
        me = User("user:minsu", "민수")
        request = {
            "threadId": THREAD, "runId": "client-run", "state": {}, "tools": [], "context": [],
            "forwardedProps": {}, "resume": [],
            "messages": [{"id": "u1", "role": "user", "content": "/meeting-notes 방금 회의 정리해 줘"}],
        }
        await skills_block_2(rt, THREAD, request, me, db)
        await wait_until(lambda: model.remaining == 0)
        await wait_idle(rt, THREAD)
    assert "결정, 할 일, 다음 회의 셋으로 나눠 쓴다." in model.requests[0].instructions


@pytest.mark.asyncio
async def test_a_picked_skill_the_agent_lacks_fails_the_run_with_skill_not_found() -> None:
    db, inst = await notes_bot()
    model = ScriptedProvider([])
    async with notes_runtime(await notes_agent(db, inst), model) as rt:
        result = await ask(rt, "/minutes 정리해 줘", skills=["minutes"])
    assert result.outcome == "failed"
    assert isinstance(result.error, SkillNotFoundError)
    assert model.requests == []


@pytest.mark.asyncio
async def test_read_skill_file_reads_a_listed_file() -> None:
    db, inst = await notes_bot()
    model = ScriptedProvider([
        Call("read_skill", {"name": "meeting-notes"}),
        Call("read_skill_file", {"name": "meeting-notes", "path": "references/format.md"}),
        Text("형식대로 썼습니다"),
    ])
    async with notes_runtime(await notes_agent(db, inst), model) as rt:
        await ask(rt, "방금 회의 정리해 줘")
    assert "references/format.md" in told(model, 1), "the file is listed"
    assert "## 할 일" in told(model, 2)


@pytest.mark.asyncio
async def test_a_second_miss_says_stop_looking() -> None:
    db, inst = await notes_bot()
    model = ScriptedProvider([
        Call("read_skill", {"name": "minutes"}),
        Call("read_skill_file", {"name": "meeting-notes", "path": "references/template.md"}),
        Text("찾지 못했습니다"),
    ])
    async with notes_runtime(await notes_agent(db, inst), model) as rt:
        await ask(rt, "회의록 양식으로 정리해 줘")
    first = told(model, 1)
    assert "minutes" in first and "meeting-notes" in first, first
    assert "Not found again. Do not look for other names or paths" in told(model, 2)


@pytest.mark.asyncio
async def test_a_preloaded_skill_is_in_the_first_request_and_not_in_the_list() -> None:
    db, inst = await notes_bot()
    model = ScriptedProvider([Text("네")])
    async with notes_runtime(await notes_agent(db, inst), model) as rt:
        await ask(rt, "안녕")
    instructions = model.requests[0].instructions
    assert "사람의 연락처와 계좌 번호는 적지 않는다." in instructions
    listed = instructions.split("- glossary")[1] if "- glossary" in instructions else ""
    assert "- house-rules" not in listed, instructions


@pytest.mark.asyncio
async def test_the_mcp_toolsets_of_the_page_build() -> None:
    db, inst = await notes_bot()
    await db.add_connector("notes", ConnectorRow("notion", "jiyoung@example.com", "user:jiyoung"))
    await db.add_connector("notes", ConnectorRow("slack", "x", "user:jiyoung"))
    found = await PageInstances(db).toolsets(inst)  # no server is contacted
    assert len(found) == 1, "only the Notion connector"
    assert isinstance(found[0], McpToolset)
    assert found[0].name == "notion"
    github = toolsets.github(db, ConnectorRow("github", "jiyoung", "user:jiyoung"))
    assert github.name == "github"
