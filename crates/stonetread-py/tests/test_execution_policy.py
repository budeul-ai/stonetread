"""Host resource checks run before use, including on a new attempt after approval."""

import pytest

from stonetread import (
    Agent, AgentCatalog, AgentResources, AgentSpec, Answer, MemoryStore,
    Message, RunStart, Runtime, ToolConnection, tool,
)
from stonetread.definition import AgentLayer, ToolsetRequest
from stonetread.testing import Call, ScriptedProvider, ScriptedToolset, Text


@pytest.mark.asyncio
@pytest.mark.parametrize("sourced", [True, False])
async def test_fixed_and_dynamic_share_one_policy(sourced: bool) -> None:
    calls: list[str] = []
    checks: list[tuple[str, AgentResources]] = []

    @tool
    def lookup() -> str:
        """Read the current branch."""
        calls.append("read")
        return "west"

    bound = lookup.with_connection(ToolConnection("branch-pass", "reader"))

    def resolve(start: RunStart) -> Agent:
        assert start.agent == "dynamic"
        return Agent("dynamic", model="scripted:local", tools=[bound])

    async def policy(start: RunStart, resources: AgentResources) -> bool:
        checks.append((start.agent, resources))
        return start.requested_by == "reader" and resources["local_connections"].get("lookup") == "branch-pass"

    store = MemoryStore()
    roles = store.agents()
    model = ScriptedProvider([Call("lookup", {}), Text("one"), Call("lookup", {}), Text("two")])
    catalog = AgentCatalog(tools=[bound], models={"desk": ("scripted", "local")})
    async with Runtime(
        store=store,
        agents=[Agent("fixed", model="scripted:local", tools=[bound])],
        model_providers=[model],
        agent_policy=policy,
        catalog=catalog if sourced else None,
        agent_source=roles if sourced else None,
        agent_resolver=None if sourced else resolve,
    ) as runtime:
        if sourced:
            spec = AgentSpec.from_yaml("key: dynamic\nmodel: desk\ninstructions: Lookup\ntools: [lookup]")
            validator = await runtime.validator()
            await roles.create(await validator.check(spec), "editor")
        for key in ("fixed", "dynamic"):
            blocked = await runtime.run(key + "-deny", key, requested_by="visitor", messages=[Message.user("Find")])
            result = await blocked.wait()
            assert result.error and result.error.code == "AGENT_SETUP_FAILED"
        assert model.requests == [] and calls == []
        for key in ("fixed", "dynamic"):
            allowed = await runtime.run(key, key, requested_by="reader", messages=[Message.user("Find")])
            assert (await allowed.wait()).outcome == "succeeded"
    assert [key for key, _ in checks] == ["fixed", "dynamic"] * 2
    for _, resources in checks:
        assert resources["model"] == {"provider": "scripted", "name": "local"}
        assert resources["tools"] == ["lookup"]
        assert resources["local_connections"] == {"lookup": "branch-pass"}
        assert not resources["connections"]
    assert calls == ["read", "read"]
    model.assert_done()


@pytest.mark.asyncio
@pytest.mark.parametrize("deny", ["initial", "layer", "connection"])
async def test_recheck_changed_resources_before_dispatch(deny: str) -> None:
    model = ScriptedProvider()
    roles = MemoryStore().agents()
    remote = ScriptedToolset("books", account="west", tools={"find": "Find books"})
    opened: list[str] = []
    checked: list[AgentResources] = []

    @tool
    def index() -> str:
        """Read the index."""
        return "index"

    def connect(request: ToolsetRequest) -> ScriptedToolset:
        opened.append(request.name)
        return remote

    def policy(start: RunStart, resources: AgentResources) -> bool:
        checked.append(resources)
        if deny == "initial":
            return False
        if deny == "layer":
            return "index" not in resources["tools"]
        return "books" not in resources["connections"]

    registry = AgentCatalog(models={"desk": ("scripted", "local")}, toolset_providers={"books": connect})
    async with Runtime(
        store=MemoryStore(), agent_source=roles, catalog=registry, model_providers=[model],
        agent_policy=policy, source_layer=lambda *_: AgentLayer(tools=[index]),
    ) as runtime:
        spec = AgentSpec.from_yaml("key: library\nmodel: desk\ninstructions: Read\ntoolsets: [{use: books, tools: [find]}]")
        validator = await runtime.validator()
        await roles.create(await validator.check(spec), "editor")
        run = await runtime.run("branch", "library", requested_by="sam", messages=[Message.user("Find")])
        result = await run.wait()
        assert result.error and result.error.code == "AGENT_SETUP_FAILED"
    assert len(checked) == {"initial": 1, "layer": 2, "connection": 3}[deny]
    assert checked[0]["members"]["books"] == {"kind": "selected", "members": ["find"]}
    assert checked[0]["connections"] == {}
    if deny != "initial":
        assert "index" in checked[1]["tools"]
    if deny == "connection":
        assert checked[-1]["connections"] == {"books": "west"}
    assert opened == (["books"] if deny == "connection" else [])
    assert model.requests == [] and not remote.calls


@pytest.mark.asyncio
async def test_approval_does_not_reuse_resource_authorization() -> None:
    allowed = True
    calls: list[str] = []

    @tool(approval=True)
    def reserve() -> str:
        """Reserve one item."""
        calls.append("reserved")
        return "ok"

    model = ScriptedProvider([Call("reserve", {})])
    async with Runtime(
        store=MemoryStore(), agents=[Agent("desk", model="scripted", tools=[reserve])],
        model_providers=[model], agent_policy=lambda *_: allowed,
    ) as runtime:
        run = await runtime.run("t", "desk", requested_by="sam", messages=[Message.user("Reserve")])
        question = (await run.wait()).interrupts[0]
        allowed = False
        resumed = await runtime.answer("t", [Answer.approve(question.id)], by="sam")
        result = await resumed.wait()
        assert result.error and result.error.code == "AGENT_SETUP_FAILED"
    assert not calls and len(model.requests) == 1
