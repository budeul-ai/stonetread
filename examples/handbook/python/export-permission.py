import asyncio
from typing import Any

from stonetread import (
    agui,
    Agent, Answer, Author, PermissionDecision, MemoryStore, Message, PendingQuestion,
    RunHandle, Runtime, ToolContext, tool,
)
from stonetread.testing import Call, ScriptedProvider, Text


def export_gate(args: dict[str, Any], ctx: ToolContext) -> PermissionDecision:
    if args["category"] == "public":
        return PermissionDecision.open()
    if args["category"] == "team":
        return PermissionDecision.approval("팀 업무 목록을 공유할까요?", remember="export.team")
    return PermissionDecision.deny("공개 또는 팀 목록만 내보낼 수 있습니다.")


@tool(gate=export_gate)
def export_list(category: str) -> str:
    """업무 목록을 텍스트로 내보낸다."""
    return "공개 일정" if category == "public" else "팀 검토 일정"


def may_answer(q: PendingQuestion, answer: Answer, by: Author) -> bool:
    return answer.remember != "always" and (
        not q.gates_call or (q.account_owner or q.requested_by) == by
    )


async def request(runtime: Runtime, thread: str, by: str) -> RunHandle:
    return await runtime.run(thread, "office", requested_by=by,
                             messages=[Message.user("팀 목록을 보여 주세요.", author=by)])


async def main() -> None:
    team = Call("export_list", {"category": "team"})
    model = ScriptedProvider([team, Text("공유했습니다."), team, Text("다시 공유했습니다."), team])
    agent = Agent("office", model="scripted", tools=[export_list])
    by = "user:sam"
    async with Runtime(store=MemoryStore(), agents=[agent], model_providers=[model],
                       may_answer=may_answer) as runtime:
        run = await request(runtime, "office-chat", by)
        first = await run.wait()
        assert first.outcome == "interrupted"
        [question] = first.interrupts
        answer = Answer.approve(question.id, remember="thread")
        continued = await run.answer([answer], by=by)
        assert (await continued.wait()).text == "공유했습니다."

        # 질문이 발생한 원래 실행만 저장한 클라이언트도 후속 실행을 찾는다.
        progress = await runtime.run_handle(run.run_ref).progress(by=by)
        assert progress.origin == run.run_ref
        assert progress.current.run_ref == continued.run_ref
        assert progress.current.status == "succeeded"
        assert any("팀 검토 일정" in m.text for m in model.requests[1].messages)

        next_run = await request(runtime, "office-chat", by)
        assert (await next_run.wait()).text == "다시 공유했습니다."
        other = await request(runtime, "other-chat", by)
        assert (await other.wait()).outcome == "interrupted"
        await other.cancel()
        assert (await agui.snapshot(runtime, "other-chat"))["pendingQuestions"] == []
    model.assert_done()
    print("팀 목록 공유 완료. 같은 대화에서 승인을 재사용했고 다른 대화의 요청은 취소했습니다.")


if __name__ == "__main__":
    asyncio.run(main())
