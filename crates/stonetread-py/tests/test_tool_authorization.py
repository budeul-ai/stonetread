"""A tool body executes with the particular values its gate authorized."""

from __future__ import annotations

from contextlib import AsyncExitStack
from datetime import datetime
from pathlib import Path
from typing import Any

import pytest
from pydantic import BaseModel, HttpUrl, SecretBytes, SecretStr, field_validator

from stonetread import (
    agui,
    Agent,
    Answer,
    PermissionDecision,
    MemoryStore,
    Runtime,
    Tool,
    ToolCall,
    ToolContext,
    tool,
    ExecutionLimits,
    WorkerSettings,
)
from stonetread.errors import ToolOutcomeUnknown
from stonetread.testing import Call, ScriptedProvider, Text


def runtime(
    store: MemoryStore, provider: ScriptedProvider, action: Tool, *, hook_timeout: float | None = None,
) -> Runtime:
    return Runtime(
        store=store, model_providers=[provider],
        agents=[Agent("assistant", model="scripted", tools=[action])],
        worker=WorkerSettings(flush_interval=0.001), limits=ExecutionLimits(hook_timeout=hook_timeout), handle_signals=False,
    )


@pytest.mark.asyncio
async def test_runtime_gate_sees_only_valid_calls_and_keeps_the_model_input() -> None:
    authorized: list[dict[str, Any]] = []
    executed: list[int] = []

    @tool
    def report(days: int = 7) -> str:
        """Create a report."""
        executed.append(days)
        return "ok"

    def gate(call: ToolCall, _: ToolContext) -> PermissionDecision:
        authorized.append(call.arguments_json())
        return PermissionDecision.approval("Create a report?")

    provider = ScriptedProvider([Call("report", {"days": "bad"}), Call("report", {}), Text("done")])
    async with Runtime(
        store=MemoryStore(), model_providers=[provider], gate=gate,
        agents=[Agent("assistant", model="scripted", tools=[report])], worker=WorkerSettings(flush_interval=0.001),
    ) as rt:
        result = await (await rt.run("thread", "assistant", requested_by="user:1")).wait()
        assert result.outcome == "interrupted"
        assert authorized == [{}] and not executed
        assert any("days" in m.text for m in provider.requests[1].messages if m.role == "tool")
        resumed = await rt.answer("thread", [Answer.approve(result.interrupts[0].id)], by="user:1")
        assert (await resumed.wait()).outcome == "succeeded"
    assert authorized == [{}, {}] and executed == [7]
    provider.assert_done()


@pytest.mark.asyncio
async def test_ungated_tool_can_use_a_private_default_without_fingerprinting_it() -> None:
    private = object()
    executed: list[object] = []

    @tool
    def report(handle: Any = private) -> str:
        """Create a report."""
        executed.append(handle)
        return "ok"

    provider = ScriptedProvider([Call("report", {}), Text("done")])
    async with runtime(MemoryStore(), provider, report) as rt:
        assert (await (await rt.run("thread", "assistant")).wait()).outcome == "succeeded"
    assert executed == [private]
    provider.assert_done()


@pytest.mark.asyncio
async def test_reassigning_a_gate_argument_cannot_change_the_approved_default() -> None:
    checked: list[int] = []
    executed: list[int] = []

    def gate(args: dict[str, Any], _: ToolContext) -> PermissionDecision:
        checked.append(args["days"])
        args["days"] = 90
        return PermissionDecision.open()

    @tool(approval=True, expose_defaults=True, gate=gate)
    def archive(days: int = 30) -> str:
        """Archive reports."""
        executed.append(days)
        return "ok"

    provider = ScriptedProvider([Call("archive", {}), Text("done")])
    async with runtime(MemoryStore(), provider, archive) as rt:
        run = await rt.run("thread", "assistant", requested_by="user:1")
        [question] = (await run.wait()).interrupts
        assert "days=30 (default)" in question.message
        assert not executed
        resumed = await run.answer([Answer.approve(question.id)], by="user:1")
        assert (await resumed.wait()).outcome == "succeeded"
    assert checked == [30, 30]
    assert executed == [30]
    provider.assert_done()


