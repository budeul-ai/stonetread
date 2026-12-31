"""The binding exposes the same activation, registration and discovery rules as Rust."""
from pathlib import Path

import pytest

from stonetread import (
    Agent,
    AgentCatalog,
    AgentSpec,
    Answer,
    Approval,
    PermissionDecision,
    MemoryStore,
    Message,
    Runtime,
    Skill,
    SkillToolset,
    load_skills_from_dir,
    tool,
)
from stonetread.definition import AgentSpecError, CatalogInventory
from stonetread.errors import InvalidArgumentError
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
    agent = Agent("office", model="scripted", skills=[booking])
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
        Agent("office", model="scripted", skills=[booking.skill, booking])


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
                    tool_refs=[*lookup.tool_refs, "calendar__book_slot"])
    calendar = ScriptedToolset("calendar", tools={
        "next_slot": "Read a slot", "book_slot": "Book a slot", "delete": "Delete a calendar",
    })
    office = Agent("office", model="scripted", tools=[room_code], toolsets=[calendar], skill_only=["room_code", "calendar"],
                   skills=[lookup, booking])
    model = ScriptedProvider([Text("ready"), Text("lookup"), Text("book"), Text("both")])
    selections = [[], ["lookup"], ["booking"], ["lookup", "booking"]]
    async with Runtime(store=MemoryStore(), agents=[office], model_providers=[model]) as runtime:
        for selected in selections:
            run = await runtime.run("t", "office", skills=selected, messages=[Message.user("Help.")])
            assert (await run.wait()).outcome == "succeeded"
    assert [set(r.tool_names) - {"read_skill"} for r in model.requests] == [
        set(), set(lookup.tool_refs), set(booking.tool_refs), set(booking.tool_refs),
    ]
    assert model.requests[-1].tool_names.count("room_code") == 1
    assert model.requests[-1].tool_names.count("calendar__next_slot") == 1
    model.assert_done()


def test_skill_approval_rejects_unstable_or_ambiguous_declarations() -> None:
    approval = Approval(remember=True)
    for skill in [
        Skill("notes", "Notes", "Private", approval=approval, preload=True),
        Skill("notes", "Notes", "Private", pin_content=True),
        Skill("notes", "Notes", "Private", approval=Approval(), pin_content=True),
        Skill("notes", "Notes", "Private", approval=Approval(remember="skill:{name}")),
        Skill("notes", "Notes", "Private", approval=Approval(remember="x" * 96), pin_content=True),
        Skill("notes", "Notes", "Private", revision="r1"),
        Skill("notes", "Notes", load=lambda: "Private", approval=approval),
        Skill("notes", "Notes", load=lambda: "Private", approval=approval, revision=" "),
        Skill("notes", "Notes", load=lambda: "Private", approval=approval, revision="r1", pin_content=True),
    ]:
        with pytest.raises(InvalidArgumentError):
            Agent("a", model="mock", skills=[skill])
    lazy = Skill("notes", "Notes", load=lambda: "Private", revision="r1", approval=approval)
    assert lazy.revision == "r1"
    [entry] = Agent("a", model="mock", skills=[lazy]).permissions()
    assert entry.remember and entry.remember.key == "skill.notes"


def test_skill_permission_inventory_resolves_pinned_keys() -> None:
    from hashlib import sha256

    def key(body: str) -> str:
        skill = Skill("notes", "Notes", body, approval=Approval(remember=True, upto="always"), pin_content=True)
        [entry] = Agent("a", model="mock", skills=[skill]).permissions()
        assert (entry.source, entry.name, entry.mode) == ("skill", "notes", "approval")
        assert entry.remember and entry.remember.upto == "always"
        assert entry.remember.matches_key(entry.remember.key)
        return entry.remember.key

    assert key("private") == f"skill.notes:{sha256(b'private').hexdigest()[:32]}"
    assert key("private") != key("updated")


