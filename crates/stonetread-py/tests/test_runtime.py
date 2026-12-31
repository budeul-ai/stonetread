"""The twins of the facade's `runtime.rs`."""

from __future__ import annotations

import asyncio
import dataclasses
import inspect
import json
from types import SimpleNamespace
from typing import Any

import pytest

from stonetread import (
    agui,
    ExecutionLimits,
    WorkerSettings,
    Agent,
    Answer,
    ClientToolResult,
    Collaboration,
    ContextPolicy,
    PermissionDecision,
    MemoryStore,
    Message,
    OutputSpeed,
    RecentRuns,
    RunRef,
    Runtime,
    ToolContext,
    ToolEvent,
    tool,
)
from stonetread.agui import ThreadUpdated
from stonetread.errors import (
    AnswerNotAllowedError,
    InvalidArgumentError,
    InvalidIdError,
    RunNotFoundError,
    ShutDownError,
    ThreadDeletedError,
    ThreadNotFoundError,
)
from stonetread.testing import Call, Reply, ScriptedProvider, Text

from app.testing import Hold


def make(model: ScriptedProvider, *agents: Agent, **settings: Any) -> Runtime:
    return Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=list(agents) or [Agent("assistant", model="scripted")],
        worker=settings.pop("worker", WorkerSettings(flush_interval=0.001)),
        **settings,
    )


def test_agent_tool_limits_require_positive_integer_counts_and_tool_names() -> None:
    with pytest.raises(InvalidArgumentError, match="max_tool_calls"):
        Agent("a", model="scripted", max_tool_calls=0)
    with pytest.raises(InvalidArgumentError, match="search"):
        Agent("a", model="scripted", tool_call_limits={"search": 0})
    with pytest.raises(InvalidArgumentError, match="tool name"):
        Agent("a", model="scripted", tool_call_limits={"bad name": 1})
    with pytest.raises(TypeError):
        Agent("a", model="scripted", tool_call_limits={"search": True})
    with pytest.raises(TypeError):
        Agent("a", model="scripted", max_tool_calls=True)


@pytest.mark.asyncio
async def test_agent_tool_limits_follow_model_order() -> None:
    calls: list[str] = []

    @tool
    def search() -> str:
        """Search for documents."""
        calls.append("search")
        return "found"

    @tool
    def read() -> str:
        """Read a document."""
        calls.append("read")
        return "text"

    agent = Agent("a", model="scripted", tools=[search, read], max_tool_calls=3, tool_call_limits={"search": 1})
    assert agent.max_tool_calls == 3 and agent.tool_call_limits == {"search": 1}
    model = ScriptedProvider([
        Reply(Call("search", {}), Call("search", {}), Call("read", {}), Call("read", {})),
        Text("summary"), Call("search", {}), Text("done"),
    ])
    async with make(model, agent) as rt:
        assert (await (await rt.run("thread", "a")).wait()).text == "summary"
        assert sorted(calls) == ["read", "search"]
        assert sum("Tool call limit" in m.text for m in model.requests[1].messages if m.role == "tool") == 2
        assert (await (await rt.run("thread", "a")).wait()).text == "done"
        assert calls.count("search") == 2
    model.assert_done()


@pytest.mark.asyncio
async def test_grouped_settings_keep_defaults_and_identify_invalid_fields() -> None:
    from datetime import timedelta

    def configured(**kw: Any) -> Runtime:
        return Runtime(
            store=MemoryStore(), agents=[Agent("a", model="scripted")],
            model_providers=[ScriptedProvider()], handle_signals=False, **kw,
        )

    for instance in (
        configured(),
        configured(worker=WorkerSettings(), limits=ExecutionLimits()),
        configured(worker=WorkerSettings(store_retry_for=timedelta(seconds=2)),
                   limits=ExecutionLimits(operation_timeout=timedelta(seconds=30))),
    ):
        async with instance:
            assert instance.is_ready()
    for path, options in (
        ("worker.store_retry_for", {"worker": WorkerSettings(store_retry_for=0)}),
        ("worker.lease_duration", {"worker": WorkerSettings(lease_duration=2, flush_interval=1)}),
        ("limits.operation_max_tokens", {"limits": ExecutionLimits(operation_max_tokens=0)}),
        ("limits.max_parallel_tools", {"limits": ExecutionLimits(max_parallel_tools=0)}),
        ("limits.question_timeout", {"limits": ExecutionLimits(question_timeout=0)}),
    ):
        with pytest.raises(InvalidArgumentError) as error:
            await configured(**options).start()
        assert path in error.value.message

    with pytest.raises(TypeError, match=r"limits\.operation_max_tokens"):
        await configured(limits=ExecutionLimits(operation_max_tokens=True)).start()
    with pytest.raises(TypeError, match="WorkerSettings"):
        configured(worker={"name": "x"})
    with pytest.raises(TypeError, match="ExecutionLimits"):
        configured(limits=WorkerSettings())
    with pytest.raises(TypeError, match="worker_name"):
        configured(worker_name="old")