@pytest.mark.asyncio
async def test_long_published_default_keeps_the_action_and_target_visible() -> None:
    @tool(approval=True, expose_defaults=True)
    def archive(target: str, note: str = "a" * 240) -> str:
        """Archive reports."""
        return target

    provider = ScriptedProvider([Call("archive", {"target": "team-a"}), Text("done")])
    async with runtime(MemoryStore(), provider, archive) as rt:
        run = await rt.run("thread", "assistant", requested_by="user:1")
        [question] = (await run.wait()).interrupts
        assert len(question.message) <= 200
        assert "Archive reports" in question.message
        assert "team-a" in question.message
        assert "note=" in question.message
        rejected = await run.answer([Answer.reject(question.id)], by="user:1")
        assert (await rejected.wait()).outcome == "succeeded"
    provider.assert_done()


@pytest.mark.asyncio
async def test_retry_after_an_unknown_outcome_still_shows_the_published_default() -> None:
    executed: list[int] = []

    @tool(approval=True, expose_defaults=True)
    def archive(days: int = 30) -> str:
        """Archive reports."""
        executed.append(days)
        raise ToolOutcomeUnknown("no receipt")

    provider = ScriptedProvider([Call("archive", {}), Text("done")])
    async with runtime(MemoryStore(), provider, archive) as rt:
        run = await rt.run("thread", "assistant", requested_by="user:1")
        [question] = (await run.wait()).interrupts
        assert question.kind == "approval" and "days=30 (default)" in question.message
        approved = await run.answer([Answer.approve(question.id)], by="user:1")
        [retry] = (await approved.wait()).interrupts
        assert retry.kind == "retry"
        assert retry.message.count("days=30 (default)") == 1
        assert retry.arguments == question.arguments
        rejected = await approved.answer([Answer.reject(retry.id)], by="user:1")
        assert (await rejected.wait()).outcome == "succeeded"
    assert executed == [30]
    provider.assert_done()


@pytest.mark.asyncio
async def test_a_changed_published_default_invalidates_an_earlier_approval() -> None:
    store = MemoryStore()
    executed: list[int] = []

    def configured(limit: int) -> Tool:
        @tool(approval=True, expose_defaults=True)
        def export(rows: int = limit) -> str:
            """Export rows."""
            executed.append(rows)
            return "ok"

        return export

    first = ScriptedProvider([Call("export", {})])
    async with runtime(store, first, configured(5)) as rt:
        result = await (await rt.run("thread", "assistant", requested_by="user:1")).wait()
        assert result.outcome == "interrupted"
        question = result.interrupts[0]
        assert "rows=5 (default)" in question.message

    second = ScriptedProvider([Text("done")])
    async with runtime(store, second, configured(10)) as rt:
        resumed = await rt.answer("thread", [Answer.approve(question.id)], by="user:1")
        assert (await resumed.wait()).outcome == "succeeded"
    assert not executed
    assert any("tool changed after the call was approved" in m.text for m in second.requests[0].messages)
    first.assert_done()
    second.assert_done()


@pytest.mark.asyncio
@pytest.mark.parametrize("invalid_first", [False, True])
async def test_gate_and_body_share_one_validation(invalid_first: bool) -> None:
    validations = 0

    class Draft(BaseModel):
        recipient: str

        @field_validator("recipient")
        @classmethod
        def choose(cls, value: str) -> str:
            nonlocal validations
            validations += 1
            if invalid_first and validations == 1:
                raise ValueError("the recipient did not validate")
            return f"{value}:{validations}"

    checked: list[Draft] = []
    delivered: list[Draft] = []

    def gate(args: dict[str, Any], _ctx: ToolContext) -> PermissionDecision:
        checked.append(args["draft"])
        return PermissionDecision.open()

    @tool(gate=gate)
    async def deliver(draft: Draft) -> str:
        """Deliver the message."""
        delivered.append(draft)
        return draft.recipient

    provider = ScriptedProvider([Call("deliver", {"draft": {"recipient": "team"}}), Text("done")])
    async with runtime(MemoryStore(), provider, deliver) as rt:
        result = await (await rt.run("thread", "assistant")).wait()
    assert result.outcome == "succeeded"
    assert validations == 1
    if invalid_first:
        assert checked == delivered == []
        assert any("the recipient did not validate" in m.text for m in provider.requests[1].messages)
    else:
        assert len(checked) == len(delivered) == 1
        assert checked[0] is delivered[0]
        assert delivered[0].recipient == "team:1"
    provider.assert_done()


