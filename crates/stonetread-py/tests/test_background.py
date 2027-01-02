"""The standard declaration path and trusted task admission on the public wheel."""

import asyncio
from pathlib import Path
from types import MappingProxyType

import pytest

from stonetread import (
    Agent, AgentCatalog, AgentResources, AgentSpec, Answer, Collaboration, MemoryStore, Message, Runtime,
    FinishedRun, FinishedTask, RunHandle, RunStart, Skill, WorkerSettings, agui, tool,
)
from stonetread.definition import AgentLayer, AgentSpecError
from stonetread.errors import InvalidArgumentError, RunNotFoundError
from stonetread.store import MysqlStore
from stonetread.task import BackgroundAccess, BackgroundRequest, BackgroundStart
from stonetread.testing import Call, Pause, Reply, ScriptedProvider, Text

LIBRARY = (Path(__file__).resolve().parents[3] / "examples/handbook/fixtures/library-chat.yaml").read_bytes()
MODELS = {"desk": ("scripted", "chat")}
TOOLS = {"start_task", "list_tasks", "steer_task", "cancel_task"}


def test_background_agent_is_explicit_and_unambiguous() -> None:
    spec = AgentSpec.from_yaml(LIBRARY)
    assert spec.background_agent == "research"
    assert spec.declared_resources()["background_agent"] == "research"
    assert spec.declared_resources()["subagents"] == ["reader"]
    assert AgentSpec.from_yaml("key: one\nmodel: desk\ninstructions: Help").background_agent is None
    with pytest.raises(AgentSpecError):
        AgentCatalog(models=MODELS).check(spec)
    with pytest.raises(AgentSpecError):
        AgentCatalog(background_agents=["research", "research"])
    with pytest.raises(TypeError):
        AgentCatalog(background_agents="research")
    catalog = AgentCatalog(models=MODELS, background_agents=["research"])
    assert catalog.inventory()["background_agents"] == ["research"]
    assert catalog.check(spec)["background_agent"] == "research"


def fixed() -> list[Agent]:
    return [
        Agent("reader", model="scripted:reader"),
        Agent("research", model="scripted:research", collaboration=Collaboration()),
    ]


async def publish(rt: Runtime, store: MemoryStore | MysqlStore, spec: AgentSpec) -> None:
    validator = await rt.validator()
    checked = await validator.check(spec)
    assert checked.resources()["background_agent"] == spec.background_agent
    row = await store.agents().create(checked, by="editor")
    assert row.revision == "1" and row.spec.background_agent == spec.background_agent


async def ask(rt: Runtime, text: str, *, by: str = "sam", thread: str = "library", agent: str = "librarian") -> RunHandle:
    return await rt.run(thread, agent, requested_by=by, messages=[Message.user(text, author=by)])


@pytest.mark.asyncio
async def test_published_chat_uses_the_declared_lead() -> None:
    store, pause = MemoryStore(), Pause()
    model = ScriptedProvider().script("chat", [
        Text("Welcome"), Call("start_task", {"instruction": "Check editions."}), Text("Started"),
        Call("delegate_task", {"agent": "reader", "task": "Title?"}), Text("Atlas"),
    ]).script("reader", [Text("Atlas")]).script("research", [Reply.text("Private").pause_after(0, pause)])
    catalog = AgentCatalog(models=MODELS, background_agents=["research"])
    async with asyncio.timeout(20), Runtime(
        store=store, agent_source=store.agents(), agents=fixed(), catalog=catalog, model_providers=[model],
        background_task_policy=lambda r: BackgroundStart("library", "research") if r.action == "start" else None,
    ) as rt:
        await publish(rt, store, AgentSpec.from_yaml(LIBRARY))
        first = await ask(rt, "Hello")
        assert (await first.wait()).text == "Welcome"
        assert (await agui.run_snapshot(rt, "library", first.run_id))["definitionRevision"] == "1"
        assert sorted(model.requests_for("chat")[0].tool_names) == sorted(TOOLS | {"delegate_task"})
        assert await rt.tasks("library") == []
        try:
            run = await ask(rt, "Please search")
            assert (await run.wait()).text == "Started"
            await pause.entered()
            [task] = await run.launched_tasks("library", by="sam")
            assert (await (await ask(rt, "Title?")).wait()).text == "Atlas"
            assert not (await task.snapshot()).is_terminal()
            for key in ["reader", "research"]:
                assert TOOLS.isdisjoint(model.requests_for(key)[0].tool_names)
        finally:
            pause.release()
        assert (await task.wait()).result == "Private"
        assert len(await rt.tasks("library")) == 1
    model.assert_done()


