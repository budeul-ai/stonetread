"""Behavior shared with Rust's definitions and A2UI suites."""

from pathlib import Path
from typing import Any
import pytest
from stonetread import (
    agui,
    AgentSpec,
    Author,
    Instruction,
    AgentCatalog,
    Collaboration,
    Runtime,
    RunStart,
    Skill,
    MemoryStore,
    Message,
    Answer,
    a2ui,
)
from stonetread.definition import (
    AgentStore,
    AgentValidator,
    CandidateRef,
    RunDefinition,
    AgentSpecError,
    AgentRevision,
    AgentLayer,
    AgentDir,
    StoredAgent,
    ToolsetRequest,
)
from stonetread.errors import (
    AgentRevisionConflictError,
    AgentAlreadyExistsError,
    AgentSetupFailedError,
    InvalidArgumentError,
)
from stonetread.store import MysqlStore
from stonetread.testing import ScriptedProvider, ScriptedToolset, Text, Call

BASE = "key: devops\nmodel: balanced\ninstructions: original\n"


def catalog() -> AgentCatalog:
    return AgentCatalog(models={"balanced": ("scripted", "local")})


@pytest.mark.asyncio
async def test_preflight_shares_runtime_definition_settings_without_starting_a_worker() -> None:
    from stonetread import ExecutionLimits, WorkerSettings, _native

    model = ScriptedProvider()
    spec = AgentSpec.from_yaml(BASE)
    before = _native._live_runtimes()
    runtime = Runtime(
        catalog=catalog(), model_providers=[model],
        worker=WorkerSettings(max_attempts=0), limits=ExecutionLimits(hook_timeout=5),
    )
    validator = await runtime.validator()
    checked = await validator.check(spec)
    assert checked.spec.to_dict() == spec.to_dict()
    assert checked.resources()["model"] == {"provider": "scripted", "name": "local"}
    assert _native._live_runtimes() == before and not model.requests
    with pytest.raises(RuntimeError, match="not started"):
        await runtime.lookup_agent("devops")
    with pytest.raises(AgentSpecError):
        await validator.check(AgentSpec.from_yaml(BASE + "tools: [missing]"))
    invalid = Runtime(
        catalog=catalog(), model_providers=[model], limits=ExecutionLimits(tool_timeout=0),
    )
    with pytest.raises(InvalidArgumentError, match=r"limits\.tool_timeout"):
        await invalid.validator()
    assert _native._live_runtimes() == before

    store = MemoryStore()
    reusable = Runtime(store=store, catalog=catalog(), model_providers=[model], agent_source=store.agents())
    before_start = await reusable.validator()
    initial = await before_start.check(spec)
    async with reusable:
        live = await reusable.validator()
        assert (await live.check(spec)).resources() == initial.resources()
    assert _native._live_runtimes() == before and not model.requests


def test_strict_input_and_errors() -> None:
    agent = AgentSpec.from_yaml(BASE)
    assert AgentSpec.from_dict(agent.to_dict()).key == "devops"
    with pytest.raises(AgentSpecError):
        AgentSpec.from_json(b'{"key":"a","model":"x","instructions":"a","metadata":{"a":1,"a":2}}')
    for extra in [
        "key: again",
        "modelAlias: unknown",
        "skills: [&a t,*a]",
        "---\nx: 1",
        "params: {extra: {}}",
    ]:
        with pytest.raises(AgentSpecError):
            AgentSpec.from_yaml(BASE + extra)
    with pytest.raises(AgentSpecError) as caught:
        catalog().check(AgentSpec.from_yaml(BASE + "tools: [x]\nskills: [y]"))
    assert [i["path"] for i in caught.value.issues] == ["tools[0]", "skills[0]"]