@pytest.mark.asyncio
async def test_runtime_forwards_every_native_setting() -> None:
    # A None value skips native dispatch, so supply a value for every builder option.
    agent = Agent("assistant", model="scripted")
    settings: dict[str, Any] = {
        "store": MemoryStore(),
        "file_store": SimpleNamespace(authorize=lambda ctx, file: False, read=lambda ctx, file: b""),
        "model_providers": [ScriptedProvider()],
        "agents": [agent],
        "task_leads": {"dynamic": Collaboration(max_tasks=1)},
        "task_lead_policy": lambda thread, key, by: None,
        "background_task_policy": lambda request: None,
        "allow_threadless_tasks": True,
        "agent_resolver": lambda start: agent,
        "catalog": None,
        "agent_source": None,
        "agent_policy": None,
        "source_layer": None,
        "observers": {"feed": lambda runtime, run: None},
        "task_observers": {"receipts": lambda runtime, event: None},
        "data": {"app": object()},
        "gate": lambda call, ctx: PermissionDecision.open(),
        "may_answer": lambda question, answer, by: True,
        "may_view_question": lambda question, by: True,
        "delegated_approvals": True,
        "require_declared_permissions": True,
        "context_policy": ContextPolicy(),
        "output_speed": OutputSpeed.unlimited(),
        "worker": WorkerSettings(
            name="test-worker", lease_duration=20, flush_interval=0.01,
            store_write_timeout=10, store_retry_for=3, shutdown_timeout=15,
            observer_retry_for=120, max_concurrent_runs=12, max_attempts=7,
        ),
        "limits": ExecutionLimits(
            client_tool_timeout=30, subagent_timeout=60, max_subagents_per_step=4,
            question_timeout=90, hook_timeout=5, tool_timeout=25, max_parallel_tools=2,
            operation_max_model_calls=8, operation_max_tokens=4096, operation_timeout=300,
        ),
        "retired_observers": ["old-feed"],
    }
    assert settings.keys() == inspect.signature(Runtime).parameters.keys() - {"handle_signals"}
    async with Runtime(**settings, handle_signals=False) as runtime:
        assert runtime._config == settings

    # A source and a custom resolver are mutually exclusive.
    from stonetread import AgentCatalog
    from stonetread.definition import AgentLayer, AgentStore
    settings.update(agent_resolver=None, catalog=AgentCatalog(), agent_source=AgentStore(),
                    agent_policy=lambda start, resources: True,
                    source_layer=lambda start, stored: AgentLayer())
    async with Runtime(**settings, handle_signals=False) as runtime:
        assert runtime._config == settings


@pytest.mark.asyncio
async def test_a_runtime_without_a_store_is_invalid_argument() -> None:
    runtime = Runtime(model_providers=[ScriptedProvider()], agents=[Agent("a", model="scripted")])
    with pytest.raises(InvalidArgumentError, match="a store is required"):
        await runtime.start()
    with pytest.raises(RuntimeError, match="not started"):
        await agui.snapshot(runtime, "t-1")


@pytest.mark.asyncio
async def test_receive_reads_the_request_and_hands_it_to_the_engine() -> None:
    @tool(approval=True)
    async def send() -> str:
        """보낸다."""
        return "sent"

    pick_date = {"name": "pick_date", "description": "Picks a date.", "parameters": {"type": "object"}}
    model = ScriptedProvider([Reply(Call("send", {}), Call("pick_date", {})), Text("보냈고 화요일로 했습니다")])
    async with make(model, Agent("assistant", model="scripted", tools=[send])) as rt:
        first = await (
            await rt.run("t-1", "assistant", messages=[Message.user("보내고 날짜도 골라 줘", author="user:1")], client_tools=[pick_date])
        ).wait()
        assert first.outcome == "interrupted"
        call = first.client_tool_calls[0].id
        # One request: the approval in `resume`, the client tool's result, a new message, and the
        # screen's tools; the request as a dict this time.
        body = {
            "threadId": "t-1", "runId": "client-run", "state": {}, "context": [], "forwardedProps": {},
            "messages": [
                {"id": "res-1", "role": "tool", "toolCallId": call, "content": "화요일"},
                {"id": "u-new", "role": "user", "content": "고마워"},
            ],
            "resume": [{"interruptId": first.interrupts[0].id, "status": "resolved", "payload": {"approved": True}}],
            "tools": [pick_date],
        }
        received = await agui.receive(rt, "t-1", body, by="user:1")
        assert [m.id for m in received.messages] == ["u-new"]
        assert received.messages[0].author == "user:1"
        assert [t["name"] for t in received.client_tools] == ["pick_date"]
        assert received.skipped_answers == []
        assert len(received.continued) == 1
        result = await received.continued[0].wait()
        assert result.outcome == "succeeded"
        assert result.text == "보냈고 화요일로 했습니다"
        # Both calls carried on: the approved one ran, the client's result reached the model.
        told = [m.text for m in model.requests[1].messages if m.role == "tool"]
        assert told == ["sent", "화요일"]
        stored = await rt.stored_messages("t-1")
        sent = next(m for m in stored if m.role == "tool" and m.content == "sent")
        assert sent.allowed_by == "approval" and sent.approved_by == "user:1"
    assert model.remaining == 0
    assert model.overdrawn == 0