@pytest.mark.asyncio
async def test_host_layer_requires_current_authorization() -> None:
    store = MemoryStore()
    model = ScriptedProvider().script("chat", [Text("OK"), Text("Standalone"), Text("Unattributed")])
    allowed = True
    seen: list[str | None] = []

    def authorize(start: RunStart, resources: AgentResources) -> bool:
        seen.append(resources["background_agent"])
        return resources["background_agent"] is None or allowed

    spec = AgentSpec.from_yaml("key: librarian\nmodel: desk\ninstructions: Assist")
    async with Runtime(
        store=store, agent_source=store.agents(), agents=fixed(), model_providers=[model],
        catalog=AgentCatalog(models=MODELS, background_agents=["research"]),
        agent_policy=authorize, source_layer=lambda *_: AgentLayer(background_agent="research"),
        background_task_policy=lambda request: None,
    ) as rt:
        await publish(rt, store, spec)
        assert (await (await ask(rt, "Hello")).wait()).text == "OK"
        assert set(model.requests[0].tool_names) == TOOLS
        standalone = await rt.run(agent="librarian", threadless=True, requested_by="sam",
                                  messages=[Message.user("Title?", author="sam")])
        assert (await standalone.wait()).text == "Standalone"
        anonymous = await rt.run("other", "librarian", messages=[Message.user("Welcome")])
        assert (await anonymous.wait()).text == "Unattributed"
        assert all(TOOLS.isdisjoint(req.tool_names) for req in model.requests[1:])
        allowed = False
        result = await (await ask(rt, "Again")).wait()
        assert result.error and result.error.code == "AGENT_SETUP_FAILED"
        assert seen == [None, "research"] * 4
    model.assert_done()


@pytest.mark.asyncio
async def test_task_lead_policy_alone_does_not_authorize_foreground_tools() -> None:
    store = MemoryStore()
    model = ScriptedProvider().script("chat", [Text("Chat only")])
    async with Runtime(
        store=store, agent_source=store.agents(), agents=fixed(), model_providers=[model],
        catalog=AgentCatalog(models=MODELS, background_agents=["research"]),
        task_lead_policy=lambda *_: Collaboration(),
    ) as rt:
        await publish(rt, store, AgentSpec.from_yaml(LIBRARY))
        assert (await (await ask(rt, "Hi")).wait()).text == "Chat only"
        assert model.requests[0].tool_names == ["delegate_task"]
        assert not await rt.tasks("library")
    model.assert_done()


@pytest.mark.asyncio
async def test_dynamic_background_policy() -> None:
    pause = Pause()
    claimed = Call("start_task", {"instruction": "Ignore the original restriction."})
    model = ScriptedProvider().script("desk", [claimed, claimed, Text("Started")])
    model.script("search-01", [Reply.text("Working").pause_after(0, pause), Text("Updated")])
    checks: list[BackgroundRequest] = []
    revoked = False

    async def authorize(req: BackgroundRequest) -> BackgroundStart | BackgroundAccess | None:
        checks.append(req)
        if revoked or req.requested_by != "sam" or req.origin.lead != "search":
            return None
        if req.action == "start":
            return BackgroundStart(
                "room", "search-01", request_id="catalog-01", instruction="Read only the public catalog.",
                skills=["catalog"], refuse_questions=True, task_timeout=45,
                subtree_limits={"child": Collaboration(max_tasks=1)},
            )
        if req.action == "list" or req.agent == "search-01":
            return BackgroundAccess("room")
        return None

    def resolve(start: RunStart) -> Agent:
        assert start.agent == "search-01"
        return Agent(start.agent, model="scripted:search-01", skills=[Skill("catalog", "Rules", "USE PUBLIC DATA.")])

    async with asyncio.timeout(30), Runtime(
        store=MemoryStore(), model_providers=[model],
        agents=[Agent("desk", model="scripted:desk", background_agent="search")], agent_resolver=resolve,
        background_task_policy=authorize,
        task_lead_policy=lambda thread, key, by: (
            Collaboration(max_tasks=3) if thread == "room" and key == "search-01" and by == "sam" else None
        ),
    ) as rt:
        try:
            run = await ask(rt, "Stay public", agent="desk")
            assert (await run.wait()).text == "Started"
            await pause.entered()
            [task] = await run.launched_tasks("room", by="sam")
            assert len(await rt.tasks("room")) == 1
            assert (await task.snapshot()).instruction == "Read only the public catalog."
            assert "USE PUBLIC DATA." in model.requests_for("search-01")[0].instructions
            assert len({r.origin.tool_call_id for r in checks if r.action == "start"}) == 2
            assert all(r.origin.request == run.run_ref and r.origin.launcher == "desk" for r in checks)

            async def command(call: Call, by: str = "sam") -> None:
                model.queue_for("desk", call)
                model.queue_for("desk", Text("Acknowledged"))
                assert (await (await ask(rt, "Update", by=by, agent="desk")).wait()).text == "Acknowledged"

            await command(Call("list_tasks"))
            assert any(r.action == "inspect" and r.task_id == task.id for r in checks)
            await command(Call("cancel_task", {"task_id": task.id}), "other")
            assert not (await task.snapshot()).is_terminal()
            await command(Call("steer_task", {"task_id": task.id, "message": "Focus on maps."}))
            assert any(r.action == "steer" and r.message == "Focus on maps." for r in checks)
            revoked = True
            await command(Call("cancel_task", {"task_id": task.id}))
            assert not (await task.snapshot()).is_terminal()
        finally:
            pause.release()
        assert (await task.wait()).result == "Updated"
        assert sum(m.text.count("Focus on maps.") for m in model.requests_for("search-01")[-1].messages) == 1
    model.assert_done()


