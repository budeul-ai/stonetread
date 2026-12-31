"""Python authoring types, converted tool results and explicit outcome semantics."""
import asyncio
import dataclasses
import json
from datetime import date, datetime, timezone
from decimal import Decimal
from enum import Enum
from typing import Annotated, Any
from uuid import UUID

import pytest
from pydantic import BaseModel

from stonetread import (
    Agent,
    Answer,
    Author,
    ContextPolicy,
    PermissionDecision,
    MemoryStore,
    Message,
    Runtime,
    ToolContext,
    tool,
    WorkerSettings,
)
from stonetread.errors import InvalidArgumentError, ToolOutcomeUnknown
from stonetread.store import MysqlStore
from stonetread.testing import Call, Pause, Reply, ScriptedProvider, Text, tool_context


class Seat(BaseModel):
    room: str


@pytest.mark.asyncio
async def test_gate_and_tool_see_the_same_typed_arguments() -> None:
    seen: list[tuple[Seat, int, str | None]] = []

    def check(args: dict[str, Any], ctx: ToolContext) -> PermissionDecision:
        seen.append((args["seat"], args["count"], args["note"]))
        return PermissionDecision.open()

    @tool(gate=check)
    def reserve(seat: Seat, count: Annotated[int, "Number of seats"] = 2, note: str | None = None) -> str:
        """Reserve seats."""
        seen.append((seat, count, note))
        return seat.room

    assert reserve.input_schema["properties"]["count"]["description"] == "Number of seats"
    assert reserve.fn(Seat(room="A")) == "A"
    seen.clear()
    model = ScriptedProvider([Call("reserve", {"seat": {"room": "A"}, "note": None}), Text("done")])
    async with Runtime(store=MemoryStore(), agents=[Agent("a", model="scripted", tools=[reserve])], model_providers=[model]) as rt:
        assert (await (await rt.run("t", "a", messages=[Message.user("reserve")])).wait()).text == "done"
    assert seen == [(Seat(room="A"), 2, None)] * 2


@pytest.mark.asyncio
async def test_completed_returns_support_common_python_values() -> None:
    class State(Enum):
        DONE = "done"

    @dataclasses.dataclass
    class Detail:
        state: State
        cost: Decimal

    @tool
    def report() -> object:
        """Read the booking."""
        return [Detail(State.DONE, Decimal("1.250")), Seat(room="A"), date(2027, 1, 2),
                datetime(2027, 1, 2, tzinfo=timezone.utc), UUID(int=1), {"unique"}, "abc\udfff"]

    assert json.loads(await report.call(tool_context("a"), {})) == [
        {"state": "done", "cost": "1.250"}, {"room": "A"}, "2027-01-02", "2027-01-02T00:00:00+00:00",
        str(UUID(int=1)), ["unique"], "abc\ufffd",
    ]

    @tool
    def lost() -> str:
        """Report a lost confirmation."""
        raise ToolOutcomeUnknown("payment processor disconnected")

    with pytest.raises(ToolOutcomeUnknown, match="payment processor disconnected"):
        await lost.call(tool_context("a"), {})


@pytest.mark.asyncio
async def test_script_pause_and_public_configuration() -> None:
    pause = Pause()
    provider = ScriptedProvider([Reply.text("all done").pause_after(0, pause)])
    assert ContextPolicy(tool_result_limit=4096).tool_result_limit == 4096
    with pytest.raises(InvalidArgumentError):
        ContextPolicy(tool_result_limit=500)
    assert "secret" not in repr(MysqlStore("mysql://user:secret@localhost/db?password=secret"))
    async with Runtime(store=MemoryStore(), agents=[Agent("a", model="scripted")],
                       model_providers=[provider], worker=WorkerSettings(observer_retry_for=60)) as rt:
        run = await rt.run("t", "a", messages=[Message.user("go")])
        await asyncio.wait_for(pause.entered(), 5)
        pause.release()
        assert (await run.wait()).text == "all done"
    provider.assert_done()

def test_authoring_errors_and_surrogates_at_public_boundaries() -> None:
    with pytest.raises(TypeError, match="model"):
        Agent("office")  # type: ignore[call-arg]

    def invalid() -> str:
        """A name a model cannot use."""
        return "ok"

    invalid.__name__ = "invalid.tool"
    with pytest.raises(InvalidArgumentError, match="tool name"):
        tool(invalid)

    bad = "a\ud800b"
    clean = "a\ufffdb"
    author = Message.user(bad, author=Author("member", name=bad)).author
    assert author is not None and author.name == clean
    assert Message.user(bad).content == clean
    assert PermissionDecision.approval(bad).message == clean
    assert Answer.reject("q", reason=bad).reason == clean
    with pytest.raises(TypeError, match="two object keys"):
        Answer.reply("q", {bad: 1, clean: 2})