def test_declared_selectors_and_tool_origins_need_no_connection() -> None:
    def unexpected(_: ToolsetRequest) -> ScriptedToolset:
        raise AssertionError("A resource preview opened a connection")

    catalog = AgentCatalog(
        models={"balanced": ("scripted", "guide")},
        skills=[Skill("tour", "Plan a tour", "Route", tool_refs=["routes__map", "routes__bus"])],
        toolset_providers={name: unexpected for name in ["full", "empty", "routes"]},
    )
    spec = AgentSpec.from_yaml(
        BASE + "toolsets: [full, {use: empty, tools: []}, "
        "{use: routes, account: branch, tools: [map]}]\nskills: [tour]"
    )
    declared = spec.declared_resources()
    assert declared["model"] == "balanced"
    assert declared["selectors"] == {"routes": "branch"}
    assert declared["connections"] == {}
    assert "absent" not in declared["members"]
    assert declared["members"]["full"] == {"kind": "all"}
    assert declared["members"]["empty"] == {"kind": "selected", "members": []}
    plan = catalog.tool_requirements(spec)
    assert plan["resources"] == catalog.check(spec)
    assert plan["resources"]["model"] == {"provider": "scripted", "name": "guide"}
    assert plan["resources"]["connections"] == {}
    assert plan["defaults"]["tools"] == ["routes__map"]
    assert plan["by_skill"]["tour"]["tools"] == ["routes__bus", "routes__map"]
    assert plan["resources"]["members"]["routes"] == {"kind": "selected", "members": ["bus", "map"]}


async def lifecycle(store: MemoryStore | MysqlStore) -> None:
    agents = store.agents()
    model = ScriptedProvider([Text("one"), Text("two")])

    async def project(start: RunStart, stored: StoredAgent) -> AgentLayer:
        assert start.agent == stored.spec.key
        return AgentLayer(instructions=[Instruction("project", "extra")])

    async with Runtime(
        store=store,
        catalog=catalog(),
        model_providers=[model],
        agent_source=agents,
        source_layer=project,
    ) as rt:
        assert not hasattr(rt, "agent_source")
        validator = await rt.validator()
        checked = await validator.check(AgentSpec.from_yaml(BASE))
        assert checked.resources()["model"] == {"provider": "scripted", "name": "local"}
        plan = checked.tool_requirements()
        assert plan["resources"] == checked.resources()
        assert plan == catalog().tool_requirements(checked.spec)
        assert await rt.lookup_agent("devops") is None
        one = await agents.create(checked, by="editor")
        published = await rt.lookup_agent("devops")
        assert published is not None
        assert published.spec.to_dict() == one.spec.to_dict()
        assert published.revision == one.revision
        assert one.revision == "1"
        assert not await rt.thread_exists("t")
        await rt.append("t", [])
        assert await rt.thread_exists("t")
        first = await rt.run("t", "devops", messages=[Message.user("go")])
        assert (await first.wait()).text == "one"
        view = await agui.run_snapshot(rt, "t", first.run_id)
        first_revision = view["definitionRevision"]
        assert first_revision == "1"
        assert view["text"] == "one"
        two = await validator.check(AgentSpec.from_yaml(BASE.replace("original", "updated")))
        await agents.update(two, expected="1", by="editor")
        original = await agents.get_revision("devops", first_revision)
        assert isinstance(original, AgentRevision) and original.spec
        assert original.revision == one.revision and original.spec.instructions == "original"
        assert original.key == "devops" and original.changed_by == "editor"
        pins = [("devops", "2"), ("missing", "1"), ("devops", "1"), ("devops", "2")]
        active = await agents.active_revisions(pins)
        assert [row.revision if row else None for row in active] == ["2", None, "1", "2"]
        current = await agents.get_revision("devops", "2")
        assert current and current.spec and current.spec.instructions == "updated"
        assert await agents.get_revision("other", "1") is None
        assert await agents.get_revision("devops", "3") is None
        for invalid in ["", "0", "01", "-1", "v1", "18446744073709551616"]:
            with pytest.raises(InvalidArgumentError):
                await agents.get_revision("devops", invalid)
        with pytest.raises(AgentRevisionConflictError):
            await agents.update(two, expected="1", by="editor")
        follow = await rt.run(agent="devops", threadless=True, messages=[Message.user("go")])
        assert (await follow.wait()).text == "two"
        assert "updated" in model.requests[1].instructions
        assert "extra" in model.requests[1].instructions
        assert (await agents.list())[0].revision == "2"
        await agents.delete("devops", "2", by="editor")
        assert await agents.get("devops") is None
        assert await agents.active_revisions(pins) == [None] * 4
        history = await agents.history("devops")
        assert [r.revision for r in history] == ["3", "2", "1"]
        assert history[0] == await agents.get_revision("devops", "3")
        assert history[0].spec is None
        assert history[2].changed_at == original.changed_at
        old = await agents.get_revision("devops", "1")
        assert old and old.spec and old.spec.to_dict() == one.spec.to_dict()
        with pytest.raises(AgentAlreadyExistsError):
            await agents.create(checked, by="editor")