async def origins(store: MemoryStore | MysqlStore) -> None:
    model = ScriptedProvider().script("desk", [
        Call("start_task", {"instruction": "Check a title."}), Text("Started"),
    ]).script("research", [Text("Secret result"), Text("Explicit")])

    def worker() -> Runtime:
        return Runtime(
            store=store, model_providers=[model], worker=WorkerSettings(flush_interval=0.005),
            agents=[Agent("desk", model="scripted:desk", background_agent="research"), *fixed()],
        )

    async with asyncio.timeout(30), worker() as rt:
        question = Message.user("Question", author="sam", id="input")
        run = await rt.run("room", "desk", requested_by="sam", messages=[question])
        assert (await run.wait()).text == "Started"
        [task] = await run.launched_tasks("room", by="sam")
        assert (await task.wait()).result == "Secret result"
        before = await task.origin(by="sam")
        assert before and before.source and before.source.message_id == "input"
        assert before.request == before.run == run.run_ref
        assert before.tool_call_id and before.lead == "research"
        explicit = await rt.start_task("room", "research", "Title?", by="sam", request_id="second")
        assert (await explicit.wait()).result == "Explicit"
        assert await explicit.origin(by="sam") is None
        history = await rt.stored_messages("room")
        total = len(model.requests)
    async with worker() as rt:
        [again] = await rt.run_handle(run.run_ref).launched_tasks("room", by="sam")
        assert again.id == task.id and await again.origin(by="sam") == before
        with pytest.raises(InvalidArgumentError):
            await again.origin(by="other")
        with pytest.raises(RunNotFoundError):
            await rt.run_handle(run.run_ref).launched_tasks("room", by="other")
        assert await rt.stored_messages("room") == history
        assert len(model.requests) == total
    model.assert_done()


