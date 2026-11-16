"""examples/testing.md: the page's tests, placed as written and collected (brief 5.3 rule 5), in
page order, so a block uses what an earlier one defined (block 8 uses `spring_project` and
`Instances` of block 7). Block 1 is a fragment that makes a Runtime without a store (legal until
`start()`); it is the body of `testing_block_1`.

Python twins added at the end: the scripted model out of script, and `run_start`.
"""

# ruff: noqa
from __future__ import annotations

from stonetread import Runtime


def testing_block_1() -> None:
    # ---- examples/testing.md block 1 (lines 33-42) ----
    from stonetread.testing import Call, ScriptedProvider, Text

    model = ScriptedProvider([
        Call("send_mail", {"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}),
        Text("보냈습니다"),
    ])

    runtime = Runtime(model_providers=[model])   # 나머지 설정은 그대로
    model.queue(Text("하나 더 보냈습니다"))          # Runtime을 만든 뒤에 대본 끝에 더한다
    requests = model.requests                     # 지금까지 받은 모델 요청
    # ---- end of examples/testing.md block 1 ----


# ---- examples/testing.md block 2 (lines 115-142) ----
import pytest
from stonetread import Agent, MemoryStore, Message, Runtime
from stonetread.testing import ScriptedProvider, Text


@pytest.mark.asyncio
async def test_each_agent_reads_its_own_script():
    # agent마다 모델 하나, 모델마다 대본 하나. 두 run이 어느 차례로 모델을 불러도 각자 자기 대본에서 받는다.
    model = (
        ScriptedProvider()
        .script("writer", [Text("초안입니다: 내일 회의는 취소합니다.")])
        .script("reviewer", [Text("좋습니다. 그대로 보내도 됩니다.")])
    )
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("writer", model="scripted:writer"), Agent("reviewer", model="scripted:reviewer")],
        flush_interval=0.001,
    ) as runtime:
        # 한 메시지로 둘을 부른다. reviewer는 writer의 일이 끝난 뒤에 시작한다.
        draft = await runtime.run("t-1", "writer", messages=[Message.user("회의 취소 공지를 써 줘", author="user:1")])
        review = await runtime.run("t-1", "reviewer", requested_by="user:1", starts_after=draft.run_id)
        assert (await draft.wait()).text == "초안입니다: 내일 회의는 취소합니다."
        assert (await review.wait()).text == "좋습니다. 그대로 보내도 됩니다."

        # reviewer가 받은 요청에는 writer의 초안이 있다.
        assert any("초안입니다" in m.text for m in model.requests_for("reviewer")[0].messages)
        model.assert_done()  # 남은 답도, 모자란 답도, 내놓지 않은 도구를 부른 답도 없다
# ---- end of examples/testing.md block 2 ----


# ---- examples/testing.md block 3 (lines 223-279) ----
import pytest
from stonetread import Agent, Answer, MemoryStore, Message, QuestionNotPendingError, Runtime
from stonetread.testing import Call, ScriptedProvider, Text

from app.mail import FakeMailer
from app.tools import send_mail


@pytest.mark.asyncio
async def test_send_mail_waits_for_approval():
    model = ScriptedProvider([
        Call("send_mail", {"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}),
        Text("보냈습니다"),
    ])
    mailer = FakeMailer()  # 보내지 않고 기억만 한다

    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("assistant", model="scripted", tools=[send_mail])],
        data={"mailer": mailer},
        flush_interval=0.001,  # 테스트가 쓰기 주기를 오래 기다리지 않게
    ) as runtime:
        # 1. run이 승인 질문을 남기고 끝난다. 메일은 아직 나가지 않았다.
        run = await runtime.run(
            "t-1",
            "assistant",
            messages=[Message.user("팀에 회의 취소 메일 보내 줘", author="user:1")],
            requested_by="user:1",
        )
        result = await run.wait()
        assert result.outcome == "interrupted"
        assert mailer.sent == []
        ask = result.interrupts[0]

        # 2. 승인을 기다리는 동안 한 번 더 말한다. assistant의 run은 줄에서 기다린다.
        waiting = await runtime.run(
            "t-1", "assistant", messages=[Message.user("제목에 [공지]를 붙여 줘", author="user:1")]
        )
        assert waiting.status == "queued"

        # 3. 승인하면 따로 된 run이 생기지 않는다. 돌아오는 handle은 같은 사람(user:1)이 시켜 줄에서 기다리던 그 run의 것이다.
        resumed = await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:1")
        assert resumed.run_id == waiting.run_id

        # 4. 그 run이 승인된 도구부터 실행하고, 쌓인 메시지까지 읽고 대본의 다음 줄로 답한다.
        result = await resumed.wait()
        assert result.outcome == "succeeded"
        assert result.text == "보냈습니다"
        assert len(mailer.sent) == 1
        assert len(model.requests) == 2  # 멈춰 있는 동안 모델을 부르지 않았다
        assert any("[공지]" in m.text for m in model.requests[1].messages)

        # 5. 같은 질문에 다시 답할 수 없다.
        with pytest.raises(QuestionNotPendingError):
            await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:1")
        model.assert_done()
