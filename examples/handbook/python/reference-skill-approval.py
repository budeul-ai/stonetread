import asyncio

from stonetread import Agent, Answer, MemoryStore, Message, Runtime, Skill, SkillToolset, tool
from stonetread.testing import Call, ScriptedProvider, Text


@tool(approval=True)
def publish_report() -> str:
    """보고서를 게시한다."""
    return "보고서를 게시했습니다."


async def main() -> None:
    binding = SkillToolset(Skill("reports", "보고서를 게시한다.", "publish_report를 호출한다."), tools=[publish_report])
    agent = Agent("office", model="scripted", toolsets=[binding])
    assert agent.skill_toolsets[0].tools == ["publish_report"]
    model = ScriptedProvider([
        Call("read_skill", {"name": "reports"}), Call("publish_report"),
        Text("게시했습니다."), Text("안녕하세요."),
    ])
    me = "user:mina"
    async with Runtime(store=MemoryStore(), agents=[agent], model_providers=[model]) as runtime:
        run = await runtime.run("demo", "office", messages=[Message.user("보고서를 게시해 줘")], requested_by=me)
        [question] = (await run.wait()).interrupts
        resumed = await runtime.answer("demo", [Answer.approve(question.id)], by=me)
        assert (await resumed.wait()).text == "게시했습니다."
        fresh = await runtime.run("demo", "office", messages=[Message.user("안녕하세요")])
        await fresh.wait()

    assert ["publish_report" in request.tool_names for request in model.requests] == [False, True, True, False]
    model.assert_done()
    print("Skill 도구를 승인해 보고서를 게시했습니다.")


if __name__ == "__main__":
    asyncio.run(main())
