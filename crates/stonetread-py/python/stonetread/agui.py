"""AG-UI admission, responses and subscriptions on an existing Runtime.

Authenticate the requester and authorize access to the thread before calling.
Filter private events before displaying or forwarding them to another user.
"""

from __future__ import annotations

import asyncio

from collections.abc import Awaitable, Callable, Mapping, Sequence
from types import MappingProxyType
from typing import Any

from . import _native
from ._native import DispatchHandle, last_event_id
from ._native import agui_interrupt as interrupt
from ._records import (
    AguiRunOptions,
    Author,
    DispatchPlan,
    Frame,
    Received,
    RunRef,
    RunSnapshot,
    RunTextCursor,
    RunTextEvent,
    RunToolCall,
    ThreadSnapshot,
    ThreadUpdated,
)
from ._runtime import Runtime, Stream, _list

__all__ = [
    "AguiRunOptions",
    "Frame",
    "Received",
    "ResponseStream",
    "RunSnapshot",
    "RunTextCursor",
    "RunTextEvent",
    "RunToolCall",
    "SSE_HEADERS",
    "ThreadSnapshot",
    "ThreadUpdated",
    "accept",
    "accept_with",
    "dispatch",
    "interrupt",
    "last_event_id",
    "receive",
    "respond",
    "respond_run",
    "respond_thread",
    "respond_with",
    "run_snapshot",
    "snapshot",
    "sse",
    "subscribe",
    "subscribe_run_text",
    "subscribe_task",
    "watch",
]

SSE_HEADERS: Mapping[str, str] = MappingProxyType(
    {"cache-control": "no-cache, no-store, no-transform", "x-accel-buffering": "no"}
)
"""Use with the text/event-stream media type to prevent proxy buffering."""


def _body(request: Mapping[str, Any] | bytes | str) -> dict[str, Any] | bytes | str:
    return dict(request) if isinstance(request, Mapping) else request


class ResponseStream(Stream[Frame]):
    """The open frame subscription returned by agui.respond."""

    def __init__(self, native: _native.ResponseSubscription) -> None:
        super().__init__(native.next_frame, native.close)
        self._sse: Callable[[], Awaitable[bytes]] | None = native.next_sse

    def as_sse(self) -> Stream[bytes]:
        """Transfer this subscription to an SSE reader before the first frame is read."""
        self._check_owner()
        if self._started or self._closed or self._close_native is None or self._sse is None:
            raise RuntimeError("choose SSE before reading or closing the response")
        reader = Stream(self._sse, self._close_native)
        self._read = self._sse = self._close_native = None
        self._closed = True
        return reader

    async def __anext__(self) -> Frame:
        self._check_owner()
        self._sse = None
        return await super().__anext__()

    async def aclose(self) -> None:
        self._check_owner()
        self._sse = None
        await super().aclose()


async def receive(
    runtime: Runtime, thread: str, request: Mapping[str, Any] | bytes | str, *, by: str | Author,
) -> Received:
    """Takes one AG-UI request whole: the answers of `resume`, client tool results and the
    person's new messages, with `by` as their author, all or nothing; queues the runs the
    answers and results carry on. `request` is the request as a dict, or the body as
    `bytes` or `str` (`await request.body()`, which also reads a body sent without a JSON
    `Content-Type`). Which agent answers the new messages is the application's choice
    (`received.messages`)."""
    return await runtime._rt().receive(thread, _body(request), by)


async def accept(
    runtime: Runtime, thread: str, agent: str, request: Mapping[str, Any] | bytes | str, *, by: str | Author,
) -> None:
    """Accept AG-UI input and reserve a single response atomically without opening a stream."""
    await runtime._rt().accept_agui(thread, agent, _body(request), by)


async def accept_with(
    runtime: Runtime, thread: str, agent: str, request: Mapping[str, Any] | bytes | str, *,
    by: str | Author, options: AguiRunOptions = AguiRunOptions(),
) -> list[str]:
    """Commit AG-UI input and return its reserved run IDs without opening a stream.

    The request threadId must match thread. Reuse the same runId, input IDs and
    options on a retry. Options apply to new ordinary messages. An answer alone
    continues the original run with its own settings.
    """
    if not isinstance(options, AguiRunOptions):
        raise TypeError("options must be an AguiRunOptions")
    return await runtime._rt().accept_agui_with(
        thread, agent, _body(request), by, skills=options.skills,
        output_speed=options.output_speed, starts_after=options.starts_after,
    )


async def dispatch(
    runtime: Runtime, thread: str, request: Mapping[str, Any] | bytes | str, *, by: str | Author,
    plans: Mapping[str, DispatchPlan],
) -> list[DispatchHandle]:
    """Reserve one plan per new message ID and continue replies in the same commit."""
    if not all(isinstance(plan, DispatchPlan) for plan in plans.values()):
        raise TypeError("plans must map message IDs to DispatchPlan objects")
    return await runtime._rt().dispatch_agui(thread, _body(request), by, dict(plans))


async def respond(
    runtime: Runtime, thread: str, agent: str, request: Mapping[str, Any] | bytes | str, *,
    by: str | Author, after: int | None = None,
) -> ResponseStream:
    """Use the request stream for AG-UI 1.0 without a cursor and the thread stream otherwise."""
    native = await runtime._rt().respond(thread, agent, _body(request), by, after)
    return ResponseStream(native)