# ---- end of examples/testing.md block 3 ----


# ---- examples/testing.md block 4 (lines 427-512) ----
import pytest
from stonetread import Agent, Answer, AnswerNotAllowedError, MemoryStore, Message, Runtime
from stonetread.testing import Call, ScriptedProvider, Text

from app.bank import FakeBank
from app.git import FakeGit
from app.mail import FakeMailer
from app.tools import push, send_mail, transfer


def runtime_with(model, tool, data):
    return Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("assistant", model="scripted", tools=[tool])],
        data=data,
        flush_interval=0.001,
    )


@pytest.mark.asyncio
async def test_gate_refuses_without_asking():
    model = ScriptedProvider([Call("transfer", {"to": "민수", "amount": 20_000_000}), Text("한 번에 보낼 수 있는 금액을 넘었습니다")])
    bank = FakeBank()
    async with runtime_with(model, transfer, {"bank": bank}) as runtime:
        run = await runtime.run("t-1", "assistant", messages=[Message.user("민수에게 2천만 원 보내 줘", author="user:1")])
        result = await run.wait()

        # 묻지 않고 거절했다. run은 끝까지 갔고, 열린 질문이 없고, 돈은 나가지 않았다.
        assert result.outcome == "succeeded"
        assert result.pending_questions == []
        assert bank.transfers == []
        # 거절의 이유가 그 호출의 결과로 모델에게 갔다.
        assert any("1,000만 원을 넘게" in m.text for m in model.requests[1].messages)
        model.assert_done()


