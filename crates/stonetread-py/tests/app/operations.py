"""examples/operations.md block 4 (send_mail), as written. Added: the imports the block assumes."""

from stonetread import ToolContext, tool  # added

# ---- examples/operations.md block 4 (lines 312-318) ----
@tool(approval=True, idempotent=True)
async def send_mail(ctx: ToolContext, to: str, subject: str, body: str) -> str:
    """메일을 보낸다. 같은 tool call로는 한 번만 나간다."""
    # 메일 서비스가 같은 키의 두 번째 요청을 버린다. 그래서 다시 실행해도 된다.
    key = f"{ctx.thread_id}/{ctx.tool_call_id}"
    await ctx.data["mailer"].send_once(key, ctx.requested_by, to, subject, body)
    return f"{to}에게 보냈다"
# ---- end of examples/operations.md block 4 ----
