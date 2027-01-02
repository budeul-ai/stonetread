"""Errors both ways."""

from __future__ import annotations

import dataclasses
import logging
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from typing import Any

import pytest

import stonetread
from stonetread import (
    agui,
    WorkerSettings,
    Agent,
    ContextAddition,
    PermissionDecision,
    MemoryStore,
    Message,
    RunStart,
    Runtime,
    StoneTreadError,
    ToolContext,
    ToolError,
    _errors,
    _native,
    tool,
)
from stonetread.errors import AgentNotFoundError, AgentSetupFailedError, InvalidArgumentError
from stonetread.testing import Call, ScriptedProvider, Text


@asynccontextmanager
async def runtime(*script: Text | Call, **settings: Any) -> AsyncIterator[tuple[Runtime, ScriptedProvider]]:
    model = ScriptedProvider(script)
    agent = settings.pop("agent", {})
    agents = [] if "agent_resolver" in settings else [Agent("a", model="scripted", **agent)]
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=agents, worker=WorkerSettings(flush_interval=0.001), **settings) as rt:
        yield rt, model
    assert model.remaining == 0
    assert model.overdrawn == 0


async def ask(rt: Runtime) -> Any:
    return await (await rt.run("t-1", "a", messages=[Message.user("해 줘", author="user:1")])).wait()


def told(model: ScriptedProvider, i: int) -> list[str]:
    return [m.text for m in model.requests[i].messages if m.role == "tool"]


def test_every_error_code_has_its_class() -> None:
    assert [cls.code for cls in _errors.ERROR_CLASSES] == _native.error_codes()
    for cls in _errors.ERROR_CLASSES:
        assert issubclass(cls, StoneTreadError)
        assert cls.__bases__ == (StoneTreadError,)
        assert getattr(stonetread.errors, cls.__name__) is cls
        assert cls.__name__.endswith("Error")
        assert cls.__name__[:-5].upper() == cls.code.replace("_", "")


@pytest.mark.asyncio
async def test_role_binding_rejects_retargeting() -> None:
    async with runtime(Text("ok")) as (rt, model):
        await ask(rt)
        with pytest.raises(InvalidArgumentError) as rejection:
            await rt.run("t-1", "a", agent_instance="east", messages=[Message.user("continue")])
        assert rejection.value.code == "INVALID_ARGUMENT"
        assert rejection.value.is_instance_binding_conflict
        assert not InvalidArgumentError(rejection.value.message).is_instance_binding_conflict
        assert len(model.requests) == 1


@pytest.mark.asyncio
async def test_a_failed_run_carries_an_error_instance() -> None:
    model = ScriptedProvider([])
    async with Runtime(
        store=MemoryStore(), model_providers=[model], agent_resolver=lambda start: "not an agent", worker=WorkerSettings(flush_interval=0.001)  # type: ignore[arg-type,return-value]
    ) as rt:
        result = await (await rt.run("t-1", "x", messages=[Message.user("해 줘", author="user:1")])).wait()
    assert result.outcome == "failed"
    assert isinstance(result.error, AgentSetupFailedError)
    assert result.error.code == "AGENT_SETUP_FAILED"
    assert result.error.message.endswith("the resolver returned str, not an Agent")
    assert model.requests == []


@pytest.mark.asyncio
async def test_agent_not_found_raised_by_a_resolver_is_agent_not_found() -> None:
    async def resolve(start: RunStart) -> Agent:
        raise AgentNotFoundError(start.agent)

    model = ScriptedProvider([])
    async with Runtime(store=MemoryStore(), model_providers=[model], agent_resolver=resolve, worker=WorkerSettings(flush_interval=0.001)) as rt:
        result = await (await rt.run("t-1", "instance:gone", messages=[Message.user("안녕", author="user:1")])).wait()
    assert result.outcome == "failed"
    assert isinstance(result.error, AgentNotFoundError)
    assert model.requests == []


