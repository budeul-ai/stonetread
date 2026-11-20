import asyncio

from stonetread import (
    Agent,
    Answer,
    MemoryStore,
    Message,
    Runtime,
    ToolOutcomeUnknown,
    tool,
)
from stonetread.testing import Call, ScriptedProvider, Text


@tool(approval=True)
async def transfer(amount: int) -> str:
    """송금 접수 뒤 영수증 연결이 끊기는 상황을 재현한다."""
    raise ToolOutcomeUnknown(f"{amount}원 송금 영수증을 받지 못했습니다.")


async def main() -> None:
    model = ScriptedProvider([Call("transfer", {"amount": 200000}), Text("재송금하지 않았습니다.")])
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("assistant", model="scripted", tools=[transfer])],
    ) as runtime:
        thread, user = "transfer-1", "user:1"
        first = await runtime.run(
            thread, "assistant", messages=[Message.user("20만 원 송금해 줘", author=user)]
        )
        [ask] = (await first.wait()).interrupts
        approved = await runtime.answer(thread, [Answer.approve(ask.id)], by=user)
        [retry] = (await approved.wait()).interrupts
        assert retry.kind == "retry"
        continuation = await runtime.answer(
            thread, [Answer.reject(retry.id, reason="이미 보냈다")], by=user
        )
        print((await continuation.wait()).text)
    model.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
