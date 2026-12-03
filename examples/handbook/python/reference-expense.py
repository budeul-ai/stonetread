import asyncio
from typing import Any, Literal

from pydantic import BaseModel
from stonetread import Agent, Answer, PermissionDecision, MemoryStore, Message, Runtime, ToolContext, tool
from stonetread.testing import Call, ScriptedProvider, Text


class Expense(BaseModel):
    amount: int


def expense_gate(args: dict[str, Any], ctx: ToolContext) -> PermissionDecision:
    expense: Expense = args["expense"]
    if expense.amount >= 100_000:
        return PermissionDecision.approval(f"{expense.amount:,} {args['currency']} 비용을 등록할까요?")
    return PermissionDecision.open()


@tool(gate=expense_gate)
async def register_expense(ctx: ToolContext, expense: Expense, currency: Literal["KRW"] = "KRW") -> str:
    """비용을 등록한다."""
    ctx.data["ledger"].append((expense.amount, currency))
    return f"{expense.amount:,} {currency}"


async def main() -> None:
    ledger = []
    model = ScriptedProvider([
        Call("register_expense", {"expense": {"amount": 120000}}), Text("비용을 등록했습니다."),
    ])
    agent = Agent("office", model="scripted", tools=[register_expense])
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=[agent],
                       data={"ledger": ledger}) as runtime:
        run = await runtime.run("expenses", "office", requested_by="user:sam",
                                messages=[Message.user("비용 12만 원을 등록해 줘.")])
        first = await run.wait()
        [question] = first.interrupts
        assert question.message == "120,000 KRW 비용을 등록할까요?"
        assert ledger == []
        resumed = await runtime.answer(run, [Answer.approve(question.id)], by="user:sam")
        result = await resumed.wait()
        assert ledger == [(120000, "KRW")]
        assert result.text == "비용을 등록했습니다."
        print(question.message, result.text)
    model.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