@pytest.mark.asyncio
async def test_published_agent_accepts_tasks_by_opt_in_and_retains_reply_links() -> None:
    store = MemoryStore()
    agents = store.agents()
    model = ScriptedProvider([Text("North"), Text("South"), Text("Summary")])

    def host() -> Runtime:
        return Runtime(store=store, model_providers=[model], catalog=catalog(), agent_source=agents,
                       task_leads={"devops": Collaboration(max_tasks=1)})

    async with host() as rt:
        validator = await rt.validator()
        await agents.create(await validator.check(AgentSpec.from_yaml(BASE)), by="editor")
        a = await rt.start_task("room", "devops", Message.user("A", id="first"),
                                            by="user:sam", inherit_context=True)
        assert (await a.wait()).result == "North"
        b = await rt.start_task("room", "devops", Message.user("B", id="second"),
                                            by="user:lee", inherit_context=True)
        assert (await b.wait()).result == "South"
        await b.publish_result(by="user:lee")
        await a.publish_result(by="user:sam")
        edit = await validator.check(AgentSpec.from_yaml(BASE.replace("original", "updated")))
        await agents.update(edit, expected="1", by="editor")
    async with host() as rt:
        c = await rt.start_task("room", "devops", Message.user("Combine", id="third"),
                                            by="user:sam", inherit_context=True)
        assert (await c.wait()).result == "Summary"
        assert "updated" in model.requests[2].instructions
        assert [m.text for m in model.requests[2].messages] == [
            "[user:sam] A", "[user:lee] B", "(reply to [user:lee]) South",
            "(reply to [user:sam]) North", "[user:sam] Combine",
        ]
        assert [m.text for m in await rt.stored_messages("room")] == [
            "A", "B", "South", "North", "Combine"
        ]
    model.assert_done()


@pytest.mark.asyncio
@pytest.mark.parametrize("base", [False, True])
async def test_a_task_selects_skill_members_with_optional_defaults(base: bool) -> None:
    store = MemoryStore()
    roles = store.agents()
    service = ScriptedToolset(
        "calendar", account="team", account_owner="sam",
        tools={"free": "Find a room", "book": "Reserve one", "remove": "Cancel"},
    )
    lookup = Skill("lookup", "Lookup", "LOOKUP RULES", tool_refs=["calendar__free"])
    book = Skill("booking", "Bookings", "BOOKING RULES", tool_refs=[*lookup.tool_refs, "calendar__book"])
    providers: list[str] = []

    def connect(req: ToolsetRequest) -> ScriptedToolset:
        assert req.requested_by == "sam" and req.account is None
        providers.append(req.name)
        return service

    registry = AgentCatalog(
        models={"balanced": ("scripted", "local")}, skills=[lookup, book],
        toolset_providers={"calendar": connect},
    )
    model = ScriptedProvider([Text("basic"), Text("lookup"), Call("calendar__book", {}), Text("done")])
    async with Runtime(
        store=store, agent_source=roles, catalog=registry, model_providers=[model],
        task_leads={"devops": Collaboration()}, delegated_approvals=True,
    ) as rt:
        defaults = "toolsets: [{use: calendar, tools: [free]}]\n" if base else ""
        spec = AgentSpec.from_yaml(BASE + defaults + "skills: [lookup, booking]")
        validator = await rt.validator()
        await roles.create(await validator.check(spec), by="editor")
        assert not providers
        for key, names in [("basic", []), ("lookup", ["lookup"])]:
            task = await rt.start_task("room", "devops", "Find", request_id=key, by="sam", skills=names)
            assert (await task.wait()).result == key
        with pytest.raises(InvalidArgumentError):
            await rt.start_task("room", "devops", "Find", request_id="lookup", by="sam")
        q = Message.user("Book", id="booking")
        task = await rt.start_task(
            "room", "devops", q, by="sam", skills=["lookup", "booking", "lookup"],
        )
        qs = await task.wait_for_questions(by="sam")
        assert qs and len(qs) == 1 and not service.calls
        same = await rt.start_task("room", "devops", q, by="sam", skills=["lookup", "booking"])
        assert task.id == same.id
        with pytest.raises(InvalidArgumentError):
            await rt.start_task("room", "devops", q, by="sam", skills=["booking"])
        await rt.answer("room", [Answer.approve(qs[0].id)], by="sam")
        assert (await task.wait()).result == "done"
        assert len(service.calls) == 1
        assert providers == ["calendar"] * 4
        assert model.requests[2].instructions.count("LOOKUP RULES") == 1
        assert "BOOKING RULES" in model.requests[3].instructions
        assert [sorted(t for t in r.tool_names if t.startswith("calendar__")) for r in model.requests] == [
            ["calendar__free"] if base else [], ["calendar__free"],
            ["calendar__book", "calendar__free"], ["calendar__book", "calendar__free"],
        ]
    model.assert_done()