@pytest.mark.asyncio
async def test_cancel_takes_the_run_ref_of_a_handle() -> None:
    hold = Hold()

    @tool
    async def held() -> str:
        """붙잡힌다."""
        await hold.wait()
        return "풀렸다"

    model = ScriptedProvider([Call("held", {})])
    async with make(model, Agent("assistant", model="scripted", tools=[held])) as rt:
        run = await rt.run("t-1", "assistant", messages=[Message.user("안녕", author="user:1")])
        await hold.entered()
        assert run.run_ref == RunRef("t-1", run.run_id)
        await rt.run_handle(run.run_ref).cancel()
        hold.release()
        result = await asyncio.wait_for(run.wait(), 5)
        assert result.outcome == "cancelled"
    assert model.remaining == 0
    assert model.overdrawn == 0


@pytest.mark.asyncio
async def test_last_event_seq_of_an_unknown_thread_is_zero() -> None:
    async with make(ScriptedProvider()) as rt:
        assert await rt.last_event_seq("never-used") == 0
        with pytest.raises(InvalidIdError):
            await rt.last_event_seq("has space")


@pytest.mark.asyncio
async def test_stored_messages_include_hidden_ones() -> None:
    async with make(ScriptedProvider()) as rt:
        hidden = dataclasses.replace(Message.user("숨은 맥락"), visible=False, for_agent="assistant")
        await rt.append("t-1", [Message.user("보이는 글", author="user:1"), hidden])
        stored = await rt.stored_messages("t-1")
        assert len(stored) == 2
        assert any(not m.visible and m.text == "숨은 맥락" and m.for_agent == "assistant" for m in stored)
        snapshot = await agui.snapshot(rt, "t-1")
        assert [m["content"] for m in snapshot["messages"]] == ["보이는 글"]
        json.dumps(snapshot)  # a dict a server returns as JSON as it is


@pytest.mark.asyncio
async def test_watch_yields_each_thread_that_moved() -> None:
    async with make(ScriptedProvider()) as rt:
        watch = await agui.watch(rt, ["t-a", "t-b", "t-a"]).open()
        updates: asyncio.Queue[ThreadUpdated] = asyncio.Queue()

        async def follow() -> None:
            async for update in watch:
                await updates.put(update)

        follower = asyncio.create_task(follow())
        await rt.append("t-a", [Message.user("가", author="user:1")])
        update = await asyncio.wait_for(updates.get(), 5)
        assert (update.thread_id, update.last_event_seq) == ("t-a", await rt.last_event_seq("t-a"))
        await rt.append("t-b", [Message.user("나", author="user:1")])
        update = await asyncio.wait_for(updates.get(), 5)
        assert (update.thread_id, update.last_event_seq) == ("t-b", await rt.last_event_seq("t-b"))
    # The shutdown ends it with one ShutDownError (D3).
    with pytest.raises(ShutDownError):
        await asyncio.wait_for(follower, 5)


@pytest.mark.asyncio
async def test_run_summaries_finds_by_agent_and_threads() -> None:
    model = ScriptedProvider()
    model.script("writer", [Text("하나"), Text("둘")]).script("reader", [Text("셋")])
    agents = [Agent("writer", model="scripted:writer"), Agent("reader", model="scripted:reader")]
    async with make(model, *agents) as rt:
        for thread, agent in [("t1", "writer"), ("t2", "writer"), ("t2", "reader")]:
            await (await rt.run(thread, agent, messages=[Message.user("해 줘", author="user:1")])).wait()
        writer = await rt.run_summaries(agent="writer")
        assert len(writer) == 2 and all(s.agent == "writer" for s in writer)
        in_t2 = await rt.run_summaries(threads=["t2"])
        assert len(in_t2) == 2 and all(s.thread_id == "t2" for s in in_t2)
        both = await rt.run_summaries(agent="reader", threads=["t2"])
        assert [s.response for s in both] == ["셋"]
    assert model.remaining == 0
    assert model.overdrawn == 0


