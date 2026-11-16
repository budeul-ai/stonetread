"""examples/tools.md: the Python blocks and the page's claims.

Lines 81-125 and 327-331 are `app/tools.py`. Lines 177-181, 224-242 and 300-305 are fragments
that use names the page assumes (`runtime`, `thread`, `ask`, `me`); each is the body of a helper
below, unchanged. Lines 177-181 answer a retry question, which only a killed process leaves: that
scenario moves the clock and kills a runtime, so it stays Rust only and the helper is type-checked,
not run (brief 5.4).
"""

from __future__ import annotations

from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from dataclasses import dataclass

import pytest

from stonetread import (
    Agent,
    Answer,
    Author,
    MemoryStore,
    Message,
    PendingQuestion,
    QuestionNotPendingError,
    RememberNotOfferedError,
    RunHandle,
    RunResult,
    Runtime,
    tools,
)
from stonetread.testing import Call, ScriptedProvider, Text

from app.bank import FakeBank
from app.docs import FakeDocs
from app.git import FakeGit
from app.mail import FakeMailer
from app.tools import plan_release, push, search, send_mail, transfer
from support.wait import wait_idle, wait_until


async def tools_block_2(runtime: Runtime, thread: str) -> None:
    # ---- examples/tools.md block 2 (lines 202-206) ----
    snapshot = await runtime.snapshot(thread)
    for q in snapshot["pendingQuestions"]:  # Rust의 GET /threads/{id}와 같은 camelCase JSON의 dict
        if q["kind"] == "retry":
            # 은행을 보고 이미 나갔으면 다시 보내지 않는다.
            await runtime.answer(thread, [Answer.reject(q["id"], reason="이미 보냈다")], by="user:1")
    # ---- end of examples/tools.md block 2 ----


async def tools_block_3(runtime: Runtime, thread: str) -> None:
    # ---- examples/tools.md block 3 (lines 249-267) ----
    run = await runtime.run(
        thread,
        "assistant",
        messages=[Message.user("내일 회의를 취소한다고 팀에 메일 보내 줘", author="user:1")],
    )

    # 1. run이 승인 질문을 남기고 끝난다.
    result = await run.wait()
    assert result.outcome == "interrupted"
    ask = result.interrupts[0]
    print(ask.message)                             # "메일을 보낸다: team@example.com ..."

    # 2. 사람이 승인한다. 이어 갈 run의 handle이 돌아온다. 같은 사람이 시킨 그 agent의 줄 선 run이고,
    #    없으면 승인을 물은 run의 요청을 물려받은 run이 새로 생긴다.
    resumed = await runtime.answer(thread, [Answer.approve(ask.id)], by="user:1")

    # 3. 그 run이 승인된 도구를 먼저 실행하고 답을 마저 쓴다.
    result = await resumed.wait()
    print(result.text)                             # "팀에 메일을 보냈습니다."
    # ---- end of examples/tools.md block 3 ----


async def tools_block_4(runtime: Runtime, thread: str, ask: PendingQuestion, me: Author) -> None:
    # ---- examples/tools.md block 4 (lines 325-330) ----
    from stonetread.tools import ask_user

    agent = Agent("assistant", model="qwen3.7-plus", tools=[ask_user()])   # ask_user(wait=True)로 고정한다

    # 답할 때. 돌아오는 handle은 답을 읽을 run의 것이다.
    await runtime.answer(thread, [Answer.reply(ask.id, {"choice": "화요일"})], by=me)
    # ---- end of examples/tools.md block 4 ----


@dataclass
class Setup:
    model: ScriptedProvider
    mailer: FakeMailer
    bank: FakeBank
    git: FakeGit
    docs: FakeDocs
    runtime: Runtime

    async def ask(self, thread: str, text: str) -> RunHandle:
        return await self.runtime.run(thread, "assistant", messages=[Message.user(text, author="user:1")])

    def told(self, i: int) -> str:
        """The text of the model's request `i`."""
        return "\n".join(m.text for m in self.model.requests[i].messages)


@asynccontextmanager
async def setup(*script: Text | Call) -> AsyncIterator[Setup]:
    model = ScriptedProvider(script)
    mailer, bank, git = FakeMailer(), FakeBank(), FakeGit()
    docs = FakeDocs(["11월 회의록: 예산을 정했다", "10월 회의록: 장소를 정했다", "행사 안내"])
    agent = Agent(
        "assistant",
        model="scripted",
        tools=[search, send_mail, transfer, push, plan_release, tools.ask_user()],
    )
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[agent],
        data={"mailer": mailer, "bank": bank, "git": git, "docs": docs},
        flush_interval=0.001,
    ) as runtime:
        yield Setup(model, mailer, bank, git, docs, runtime)
    assert model.remaining == 0
    assert model.overdrawn == 0


