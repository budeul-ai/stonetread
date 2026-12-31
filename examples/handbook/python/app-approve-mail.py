import asyncio
from unittest import TestCase

from stonetread import WorkerSettings, Agent, Answer, MemoryStore, Message, Runtime, ToolContext, tool
from stonetread.errors import QuestionNotPendingError
from stonetread.testing import Call, ScriptedProvider, Text


class FakeMailer:
    def __init__(self):
        self.sent = []


@tool(approval=True)
async def send_mail(ctx: ToolContext, to: str, subject: str, body: str) -> str:
    """메일 발송기에 전달할 메시지를 기록한다."""
    ctx.data["mailer"].sent.append((to, subject, body))
    return f"{to}에게 보냈다"


async def main():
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
    mailer = FakeMailer()  # 보내지 않고 기억만 한다

    async with Runtime(
        store=MemoryStore(),
        model_providers=[provider],
        agents=[Agent("assistant", model="scripted", tools=[send_mail])],
        data={"mailer": mailer},
        worker=WorkerSettings(flush_interval=0.001),  # 테스트가 쓰기 주기를 오래 기다리지 않게
    ) as runtime:
        # 1. run이 승인 질문을 남기고 끝난다. 메일은 아직 나가지 않았다.
        run = await runtime.run(
            "t-1",
            "assistant",
            messages=[Message.user("팀에 회의 취소 메일 보내 줘", author="user:1")],
            requested_by="user:1",
        )
        result = await run.wait()
        assert result.outcome == "interrupted"
        assert mailer.sent == []
        ask = result.interrupts[0]

        # 2. 승인을 기다리는 동안 한 번 더 말한다. assistant의 run은 줄에서 기다린다.
        waiting = await runtime.run(
            "t-1", "assistant", messages=[Message.user("제목에 [공지]를 붙여 줘", author="user:1")]
        )
        assert waiting.status == "queued"

        # 3. 승인하면 따로 된 run이 생기지 않는다. 돌아오는 handle은 같은 사람(user:1)이 시켜 줄에서 기다리던 그 run의 것이다.
        resumed = await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:1")
        assert resumed.run_id == waiting.run_id

        # 4. 그 run이 승인된 도구부터 실행하고, 쌓인 메시지까지 읽고 대본의 다음 줄로 답한다.
        result = await resumed.wait()
        assert result.outcome == "succeeded"
        assert result.text == "보냈습니다"
        assert len(mailer.sent) == 1
        assert len(provider.requests) == 2  # 멈춰 있는 동안 모델을 부르지 않았다
        assert any("[공지]" in m.text for m in provider.requests[1].messages)

        # 5. 같은 질문에 다시 답할 수 없다.
        with TestCase().assertRaises(QuestionNotPendingError):
            await runtime.answer("t-1", [Answer.approve(ask.id)], by="user:1")
        provider.assert_done()
    print("모든 검증을 통과했습니다.")


if __name__ == "__main__":
    asyncio.run(main())