@pytest.mark.asyncio
async def test_grant_and_revoke_grant_round_trip() -> None:
    async with make(ScriptedProvider()) as rt:
        await rt.append("t-1", [Message.user("안녕", author="user:1")])
        grant = await rt.grant(
            "assistant", "github.push:acme/site", requested_by="user:1", thread="t-1",
            granted_by="user:1", expires_in=3600, agent_instance="desk-west",
        )
        assert grant.agent_instance == "desk-west"
        assert await rt.grants(agent_instance="desk-west") == [grant]
        assert not await rt.grants(agent_instance="desk-east")
        assert grant.expires_at is not None
        assert 3590 <= (grant.expires_at - grant.created_at).total_seconds() <= 3600
        listed = await rt.grants(granted_by="user:1")
        assert [(g.id, g.expires_at) for g in listed] == [(grant.id, grant.expires_at)]
        await rt.revoke_grant(grant.id, by="user:1")
        assert await rt.grants(granted_by="user:1") == []
        revoked = await rt.grants(granted_by="user:1", include_revoked=True)
        assert revoked[0].revoked_by == "user:1"
        await rt.revoke_grant(grant.id, by="user:1")  # a revoked one is fine


# ---- Python only: the lifecycle ----


@pytest.mark.asyncio
async def test_start_twice_and_a_second_start_after_shutdown_are_runtime_errors() -> None:
    rt = make(ScriptedProvider())
    await rt.start()
    with pytest.raises(RuntimeError, match="started already"):
        await rt.start()
    await rt.shutdown()
    await rt.shutdown()  # twice is fine
    with pytest.raises(RuntimeError, match="cannot start again"):
        await rt.start()
    with pytest.raises(ShutDownError):
        await rt.run("t-1", "assistant")


def test_a_single_item_where_a_list_goes_says_so() -> None:
    with pytest.raises(TypeError, match=r"agents is a list of Agent, not Agent: write \[Agent\(..\)\]"):
        Runtime(store=MemoryStore(), agents=Agent("a", model="scripted"))  # type: ignore[arg-type]


@pytest.mark.asyncio
async def test_answers_given_as_one_answer_say_to_write_a_list() -> None:
    async with make(ScriptedProvider()) as rt:
        with pytest.raises(TypeError, match=r"answers is a list: write \[Answer.approve\(..\)\]"):
            await rt.answer("t-1", Answer.approve("q"), by="user:1")  # type: ignore[arg-type]


# ---- twins of the facade's tests added in its second pass ----


@pytest.mark.asyncio
async def test_two_providers_with_one_name_are_invalid_argument() -> None:
    rt = Runtime(store=MemoryStore(), model_providers=[ScriptedProvider(), ScriptedProvider()], agents=[Agent("a", model="scripted")])
    with pytest.raises(InvalidArgumentError, match="scripted"):
        await rt.start()


@pytest.mark.asyncio
async def test_cancel_thread_of_an_unknown_thread_is_ok() -> None:
    async with make(ScriptedProvider()) as rt:
        await rt.cancel_thread("never-used")


@pytest.mark.asyncio
async def test_a_second_shutdown_waits_for_the_first() -> None:
    rt = make(ScriptedProvider())
    await rt.start()
    await asyncio.wait_for(asyncio.gather(rt.shutdown(), rt.shutdown()), 5)
    with pytest.raises(ShutDownError):
        await rt.run("t-1", "assistant")


@pytest.mark.asyncio
async def test_an_empty_watch_stays_open_until_shutdown() -> None:
    rt = make(ScriptedProvider())
    await rt.start()
    seen: list[ThreadUpdated] = []

    async def follow() -> None:
        async for update in agui.watch(rt, []):
            seen.append(update)

    follower = asyncio.create_task(follow())
    await asyncio.sleep(0.05)
    assert not follower.done()
    await rt.shutdown()
    with pytest.raises(ShutDownError):
        await asyncio.wait_for(follower, 5)
    assert seen == []


@pytest.mark.asyncio
async def test_a_grant_for_an_unknown_thread_is_thread_not_found_and_for_a_deleted_one_thread_deleted() -> None:
    async with make(ScriptedProvider()) as rt:
        async def grant(thread: str) -> Any:
            return await rt.grant("assistant", "k", requested_by="user:1", thread=thread, granted_by="user:1")

        with pytest.raises(ThreadNotFoundError):
            await grant("unknown")
        await rt.append("archived", [Message.user("가", author="user:1")])
        await rt.archive_thread("archived")
        await grant("archived")
        await rt.append("deleted", [Message.user("나", author="user:1")])
        await rt.delete_thread("deleted")
        with pytest.raises(ThreadDeletedError):
            await grant("deleted")