def interrupts(result: RunResult) -> list[PendingQuestion]:
    assert result.outcome == "interrupted", result
    return list(result.interrupts)


@pytest.mark.asyncio
async def test_search_reads_the_apps_state_from_the_context() -> None:
    async with setup(Call("search", {"query": "회의록"}), Text("찾았습니다")) as s:
        await (await s.ask("t-1", "회의록 찾아 줘")).wait()
        assert s.docs.searched == [("t-1", "회의록", 5)]  # the default of `limit`
        assert "11월 회의록: 예산을 정했다\n10월 회의록: 장소를 정했다" in s.told(1)


@pytest.mark.asyncio
async def test_send_mail_asks_with_its_description_and_argument_values() -> None:
    arguments = {"body": "내일 회의는 취소합니다.", "subject": "회의 취소", "to": "team@example.com"}
    async with setup(Call("send_mail", arguments)) as s:
        asks = interrupts(await (await s.ask("t-1", "메일 보내 줘")).wait())
        assert asks[0].message == "메일을 보낸다: team@example.com, 회의 취소, 내일 회의는 취소합니다."
        assert asks[0].kind == "approval"
        assert s.mailer.sent == []


@pytest.mark.asyncio
async def test_a_transfer_up_to_100000_runs_without_asking() -> None:
    async with setup(Call("transfer", {"to": "민수", "amount": 100_000}), Text("보냈습니다")) as s:
        result = await (await s.ask("t-1", "민수에게 10만 원")).wait()
        assert result.outcome == "succeeded"
        assert len(s.bank.transfers) == 1
        assert s.bank.transfers[0].amount == 100_000
        assert s.bank.transfers[0].approver is None  # a gate opened it


@pytest.mark.asyncio
async def test_a_transfer_above_100000_asks() -> None:
    async with setup(Call("transfer", {"to": "민수", "amount": 100_001})) as s:
        asks = interrupts(await (await s.ask("t-1", "민수에게 보내 줘")).wait())
        assert asks[0].message == "민수에게 100001원을 보낼까요?"
        assert asks[0].expires_at is not None  # the gate gave the question an hour
        assert s.bank.transfers == []


@pytest.mark.asyncio
async def test_a_transfer_above_10000000_is_refused_without_asking() -> None:
    async with setup(Call("transfer", {"to": "민수", "amount": 20_000_000}), Text("보낼 수 없습니다")) as s:
        result = await (await s.ask("t-1", "민수에게 2천만 원")).wait()
        assert result.outcome == "succeeded"
        assert result.pending_questions == []
        assert "한 번에 1,000만 원을 넘게 보낼 수 없다" in s.told(1)
        assert s.bank.transfers == []


@pytest.mark.asyncio
async def test_an_approved_transfer_reads_who_approved_it() -> None:
    async with setup(Call("transfer", {"to": "민수", "amount": 300_000}), Text("보냈습니다")) as s:
        asks = interrupts(await (await s.ask("t-1", "민수에게 30만 원")).wait())
        await (await s.runtime.answer("t-1", [Answer.approve(asks[0].id)], by="user:1")).wait()
        assert len(s.bank.transfers) == 1
        approver = s.bank.transfers[0].approver
        assert isinstance(approver, Author)
        assert approver == "user:1"


@pytest.mark.asyncio
async def test_push_offers_remember_keyed_by_the_repo() -> None:
    async with setup(Call("push", {"repo": "acme/site", "branch": "feature"})) as s:
        asks = interrupts(await (await s.ask("t-1", "push해 줘")).wait())
        assert asks[0].message == "acme/site에 push할까요?"
        assert asks[0].remember is not None
        assert asks[0].remember.key == "github.push:acme/site"


@pytest.mark.asyncio
async def test_push_to_main_is_refused_even_with_a_remembered_approval() -> None:
    async with setup(Call("push", {"repo": "acme/site", "branch": "main"}), Text("main에는 push하지 않았습니다")) as s:
        await s.runtime.grant(
            "assistant", "github.push:acme/site", requested_by="user:1", every_thread=True, granted_by="user:1"
        )
        result = await (await s.ask("t-1", "main에 push해 줘")).wait()
        assert result.outcome == "succeeded"
        assert "main에는 직접 push하지 않는다" in s.told(1)
        assert s.git.pushes == []


