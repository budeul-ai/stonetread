import asyncio

from stonetread import (
    Agent,
    Answer,
    MemoryStore,
    Message,
    Runtime,
    ToolContext,
    ToolOutcomeUnknown,
    tool,
)
from stonetread.testing import Call, ScriptedProvider, Text


class Mailer:
    def __init__(self) -> None:
        self.deliveries: dict[tuple[str | None, str], str] = {}
        self.attempts = 0

    def send_once(self, key: tuple[str | None, str], to: str) -> str:
        self.attempts += 1
        if key in self.deliveries:
            return self.deliveries[key]
        self.deliveries[key] = f"{to}에게 발송했습니다."
        # 메일을 접수한 서비스가 첫 응답을 돌려주기 전에 연결이 끊긴다.
        raise ToolOutcomeUnknown("발송 영수증을 받지 못했습니다.")


@tool(approval=True, idempotent=True)
async def send_mail(ctx: ToolContext, to: str) -> str:
    """배포 일정을 메일로 알린다. 같은 호출에 대해서는 영수증을 재사용한다."""
    key = (ctx.thread_id, ctx.tool_call_id)
    mailer: Mailer = ctx.data["mailer"]
    return mailer.send_once(key, to)


async def main() -> None:
    mailer = Mailer()
    model = ScriptedProvider(
        [Call("send_mail", {"to": "team@example.test"}), Text("발송했습니다.")]
    )
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("writer", model="scripted", tools=[send_mail])],
        data={"mailer": mailer},
    ) as runtime:
        thread, user = "ops-mail", "user:editor"
        run = await runtime.run(
            thread, "writer", messages=[Message.user("팀에 배포 일정을 알려 줘.", author=user)]
        )
        [ask] = (await run.wait()).interrupts
        approved = await runtime.answer(thread, [Answer.approve(ask.id)], by=user)
        result = await approved.wait()
        assert result.outcome == "succeeded", result.error
        assert (mailer.attempts, len(mailer.deliveries)) == (2, 1)
        print(f"도구 실행 {mailer.attempts}회, 발송 {len(mailer.deliveries)}건")
        model.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
