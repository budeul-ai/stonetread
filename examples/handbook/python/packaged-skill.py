import asyncio
import tempfile
from pathlib import Path

from stonetread import Agent, Answer, Approval, MemoryStore, Message, Runtime, Skill
from stonetread.testing import Call, ScriptedProvider, Text


async def main() -> None:
    with tempfile.TemporaryDirectory() as directory:
        package = Path(directory) / "meeting-notes"
        (package / "references").mkdir(parents=True)
        (package / "SKILL.md").write_text(
            "---\nname: meeting-notes\ndescription: 회의록 작성 방법\n---\n"
            "회의록에 references/format.md 양식을 사용한다.\n", encoding="utf-8",
        )
        (package / "references/format.md").write_text("## 결정 사항\n## 담당자와 기한\n", encoding="utf-8")

        skill = Skill.from_dir(package, approval=Approval(remember=True), pin_content=True)
        agent = Agent("office", model="scripted", skills=[skill])
        model = ScriptedProvider([
            Call("read_skill", {"name": "meeting-notes"}),
            Call("read_skill_file", {"name": "meeting-notes", "path": "references/format.md"}),
            Text("회의록 양식을 읽었습니다."),
        ])
        async with Runtime(store=MemoryStore(), model_providers=[model], agents=[agent]) as runtime:
            run = await runtime.run("office-chat", "office", messages=[
                Message.user("회의록 양식을 찾아 주세요.", author="user:lee"),
            ])
            [question] = (await run.wait()).interrupts
            assert question.tool == "read_skill"
            answer = Answer.approve(question.id, remember="thread")
            resumed = await runtime.answer(run, [answer], by="user:lee")
            result = await resumed.wait()

    assert any("references/format.md" in m.text for m in model.requests[1].messages)
    assert any("## 담당자와 기한" in m.text for m in model.requests[2].messages)
    model.assert_done()
    print(result.text)


if __name__ == "__main__":
    asyncio.run(main())
