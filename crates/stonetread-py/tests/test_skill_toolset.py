"""The binding exposes the same activation, registration and discovery rules as Rust."""
from pathlib import Path

import pytest

from stonetread import Agent, PermissionDecision, InvalidArgumentError, MemoryStore, Message, Runtime, Skill, SkillToolset, load_skills_from_dir, tool
from stonetread.testing import Call, ScriptedProvider, ScriptedToolset, Text


@pytest.mark.asyncio
async def test_skill_activation_exposes_local_and_remote_tools_to_one_run() -> None:
    @tool
    def reserve() -> str:
        """Reserve the room."""
        return "booked"

    rooms = ScriptedToolset("rooms", tools={"list": "List rooms"}, gate=lambda *_: PermissionDecision.open())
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


@pytest.mark.asyncio
async def test_packaged_and_python_skills_select_from_the_same_pool(tmp_path: Path) -> None:
    @tool
    def room_code() -> str:
        """Look up the room code."""
        return "R-17"

    directory = tmp_path / "lookup"
    directory.mkdir()
    (directory / "SKILL.md").write_text(
        "---\nname: lookup\ndescription: Find a room\nmetadata:\n"
        "  adk_additional_tools: [room_code, calendar__next_slot]\n---\nCheck the calendar."
    )
    lookup = Skill.from_dir(directory)
    booking = Skill("booking", "Book a room", "Book after checking availability.",
                    tools=[*lookup.tools, "calendar__book_slot"])
    calendar = ScriptedToolset("calendar", tools={
        "next_slot": "Read a slot", "book_slot": "Book a slot", "delete": "Delete a calendar",
    })
    office = Agent("office", model="scripted", skill_tools=[room_code, calendar],
                   skills=[lookup, booking])
    model = ScriptedProvider([Text("ready"), Text("lookup"), Text("book"), Text("both")])
    selections = [[], ["lookup"], ["booking"], ["lookup", "booking"]]
    async with Runtime(store=MemoryStore(), agents=[office], model_providers=[model]) as runtime:
        for selected in selections:
            run = await runtime.run("t", "office", skills=selected, messages=[Message.user("Help.")])
            assert (await run.wait()).outcome == "succeeded"
    helpers = {"read_skill", "read_skill_file"}
    assert [set(r.tool_names) - helpers for r in model.requests] == [
        set(), set(lookup.tools), set(booking.tools), set(booking.tools),
    ]
    assert model.requests[-1].tool_names.count("room_code") == 1
    assert model.requests[-1].tool_names.count("calendar__next_slot") == 1
    model.assert_done()
