"""examples/tools.md lines 81-125 and 327-331, as written; and the tools `build` and `deploy` of
examples/testing.md "기다리지 않는 질문" (the page imports them from app.tools)."""

# ---- examples/tools.md block 1 (lines 77-124) ----
from datetime import timedelta
from typing import Any

from stonetread import Gate, ToolContext, tool


@tool(idempotent=True)
async def search(ctx: ToolContext, query: str, limit: int = 5) -> str:
    """프로젝트 문서에서 찾는다."""
    hits = await ctx.data["docs"].search(ctx.thread_id, query, limit)
    return "\n".join(hits)


@tool(approval=True)
async def send_mail(ctx: ToolContext, to: str, subject: str, body: str) -> str:
    """메일을 보낸다."""
    await ctx.data["mailer"].send(ctx.requested_by, to, subject, body)
    return f"{to}에게 보냈다"


def transfer_gate(args: dict[str, Any], ctx: ToolContext) -> Gate:
    if args["amount"] > 10_000_000:
        return Gate.deny("한 번에 1,000만 원을 넘게 보낼 수 없다")   # 묻지 않고 거절한다
    if args["amount"] > 100_000:
        return Gate.approval(f"{args['to']}에게 {args['amount']}원을 보낼까요?", expires_in=timedelta(hours=1))
    return Gate.open()


@tool(gate=transfer_gate)
async def transfer(ctx: ToolContext, to: str, amount: int) -> str:
    """돈을 보낸다. 10만 원이 넘으면 승인을 받고, 1,000만 원이 넘으면 보내지 않는다."""
    # 승인을 거쳐 실행되면 승인한 사람이 있다. gate가 열었으면 None이다.
    await ctx.data["bank"].transfer(to, amount, ctx.approved_by)
    return f"{amount}원을 보냈다"


def push_gate(args: dict[str, Any], ctx: ToolContext) -> Gate:
    if args["branch"] == "main":
        return Gate.deny("main에는 직접 push하지 않는다")
    # 기억을 내놓는다. 저장소를 키에 넣어서, "계속"이라고 하면 같은 저장소의 push만 다시 묻지 않는다.
    return Gate.approval(f"{args['repo']}에 push할까요?", remember=f"github.push:{args['repo']}")


@tool(gate=push_gate)
async def push(ctx: ToolContext, repo: str, branch: str) -> str:
    """저장소에 push한다."""
    await ctx.data["git"].push(repo, branch)
    return f"{repo}에 {branch}를 push했다"
# ---- end of examples/tools.md block 1 ----


# ---- examples/tools.md block 5 (lines 352-356) ----
@tool
async def plan_release(ctx: ToolContext, version: str) -> str:
    """릴리스를 준비한다."""
    question = await ctx.post_question("릴리스 노트를 고객에게도 보낼까요?", choices=["보낸다", "보내지 않는다"])
    return f"{version} 준비를 시작했다. 질문 {question.id}의 답은 나중에 메시지로 온다."
# ---- end of examples/tools.md block 5 ----


# ---- the tools of examples/testing.md "기다리지 않는 질문" (the app's own) ----
@tool
async def build(ctx: ToolContext) -> str:
    """릴리스를 빌드한다. 테스트가 Hold로 붙잡아 둘 수 있다."""
    await ctx.data["building"].wait()
    return "빌드했다"


@tool
async def deploy(env: str) -> str:
    """정한 환경에 배포한다."""
    return f"{env}에 배포했다"