@pytest.mark.asyncio
async def test_after_shutdown_each_call_that_needs_the_engine_is_shut_down() -> None:
    rt = make(ScriptedProvider())
    await rt.start()
    await rt.append("t-1", [Message.user("안녕", author="user:1")])
    await rt.shutdown()
    with pytest.raises(ShutDownError) as caught:
        await rt.run("t-1", "assistant", messages=[Message.user("또", author="user:1")])
    assert caught.value.code == "SHUT_DOWN"
    with pytest.raises(ShutDownError):
        await rt.cancel_thread("t-1")
    # Reads still answer.
    assert len((await agui.snapshot(rt, "t-1"))["messages"]) == 1
    assert len(await rt.stored_messages("t-1")) == 1


@pytest.mark.asyncio
async def test_a_wait_in_flight_returns_shut_down() -> None:
    hold = Hold()  # never released

    @tool
    async def held() -> str:
        """붙잡힌다."""
        await hold.wait()
        return "never"

    model = ScriptedProvider([Call("held", {})])
    rt = make(model, Agent("assistant", model="scripted", tools=[held]), worker=WorkerSettings(flush_interval=0.001, shutdown_timeout=0.05))
    await rt.start()
    run = await rt.run("t-1", "assistant", messages=[Message.user("안녕", author="user:1")])
    await hold.entered()
    waiting = asyncio.create_task(run.wait())
    await rt.shutdown()
    with pytest.raises(ShutDownError):
        await asyncio.wait_for(waiting, 5)
    assert model.remaining == 0


@pytest.mark.asyncio
async def test_current_status_reads_the_store() -> None:
    hold = Hold()

    @tool
    async def held() -> str:
        """붙잡힌다."""
        await hold.wait()
        return "풀렸다"

    model = ScriptedProvider()
    model.script("first", [Call("held", {}), Text("첫째")]).script("other", [Text("둘째")])
    agents = [Agent("assistant", model="scripted:first", tools=[held]), Agent("other", model="scripted:other")]
    async with make(model, *agents) as rt:
        running = await rt.run("t-1", "assistant", messages=[Message.user("하나", author="user:1")])
        await hold.entered()
        queued = await rt.run("t-1", "other", messages=[Message.user("둘", author="user:1")])
        assert queued.status == "queued"
        assert await running.current_status() == "running"
        assert await queued.current_status() == "queued"
        hold.release()
        await queued.wait()
        assert queued.status == "queued"  # the field does not move
        assert await queued.current_status() == "succeeded"
        assert await running.current_status() == "succeeded"
    model.assert_done()


def client_tool(name: str) -> dict[str, Any]:
    return {"name": name, "description": "Picks a date.", "parameters": {"type": "object"}}


async def client_call_open(rt: Runtime) -> tuple[str, int]:
    """A run that waits for its client tool `pick_date`; returns the call's id and the number of
    stored messages."""
    result = await (
        await rt.run("t-1", "assistant", messages=[Message.user("날짜 골라 줘", author="user:1")], client_tools=[client_tool("pick_date")])
    ).wait()
    return result.client_tool_calls[0].id, len(await rt.stored_messages("t-1"))


@pytest.mark.asyncio
async def test_receive_refuses_a_client_tool_result_the_app_does_not_allow() -> None:
    model = ScriptedProvider([Call("pick_date", {})])
    async with make(model, may_answer=lambda question, answer, by: by == "user:1") as rt:
        call, before = await client_call_open(rt)
        body = {
            "threadId": "t-1", "runId": "client-run", "state": {}, "context": [], "forwardedProps": {}, "tools": [],
            "messages": [{"id": "res-1", "role": "tool", "toolCallId": call, "content": "화요일"}],
        }
        with pytest.raises(AnswerNotAllowedError):
            await agui.receive(rt, "t-1", body, by="user:2")
        assert len(await rt.stored_messages("t-1")) == before
    model.assert_done()


@pytest.mark.asyncio
async def test_submit_tool_results_is_not_checked_by_may_answer() -> None:
    model = ScriptedProvider([Call("pick_date", {}), Text("화요일로 했습니다")])
    async with make(model, may_answer=lambda question, answer, by: False) as rt:
        call, _ = await client_call_open(rt)
        handles = await rt.submit_tool_results("t-1", [ClientToolResult(call, "화요일")])
        assert len(handles) == 1
        assert (await handles[0].wait()).text == "화요일로 했습니다"
    model.assert_done()


# ---- Python only: the tool context in a run, and the stream arguments ----


@pytest.mark.asyncio
async def test_after_and_beginning_together_are_a_type_error() -> None:
    async with make(ScriptedProvider()) as rt:
        with pytest.raises(TypeError, match="after= or beginning=True, not both"):
            agui.subscribe(rt, "t-1", after=3, beginning=True)
        with pytest.raises(InvalidIdError):
            agui.subscribe(rt, "has space")  # the id is checked at the call


