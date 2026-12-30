"""A visitor desk keeps a route card and its map in a single published record."""
import asyncio

from stonetread import Agent, MemoryStore, Message, Runtime, Skill
from stonetread.testing import Call, ScriptedProvider, Text


async def main() -> None:
    card = Skill.from_document(
        "---\nname: lake\ndescription: 호수 산책로 안내\n---\n지도에서 입구를 확인한다.",
        {"maps/start.md": "입구는 북문이다."},
    ).with_name("lake-v3")
    desk = Agent("desk", model="scripted", skills=[card])
    model = ScriptedProvider([
        Call("read_skill", {"name": "lake-v3"}),
        Call("read_skill_file", {"name": "lake-v3", "path": "maps/start.md"}),
        Text("북문에서 출발하세요."),
    ])
    async with Runtime(store=MemoryStore(), agents=[desk], model_providers=[model]) as runtime:
        run = await runtime.run("visit", "desk", messages=[Message.user("호수 산책로는 어디서 출발하나요?")])
        result = await run.wait()
    model.assert_done()
    assert any("입구는 북문이다." in m.text for m in model.requests[2].messages)
    print(result.text)


if __name__ == "__main__":
    asyncio.run(main())
