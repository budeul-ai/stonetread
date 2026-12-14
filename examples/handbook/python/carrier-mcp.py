import asyncio

from stonetread import Agent, Answer, MemoryStore, Message, Runtime
from stonetread.mcp import McpToolset
from stonetread.testing import Call, ScriptedProvider, Text


async def main() -> None:
    # Deskhand 데모 서버가 정의한 로컬 acme-east 계정.
    config = {
        "name": "carrier",
        "url": "http://127.0.0.1:18085/mcp",
        "account": "mcp:v1:acme-east",
        "account_owner": {"id": "user:sam"},
        "tools": ["track_parcel", "book_pickup"],
        "idempotent": ["track_parcel"],
        "policy": {
            "default": {"closed": "등록되지 않은 배송 도구입니다."},
            "open": ["track_parcel"],
            "approval": [{
                "tools": ["book_pickup"],
                "message": "acme-east 계정으로 수거를 예약할까요?",
            }],
        },
    }
    carrier = McpToolset.from_config(config, credentials=lambda request: "demo-token-east-7f3a")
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