@pytest.mark.asyncio
async def test_another_exception_in_a_resolver_exposes_its_type_and_logs_its_traceback(caplog: pytest.LogCaptureFixture) -> None:
    def resolve(start: RunStart) -> Agent:
        raise KeyError("db")

    model = ScriptedProvider([])
    async with Runtime(store=MemoryStore(), model_providers=[model], agent_resolver=resolve, worker=WorkerSettings(flush_interval=0.001)) as rt:
        result = await (await rt.run("t-1", "a", messages=[Message.user("안녕", author="user:1")])).wait()
    assert isinstance(result.error, AgentSetupFailedError)
    assert "KeyError raised in the hook" in result.error.message
    assert "db" not in result.error.message
    assert "KeyError: 'db'" in caplog.text


@pytest.mark.asyncio
async def test_an_exception_in_a_context_source_is_agent_setup_failed() -> None:
    async def before_run(start: RunStart) -> ContextAddition:
        raise ConnectionError("the notices service is down")

    model = ScriptedProvider([])
    agent = Agent("a", model="scripted", context_sources=[before_run])
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=[agent], worker=WorkerSettings(flush_interval=0.001)) as rt:
        result = await ask(rt)
    assert isinstance(result.error, AgentSetupFailedError)
    assert "ConnectionError raised in the hook" in result.error.message
    assert "the notices service is down" not in result.error.message


@pytest.mark.asyncio
async def test_an_exception_in_a_tool_gate_denies_with_the_permission_sentence() -> None:
    def broken_gate(args: dict[str, Any], ctx: ToolContext) -> PermissionDecision:
        raise RuntimeError("the gate is broken")

    @tool(gate=broken_gate)
    async def guarded() -> str:
        """지킨다."""
        return "ran"

    async with runtime(Call("guarded", {}), Text("끝"), agent={"tools": [guarded]}) as (rt, model):
        await ask(rt)
        text = "\n".join(told(model, 1))
    assert "the permission for this call could not be checked" in text


@pytest.mark.asyncio
async def test_a_tool_exception_reaches_the_model_as_type_and_message() -> None:
    @tool
    async def lookup(path: str) -> str:
        """찾는다."""
        raise LookupError(f"{path}는 없다")

    async with runtime(Call("lookup", {"path": "a.md"}), Text("끝"), agent={"tools": [lookup]}) as (rt, model):
        await ask(rt)
        assert told(model, 1) == ["Error: LookupError: a.md는 없다"]


@pytest.mark.asyncio
async def test_a_tool_error_reaches_the_model_as_its_message() -> None:
    @tool
    async def lookup(path: str) -> str:
        """찾는다."""
        raise ToolError(f"{path}는 없다. 다른 이름으로 찾아 보라")

    async with runtime(Call("lookup", {"path": "a.md"}), Text("끝"), agent={"tools": [lookup]}) as (rt, model):
        await ask(rt)
        assert told(model, 1) == ["Error: a.md는 없다. 다른 이름으로 찾아 보라"]


@pytest.mark.asyncio
async def test_a_hook_exception_is_logged_with_its_traceback(caplog: pytest.LogCaptureFixture) -> None:
    @tool
    async def lookup(path: str) -> str:
        """찾는다."""
        raise LookupError("없다")

    @tool
    async def refuses(path: str) -> str:
        """거절한다."""
        raise ToolError("일부러")

    caplog.set_level(logging.DEBUG, logger="stonetread")
    script = (Call("lookup", {"path": "a"}), Call("refuses", {"path": "b"}), Text("끝"))
    async with runtime(*script, agent={"tools": [lookup, refuses]}) as (rt, _):
        await ask(rt)
    warnings = [r for r in caplog.records if r.levelno == logging.WARNING and "lookup" in r.getMessage()]
    assert len(warnings) == 1
    assert warnings[0].exc_info
    assert warnings[0].exc_info[0] is LookupError
    on_purpose = [r for r in caplog.records if "refuses" in r.getMessage()]
    assert [r.levelno for r in on_purpose] == [logging.DEBUG]