@pytest.mark.asyncio
async def test_the_approval_flow_of_the_page(capsys: pytest.CaptureFixture[str]) -> None:
    arguments = {"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}
    async with setup(Call("send_mail", arguments), Text("팀에 메일을 보냈습니다.")) as s:
        await tools_block_3(s.runtime, "t-1")
        assert len(s.mailer.sent) == 1  # the mail is sent once
        assert s.mailer.sent[0].to == "team@example.com"
        assert s.mailer.sent[0].by == "user:1"
    out = capsys.readouterr().out
    assert out == "메일을 보낸다: team@example.com, 회의 취소, 내일 회의는 취소합니다.\n팀에 메일을 보냈습니다.\n"


@pytest.mark.asyncio
async def test_answering_twice_is_question_not_pending() -> None:
    async with setup(Call("send_mail", {"to": "a@example.com", "subject": "s", "body": "b"}), Text("보냈습니다")) as s:
        asks = interrupts(await (await s.ask("t-1", "보내 줘")).wait())
        first = await s.runtime.answer("t-1", [Answer.approve(asks[0].id)], by="user:1")
        with pytest.raises(QuestionNotPendingError):
            await s.runtime.answer("t-1", [Answer.approve(asks[0].id)], by="user:1")
        await first.wait()
        assert len(s.mailer.sent) == 1


@pytest.mark.asyncio
async def test_remember_on_send_mail_is_remember_not_offered() -> None:
    async with setup(Call("send_mail", {"to": "a@example.com", "subject": "s", "body": "b"})) as s:
        asks = interrupts(await (await s.ask("t-1", "보내 줘")).wait())
        with pytest.raises(RememberNotOfferedError):
            await s.runtime.answer("t-1", [Answer.approve(asks[0].id, remember="thread")], by="user:1")
        assert len((await s.runtime.snapshot("t-1"))["pendingQuestions"]) == 1


@pytest.mark.asyncio
async def test_ask_user_waits_when_the_model_says_so() -> None:
    async with setup(Call("ask_user", {"question": "어느 요일로 할까요?", "wait": True}), Text("화요일로 하겠습니다")) as s:
        asks = interrupts(await (await s.ask("t-1", "회의 잡아 줘")).wait())
        assert asks[0].message == "어느 요일로 할까요?"
        result = await (await s.runtime.answer("t-1", [Answer.reply(asks[0].id, "화요일")], by="user:1")).wait()
        assert result.text == "화요일로 하겠습니다"
        assert "화요일" in s.told(1)


@pytest.mark.asyncio
async def test_ask_user_without_waiting_goes_on() -> None:
    async with setup(Call("ask_user", {"question": "스테이징부터 할까요?", "wait": False}), Text("우선 준비하겠습니다")) as s:
        result = await (await s.ask("t-1", "릴리스 준비해 줘")).wait()
        assert result.outcome == "succeeded"
        assert result.text == "우선 준비하겠습니다"
        pending = (await s.runtime.snapshot("t-1"))["pendingQuestions"]
        assert len(pending) == 1
        assert pending[0]["blocking"] is False


@pytest.mark.asyncio
async def test_ask_user_answered_with_a_reply_reaches_the_model() -> None:
    async with setup(Call("ask_user", {"question": "어느 요일?", "wait": True}), Text("화요일로 잡았습니다")) as s:
        asks = interrupts(await (await s.ask("t-1", "회의 잡아 줘")).wait())
        await tools_block_4(s.runtime, "t-1", asks[0], Author("user:1"))
        await wait_idle(s.runtime, "t-1")
        await wait_until(lambda: len(s.model.requests) == 2)
        assert "화요일" in s.told(1)


@pytest.mark.asyncio
async def test_plan_release_posts_a_question_and_the_run_goes_on() -> None:
    async with setup(Call("plan_release", {"version": "1.4.0"}), Text("준비를 시작했습니다")) as s:
        result = await (await s.ask("t-1", "1.4.0 릴리스 준비해 줘")).wait()
        assert result.outcome == "succeeded"
        pending = (await s.runtime.snapshot("t-1"))["pendingQuestions"]
        assert len(pending) == 1
        question = pending[0]["id"]
        assert question.endswith(":q1")
        assert pending[0]["choices"] == ["보낸다", "보내지 않는다"]
        assert f"질문 {question}의 답은" in s.told(1)
        stored = await s.runtime.stored_messages("t-1")
        assert any(m.id == f"card-{question}" for m in stored)