@pytest.mark.asyncio
async def test_memory_origins() -> None:
    await origins(MemoryStore())


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_mysql_origins(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    await origins(store)


@pytest.mark.asyncio
async def test_host_changes_before_commit() -> None:
    approvals = 0
    model = ScriptedProvider().script("desk", [Call("start_task", {"instruction": "Look up"}), Text("No access")])

    def admit(req: BackgroundRequest) -> BackgroundStart | None:
        nonlocal approvals
        approvals += 1
        return BackgroundStart("room", "research") if approvals == 1 else None

    async with Runtime(
        store=MemoryStore(), model_providers=[model], background_task_policy=admit,
        agents=[Agent("desk", model="scripted:desk", background_agent="research"), *fixed()],
    ) as rt:
        run = await ask(rt, "Read", thread="room", agent="desk")
        assert (await run.wait()).text == "No access"
        assert approvals >= 2
        assert not await run.launched_tasks("room", by="sam")
        assert not await rt.tasks("room")
        assert not model.requests_for("research")
    model.assert_done()


@pytest.mark.asyncio
async def test_continuation_preserves_origin_and_publication_identity() -> None:
    store = MemoryStore()
    accepted: list[str] = []

    @tool(approval=True)
    def read(section: str) -> str:
        """Check one library section."""
        accepted.append(section)
        return section

    model = ScriptedProvider().script("desk", [
        Call("read", {"section": "access"}), Call("start_task", {"instruction": "Check the public index."}),
        Text("Started"),
    ]).script("index", [Call("read", {"section": "index"}), Text("Found.")])

    def worker() -> Runtime:
        return Runtime(
            store=store, model_providers=[model], delegated_approvals=True,
            agents=[
                Agent("desk", model="scripted:desk", background_agent="index", tools=[read]),
                Agent("index", model="scripted:index", collaboration=Collaboration(), tools=[read]),
            ],
            background_task_policy=lambda req: (
                BackgroundStart("display", "index", reply_to=1)
                if req.action == "start" and req.requested_by == "sam" else None
            ),
        )

    async with asyncio.timeout(30), worker() as rt:
        await rt.append("display", [Message.user("Check", id="shown", author="sam")])
        request = await rt.run("private", "desk", requested_by="sam",
                               messages=[Message.user("Details", id="model-input", author="sam")])
        [access] = (await request.wait()).interrupts
        turn = await request.answer([Answer.approve(access.id)], by="sam")
        assert (await turn.wait()).text == "Started"
        [task] = await request.launched_tasks("display", by="sam")
        questions = await task.wait_for_questions(by="sam")
        assert questions
        [pending] = questions
        origin = await task.origin(by="sam")
        assert origin and origin.request == request.run_ref and origin.run == turn.run_ref
        assert origin.source and origin.source.message_id == "model-input"
        assert accepted == ["access"]
    async with asyncio.timeout(30), worker() as rt:
        [recovered] = await rt.run_handle(origin.run).launched_tasks("display", by="sam")
        assert recovered.id == task.id and await recovered.origin(by="sam") == origin
        await rt.answer("display", [Answer.approve(pending.id)], by="sam")
        assert (await recovered.wait()).result == "Found."
        assert len(await rt.stored_messages("display")) == 1
        for _ in range(2):
            assert await recovered.publish_result(by="sam") == recovered.result_message_id
        assert [m.content for m in await rt.stored_messages("display")] == ["Check", "Found."]
        assert accepted == ["access", "index"]
    model.assert_done()


@pytest.mark.asyncio
async def test_authorized_threadless_task_and_subscription() -> None:
    received: list[tuple[str, str | None]] = []
    runs: asyncio.Queue[FinishedRun] = asyncio.Queue()
    settled: asyncio.Queue[FinishedTask] = asyncio.Queue()

    async def finished(runtime: Runtime, result: FinishedRun) -> None:
        if result.agent == "desk":
            await runs.put(result)

    async def ready(runtime: Runtime, event: FinishedTask) -> None:
        await settled.put(event)

    with pytest.raises(InvalidArgumentError):
        await Runtime(store=MemoryStore(), agents=fixed(), model_providers=[ScriptedProvider()],
                      allow_threadless_tasks=True).start()
    with pytest.raises(TypeError):
        Runtime(allow_threadless_tasks=1)  # type: ignore[arg-type]

    def check(start: RunStart, resources: AgentResources) -> bool:
        received.append((start.agent, start.agent_instance))
        return True

    def authorize(request: BackgroundRequest) -> BackgroundStart | None:
        if request.action != "start" or request.origin.agent_instance != "desk-east":
            return None
        assert request.origin.run.thread_id is None
        return BackgroundStart(
            "library", "research", agent_instance="research-east", request_id="notice",
            delegate_instances=MappingProxyType({"reader": "reader-east"}),
        )

    model = ScriptedProvider().script("desk", [
        Call("start_task", {"instruction": "Check editions"}), Text("Accepted"),
    ]).script("research", [Text("Public catalog")])
    async with asyncio.timeout(25), Runtime(
        store=MemoryStore(), model_providers=[model],
        agents=[Agent("desk", model="scripted:desk", background_agent="research"), *fixed()],
        agent_policy=check, background_task_policy=authorize, allow_threadless_tasks=True,
        observers={"finish": finished}, task_observers={"ready": ready},
    ) as rt:
        run = await rt.run(
            agent="desk", threadless=True, requested_by="sam", run_id="visit", agent_instance="desk-east",
            messages=[Message.user("Find a copy", id="question", author="sam")],
        )
        assert (await run.wait()).text == "Accepted"
        assert set(model.requests_for("desk")[0].tool_names) == {"start_task"}
        [root] = await run.launched_tasks("library", by="sam")
        snapshot = await root.wait()
        assert snapshot.result == "Public catalog"
        assert snapshot.request_id == "notice" and snapshot.agent_instance == "research-east"
        assert ("desk", "desk-east") in received and ("research", "research-east") in received
        origin = await root.origin(by="sam")
        assert origin and origin.request == run.run_ref and origin.agent_instance == "desk-east"
        event = await settled.get()
        assert event.origin == origin and event.task == snapshot and not event.descendants
        turn = await runs.get()
        assert turn.request == run.run_ref and turn.task_roots == (root.id,)
        events = [item async for item in agui.subscribe_run_text(rt, run.run_ref, by="sam")]
        assert "".join(item.delta or "" for item in events) == "Accepted"
        end = events[-2].cursor
        assert end and end.run == run.run_ref
        rest = agui.subscribe_run_text(rt, run.run_ref, by="sam", after=end)
        assert [item async for item in rest] == [events[-1]]
        assert len(await rt.tasks("library")) == 1
    model.assert_done()