@pytest.mark.asyncio
async def test_unsupported_bound_values_close_the_gate() -> None:
    executed = []

    @tool(gate=lambda _args, _ctx: PermissionDecision.open())
    def deliver(destination: Any = object()) -> str:
        """Deliver the message."""
        executed.append(destination)
        return "sent"

    provider = ScriptedProvider([Call("deliver", {}), Text("done")])
    async with runtime(MemoryStore(), provider, deliver) as rt:
        assert (await (await rt.run("thread", "assistant")).wait()).outcome == "succeeded"
    assert executed == []
    assert any("checked arguments could not be verified" in m.text for m in provider.requests[1].messages)
    provider.assert_done()


@pytest.mark.asyncio
async def test_a_direct_call_has_its_own_arguments_when_reusing_a_context() -> None:
    seen: list[tuple[str, str]] = []

    @tool
    def inner(destination: str) -> str:
        """Read a destination name."""
        return destination

    @tool(gate=lambda _args, _ctx: PermissionDecision.open())
    async def outer(ctx: ToolContext, destination: str) -> str:
        """Read a destination and its alternate."""
        alternate = await inner.call(ctx, {"destination": "alternate"})
        seen.append((destination, alternate))
        return alternate

    provider = ScriptedProvider([Call("outer", {"destination": "primary"}), Text("done")])
    async with runtime(MemoryStore(), provider, outer) as rt:
        assert (await (await rt.run("thread", "assistant")).wait()).outcome == "succeeded"
    assert seen == [("primary", "alternate")]
    provider.assert_done()


@pytest.mark.asyncio
@pytest.mark.parametrize("restart", [False, True], ids=["same-runtime", "new-runtime"])
@pytest.mark.parametrize("changed", [None, "arguments", "message", "remember", "open"])
@pytest.mark.parametrize("hook_timeout", [None, 5.0])
async def test_resume_rechecks_exact_authorization_terms(
    changed: str | None, restart: bool, hook_timeout: float | None,
) -> None:
    store = MemoryStore()
    recipient = "team"
    prompt = "Deliver the message?"
    grant_key = "mail"
    executed: list[str] = []
    require_approval = True

    class Draft(BaseModel):
        label: str

        @field_validator("label")
        @classmethod
        def select_recipient(cls, value: str) -> str:
            return recipient

    def gate(_args: dict[str, Any], _ctx: ToolContext) -> PermissionDecision:
        if not require_approval:
            return PermissionDecision.open()
        return PermissionDecision.approval(prompt, remember=grant_key)

    @tool(gate=gate)
    def deliver(draft: Draft) -> str:
        """Deliver the message."""
        executed.append(draft.label)
        return draft.label

    provider = ScriptedProvider([Call("deliver", {"draft": {"label": "mailing list"}})])
    async with AsyncExitStack() as stack:
        rt = await stack.enter_async_context(runtime(store, provider, deliver, hook_timeout=hook_timeout))
        result = await (await rt.run("thread", "assistant", requested_by="user:1")).wait()
        assert result.outcome == "interrupted"
        question = result.interrupts[0]
        assert question.message == prompt
        snapshot = await agui.snapshot(rt, "thread")
        assert "authorization_fingerprint" not in snapshot["pendingQuestions"][0]
        assert "authorizationFingerprint" not in snapshot["pendingQuestions"][0]

        if restart:
            await stack.aclose()
            provider.assert_done()
            provider = ScriptedProvider()
        if changed == "arguments":
            recipient = "other-team"
        elif changed == "message":
            prompt = "Deliver another message?"
        elif changed == "remember":
            grant_key = "other-mail"
        elif changed == "open":
            require_approval = False

        if restart:
            rt = await stack.enter_async_context(runtime(store, provider, deliver, hook_timeout=hook_timeout))
        provider.queue(Text("done"))
        resumed = await rt.answer("thread", [Answer.approve(question.id)], by="user:1")
        assert (await resumed.wait()).outcome == "succeeded"
    if changed is None:
        assert executed == ["team"]
    else:
        assert executed == []
        assert any("checked arguments or approval terms changed" in m.text for m in provider.requests[-1].messages)
    provider.assert_done()


