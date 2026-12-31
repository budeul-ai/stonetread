"""A host declaration is independent of the tool's permission or result."""
from __future__ import annotations

import asyncio
from typing import Any

import pytest

from stonetread import (
    WorkerSettings,
    Agent,
    Answer,
    CallOrigin,
    Collaboration,
    MemoryStore,
    PermissionDecision,
    Runtime,
    Tool,
    ToolEffect,
    tool,
)
from stonetread.errors import InvalidArgumentError
from stonetread.task import TaskToolOutcome
from stonetread.mcp import McpToolset, ToolsetTool
from stonetread.testing import Call, Reply, ScriptedProvider, ScriptedToolset, Text


def test_old_records_and_invalid_effects() -> None:
    old = TaskToolOutcome(CallOrigin(), "run", "call", "lookup", "succeeded")
    assert old.effect == "unknown" and old.toolset is None
    assert ToolsetTool("lookup", "Read", {}).effect == "unknown"
    address = "https://tools.example.invalid/mcp"
    McpToolset("docs", address, effects={"fetch": "read_only"})
    McpToolset.from_config({"name": "docs", "url": address}, effects={"fetch": "read_only"})
    invalid: Any = "invalid"
    with pytest.raises(InvalidArgumentError, match="effect"):
        McpToolset("docs", address, effects={"fetch": invalid})
    with pytest.raises(InvalidArgumentError, match="effect"):
        Tool.function("write", "Write", {"type": "object"}, lambda _cx, _args: "ok", effect=invalid)


@pytest.mark.asyncio
async def test_tool_effects_are_bound_to_the_original_call() -> None:
    invoked: list[str] = []
    seen: list[ToolEffect] = []

    @tool(approval=True, effect="read_only")
    def inspect_item() -> str:
        """Inspect an item."""
        invoked.append("inspect")
        return "inspected"

    def gate(member: ToolsetTool, *_: object) -> PermissionDecision:
        seen.append(member.effect)
        return PermissionDecision.open()

    assert inspect_item.effect == "read_only"
    assert not inspect_item.is_idempotent
    remote = ScriptedToolset(
        "docs", tools={"write": "Publish"}, gate=gate, effects={"write": "external_change"},
    )
    model = ScriptedProvider([
        Reply(Call("inspect_item", {})), Reply(Call("docs__write", {})), Text("Done"),
    ])
    lead = Agent("lead", model="scripted", collaboration=Collaboration(),
                 tools=[inspect_item], toolsets=[remote])
    owner = "user:sam"
    async with asyncio.timeout(30), Runtime(
        store=MemoryStore(), agents=[lead], model_providers=[model],
        delegated_approvals=True, worker=WorkerSettings(flush_interval=0.002),
    ) as rt:
        task = await rt.start_task("room", "lead", "Run", by=owner, request_id="task")
        questions = await task.wait_for_questions(by=owner)
        assert questions and len(questions) == 1
        pending = (await task.tool_outcomes(by=owner))[0]
        assert pending.effect == "read_only" and pending.status == "awaiting_approval"
        await rt.answer("room", [Answer.reject(questions[0].id)], by=owner)
        await task.wait()
        first, second = await task.tool_outcomes(by=owner)
        assert first.effect == "read_only" and first.status == "rejected" and not invoked
        assert first.toolset is None and first.run_id == pending.run_id
        assert second.toolset == "docs" and second.effect == "external_change"
        assert second.status == "succeeded" and seen == ["external_change"]
        assert len(remote.calls) == 1
    model.assert_done()