@pytest.mark.asyncio
async def test_task_lead_policy_checks_definitions_published_after_startup() -> None:
    store = MemoryStore()
    agents = store.agents()
    model = ScriptedProvider([Text("Done")])

    async def policy(thread: str, key: str, by: Author) -> Collaboration | None:
        if thread == "room" and by.id == "user:sam" and await agents.get(key):
            return Collaboration(max_tasks=1)
        return None

    async with Runtime(
        store=store, catalog=catalog(), agent_source=agents,
        model_providers=[model], task_lead_policy=policy,
    ) as rt:
        question = Message.user("Read", id="one")
        with pytest.raises(InvalidArgumentError):
            await rt.start_task("room", "devops", question, by="user:sam")
        assert await rt.stored_messages("room") == []
        validator = await rt.validator()
        await agents.create(await validator.check(AgentSpec.from_yaml(BASE)), by="editor")
        task = await rt.start_task("room", "devops", question, by="user:sam")
        assert (await task.wait()).result == "Done"
        retry = await rt.start_task("room", "devops", question, by="user:sam")
        assert retry.id == task.id
        for thread, author in [("room", "user:lee"), ("other", "user:sam")]:
            with pytest.raises(InvalidArgumentError):
                await rt.start_task(thread, "devops", "Read", by=author, request_id="next")
        await agents.delete("devops", "1", by="editor")
        with pytest.raises(InvalidArgumentError):
            await rt.start_task("room", "devops", question, by="user:sam")
        assert len(await rt.tasks("room")) == 1
    model.assert_done()


@pytest.mark.asyncio
async def test_task_lead_policy_rejects_invalid_returns_and_errors() -> None:
    def policy(thread: str, key: str, by: Author) -> Any:
        if key == "wrong":
            return True
        if key == "limits":
            return Collaboration(max_tasks=0)
        raise ValueError("private detail")

    store = MemoryStore()
    async with Runtime(
        store=store, catalog=catalog(), agent_source=store.agents(),
        model_providers=[ScriptedProvider()], task_lead_policy=policy,
    ) as rt:
        for key in ["wrong", "raises"]:
            with pytest.raises(AgentSetupFailedError) as exc:
                await rt.start_task("room", key, "Read", by="sam", request_id=key)
            assert "private detail" not in str(exc.value)
        with pytest.raises(InvalidArgumentError):
            await rt.start_task("room", "limits", "Read", by="sam", request_id="limits")
        assert await rt.tasks("room") == []


@pytest.mark.asyncio
async def test_task_leads_require_one_resolver_and_a_unique_key() -> None:
    with pytest.raises(InvalidArgumentError, match="task_lead"):
        async with Runtime(store=MemoryStore(), model_providers=[ScriptedProvider()],
                           task_leads={"devops": Collaboration()}):
            pytest.fail("missing resolver")


