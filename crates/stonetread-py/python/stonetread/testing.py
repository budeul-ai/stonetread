"""What an application's tests use: a scripted model, a scripted toolset, a `RunStart` for a
resolver, a `ToolContext` for calling a tool directly, and a wait for the observers.

Every test that uses `ScriptedProvider` can end with `assert model.remaining == 0` and
`assert model.overdrawn == 0`: the script was used up, and no request found it empty.
"""

from __future__ import annotations

from collections.abc import Mapping
from typing import TYPE_CHECKING, Any

from . import _native
from ._native import Pause, ScriptedProvider, ScriptedToolset, ToolContext
from ._records import (
    Call,
    CallOrigin,
    ChatMessage,
    Reply,
    RunStart,
    ScriptedRequest,
    Text,
    ToolCallRequest,
    ToolsetCall,
)

if TYPE_CHECKING:
    from ._runtime import Runtime

__all__ = [
    "Call",
    "ChatMessage",
    "Pause",
    "Reply",
    "ScriptedProvider",
    "ScriptedRequest",
    "ScriptedToolset",
    "Text",
    "ToolCallRequest",
    "ToolsetCall",
    "observers_delivered",
    "run_start",
    "tool_context",
]


async def observers_delivered(runtime: Runtime) -> None:
    """Waits until every observer has been called for every finished run (`run.wait()` waits for
    the run only)."""
    await _native.observers_delivered(runtime._rt())


def run_start(agent: str, thread: str) -> RunStart:
    """A `RunStart` for testing a resolver: a new run id, attempt 1, nobody who asked."""
    return _native.run_start(agent, thread)


def tool_context(
    agent: str,
    *,
    thread: str | None = None,
    run: str | None = None,
    tool_call: str | None = None,
    requested_by: str | None = None,
    approved_by: str | None = None,
    input: Any = None,
    data: Mapping[str, Any] | None = None,
    origin: CallOrigin | None = None,
) -> ToolContext:
    """A `ToolContext` for calling a tool directly (`await tool.call(ctx, {..})`, or
    `await my_tool.fn(ctx, ..)`): new ids unless given, not cancelled; `post_question` raises
    `ToolError`, since nothing hosts the call."""
    from types import MappingProxyType

    proxy = MappingProxyType(dict(data)) if data is not None else None
    return _native.tool_context(
        agent,
        thread=thread,
        run=run,
        tool_call=tool_call,
        requested_by=requested_by,
        approved_by=approved_by,
        input=input,
        data=proxy,
        origin=origin,
    )
