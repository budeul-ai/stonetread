"""The twins of the facade's `hooks.rs`: the application gate and `may_answer`, a
plain `def` and an `async def` alike."""

from __future__ import annotations

import asyncio
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from typing import Any

import pytest

from stonetread import (
    agui,
    WorkerSettings,
    Agent,
    Answer,
    PermissionDecision,
    MemoryStore,
    Message,
    PendingQuestion,
    Runtime,
    ToolCall,
    ToolContext,
    tool,
)
from stonetread.errors import AnswerNotAllowedError
from stonetread.testing import Call, ScriptedProvider, Text

PERMISSION_NOT_CHECKED = "the permission for this call could not be checked"


def tools(runs: list[str]) -> list[Any]:
    @tool
    async def send() -> str:
        """보낸다."""
        runs.append("send")
        return "sent"

    @tool(approval=True)
    async def careful() -> str:
        """묻고 보낸다."""
        return "sent"

    return [send, careful]


@asynccontextmanager
async def runtime(*script: Text | Call, **settings: Any) -> AsyncIterator[tuple[Runtime, ScriptedProvider, list[str]]]:
    model = ScriptedProvider(script)
    runs: list[str] = []
    agent = Agent("assistant", model="scripted", tools=tools(runs))
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=[agent], worker=WorkerSettings(flush_interval=0.001), **settings) as rt:
        yield rt, model, runs
    assert model.remaining == 0
    assert model.overdrawn == 0


async def ask(rt: Runtime) -> Any:
    return await (await rt.run("t-1", "assistant", messages=[Message.user("보내 줘", author="user:1")])).wait()


def told(model: ScriptedProvider) -> str:
    return "\n".join(m.text for m in model.requests[1].messages if m.role == "tool")


def refuse_sync(call: ToolCall, ctx: ToolContext) -> PermissionDecision:
    return PermissionDecision.deny(f"{call.name}: {ctx.requested_by}는 보낼 수 없다")


async def refuse_async(call: ToolCall, ctx: ToolContext) -> PermissionDecision:
    return PermissionDecision.deny(f"{call.name}: {ctx.requested_by}는 보낼 수 없다")


@pytest.mark.parametrize("gate", [refuse_sync, refuse_async], ids=["def", "async def"])
@pytest.mark.asyncio
async def test_a_gate_returning_a_plain_gate_is_taken(gate: Any) -> None:
    async with runtime(Call("send", {}), Text("못 보냈습니다"), gate=gate) as (rt, model, runs):
        await ask(rt)
        assert "send: user:1는 보낼 수 없다" in told(model)
        assert runs == []


@pytest.mark.asyncio
async def test_a_gate_that_fails_refuses_the_call_and_the_run_goes_on() -> None:
    async def broken(call: ToolCall, ctx: ToolContext) -> PermissionDecision:
        raise ConnectionError("the members table is down")

    async with runtime(Call("send", {}), Text("못 보냈습니다"), gate=broken) as (rt, model, runs):
        result = await ask(rt)
        assert result.outcome == "succeeded"
        assert PERMISSION_NOT_CHECKED in told(model)
        assert runs == []


@pytest.mark.asyncio
async def test_a_gate_returning_something_else_refuses_the_call() -> None:
    def forgot_to_return(call: ToolCall, ctx: ToolContext) -> PermissionDecision:
        return None  # type: ignore[return-value]

    async with runtime(Call("send", {}), Text("못 보냈습니다"), gate=forgot_to_return) as (rt, model, runs):
        await ask(rt)
        assert PERMISSION_NOT_CHECKED in told(model)
        assert runs == []


def only_user_2(question: PendingQuestion, answer: Answer, by: str) -> bool:
    return by == "user:2"


async def only_user_2_async(question: PendingQuestion, answer: Answer, by: str) -> bool:
    return by == "user:2"


@pytest.mark.parametrize("may_answer", [only_user_2, only_user_2_async], ids=["def", "async def"])
@pytest.mark.asyncio
async def test_may_answer_returning_a_bool_is_taken(may_answer: Any) -> None:
    async with runtime(Call("careful", {}), Text("보냈습니다"), may_answer=may_answer) as (rt, _, _runs):
        ask_ = (await ask(rt)).interrupts[0]
        with pytest.raises(AnswerNotAllowedError):
            await rt.answer("t-1", [Answer.approve(ask_.id)], by="user:1")
        await (await rt.answer("t-1", [Answer.approve(ask_.id)], by="user:2")).wait()


@pytest.mark.parametrize("result", ["raises", "returns None", "returns 1"])
@pytest.mark.asyncio
async def test_may_answer_that_fails_is_a_refusal(result: str) -> None:
    def may_answer(question: PendingQuestion, answer: Answer, by: str) -> Any:
        if result == "raises":
            raise ConnectionError("the members table is down")
        return None if result == "returns None" else 1  # not exactly True or False

    async with runtime(Call("careful", {}), may_answer=may_answer) as (rt, _, _runs):
        ask_ = (await ask(rt)).interrupts[0]
        with pytest.raises(AnswerNotAllowedError):
            await rt.answer("t-1", [Answer.approve(ask_.id)], by="user:1")
        assert len((await agui.snapshot(rt, "t-1"))["pendingQuestions"]) == 1


@pytest.mark.asyncio
async def test_a_gate_that_never_returns_does_not_hold_a_stop() -> None:
    entered = asyncio.Event()

    async def stuck(call: ToolCall, ctx: ToolContext) -> PermissionDecision:
        entered.set()
        await asyncio.Event().wait()  # never
        return PermissionDecision.open()

    model = ScriptedProvider()
    model.script("a", [Call("send", {})]).script("next", [Text("다음 에이전트")])
    runs: list[str] = []
    agents = [Agent("assistant", model="scripted:a", tools=tools(runs)), Agent("next", model="scripted:next")]
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=agents, gate=stuck, worker=WorkerSettings(flush_interval=0.001)) as rt:
        run = await rt.run("t-1", "assistant", messages=[Message.user("보내 줘", author="user:1")])
        await asyncio.wait_for(entered.wait(), 5)
        await rt.cancel_thread("t-1")
        assert (await asyncio.wait_for(run.wait(), 5)).outcome == "cancelled"
        following = await rt.run("t-1", "next", messages=[Message.user("이어서", author="user:1")])
        assert (await asyncio.wait_for(following.wait(), 5)).text == "다음 에이전트"
    assert runs == []
    model.assert_done()