@pytest.mark.asyncio
async def test_memory_lifecycle() -> None:
    await lifecycle(MemoryStore())


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_mysql_lifecycle(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    await lifecycle(store)


@pytest.mark.asyncio
async def test_reload(tmp_path: Path) -> None:
    (tmp_path / "a.yaml").write_text(BASE.replace("original", "{file: body.md}"))
    (tmp_path / "body.md").write_text("hello")
    source = AgentDir(tmp_path)
    async with Runtime(
        store=MemoryStore(),
        catalog=catalog(),
        agent_source=source,
        model_providers=[ScriptedProvider()],
    ) as rt:
        (tmp_path / "body.md").write_text("new")
        (tmp_path / "bad.yml").write_text(BASE)
        with pytest.raises(AgentSpecError):
            await source.reload(rt)
        row = await source.get("devops")
        assert row and row.spec.instructions == "hello"
        (tmp_path / "bad.yml").unlink()
        await source.reload(rt)
        row = await source.get("devops")
        assert row and row.spec.instructions == "new"


@pytest.mark.asyncio
async def test_render() -> None:
    def render(total: int, component: str = "Text") -> Any:
        return Call(
            "render_a2ui",
            {
                "surfaceId": "cart",
                "components": [{"id": "root", "component": component, "text": "cart"}],
                "data": {"total": total},
            },
        )

    model = ScriptedProvider(
        [render(0, "Absent"), render(1), render(2), Text("done"), render(3), Text("done")]
    )
    store = MemoryStore()
    registry = AgentCatalog(
        tools=[a2ui.render_tool(a2ui.UiCatalog.basic().keeping(["Text"]))],
        models={"balanced": ("scripted", "local")},
    )
    async with Runtime(
        store=store, model_providers=[model], agent_source=store.agents(), catalog=registry
    ) as rt:
        spec = AgentSpec.from_yaml(BASE + "tools: [render_a2ui]")
        validator = await rt.validator()
        await store.agents().create(await validator.check(spec), "me")
        for _ in range(2):
            run = await rt.run("t", "devops", messages=[Message.user("draw")])
            assert (await run.wait()).text == "done"
        view = await agui.snapshot(rt, "t")
        assert sum(row.get("activityType") == "a2ui-surface" for row in view["messages"]) == 3


@pytest.mark.asyncio
async def test_toolset_providers_and_custom_source() -> None:
    calls: list[str] = []
    remote = ScriptedToolset(
        "github",
        tools={"search": "look up"},
        account="acct",
        results={"search": "ok"},
        policy={"open": ["search"], "default": {"closed": "no"}},
    )

    async def connect(req: ToolsetRequest) -> ScriptedToolset:
        assert req.requested_by == "me"
        assert isinstance(req, ToolsetRequest)
        calls.append(req.name)
        return remote

    class Source:
        async def get(self, key: str) -> StoredAgent | None:
            return StoredAgent(
                AgentSpec.from_yaml(BASE + "toolsets: [{use: github, approval: true}]"), "r1"
            )

    registry = AgentCatalog(models={"balanced": ("scripted", "local")}, toolset_providers={"github": connect})
    model = ScriptedProvider([Call("github__search", {}), Text("found")])
    async with Runtime(
        store=MemoryStore(),
        catalog=registry,
        model_providers=[model],
        agent_source=Source(),
        agent_policy=lambda s, u: s.requested_by == "me",
    ) as rt:
        run = await rt.run("t", "devops", requested_by="me", messages=[Message.user("search")])
        result = await run.wait()
        assert result.outcome == "interrupted", result
        resumed = await rt.answer("t", [Answer.approve(result.interrupts[0].id)], by="me")
        assert (await resumed.wait()).text == "found"
        assert calls == ["github", "github"]

    # A custom resolver can also assemble the catalog outside a running Runtime.
    from stonetread import Author, RunRef, SubagentParent
    from stonetread.task import TeamLink

    parent = SubagentParent(RunRef("t", "parent"), "c1", "c1", "task")
    start = RunStart(
        None,
        "child",
        "devops",
        Author("me"),
        2,
        root_run_id="child",
        subagent_parent=parent,
        restored_model="scripted:local",
    )
    seen: list[RunStart] = []

    def sync_connect(request: ToolsetRequest) -> ScriptedToolset:
        seen.append(request.start)
        return remote

    custom = AgentCatalog(
        models={"balanced": ("scripted", "local")}, toolset_providers={"github": sync_connect}
    )
    assembled = await custom.assemble_for_resolver(
        AgentSpec.from_yaml(BASE + "toolsets: [github]"),
        start,
        layer=AgentLayer(instructions=[Instruction("project", "extra")]),
    )
    assert assembled.toolsets == ["github"]
    assert assembled.instructions[-1].text == "extra"
    assert seen[0].subagent_parent and seen[0].subagent_parent.run == parent.run
    assert seen[0].restored_model == "scripted:local"
    assert seen[0].team is None
    team = TeamLink("room", "root", "root.1", "root.1")
    linked = RunStart(None, "turn", "devops", Author("me"), 1, root_run_id="root.1", team=team)
    await custom.assemble_for_resolver(AgentSpec.from_yaml(BASE + "toolsets: [github]"), linked)
    assert seen[-1].team == team and seen[-1].subagent_parent is None


@pytest.mark.asyncio
@pytest.mark.parametrize("remove", [False, True])
async def test_lookup_during_approval_does_not_restore_old_tools(remove: bool) -> None:
    store = MemoryStore()
    agents = store.agents()
    toolset = ScriptedToolset(
        "museum",
        tools={"find": "find an exhibit"},
        account="desk",
        policy={"open": ["find"], "default": {"closed": "unavailable"}},
    )
    registry = AgentCatalog(models={"balanced": ("scripted", "local")}, toolsets=[toolset])
    model = ScriptedProvider([Call("museum__find", {}), Text("done")])
    async with Runtime(store=store, agent_source=agents, model_providers=[model], catalog=registry) as rt:
        tools = "toolsets: [{use: museum, approval: true}]"
        validator = await rt.validator()
        first = await validator.check(AgentSpec.from_yaml(BASE + tools))
        await agents.create(first, by="editor")
        run = await rt.run("t", "devops", requested_by="me", messages=[Message.user("find")])
        question = (await run.wait()).interrupts[0]
        updated = BASE.replace("original", "updated") + ("" if remove else tools)
        second = await validator.check(AgentSpec.from_yaml(updated))
        await agents.update(second, expected="1", by="editor")
        row = await agents.get_revision("devops", "1")
        assert row and row.spec and row.spec.instructions == "original"
        assert not toolset.calls
        resumed = await rt.answer("t", [Answer.approve(question.id)], by="me")
        assert (await resumed.wait()).text == "done"
        assert "updated" in model.requests[-1].instructions
        assert len(toolset.calls) == (0 if remove else 1)


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_unknown_frame_preserves_extensions_and_continues(mysql_url: str) -> None:
    from urllib.parse import urlsplit
    import pymysql  # type: ignore[import-untyped]
    from stonetread import Agent

    store = MysqlStore(mysql_url)
    await store.migrate()
    async with Runtime(
        store=store,
        model_providers=[ScriptedProvider([Text("answer")])],
        agents=[Agent("a", model="scripted")],
    ) as rt:
        await (await rt.run("events", "a", messages=[Message.user("go")])).wait()
    parts = urlsplit(mysql_url)
    conn = pymysql.connect(
        host=parts.hostname,
        port=parts.port,
        user=parts.username,
        password=parts.password,
        database=parts.path.lstrip("/"),
    )
    try:
        with conn.cursor() as cursor:
            assert (
                cursor.execute(
                    "UPDATE st_events SET event_type='FUTURE_EVENT', "
                    "payload=JSON_OBJECT('type','FUTURE_EVENT','extra',42) "
                    "WHERE event_type='TEXT_MESSAGE_CONTENT' LIMIT 1"
                )
                == 1
            )
        conn.commit()
    finally:
        conn.close()
    async with Runtime(
        store=store, model_providers=[ScriptedProvider()], agents=[Agent("a", model="scripted")]
    ) as rt:
        frames = [f async for f in agui.subscribe(rt, "events", beginning=True, until_idle=True)]
        future = next(f for f in frames if f.event["type"] == "FUTURE_EVENT")
        assert future.event["extra"] == 42
        assert frames[-1].event["type"] == "RUN_FINISHED"
        assert future.seq and frames[-1].seq and future.seq < frames[-1].seq


@pytest.mark.asyncio
async def test_invalid_provider_and_policy_do_not_call_model() -> None:
    model = ScriptedProvider()
    agents = MemoryStore().agents()
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agent_source=agents,
        catalog=catalog(),
        agent_policy=lambda *_: False,
    ) as rt:
        bad = AgentSpec.from_yaml(BASE.replace("balanced", "{provider: typo, name: demo}"))
        validator = await rt.validator()
        with pytest.raises(AgentSpecError) as error:
            await validator.check(bad)
        assert error.value.issues[0]["code"] == "UNKNOWN_PROVIDER"
        await agents.create(await validator.check(AgentSpec.from_yaml(BASE)), "editor")
        result = await (await rt.run("t", "devops", messages=[Message.user("go")])).wait()
        assert result.error and result.error.code == "AGENT_SETUP_FAILED"
        assert not model.requests