async def respond_with(
    runtime: Runtime, thread: str, agent: str, request: Mapping[str, Any] | bytes | str, *,
    by: str | Author, after: int | None = None, options: AguiRunOptions = AguiRunOptions(),
) -> ResponseStream:
    """Track the submission as in accept_with and open the stream selected by respond.

    Reuse the same threadId, runId, input and options on retry, even when
    resuming the conversation from the last applied event sequence in after.
    """
    if not isinstance(options, AguiRunOptions):
        raise TypeError("options must be an AguiRunOptions")
    native = await runtime._rt().respond_with(
        thread, agent, _body(request), by, after, skills=options.skills,
        output_speed=options.output_speed, starts_after=options.starts_after,
    )
    return ResponseStream(native)


async def respond_run(
    runtime: Runtime, thread: str, agent: str, request: Mapping[str, Any] | bytes | str, *, by: str | Author,
) -> ResponseStream:
    """Stream this request's runId. Reuse the same IDs and body to replay a committed request."""
    native = await runtime._rt().respond(thread, agent, _body(request), by, stream="run")
    return ResponseStream(native)


async def respond_thread(
    runtime: Runtime, thread: str, agent: str, request: Mapping[str, Any] | bytes | str, *,
    by: str | Author, after: int | None = None,
) -> ResponseStream:
    """Accept the request and stream the whole conversation through idle."""
    native = await runtime._rt().respond(thread, agent, _body(request), by, after, stream="thread")
    return ResponseStream(native)


def _thread_subscription(
    runtime: Runtime, thread: str, after: int | None, beginning: bool, until_idle: bool,
) -> tuple[_native.ResponseSubscription, asyncio.Future[None]]:
    if after is not None and beginning:
        raise TypeError("pass after= or beginning=True, not both")
    native = runtime._rt()
    runtime._check_streams()
    return native.subscribe(thread, after, beginning, until_idle)


def subscribe(
    runtime: Runtime,
    thread: str,
    *,
    after: int | None = None,
    beginning: bool = False,
    until_idle: bool = False,
) -> Stream[Frame]:
    """The thread's events, as `Frame`s, from the current state (the default), from after the
    event `after`, or from the beginning. `until_idle=True` ends it when the thread is idle.
    Registration starts at this call. Await `stream.open()` to wait for it, or use `async for`.
    Closing or dropping the stream releases the subscription."""
    source, opening = _thread_subscription(runtime, thread, after, beginning, until_idle)
    return Stream(source.next_frame, source.close, opening)


def sse(
    runtime: Runtime,
    thread: str,
    *,
    after: int | None = None,
    beginning: bool = False,
    until_idle: bool = False,
) -> Stream[bytes]:
    """The same events as SSE bytes, with a keep-alive comment after 15 s of silence.
    Await `agui.sse(runtime, ...).open()` to surface registration errors before sending headers."""
    source, opening = _thread_subscription(runtime, thread, after, beginning, until_idle)
    return Stream(source.next_sse, source.close, opening)


def subscribe_task(
    runtime: Runtime, thread: str, task_id: str, *, by: str | Author, after: int | None = None,
) -> Stream[Frame]:
    """Follow one requester's private task events across turns.

    Authenticate by and authorize the conversation first. Replays retained frames by
    default. Resume with the last applied frame's seq for that task. An expired or
    future cursor raises InvalidArgumentError. Inspect `task.usage(by=...)` for the final status.
    Frames can contain private reasoning and tool payloads. Filter before displaying.
    Closing this stream leaves the task running.
    """
    native = runtime._rt()
    runtime._check_streams()
    source, opening = native.subscribe_task(thread, task_id, by, after)
    return Stream(source.next_frame, source.close, opening)


def subscribe_run_text(
    runtime: Runtime, run: RunRef, *, by: str | Author, after: RunTextCursor | None = None,
) -> Stream[RunTextEvent]:
    """Read text from one existing run, including work in progress.

    Authenticate the requester and check access to the conversation before opening.
    A draft can precede a tool call. Check disclosure before forwarding it.
    Resume with the last applied cursor for this run. An unknown run or an
    expired cursor raises InvalidArgumentError on open. A finished event ends
    the stream, including on interruption or merge. A continuation has its own ID.
    Cancelling a read keeps the next item. Closing the stream leaves the run active.
    """
    native = runtime._rt()
    runtime._check_streams()
    if not isinstance(run, RunRef):
        raise TypeError("subscribe_run_text() requires a RunRef")
    source, opening = native.subscribe_run_text(run, by, after)
    return Stream(source.next_event, source.close, opening)


def watch(runtime: Runtime, threads: Sequence[str]) -> Stream[ThreadUpdated]:
    """Watch each thread from its current head. A deletion is its final update.
    The watch stays open until closed, dropped, or the runtime shuts down."""
    _list(threads, "threads", "str")
    native = runtime._rt()
    runtime._check_streams()
    source, opening = native.watch(threads)
    return Stream(source.next_update, source.close, opening)


async def run_snapshot(runtime: Runtime, thread: str, run_id: str) -> RunSnapshot:
    """Read a conversation run and its pending questions without waiting."""
    return await runtime._rt().run_snapshot(thread, run_id)


async def snapshot(runtime: Runtime, thread: str) -> ThreadSnapshot:
    """The visible conversation with AG-UI keys `threadId`, `messages`, `pendingQuestions`
    and optional `state`."""
    return await runtime._rt().snapshot(thread)
