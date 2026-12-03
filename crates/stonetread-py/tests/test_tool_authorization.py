"""A tool body executes with the particular values its gate authorized."""

from __future__ import annotations

from datetime import datetime
from pathlib import Path
from typing import Any

import pytest
from pydantic import BaseModel, HttpUrl, SecretBytes, SecretStr, field_validator

from stonetread import Agent, Answer, PermissionDecision, MemoryStore, Runtime, Tool, ToolContext, ToolOutcomeUnknown, tool
from stonetread.testing import Call, ScriptedProvider, Text


def runtime(store: MemoryStore, provider: ScriptedProvider, action: Tool) -> Runtime:
    return Runtime(
        store=store, model_providers=[provider],
        agents=[Agent("assistant", model="scripted", tools=[action])],
        flush_interval=0.001, handle_signals=False,
    )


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
@pytest.mark.parametrize("changed", [None, "arguments", "message", "remember"])
async def test_a_later_runtime_rechecks_exact_authorization_terms(changed: str | None) -> None:
    store = MemoryStore()
    recipient = "team"
    prompt = "Deliver the message?"
    grant_key = "mail"
    executed: list[str] = []

    class Draft(BaseModel):
        label: str

        @field_validator("label")
        @classmethod
        def select_recipient(cls, value: str) -> str:
            return recipient

    def gate(_args: dict[str, Any], _ctx: ToolContext) -> PermissionDecision:
        return PermissionDecision.approval(prompt, remember=grant_key)

    @tool(gate=gate)
    def deliver(draft: Draft) -> str:
        """Deliver the message."""
        executed.append(draft.label)
        return draft.label

    first = ScriptedProvider([Call("deliver", {"draft": {"label": "mailing list"}})])
    async with runtime(store, first, deliver) as rt:
        result = await (await rt.run("thread", "assistant", requested_by="user:1")).wait()
        assert result.outcome == "interrupted"
        question = result.interrupts[0]
        assert question.message == prompt
        snapshot = await rt.snapshot("thread")
        assert "authorization_fingerprint" not in snapshot["pendingQuestions"][0]
        assert "authorizationFingerprint" not in snapshot["pendingQuestions"][0]

    if changed == "arguments":
        recipient = "other-team"
    if changed == "message":
        prompt = "Deliver another message?"
    if changed == "remember":
        grant_key = "other-mail"
    second = ScriptedProvider([Text("done")])
    async with runtime(store, second, deliver) as rt:
        resumed = await rt.answer("thread", [Answer.approve(question.id)], by="user:1")
        assert (await resumed.wait()).outcome == "succeeded"
    if changed is None:
        assert executed == ["team"]
    else:
        assert executed == []
        assert any("checked arguments or approval terms changed" in m.text for m in second.requests[0].messages)
    first.assert_done()
    second.assert_done()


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
        answered = await rt.answer(run, [Answer.approve(first.interrupts[0].id)], by="user:demo")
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
