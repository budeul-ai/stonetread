import asyncio

from stonetread import ToolContext, tool
from stonetread.testing import tool_context


class FakeMailer:
    def __init__(self):
        self.sent = []


@tool(approval=True)
async def send_mail(ctx: ToolContext, to: str, subject: str, body: str) -> str:
    """메일 발송기에 전달할 메시지를 기록한다."""
    ctx.data["mailer"].sent.append((to, subject, body))
    return f"{to}에게 보냈다"


async def main():
    mailer = FakeMailer()
    ctx = tool_context("assistant", requested_by="user:1", data={"mailer": mailer})

    # await tool.call(..)은 모델이 읽는 글(str)을 돌려준다. 실패하면 ToolError를 던진다.
    out = await send_mail.call(
        ctx, {"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}
    )
    assert out == "team@example.com에게 보냈다"
    assert len(mailer.sent) == 1
    print("모든 검증을 통과했습니다.")


if __name__ == "__main__":
    asyncio.run(main())
