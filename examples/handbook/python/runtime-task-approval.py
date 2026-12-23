"""수신자 두 명 중 한 명에게만 발송을 허용한다. 메일은 메모리에만 기록한다."""
import asyncio
import json

from stonetread import Agent, Answer, Collaboration, MemoryStore, Runtime, ToolContext, tool
from stonetread.testing import Call, Reply, ScriptedProvider, Text


@tool(approval=True)
async def send_mail(ctx: ToolContext, to: str) -> str:
    """회의록을 보낼 수신자를 기록한다."""
    ctx.data["mailbox"].append(to)
    return "기록했습니다."


async def main() -> None:
    model = ScriptedProvider([
        Reply(
            Call("send_mail", {"to": "team@example.com"}),
            Call("send_mail", {"to": "guest@example.com"}),
        ),
        Text("수신자별로 처리했습니다."),
    ])
    mailbox: list[str] = []
    agent = Agent("mail", model="scripted", collaboration=Collaboration(), tools=[send_mail])
    async with asyncio.timeout(15), Runtime(
        delegated_approvals=True,
        store=MemoryStore(),
        agents=[agent],
        model_providers=[model],
        data={"mailbox": mailbox},
    ) as rt:
        thread, owner = "meeting", "user:sam"
        task = await rt.start_task(
            thread, "mail", "두 사람에게 회의록 보내기", by=owner, request_id="minutes-1",
        )
        questions = await task.wait_for_questions(by=owner)
        assert questions and len(questions) == 2 and not mailbox
        answers = []
        for q in questions:
            assert q.origin.task_id == task.id
            assert q.kind == "approval" and q.tool == "send_mail" and q.arguments
            # 이 예제에서는 두 수신자를 확인한 사용자의 선택을 재현한다.
            if json.loads(q.arguments)["to"] == "team@example.com":
                answers.append(Answer.approve(q.id))
            else:
                answers.append(Answer.reject(q.id))
        await rt.answer(thread, answers, by=owner)
        done = await task.wait()
        calls = await task.tool_outcomes(by=owner)
        assert done.status == "completed"
        assert len(calls) == 2 and calls[0].tool_call_id != calls[1].tool_call_id
        assert {c.status for c in calls} == {"succeeded", "rejected"}
        assert mailbox == ["team@example.com"]
    model.assert_done()
    print("업무 완료 · 모의 발송 1건, 거절 1건")


if __name__ == "__main__":
    asyncio.run(main())