@pytest.mark.asyncio
async def test_a_tool_emits_progress_the_subscribers_see() -> None:
    @tool
    def progress(ctx: ToolContext) -> str:
        """진행을 알린다."""
        ctx.emit(ToolEvent.state({"step": 1}))  # a def tool may emit from its worker thread
        ctx.emit(ToolEvent.custom("deploy.progress", {"done": 50}))
        return "ok"

    model = ScriptedProvider([Call("progress", {}), Text("끝")])
    async with make(model, Agent("assistant", model="scripted", tools=[progress])) as rt:
        frames = agui.subscribe(rt, "t-1", beginning=True, until_idle=True)
        await (await rt.run("t-1", "assistant", messages=[Message.user("해 줘", author="user:1")])).wait()
        events = [f.event async for f in frames]
    assert {"type": "STATE_SNAPSHOT", "snapshot": {"step": 1}}.items() <= next(e for e in events if e["type"] == "STATE_SNAPSHOT").items()
    custom = next(e for e in events if e["type"] == "CUSTOM")
    assert (custom["name"], custom["value"]) == ("deploy.progress", {"done": 50})
    model.assert_done()


@pytest.mark.asyncio
async def test_a_gate_input_is_read_by_the_tool_as_ctx_input() -> None:
    def ask_env(args: dict[str, Any], ctx: ToolContext) -> PermissionDecision:
        return PermissionDecision.input("어디에 배포할까요?", {"type": "object", "properties": {"env": {"type": "string"}}})

    seen: list[Any] = []

    @tool(gate=ask_env)
    async def deploy(ctx: ToolContext) -> str:
        """배포한다."""
        seen.append(ctx.input)
        return f"{ctx.input['env']}에 배포했다"

    model = ScriptedProvider([Call("deploy", {}), Text("배포했습니다")])
    async with make(model, Agent("assistant", model="scripted", tools=[deploy])) as rt:
        asked = await (await rt.run("t-1", "assistant", messages=[Message.user("배포해 줘", author="user:1")])).wait()
        question = asked.interrupts[0]
        assert (question.kind, question.message) == ("input", "어디에 배포할까요?")
        assert question.response_schema == {"type": "object", "properties": {"env": {"type": "string"}}}
        result = await (await rt.answer("t-1", [Answer.reply(question.id, {"env": "staging"})], by="user:1")).wait()
    assert result.text == "배포했습니다"
    assert seen == [{"env": "staging"}]
    model.assert_done()


@pytest.mark.asyncio
async def test_after_shutdown_the_store_reads_still_work() -> None:
    model = ScriptedProvider([Text("끝")])
    rt = make(model)
    await rt.start()
    await (await rt.run("t-1", "assistant", messages=[Message.user("안녕", author="user:1")])).wait()
    await rt.shutdown()
    assert len((await agui.snapshot(rt, "t-1"))["messages"]) == 2
    assert len(await rt.stored_messages("t-1")) == 2
    assert await rt.last_event_seq("t-1") > 0
    assert len(await rt.run_summaries(threads=["t-1"])) == 1
    assert await rt.grants() == []
    model.assert_done()


@pytest.mark.asyncio
async def test_a_wait_after_shutdown_gives_a_finished_runs_result() -> None:
    hold = Hold()  # never released

    @tool
    async def held() -> str:
        """붙잡힌다."""
        await hold.wait()
        return "never"

    model = ScriptedProvider()
    model.script("done", [Text("끝났다")]).script("held", [Call("held", {})])
    agents = [Agent("done", model="scripted:done"), Agent("held", model="scripted:held", tools=[held])]
    rt = make(model, *agents, worker=WorkerSettings(flush_interval=0.001, shutdown_timeout=0.05))
    await rt.start()
    finished = await rt.run("t-1", "done", messages=[Message.user("하나", author="user:1")])
    await finished.wait()
    unfinished = await rt.run("t-2", "held", messages=[Message.user("둘", author="user:1")])
    await hold.entered()
    await rt.shutdown()
    assert (await finished.wait()).text == "끝났다"
    with pytest.raises(ShutDownError):
        await asyncio.wait_for(unfinished.wait(), 5)
    model.assert_done()


@pytest.mark.asyncio
async def test_current_status_works_after_shutdown() -> None:
    model = ScriptedProvider([Text("끝")])
    rt = make(model)
    await rt.start()
    run = await rt.run("t-1", "assistant", messages=[Message.user("안녕", author="user:1")])
    await run.wait()
    await rt.shutdown()
    assert await run.current_status() == "succeeded"
    model.assert_done()


@pytest.mark.asyncio
async def test_a_drop_after_shutdown_logs_nothing(caplog: pytest.LogCaptureFixture) -> None:
    import gc
    import logging

    model = ScriptedProvider([Text("끝")])
    rt = make(model)
    await rt.start()
    await (await rt.run("t-1", "assistant", messages=[Message.user("안녕", author="user:1")])).wait()
    await rt.shutdown()
    caplog.set_level(logging.DEBUG)
    del rt
    gc.collect()
    assert [r.getMessage() for r in caplog.records if r.levelno >= logging.WARNING] == []
    model.assert_done()


