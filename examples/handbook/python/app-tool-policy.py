import asyncio
from datetime import timedelta
from typing import Any
from unittest import TestCase

from stonetread import (
    agui,
    WorkerSettings,
    Agent,
    Answer,
    Approval,
    PermissionDecision,
    MemoryStore,
    Message,
    Runtime,
    ToolContext,
    tool,
)
from stonetread.errors import AnswerNotAllowedError
from stonetread.testing import Call, ScriptedProvider, Text


def runtime_with(provider, tool, data):
    return Runtime(
        store=MemoryStore(),
        model_providers=[provider],
        agents=[Agent("assistant", model="scripted", tools=[tool])],
        data=data,
        worker=WorkerSettings(flush_interval=0.001),
    )


class FakeMailer:
    def __init__(self):
        self.sent = []


@tool(approval=True)
async def send_mail(ctx: ToolContext, to: str, subject: str, body: str) -> str:
    """메일 발송기에 전달할 메시지를 기록한다."""
    ctx.data["mailer"].sent.append((to, subject, body))
    return f"{to}에게 보냈다"


def transfer_gate(args: dict[str, Any], ctx: ToolContext) -> PermissionDecision:
    if args["amount"] > 10_000_000:
        return PermissionDecision.deny("한 번에 1,000만 원을 넘게 보낼 수 없다")  # 묻지 않고 거절한다
    if args["amount"] > 100_000:
        return PermissionDecision.approval(
            f"{args['to']}에게 {args['amount']}원을 보낼까요?", expires_in=timedelta(hours=1)
        )
    return PermissionDecision.open()


@tool(gate=transfer_gate)
async def transfer(ctx: ToolContext, to: str, amount: int) -> str:
    """돈을 보낸다. 10만 원이 넘으면 승인을 받고, 1,000만 원이 넘으면 보내지 않는다."""
    # 승인을 거쳐 실행되면 승인한 사람이 있다. gate가 열었으면 None이다.
    ctx.data["bank"].append((to, amount, ctx.approved_by))
    return f"{amount}원을 보냈다"


def push_gate(args: dict[str, Any], ctx: ToolContext) -> PermissionDecision:
    if args["branch"] == "main":
        return PermissionDecision.deny("main에는 직접 push하지 않는다")
    return PermissionDecision.open()


@tool(gate=push_gate, approval=Approval(remember="github.push:{repo}"))
async def push(ctx: ToolContext, repo: str, branch: str) -> str:
    """저장소에 push한다."""
    ctx.data["git"].append((repo, branch))
    return f"{repo}에 {branch}를 push했다"


async def gate_refuses_without_asking():
    provider = ScriptedProvider(
        [
            Call("transfer", {"to": "민수", "amount": 20_000_000}),
            Text("한 번에 보낼 수 있는 금액을 넘었습니다"),
        ]
    )
    bank = []
    async with runtime_with(provider, transfer, {"bank": bank}) as runtime:
        run = await runtime.run(
            "t-1",
            "assistant",
            messages=[Message.user("민수에게 2천만 원 보내 줘", author="user:1")],
        )
        result = await run.wait()

        # 묻지 않고 거절했다. run은 끝까지 갔고, 열린 질문이 없고, 돈은 나가지 않았다.
        assert result.outcome == "succeeded"
        assert result.pending_questions == []
        assert bank == []
        # 거절의 이유가 그 호출의 결과로 모델에게 갔다.
        assert any("1,000만 원을 넘게" in m.text for m in provider.requests[1].messages)
        provider.assert_done()


async def only_the_requester_may_approve():
    provider = ScriptedProvider(
        [
            Call(
                "send_mail",
                {
                    "to": "team@example.com",
                    "subject": "회의 취소",
                    "body": "내일 회의는 취소합니다.",
                },
            ),
            Text("보냈습니다"),
        ]
    )
    mailer = FakeMailer()
    async with runtime_with(provider, send_mail, {"mailer": mailer}) as runtime:
        # requested_by를 주지 않았다. 사람 메시지의 글쓴이(user:1)가 시킨 사람이 된다.
        run = await runtime.run(
            "t-1",
            "assistant",
            messages=[Message.user("팀에 회의 취소 메일 보내 줘", author="user:1")],
        )
        ask = (await run.wait()).interrupts[0]

        # 시킨 사람이 아닌 user:2가 승인한다. 기본 규칙으로는 시킨 사람(user:1)만 답할 수 있다.
        with TestCase().assertRaises(AnswerNotAllowedError):
            await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:2")
        # 아무것도 저장되지 않았다. 질문은 열려 있고 메일은 나가지 않았다.
        assert len((await agui.snapshot(runtime, "t-1"))["pendingQuestions"]) == 1
        assert mailer.sent == []

        # 시킨 사람이 답하면 받는다.
        resumed = await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:1")
        await resumed.wait()
        assert len(mailer.sent) == 1
        provider.assert_done()


async def remembered_approval_skips_the_second_question():
    provider = ScriptedProvider(
        [
            Call("push", {"repo": "acme/site", "branch": "feature"}),
            Call("push", {"repo": "acme/site", "branch": "fix"}),
            Text("두 브랜치를 push했습니다"),
        ]
    )
    git = []
    async with runtime_with(provider, push, {"git": git}) as runtime:
        # 여기서도 메시지의 글쓴이(user:1)가 시킨 사람이다. 기억한 승인은 그 사람의 일에 맞는다.
        run = await runtime.run(
            "t-1",
            "assistant",
            messages=[Message.user("feature와 fix를 push해 줘", author="user:1")],
        )
        ask = (await run.wait()).interrupts[0]

        assert ask.remember.key == "github.push:acme/site"
        assert ask.remember.upto == "thread"
        resumed = await runtime.answer(
            "t-1", [Answer.approve(ask.id, remember="thread")], by="user:1"
        )
        result = await resumed.wait()

        # 두 번째 push는 같은 키(github.push:acme/site)라서 묻지 않고 실행했다.
        assert result.outcome == "succeeded"
        assert len(git) == 2
        grants = await runtime.grants(granted_by="user:1")
        assert [g.key for g in grants] == ["github.push:acme/site"]
        provider.assert_done()


async def main() -> None:
    await gate_refuses_without_asking()
    await only_the_requester_may_approve()
    await remembered_approval_skips_the_second_question()
    print("모든 검증을 통과했습니다.")


if __name__ == "__main__":
    asyncio.run(main())