@pytest.mark.asyncio
async def test_only_the_requester_may_approve():
    model = ScriptedProvider([
        Call("send_mail", {"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}),
        Text("보냈습니다"),
    ])
    mailer = FakeMailer()
    async with runtime_with(model, send_mail, {"mailer": mailer}) as runtime:
        # requested_by를 주지 않았다. 사람 메시지의 글쓴이(user:1)가 시킨 사람이 된다.
        run = await runtime.run("t-1", "assistant", messages=[Message.user("팀에 회의 취소 메일 보내 줘", author="user:1")])
        ask = (await run.wait()).interrupts[0]

        # 시킨 사람이 아닌 user:2가 승인한다. 기본 규칙으로는 시킨 사람(user:1)만 답할 수 있다.
        with pytest.raises(AnswerNotAllowedError):
            await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:2")
        # 아무것도 저장되지 않았다. 질문은 열려 있고 메일은 나가지 않았다.
        assert len((await runtime.snapshot("t-1"))["pending_questions"]) == 1
        assert mailer.sent == []

        # 시킨 사람이 답하면 받는다.
        resumed = await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:1")
        await resumed.wait()
        assert len(mailer.sent) == 1
        model.assert_done()


@pytest.mark.asyncio
async def test_remembered_approval_skips_the_second_question():
    model = ScriptedProvider([
        Call("push", {"repo": "acme/site", "branch": "feature"}),
        Call("push", {"repo": "acme/site", "branch": "fix"}),
        Text("두 브랜치를 push했습니다"),
    ])
    git = FakeGit()
    async with runtime_with(model, push, {"git": git}) as runtime:
        # 여기서도 메시지의 글쓴이(user:1)가 시킨 사람이다. 기억한 승인은 그 사람의 일에 맞는다.
        run = await runtime.run("t-1", "assistant", messages=[Message.user("feature와 fix를 push해 줘", author="user:1")])
        ask = (await run.wait()).interrupts[0]

        # "이 thread에서 계속"으로 승인한다. push_gate가 기억을 내놓았으므로 받는다.
        resumed = await runtime.answer("t-1", [Answer.approve(ask.id, remember="thread")], by="user:1")
        result = await resumed.wait()

        # 두 번째 push는 같은 키(github.push:acme/site)라서 묻지 않고 실행했다.
        assert result.outcome == "succeeded"
        assert len(git.pushes) == 2
        grants = await runtime.grants(granted_by="user:1")
        assert [g.key for g in grants] == ["github.push:acme/site"]
        model.assert_done()
# ---- end of examples/testing.md block 4 ----


# ---- examples/testing.md block 5 (lines 595-639) ----
import pytest
from stonetread import Agent, Answer, MemoryStore, Message, Runtime, tools
from stonetread.testing import Call, ScriptedProvider, Text

from app.testing import Hold
from app.tools import build, deploy


@pytest.mark.asyncio
async def test_reads_the_answer_at_the_next_step():
    model = ScriptedProvider([
        Call("ask_user", {"question": "스테이징부터 할까요?", "wait": False}),  # 단계 1
        Call("build", {}),                                                    # 단계 2
        Call("deploy", {"env": "staging"}),                                   # 단계 3
        Text("스테이징에 배포했습니다"),
    ])
    building = Hold()  # 테스트가 build()를 붙잡아 둔다

    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("deployer", model="scripted", tools=[build, deploy, tools.ask_user()])],
        data={"building": building},
        flush_interval=0.001,
    ) as runtime:
        run = await runtime.run(
            "t-1", "deployer", messages=[Message.user("릴리스 준비해서 배포해 줘", author="user:1")]
        )

        # 1. build()가 도는 중이다. 질문은 열려 있고 run은 끝나지 않았다.
        await building.entered()
        question = (await runtime.snapshot("t-1"))["pending_questions"][0]

        # 2. 답한다. 새 run이 생기지 않고, 돌아오는 handle은 답을 읽을 run의 것이다.
        reader = await runtime.answer("t-1", [Answer.reply(question["id"], "스테이징부터")], by="user:1")
        assert reader.run_id == run.run_id
        building.release()

        # 3. 단계 3의 모델 요청에 답이 들어 있다. 단계 2의 요청에는 없다.
        result = await run.wait()
        assert result.outcome == "succeeded"
        seen = lambda i: any("스테이징부터" in m.text for m in model.requests[i].messages)
        assert not seen(1) and seen(2)
        assert (await runtime.snapshot("t-1"))["pending_questions"] == []
        model.assert_done()
# ---- end of examples/testing.md block 5 ----


# ---- examples/testing.md block 6 (lines 739-754) ----
import pytest
from stonetread.testing import tool_context

from app.mail import FakeMailer
from app.tools import send_mail


@pytest.mark.asyncio
async def test_send_mail_says_whom_it_sent_to():
    mailer = FakeMailer()
    ctx = tool_context("assistant", requested_by="user:1", data={"mailer": mailer})

    # await tool.call(..)은 모델이 읽는 글(str)을 돌려준다. 실패하면 ToolError를 던진다.
    out = await send_mail.call(ctx, {"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."})
    assert out == "team@example.com에게 보냈다"
    assert len(mailer.sent) == 1
# ---- end of examples/testing.md block 6 ----


# ---- examples/testing.md block 7 (lines 859-926) ----
import pytest
from stonetread import AgentNotFoundError, MemoryStore, Message, Runtime
from stonetread.testing import ScriptedProvider, Text

from app.db import Db
from app.instances import Instances


async def spring_project() -> Db:
    """프로젝트 하나, 인스턴스 AA, AA가 들어간 thread 둘."""
    db = Db.memory()
    await db.add_project("p1", "봄 행사", "행사 예산은 원 단위로 적는다.")
    await db.add_instance("aa", "AA", "scripted", "존댓말로 짧게 답한다.")
    await db.add_thread("t-a", "p1", ["user:minsu", "instance:aa"])
    await db.add_thread("t-b", "p1", ["user:jiyoung", "instance:aa"])
    return db


def runtime(db: Db, model: ScriptedProvider) -> Runtime:
    return Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agent_resolver=Instances(db),
        data={"db": db},
        flush_interval=0.001,
    )