# ---- run_handle, scopes and client tools (the facade's later tests) ----


@pytest.mark.asyncio
async def test_run_handle_of_an_unknown_run_is_run_not_found() -> None:
    model = ScriptedProvider([Text("끝")])
    async with make(model) as rt:
        missing = rt.run_handle(RunRef("never-used", "r-1"))
        assert missing.status is None
        with pytest.raises(RunNotFoundError):
            await missing.current_status()
        with pytest.raises(RunNotFoundError):
            await missing.progress(by="user:1")
        with pytest.raises(RunNotFoundError):
            await missing.cancel()
        with pytest.raises(InvalidIdError):
            await rt.run_handle(RunRef("never-used", "")).progress(by="user:1")
        await (await rt.run("t-1", "assistant", messages=[Message.user("해 줘", author="user:1")])).wait()
        with pytest.raises(RunNotFoundError):
            await rt.run_handle(RunRef("t-1", "r-unknown")).current_status()
    model.assert_done()


def held_tool(hold: Hold) -> Any:
    @tool
    async def held() -> str:
        """붙잡힌다."""
        await hold.wait()
        return "풀렸다"

    return held


@pytest.mark.asyncio
async def test_a_reattached_handle_never_caches_status() -> None:
    hold = Hold()
    model = ScriptedProvider()
    model.script("first", [Call("held", {}), Text("하나")]).script("other", [Text("둘")])
    agents = [Agent("assistant", model="scripted:first", tools=[held_tool(hold)]), Agent("other", model="scripted:other")]
    async with make(model, *agents) as rt:
        first = await rt.run("t-1", "assistant", messages=[Message.user("하나", author="user:1")])
        await hold.entered()
        queued = await rt.run("t-1", "other", messages=[Message.user("둘", author="user:1")])
        read = rt.run_handle(queued.run_ref)
        assert read.status is None
        assert await read.current_status() == "queued"
        hold.release()
        await first.wait()
        await read.wait()
        assert read.status is None  # reads do not turn an address into a snapshot
        assert await read.current_status() == "succeeded"
    model.assert_done()


@pytest.mark.asyncio
async def test_a_handle_made_on_another_runtime_waits_to_the_result() -> None:
    hold = Hold()
    store = MemoryStore()
    model_a, model_b = ScriptedProvider([Call("held", {}), Text("A가 끝냈다")]), ScriptedProvider()
    a = Runtime(store=store, model_providers=[model_a], agents=[Agent("assistant", model="scripted", tools=[held_tool(hold)])], worker=WorkerSettings(flush_interval=0.001))
    b = Runtime(store=store, model_providers=[model_b], agents=[Agent("assistant", model="scripted")], worker=WorkerSettings(flush_interval=0.001))
    async with a:
        run = await a.run("t-1", "assistant", messages=[Message.user("해 줘", author="user:1")])
        await hold.entered()
        # B reads A's running run; only start B once A has claimed it.
        async with b:
            on_b = b.run_handle(run.run_ref)
            assert on_b.status is None and await on_b.current_status() == "running"
            assert on_b.run_ref == run.run_ref
            hold.release()
            assert (await asyncio.wait_for(on_b.wait(), 5)).text == "A가 끝냈다"
    model_a.assert_done()
    model_b.assert_done()


@pytest.mark.asyncio
async def test_run_handle_works_after_shutdown() -> None:
    model = ScriptedProvider([Text("끝")])
    rt = make(model)
    await rt.start()
    run = await rt.run("t-1", "assistant", messages=[Message.user("해 줘", author="user:1")])
    await run.wait()
    await rt.shutdown()
    read = rt.run_handle(run.run_ref)
    assert read.status is None and (await read.wait()).text == "끝"
    model.assert_done()


@pytest.mark.asyncio
async def test_run_summaries_with_an_empty_thread_list_reads_nothing() -> None:
    model = ScriptedProvider([Text("끝")])
    async with make(model) as rt:
        await (await rt.run("t-1", "assistant", messages=[Message.user("해 줘", author="user:1")])).wait()
        assert len(await rt.run_summaries()) == 1  # no list: any thread
        assert await rt.run_summaries(threads=[]) == []  # a scope never widens when it is empty
    model.assert_done()