@pytest.mark.asyncio
async def test_only_an_absent_batch_falls_back_to_get() -> None:
    reads: list[str] = []

    class Source:
        async def get(self, key: str) -> StoredAgent:
            reads.append(key)
            return StoredAgent(AgentSpec.from_yaml(BASE), "1")

        async def get_for_run(self, start: RunStart) -> RunDefinition:
            spec = AgentSpec.from_yaml(
                f"key: {start.agent}\nmodel: balanced\ninstructions: help\n"
                "subagents: [{key: devops, description: maintain}]"
            )
            candidates = {
                "batch": [CandidateRef("devops", "1")],
                "missing": [],
                "individual": None,
            }
            return RunDefinition(StoredAgent(spec, "1"), candidates[start.agent])

    model = ScriptedProvider([Text("one"), Text("two")])
    async with Runtime(
        store=MemoryStore(), catalog=catalog(), model_providers=[model], agent_source=Source()
    ) as rt:
        async def run(key: str) -> str:
            result = await (await rt.run("t", key, messages=[Message.user("go")])).wait()
            return result.error.code if result.error else result.text

        assert await run("missing") == "AGENT_SETUP_FAILED"
        assert await run("batch") == "one"
        assert not reads
        assert await run("individual") == "two"
        assert reads == ["devops"]


