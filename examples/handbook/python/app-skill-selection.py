import asyncio

from stonetread import Agent, MemoryStore, Message, Runtime, Skill
from stonetread.testing import ScriptedProvider, Text


async def meeting_body() -> str:
    return "결정, 할 일, 다음 회의를 적는다."


async def main() -> None:
    base = Skill("meeting-notes", "기본 회의록", "기본 양식을 쓴다.")
    local = Skill("meeting-notes", "프로젝트 회의록", load=meeting_body)
    rules = Skill("house-rules", "공통 지침", "연락처는 적지 않는다.", preload=True)
    skills = {s.name: s for s in (base, local, rules)}
    agent = Agent("notes", model="scripted", skills=list(skills.values()))
    model = ScriptedProvider([Text("회의록을 정리했습니다.")])
    async with Runtime(store=MemoryStore(), agents=[agent], model_providers=[model]) as runtime:
        text = "/meeting-notes 오늘 회의를 정리해 줘"
        first = text.split(maxsplit=1)[0]
        selected = [first[1:]] if first.startswith("/") else []
        run = await runtime.run(
            "notes-chat", "notes", messages=[Message.user(text)], skills=selected
        )
        result = await run.wait()
        instructions = model.requests[0].instructions
        assert "결정, 할 일, 다음 회의" in instructions and "연락처는 적지 않는다." in instructions
        assert "기본 양식을 쓴다." not in instructions
        print(result.text)
    model.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