@pytest.mark.asyncio
async def test_recent_runs_of_no_thread_pass_nothing_on() -> None:
    model = ScriptedProvider()
    model.script("unscoped", [Text("비밀을 들었다"), Text("새 일")]).script("scoped", [Text("비밀을 들었다"), Text("새 일")])
    agents = [
        Agent("unscoped", model="scripted:unscoped", context_sources=[RecentRuns(threads=[])]),
        Agent("scoped", model="scripted:scoped", context_sources=[RecentRuns(threads=["t-a"])]),
    ]
    async with make(model, *agents) as rt:
        for key in ("unscoped", "scoped"):
            await (await rt.run("t-a", key, messages=[Message.user("다른 고객의 주문 번호는 7731이다", author="user:1")])).wait()
        for key in ("unscoped", "scoped"):
            await (await rt.run("t-b", key, messages=[Message.user("새 일을 하자", author="user:1")])).wait()

    def told(agent: str) -> str:
        return "\n".join(m.text for m in model.requests_for(agent)[1].messages)

    assert "7731" not in told("unscoped")  # the empty list passed nothing on
    assert "7731" in told("scoped")
    model.assert_done()


async def asked_with_a_client_tool(rt: Runtime) -> Any:
    """A run offered the client tool `pick_date` that stops on the approval of `deploy`."""
    pick_date = {"name": "pick_date", "description": "Picks a date.", "parameters": {"type": "object"}}
    asked = await (
        await rt.run("t-1", "assistant", messages=[Message.user("배포해 줘", author="user:1")], client_tools=[pick_date])
    ).wait()
    assert asked.outcome == "interrupted"
    return asked.interrupts[0]


def deploying() -> tuple[ScriptedProvider, Agent]:
    @tool(approval=True)
    async def deploy() -> str:
        """배포한다."""
        return "배포했다"

    return ScriptedProvider([Call("deploy", {}), Text("배포했다")]), Agent("assistant", model="scripted", tools=[deploy])


@pytest.mark.parametrize("given", ["left out", "an empty list"])
@pytest.mark.asyncio
async def test_a_run_given_no_client_tools_inherits_the_asking_runs(given: str) -> None:
    # Also the facade's an_empty_client_tool_list_offers_none, as the second case.
    model, agent = deploying()
    async with make(model, agent) as rt:
        question = await asked_with_a_client_tool(rt)
        settings: dict[str, Any] = {} if given == "left out" else {"client_tools": []}
        carrier = await rt.run("t-1", "assistant", messages=[Message.user("이어서", author="user:1")], **settings)
        assert carrier.status == "queued"
        await rt.answer("t-1", [Answer.approve(question.id)], by="user:1")
        assert (await asyncio.wait_for(carrier.wait(), 5)).text == "배포했다"
    names = model.requests[1].tool_names
    assert "deploy" in names  # the agent's own tool is still offered
    assert ("pick_date" in names) == (given == "left out")
    model.assert_done()

def test_inventory_keeps_custom_gates_and_undeclared_tools_distinct() -> None:
    from stonetread import Approval
    from stonetread.testing import ScriptedToolset

    @tool
    def unmarked() -> str:
        """Unmarked."""
        return "ok"

    @tool(open=True)
    def view() -> str:
        """View."""
        return "ok"

    @tool(approval=Approval(remember="write:{team}", upto="always"))
    def save(team: str) -> str:
        """Save."""
        return team

    def gate(_: Any, ctx: ToolContext) -> PermissionDecision:
        raise AssertionError("listing must not execute this gate")

    @tool(gate=gate)
    def custom() -> str:
        """Custom."""
        return "ok"

    docs = ScriptedToolset("docs", tools={"remove":"Remove"}, policy={
        "default": "ask", "open": ["read"], "deny": [{"tools": ["remove"], "reason": "no"}]
    })
    agent = Agent("a", model="scripted", tools=[unmarked, view, save, custom], toolsets=[docs])
    items = {item.name: item for item in agent.permissions()}
    assert items["unmarked"].mode == "undeclared"
    assert items["view"].mode == "open"
    assert items["custom"].mode == "custom"
    assert items["docs__remove"].mode == "deny"
    assert items["docs__*"].mode == "approval"
    assert items["docs__read"].source_name == "docs"
    assert items["save"].mode == "approval"
    remember = items["save"].remember
    assert remember is not None and remember.upto == "always"
    assert remember.matches_key("write:team-7") and not remember.matches_key("write:other:team")
    assert docs.calls == []


@pytest.mark.asyncio
async def test_strict_permissions_check_static_and_resolved_agents_before_the_model() -> None:
    from stonetread import RunStart

    @tool
    def price() -> str:
        """Get price."""
        return "ok"

    agent = Agent("a", model="scripted", tools=[price])
    model = ScriptedProvider()
    with pytest.raises(InvalidArgumentError, match="price"):
        await make(model, agent, require_declared_permissions=True).start()

    def resolve(_: RunStart) -> Agent:
        return agent

    async with Runtime(store=MemoryStore(), agent_resolver=resolve, model_providers=[model],
                       require_declared_permissions=True) as rt:
        result = await (await rt.run("t", "a")).wait()
        assert result.error is not None and result.error.code == "AGENT_SETUP_FAILED"
    assert model.requests == []
