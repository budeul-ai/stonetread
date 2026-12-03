import asyncio

from stonetread import Agent, Answer, PermissionDecision, MemoryStore, Message, Runtime, ToolContext
from stonetread.mcp import McpToolset, ToolsetTool
from stonetread.testing import Call, ScriptedProvider, Text


def carrier_gate(tool: ToolsetTool, ctx: ToolContext) -> PermissionDecision:
    if tool.name == "track_parcel":
        return PermissionDecision.open()
    if tool.name == "book_pickup":
        return PermissionDecision.approval("acme-east 계정으로 수거를 예약할까요?")
    return PermissionDecision.deny("등록되지 않은 배송 도구입니다.")


async def main() -> None:
    # Deskhand 데모 서버가 정의한 로컬 acme-east 계정.
    carrier = McpToolset(
        "carrier", "http://127.0.0.1:18085/mcp",
        account="acme-east", account_owner="user:sam",
        credentials=lambda request: "demo-token-east-7f3a",
        tools=["track_parcel", "book_pickup"], idempotent=["track_parcel"], gate=carrier_gate,
    )
    agent = Agent("orders", model="scripted", toolsets=[carrier])
    model = ScriptedProvider([
        Call("carrier__track_parcel", {"order_id": "O-123"}),
        Call("carrier__book_pickup", {"order_id": "O-123", "date": "2026-12-02"}),
        Text("O-123 배송을 확인하고 수거를 예약했습니다."),
    ])
    async with Runtime(store=MemoryStore(), agents=[agent], model_providers=[model]) as runtime:
        run = await runtime.run("orders-chat", "orders", messages=[
            Message.user("O-123을 조회하고 12월 2일 수거를 예약해 줘.", author="user:lee"),
        ])
        first = await run.wait()
        assert first.outcome == "interrupted", "배송 데모 서버와 연결 후 수거 승인을 기다려야 합니다."
        [question] = first.interrupts
        resumed = await runtime.answer(run, [Answer.approve(question.id)], by="user:sam")
        result = await resumed.wait()
    assert any("Springfield depot" in m.text for m in model.requests[1].messages)
    assert any("Pickup booked for O-123" in m.text for m in model.requests[2].messages)
    model.assert_done()
    print(result.text)


if __name__ == "__main__":
    asyncio.run(main())