@pytest.mark.asyncio
async def test_publication_uses_only_the_authorized_batch() -> None:
    import asyncio
    from stonetread import _native

    reads: list[str] = []
    loop = asyncio.get_running_loop()

    class Source:
        async def get(self, key: str) -> StoredAgent:
            assert asyncio.get_running_loop() is loop
            reads.append(key)
            return StoredAgent(AgentSpec.from_yaml(BASE), "1")

    before = _native._live_runtimes()
    model = ScriptedProvider()
    validator = await Runtime(
        catalog=catalog(), agent_source=Source(), model_providers=[model],
    ).validator()
    assert isinstance(validator, AgentValidator)
    spec = AgentSpec.from_yaml(
        "key: desk\nmodel: balanced\ninstructions: Guide\n"
        "subagents: [{key: devops, description: maintain}]"
    )
    child = CandidateRef("devops", "1")
    checked = await validator.check(spec, candidates=[child])
    assert checked.spec.to_dict() == spec.to_dict()
    assert checked.resources()["subagents"] == ["devops"]
    for invalid in ([], [child, child], [CandidateRef("devops", "")], [child, CandidateRef("extra", "2")]):
        with pytest.raises(AgentSpecError):
            await validator.check(spec, candidates=invalid)
    assert reads == []
    assert (await validator.check(spec)).resources() == checked.resources()
    assert reads == ["devops"] and not model.requests
    assert _native._live_runtimes() == before


async def check_install(agents: AgentStore) -> None:
    validator = await Runtime(catalog=catalog(), model_providers=[ScriptedProvider()]).validator()
    one = await validator.check(AgentSpec.from_yaml(BASE))
    two = await validator.check(AgentSpec.from_yaml(BASE.replace("devops", "archive")))
    conflicting = await validator.check(AgentSpec.from_yaml(BASE.replace("original", "changed")))
    assert await agents.install([], by="deploy") == []
    first = await agents.install([one], by="deploy")
    with pytest.raises(AgentAlreadyExistsError):
        await agents.install([two, conflicting], by="deploy")
    assert await agents.get("archive") is None
    with pytest.raises(InvalidArgumentError):
        await agents.install([two, two], by="deploy")
    saved = await agents.install([one, two], by="deploy")
    assert [row.spec.key for row in saved] == ["devops", "archive"]
    assert saved[0].revision == first[0].revision
    retry = await agents.install([one, two], by="deploy")
    assert [row.to_dict() for row in retry] == [row.to_dict() for row in saved]
    assert len(await agents.history("devops")) == 1
    await agents.delete("devops", first[0].revision, by="editor")
    with pytest.raises(AgentAlreadyExistsError):
        await agents.install([one], by="deploy")


@pytest.mark.asyncio
async def test_memory_install() -> None:
    await check_install(MemoryStore().agents())


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_mysql_install(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    await check_install(store.agents())