@pytest.mark.asyncio
async def test_guarded_skill_files_require_activation_and_observe_content_changes(tmp_path: Path) -> None:
    directory = tmp_path / "notes"
    directory.mkdir()
    (directory / "SKILL.md").write_text("---\nname: notes\ndescription: Meeting notes\n---\nPrivate body")
    attachment = directory / "format.md"
    attachment.write_text("Private format")

    def build() -> Agent:
        skill = Skill.from_dir(directory, approval=Approval(remember=True), pin_content=True)
        return Agent("office", model="scripted", skills=[skill])

    agent = build()
    file = Call("read_skill_file", {"name": "notes", "path": "format.md"})
    model = ScriptedProvider([file, Call("read_skill", {"name": "notes"}), file, Text("done"), file, Text("picked")])
    async with Runtime(store=MemoryStore(), agents=[agent], model_providers=[model]) as rt:
        run = await rt.run("t", "office", messages=[Message.user("read", author="user:lee")])
        [q] = (await run.wait()).interrupts
        assert q.remember and q.remember.key.startswith("skill.notes:")
        assert "Private" not in q.message
        assert "read_skill first" in model.requests[1].messages[-1].text
        result = await (await run.answer([Answer.approve(q.id, remember="thread")], by="user:lee")).wait()
        assert result.outcome == "succeeded"
        assert model.requests[3].messages[-1].text == "Private format"
        picked = await rt.run("picked", "office", messages=[Message.user("selected")], skills=["notes"])
        assert (await picked.wait()).outcome == "succeeded"
        assert model.requests[5].messages[-1].text == "Private format"
    attachment.write_text("Edited format")
    [changed] = build().permissions()
    assert changed.remember and changed.remember.key != q.remember.key
    model.assert_done()


def test_static_skill_document_matches_directory(tmp_path: Path) -> None:
    doc = ("---\nname: guide\ndescription: Visitor guide\n"
           "metadata:\n  adk_additional_tools: [hours]\n---\nCheck the map.")
    package = tmp_path / "guide"
    (package / "docs").mkdir(parents=True)
    (package / "SKILL.md").write_text(doc)
    (package / "docs/map.md").write_text("North")
    disk = Skill.from_dir(package)
    source = Skill.from_document(doc, {"docs/map.md": "North"}, approval=Approval(remember=True),
                                 pin_content=True)
    alias = source.with_name("guide-v3")
    assert (source.name, alias.name) == ("guide", "guide-v3")
    assert alias.fingerprint == disk.fingerprint != Skill.from_document(doc).fingerprint
    assert alias.tool_refs == disk.tool_refs == ["hours"]
    assert alias.front_matter == disk.front_matter
    with pytest.raises(InvalidArgumentError):
        source.with_name("bad name")
    with pytest.raises(InvalidArgumentError):
        Skill.from_document(doc, {"../hidden.md": "text"})


@pytest.mark.asyncio
async def test_one_catalog_registration_supports_defaults_and_shared_skill_members() -> None:
    @tool
    def format_title() -> str:
        """Format the title."""
        return "Title"

    archive = ScriptedToolset(
        "archive", tools={"today": "Today", "source": "Source", "hidden": "Hidden"},
        gate=lambda *_: PermissionDecision.open(),
    )
    catalog = AgentCatalog(
        models={"desk": ("scripted", "daily")}, tools=[format_title], toolsets=[archive],
        skill_only=["format_title"], toolset_providers={"press": lambda _: pytest.fail("provider called")},
        skills=[Skill("proof", "Proofread", "Check.", tool_refs=["format_title", "archive__source"])],
    )
    inventory: CatalogInventory = catalog.inventory()
    assert inventory["tools"][0]["skill_only"] is True
    assert inventory["tools"][0]["members"][0]["name"] == "format_title"
    assert inventory["toolsets"][0] == {"name": "archive", "connector": False, "skill_only": False, "policy": None}
    assert inventory["toolsets"][1] == {"name": "press", "connector": True, "skill_only": False}
    assert inventory["skills"][0]["tools"] == ["format_title", "archive__source"]
    assert inventory["models"]["desk"] == {"provider": "scripted", "name": "daily"}
    role = "key: daily\nmodel: desk\ninstructions: Check.\nskills: [proof]\n"
    with pytest.raises(AgentSpecError):
        catalog.check(AgentSpec.from_yaml(role + "tools: [format_title]"))
    with pytest.raises(AgentSpecError):
        catalog.check(AgentSpec.from_yaml(role + "toolsets: [archive]"))
    store = MemoryStore()
    roles = store.agents()
    model = ScriptedProvider([Text("default"), Text("selected")])
    async with Runtime(store=store, catalog=catalog, agent_source=roles, model_providers=[model]) as rt:
        spec = AgentSpec.from_yaml(role + "toolsets: [{use: archive, tools: [today]}]")
        validator = await rt.validator()
        await roles.create(await validator.check(spec), by="author")
        for selected in ([], ["proof"]):
            run = await rt.run("desk", "daily", skills=selected, messages=[Message.user("Check.")])
            assert (await run.wait()).outcome == "succeeded"
    assert [sorted(r.tool_names) for r in model.requests] == [
        ["archive__today", "read_skill"],
        ["archive__source", "archive__today", "format_title", "read_skill"],
    ]
    model.assert_done()
