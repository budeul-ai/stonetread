import asyncio

from stonetread import Agent, Answer, MemoryStore, Message, Runtime, ToolContext, tool
from stonetread.testing import Call, ScriptedProvider, Text
from stonetread.tools import ask_user


@tool
async def plan_release(ctx: ToolContext, version: str) -> str:
    """릴리스 노트의 수신자를 묻고 준비를 계속한다."""
    question = await ctx.post_question("고객에게도 보낼까요?", choices=["보낸다", "보내지 않는다"])
    return f"{version} 준비 시작. 수신자 질문 {question.id}"


async def main() -> None:
    model = ScriptedProvider(
        [
            Call("ask_user", {"question": "언제 배포할까요?", "wait": True}),
            Call("plan_release", {"version": "1.0"}),
            Text("릴리스 준비 중입니다."),
            Text("고객에게도 릴리스 노트를 보냅니다."),
        ]
    )
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("assistant", model="scripted", tools=[ask_user(), plan_release])],
    ) as runtime:
        thread, user = "release-1", "user:1"
        first = await runtime.run(
            thread, "assistant", messages=[Message.user("1.0 배포를 준비해 줘", author=user)]
        )
        [ask] = (await first.wait()).interrupts
        next_run = await runtime.answer(thread, [Answer.reply(ask.id, "화요일")], by=user)
        result = await next_run.wait()
        assert result.outcome == "succeeded"
        [recipient] = result.pending_questions
        last = await runtime.answer(thread, [Answer.reply(recipient.id, "보낸다")], by=user)
        print((await last.wait()).text)
    model.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
