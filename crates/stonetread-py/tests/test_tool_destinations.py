"""Connection identity and fixed destination are independent authorization boundaries."""
from __future__ import annotations

import pytest

from stonetread import (
    WorkerSettings,
    Agent,
    Answer,
    MemoryStore,
    Message,
    Runtime,
    ToolConnection,
    ToolContext,
    ToolTarget,
    tool,
)
from stonetread.errors import InvalidArgumentError, RunNotFoundError
from stonetread.mcp import McpToolset
from stonetread.testing import Call, Reply, ScriptedProvider, Text


def test_destination_validation_and_binding() -> None:
    with pytest.raises(InvalidArgumentError):
        ToolTarget("catalogue", "../other")
    with pytest.raises(InvalidArgumentError):
        ToolConnection("local:v1:catalogue:north")
    conn = ToolConnection("pass-1", "user:lee")
    target = ToolTarget("catalogue", "north")
    client = McpToolset(
        "catalogue", "https://catalogue.example/mcp", connection=conn, target=target,
    )
    assert client.connection == conn
    assert client.target == target
    assert client.account == conn.id
    assert client.account_owner == conn.owner
    with pytest.raises(TypeError, match="cannot replace"):
        McpToolset("catalogue", "https://catalogue.example/mcp", account="other", connection=conn)


@pytest.mark.asyncio
async def test_connection_and_destination_survive_approval() -> None:
    owner = "user:lee"
    user = "user:sam"
    card = ToolConnection("pass-1", owner)
    north = ToolTarget("catalogue", "north")
    calls: list[str] = []

    @tool(approval=True)
    def inspect_entry(ctx: ToolContext) -> str:
        """Inspect a single entry."""
        assert ctx.connection == card
        assert ctx.target == north
        assert ctx.approved_by == owner
        assert ctx.requested_by == user
        calls.append("ok")
        return "checked"

    bound = inspect_entry.with_target(north).with_connection(card)
    assert inspect_entry.target is None and inspect_entry.connection is None
    assert bound.connection == card and bound.target == north
    model = ScriptedProvider([Reply(Call("inspect_entry", {})), Text("Done")])
    async with Runtime(
        store=MemoryStore(), agents=[Agent("lead", model="scripted", tools=[bound])],
        model_providers=[model], worker=WorkerSettings(flush_interval=0.002),
    ) as rt:
        result = await rt.run("room", "lead", messages=[Message.user("Check", author=user)], requested_by=user)
        assert not calls
        q = (await result.wait()).interrupts[0]
        assert q.connection == card and q.target == north
        continuation = await rt.answer("room", [Answer.approve(q.id)], by=owner)
        await continuation.wait()
        assert calls == ["ok"]
        [(metadata, proof)] = await result.tool_results(by=user)
        assert proof and proof.call == metadata
        assert proof.requested_by == user and proof.approved_by == owner
        assert proof.connection == card and proof.target == north
        with pytest.raises(RunNotFoundError):
            await result.tool_results(by=owner)
        grant = await rt.grant(
            "lead", "inspect", connection=card, target=north, granted_by=owner,
            requested_by=user, thread="room",
        )
        assert grant.connection == card and grant.target == north
        assert grant.granted_by == owner
    model.assert_done()