@pytest.mark.asyncio
async def test_an_unreadable_tool_return_preserves_execution_and_reports_its_path() -> None:
    @tool
    async def odd() -> str:
        """이상하다."""
        return {"ids": object()}  # type: ignore[return-value]

    async with runtime(Call("odd", {}), Text("끝"), agent={"tools": [odd]}) as (rt, model):
        await ask(rt)
        assert told(model, 1) == ["The tool completed, but its result could not be read: the result['ids']: object is not JSON"]


def looped() -> list[Any]:
    value: list[Any] = []
    value.append(value)
    return value


def far_too_deep() -> list[Any]:
    deep: list[Any] = []
    end = deep
    for _ in range(200_000):
        end.append([])
        end = end[0]
    return deep


@pytest.mark.asyncio
@pytest.mark.parametrize(
    ("value", "why"),
    [
        (looped, "the result[0]: the value contains itself, so it is not JSON"),
        (far_too_deep, "the result" + "[0]" * 100 + ": the value is nested deeper than 100 lists and dicts, so it is not JSON"),
    ],
    ids=["contains-itself", "200000-deep"],
)
async def test_an_unbounded_tool_result_is_reported_without_repeating_the_call(value: Any, why: str) -> None:
    @tool
    async def report() -> object:
        """보고서를 준다."""
        return value()

    async with runtime(Call("report", {}), Text("끝"), agent={"tools": [report]}) as (rt, model):
        result = await ask(rt)
        assert told(model, 1) == [f"The tool completed, but its result could not be read: {why}"]
    assert (result.outcome, result.text) == ("succeeded", "끝")


@pytest.mark.asyncio
async def test_receive_with_metadata_that_contains_itself_is_a_type_error_and_the_runtime_goes_on() -> None:
    body = {"threadId": "t-1", "runId": "r-1", "messages": [{"id": "m-1", "role": "user", "content": "x", "metadata": looped()}]}
    async with runtime(Text("끝")) as (rt, _):
        with pytest.raises(TypeError) as caught:
            await agui.receive(rt, "t-1", body, by="user:1")
        assert str(caught.value) == "request['messages'][0]['metadata'][0]: the value contains itself, so it is not JSON"
        result = await ask(rt)
    assert result.text == "끝"


@pytest.mark.asyncio
async def test_a_context_source_returning_a_value_that_contains_itself_is_agent_setup_failed() -> None:
    async def before_run(start: RunStart) -> ContextAddition:
        note = Message.user("참고", author="user:1")
        return ContextAddition(messages=[dataclasses.replace(note, metadata={"loop": looped()})])

    model = ScriptedProvider([])
    agent = Agent("a", model="scripted", context_sources=[before_run])
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=[agent], worker=WorkerSettings(flush_interval=0.001)) as rt:
        result = await ask(rt)
    assert isinstance(result.error, AgentSetupFailedError)
    assert "TypeError: Message.metadata['loop'][0]: the value contains itself" in result.error.message


@pytest.mark.asyncio
async def test_a_skill_loader_that_fails_fails_a_run_that_picked_the_skill() -> None:
    def load() -> str:
        raise ConnectionError("the skills table is down")

    skill = stonetread.Skill("notes", "회의록 쓰는 법", load=load)
    model = ScriptedProvider([])
    agent = Agent("a", model="scripted", skills=[skill])
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=[agent], worker=WorkerSettings(flush_interval=0.001)) as rt:
        run = await rt.run("t-1", "a", messages=[Message.user("/notes", author="user:1")], skills=["notes"])
        result = await run.wait()
    assert result.outcome == "failed"
    assert isinstance(result.error, stonetread.errors.SkillNotFoundError)
    assert "ConnectionError raised in the hook" in result.error.message
    assert "the skills table is down" not in result.error.message
    assert model.requests == []


def test_qwen_cloud_without_a_key_is_model_failed(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("QWEN_API_KEY", raising=False)
    with pytest.raises(stonetread.errors.ModelFailedError, match="QWEN_API_KEY"):
        stonetread.qwen_cloud()


def test_openai_without_a_key_is_model_failed(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("OPENAI_API_KEY", raising=False)
    with pytest.raises(stonetread.errors.ModelFailedError, match="OPENAI_API_KEY"):
        stonetread.openai()