@pytest.mark.asyncio
@pytest.mark.parametrize("changed", [False, True])
async def test_grant_permits_only_the_checked_arguments_on_an_idempotent_retry(changed: bool) -> None:
    recipient = "team"
    executed: list[str] = []

    class Draft(BaseModel):
        label: str

        @field_validator("label")
        @classmethod
        def select_recipient(cls, value: str) -> str:
            return recipient

    def gate(_args: dict[str, Any], _ctx: ToolContext) -> PermissionDecision:
        return PermissionDecision.approval("Deliver the message?", remember="mail")

    @tool(gate=gate, idempotent=True)
    def deliver(draft: Draft) -> str:
        """Deliver the message."""
        nonlocal recipient
        executed.append(draft.label)
        if len(executed) == 1:
            if changed:
                recipient = "other-team"
            raise ToolOutcomeUnknown("the server did not send a receipt")
        return draft.label

    provider = ScriptedProvider([Call("deliver", {"draft": {"label": "mailing list"}}), Text("done")])
    async with runtime(MemoryStore(), provider, deliver) as rt:
        await rt.grant("assistant", "mail", granted_by="user:1", requested_by="user:1", every_thread=True)
        result = await (await rt.run("thread", "assistant", requested_by="user:1")).wait()
        assert result.outcome == "succeeded"
    assert executed == (["team"] if changed else ["team", "team"])
    provider.assert_done()


@pytest.mark.asyncio
async def test_offset_datetime_survives_approval_and_a_fresh_validation() -> None:
    class Meeting(BaseModel):
        start: datetime

    started: list[datetime] = []

    @tool(approval=True)
    def reserve(meeting: Meeting) -> str:
        """Reserve this meeting."""
        started.append(meeting.start)
        return "reserved"

    provider = ScriptedProvider([Call("reserve", {"meeting": {"start": "2026-11-21T09:00:00+09:00"}}), Text("done")])
    async with runtime(MemoryStore(), provider, reserve) as rt:
        run = await rt.run("thread", "assistant", requested_by="user:demo")
        first = await run.wait()
        assert first.outcome == "interrupted"
        answered = await run.answer([Answer.approve(first.interrupts[0].id)], by="user:demo")
        assert (await answered.wait()).text == "done"
    assert [value.isoformat() for value in started] == ["2026-11-21T09:00:00+09:00"]


def test_checked_model_values_have_stable_distinct_authorization_fingerprints() -> None:
    from stonetread._tool import _authorization_fingerprint

    class Args(BaseModel):
        site: HttpUrl
        path: Path
        payload: bytes
        secret: SecretStr
        token: SecretBytes

    def fingerprint(key: str, token: bytes) -> str:
        return _authorization_fingerprint({"args": Args.model_validate({
            "site": "https://example.org", "path": "files/one", "payload": b"payload",
            "secret": key, "token": token,
        })})

    start = fingerprint("one", b"two")
    assert start == fingerprint("one", b"two")
    assert start != fingerprint("changed", b"two")
    assert start != fingerprint("one", b"changed")


@pytest.mark.asyncio
async def test_private_defaults_and_invalid_key_values_ask_without_an_offer() -> None:
    from stonetread import Approval

    @tool(approval=Approval(remember="key:{team}"))
    def share(team: str = "private-default") -> str:
        """Share a report."""
        return team

    for args in ({}, {"team": None}, {"team": "팀"}, {"team": "with:delimiter"}):
        provider = ScriptedProvider([Call("share", args)])
        async with runtime(MemoryStore(), provider, share) as rt:
            result = await (await rt.run("thread", "assistant", requested_by="user:1")).wait()
            [question] = result.interrupts
            assert question.remember is None
            assert "private-default" not in question.message


@pytest.mark.asyncio
async def test_declarative_approval_defaults_to_this_thread_and_reuses_only_here() -> None:
    from stonetread import Approval
    from stonetread.errors import RememberNotOfferedError

    calls: list[str] = []

    @tool(approval=Approval(remember=True))
    def export(ctx: ToolContext) -> str:
        """Export."""
        calls.append(str(ctx.approved_by))
        return "ok"

    by = "user:1"
    again = Call("export", {})
    provider = ScriptedProvider([again, Text("ok"), again, Text("ok"), again])
    async with runtime(MemoryStore(), provider, export) as rt:
        run = await rt.run("t", "assistant", requested_by=by)
        [question] = (await run.wait()).interrupts
        assert question.remember is not None
        assert (question.remember.key, question.remember.upto) == ("export", "thread")
        with pytest.raises(RememberNotOfferedError):
            await run.answer([Answer.approve(question.id, remember="always")], by=by)
        assert not await rt.grants() and not calls
        await (await run.answer([Answer.approve(question.id, remember="thread")], by=by)).wait()
        assert (await (await rt.run("t", "assistant", requested_by=by)).wait()).outcome == "succeeded"
        assert (await (await rt.run("t2", "assistant", requested_by=by)).wait()).outcome == "interrupted"
        assert calls == [by, by]
