import asyncio

from stonetread import Agent, MemoryStore, Message, Runtime, Skill, SkillToolset, tool
from stonetread.testing import Call, ScriptedProvider, Text


@tool(idempotent=True)
def format_decision(decision: str) -> str:
    """회의에서 결정한 내용을 회의록 한 줄로 만든다."""
    return f"- 결정: {decision}"


async def main() -> None:
    skill = Skill("meeting-notes", "회의 결과를 회의록으로 정리할 때 사용한다.",
                  "결정 사항은 format_decision으로 정리한다. 담당자와 기한도 적는다.")
    minutes = SkillToolset(skill, tools=[format_decision])
    agent = Agent("office", model="scripted", toolsets=[minutes])
    model = ScriptedProvider([
        Call("format_decision", {"decision": "금요일 배포"}), Text("- 결정: 금요일 배포"),
    ])
    async with Runtime(store=MemoryStore(), agents=[agent], model_providers=[model]) as runtime:
        run = await runtime.run("office-chat", "office", skills=["meeting-notes"],
                                messages=[Message.user("이번 주 금요일에 배포하기로 했어. 회의록을 써 줘.")])
        result = await run.wait()
    first, second = model.requests
    assert "담당자와 기한" in first.instructions
    assert "format_decision" in first.tool_names
    assert any("- 결정: 금요일 배포" in m.text for m in second.messages)
    model.assert_done()
    print(result.text)


if __name__ == "__main__":
    asyncio.run(main())
