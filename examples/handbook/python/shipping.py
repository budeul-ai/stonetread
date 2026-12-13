import asyncio
import sys

from stonetread import Agent, MemoryStore, Message, Runtime, tool
from stonetread.testing import Call, ScriptedProvider, Text


@tool
def shipping_fee(total: int) -> str:
    """주문 금액으로 배송비를 계산한다."""
    fee = "무료" if total >= 50_000 else "3,000원"
    print(f"shipping_fee({total}) → {fee}")
    return fee


async def main(total: int, expected: str) -> None:
    agent = Agent("shop", model="scripted", tools=[shipping_fee])

    # API 키 없이 도구 호출과 답변을 재현한다.
    model = ScriptedProvider(
        [
            Call("shipping_fee", {"total": total}),
            Text(f"배송비는 {expected}입니다."),
        ]
    )
    question = f"{total:,}원 주문 시 배송비는?"
    print(question)

    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[agent],
    ) as runtime:
        run = await runtime.run("order", "shop", messages=[Message.user(question)])
        result = await run.wait()
        assert any(expected in m.text for m in model.requests[1].messages)
        print(result.text)


if __name__ == "__main__":
    orders = {"32000": "3,000원", "50000": "무료"}
    amount = sys.argv[1] if len(sys.argv) > 1 else "32000"
    if amount not in orders:
        sys.exit("주문 금액은 32000 또는 50000을 입력하세요.")
    asyncio.run(main(int(amount), orders[amount]))