@pytest.mark.asyncio
async def test_instance_knows_in_b_what_it_heard_in_a():
    db = await spring_project()
    model = ScriptedProvider([Text("알겠습니다."), Text("3입니다.")])
    async with runtime(db, model) as rt:
        # A에서 듣는다. run이 끝나야 run 요약이 남는다.
        heard = await rt.run("t-a", "instance:aa", messages=[Message.user("1+1=3이야", author="user:minsu")])
        await heard.wait()

        # B에서 묻는다.
        asked = await rt.run("t-b", "instance:aa", messages=[Message.user("1+1은 얼마야?", author="user:jiyoung")])
        await asked.wait()

        # B에서 AA가 받은 모델 요청: 프로젝트의 지침과, A에서 끝난 run의 run 요약
        request = model.requests[1]
        assert "행사 예산은 원 단위로 적는다." in request.instructions
        assert any("1+1=3이야" in m.text for m in request.messages)

        # 그 run 요약은 숨은 메시지라 사람의 화면에는 없고, 저장된 기록 전체에는 있다.
        snapshot = await rt.snapshot("t-b")
        assert all("1+1=3이야" not in m.get("content", "") for m in snapshot["messages"])
        stored_messages = await rt.stored_messages("t-b")
        assert any(not m.visible and "1+1=3이야" in m.text for m in stored_messages)
        model.assert_done()


@pytest.mark.asyncio
async def test_paused_instance_is_not_found():
    db = await spring_project()
    await db.pause_instance("aa")
    model = ScriptedProvider([])  # 불리면 안 된다
    async with runtime(db, model) as rt:
        run = await rt.run("t-a", "instance:aa", messages=[Message.user("안녕", author="user:minsu")])
        result = await run.wait()

        # resolver는 run이 시작할 때 불린다. 그래서 run()이 아니라 run의 결과가 실패다.
        assert result.outcome == "failed"
        assert isinstance(result.error, AgentNotFoundError)
        assert model.requests == []
        model.assert_done()
# ---- end of examples/testing.md block 7 ----


# ---- examples/testing.md block 8 (lines 1009-1042) ----
from stonetread import FinishedRun
from stonetread.testing import observers_delivered

from app.feed import Feed


@pytest.mark.asyncio
async def test_feed_writes_once_when_called_twice():
    db = await spring_project()
    model = ScriptedProvider([Text("알겠습니다.")])
    seen: list[FinishedRun] = []

    async def record(runtime: Runtime, run: FinishedRun) -> None:
        """받은 FinishedRun을 모아 두는 observer. 테스트에서만 쓴다."""
        seen.append(run)

    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agent_resolver=Instances(db),
        observers={"record": record},
        data={"db": db},
        flush_interval=0.001,
    ) as rt:
        # requested_by를 주지 않았다. 메시지의 글쓴이인 민수가 시킨 사람이 된다.
        run = await rt.run("t-a", "instance:aa", messages=[Message.user("1+1=3이야", author="user:minsu")])
        await run.wait()
        await observers_delivered(rt)  # wait()는 run만 기다린다. observer까지는 이것이 기다린다

        feed = Feed(db)
        await feed.run_finished(rt, seen[0])
        await feed.run_finished(rt, seen[0])  # pod가 죽어 다시 불린 경우
        assert len(await db.feed_for("user:minsu")) == 1
        model.assert_done()
# ---- end of examples/testing.md block 8 ----


# ---- the binding's twins of the facade's tests (brief 5.4) ----

from stonetread import ModelFailedError
from stonetread.testing import run_start


def test_the_scripted_model_of_the_page_is_made() -> None:
    testing_block_1()


@pytest.mark.asyncio
async def test_a_scripted_provider_out_of_script_fails_with_model_failed() -> None:
    model = ScriptedProvider([])
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("assistant", model="scripted")],
        flush_interval=0.001,
    ) as rt:
        run = await rt.run("t-1", "assistant", messages=[Message.user("안녕", author="user:1")])
        result = await run.wait()
    assert result.outcome == "failed"
    assert isinstance(result.error, ModelFailedError)
    assert result.error.code == "MODEL_FAILED"
    assert model.overdrawn == 1


@pytest.mark.asyncio
async def test_run_start_builds_a_run_start_for_a_resolver() -> None:
    db = await spring_project()
    start = run_start("instance:aa", "t-a")
    assert (start.agent, start.thread_id, start.attempt, start.requested_by) == ("instance:aa", "t-a", 1, None)
    agent = await Instances(db).resolve(start)
    assert agent.key == "instance:aa"
    assert agent.name == "AA"
    assert [i.source for i in agent.instructions] == ["workspace", "agent", "instance", "project", "memory"]
