"""The binding exposes the same activation, registration and discovery rules as Rust."""
from pathlib import Path

import pytest

from stonetread import Agent, GateDecision, InvalidArgumentError, MemoryStore, Message, Runtime, Skill, SkillToolset, load_skills_from_dir, tool
from stonetread.testing import Call, ScriptedProvider, ScriptedToolset, Text


@pytest.mark.asyncio
async def test_skill_activation_exposes_local_and_remote_tools_to_one_run() -> None:
    @tool
    def reserve() -> str:
        """Reserve the room."""
        return "booked"

    rooms = ScriptedToolset("rooms", tools={"list": "List rooms"}, gate=lambda *_: GateDecision.open())
    booking = SkillToolset(Skill("booking", "Book rooms", "Reserve after checking."), tools=[reserve], toolsets=[rooms])
    assert (booking.skill.name, booking.tools, booking.toolsets) == ("booking", ["reserve"], ["rooms"])
    agent = Agent("office", model="scripted", toolsets=[booking])
    assert [binding.skill.name for binding in agent.skill_toolsets] == ["booking"]
    model = ScriptedProvider([Call("read_skill", {"name": "booking"}), Call("reserve"), Text("done"), Text("next"), Text("picked")])
    async with Runtime(store=MemoryStore(), agents=[agent], model_providers=[model]) as rt:
        for selected in ([], [], ["booking"]):
            result = await (await rt.run("t", "office", skills=selected, messages=[Message.user("help")])).wait()
            assert result.outcome == "succeeded"
    assert [set(request.tool_names) & {"reserve", "rooms__list"} for request in model.requests] == [
        set(), {"reserve", "rooms__list"}, {"reserve", "rooms__list"}, set(), {"reserve", "rooms__list"},
    ]
    model.assert_done()
    with pytest.raises(InvalidArgumentError):
        Agent("office", model="scripted", skills=[booking.skill], toolsets=[booking])


def test_bulk_skill_loading_is_ordered_and_reports_a_bad_package(tmp_path: Path) -> None:
    for name in ("b", "a", ".hidden"):
        folder = tmp_path / name
        folder.mkdir()
        (folder / "SKILL.md").write_text(f"---\nname: {name.lstrip('.')}\ndescription: Help\n---\nRead me.")
    (tmp_path / "alias").symlink_to(tmp_path / "a", target_is_directory=True)
    (tmp_path / "empty").mkdir()
    assert [skill.name for skill in load_skills_from_dir(tmp_path)] == ["a", "b"]
    (tmp_path / "b" / "SKILL.md").write_text("invalid")
    with pytest.raises(InvalidArgumentError, match="b"):
        load_skills_from_dir(tmp_path)
