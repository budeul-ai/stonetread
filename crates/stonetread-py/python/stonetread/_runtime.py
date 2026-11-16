"""`Runtime`: the one object an application holds (phase 9 brief 2.10, 2.11, 3.3).

Every method that does work is a coroutine, so `asyncio.create_task(runtime.run(..))` works.
`subscribe`, `sse` and `watch` are plain methods that return async iterators.
"""

from __future__ import annotations

import atexit
import contextvars
import logging
import signal
import threading
import types
import warnings
import weakref
from collections.abc import AsyncIterator, Callable, Iterable, Mapping, Sequence
from datetime import timedelta
from types import FrameType, MappingProxyType
from typing import TYPE_CHECKING, Any

from . import _native
from ._native import Answer, NativeRuntime, OutputSpeed, RunHandle

if TYPE_CHECKING:
    from ._native import Agent, ContextPolicy, MemoryStore, MysqlStore, ToolContext
    from ._records import (
        ClientToolResult,
        Frame,
        Grant,
        Message,
        PendingQuestion,
        Received,
        RunRef,
        RunSummary,
        StoredMessage,
        ThreadUpdated,
        ToolCall,
    )
    from ._native import Gate, OpenAiCompatible, ScriptedProvider

__all__ = ["SSE_HEADERS", "Runtime"]

log = logging.getLogger("stonetread")

SSE_HEADERS: Mapping[str, str] = MappingProxyType(
    {"cache-control": "no-cache, no-store, no-transform", "x-accel-buffering": "no"}
)
"""The headers the Rust SSE response sends besides the media type, for
`StreamingResponse(runtime.sse(..), media_type="text/event-stream", headers=SSE_HEADERS)`: they keep
proxies from buffering the stream."""

Seconds = int | float | timedelta
Author = str

_SIGNALS = (signal.SIGTERM, signal.SIGINT)


class _Signals:
    """One SIGTERM/SIGINT handler per process, for every live Runtime that handles signals: it
    begins each one's shutdown, then calls the handler that was there before (brief 2.10). The
    first Runtime installs it; the last one's `shutdown()` puts back what was there."""

    def __init__(self) -> None:
        self.runtimes: weakref.WeakSet[Runtime] = weakref.WeakSet()
        self.previous: dict[int, Any] = {}
        self.installed = False
        self.handler = self._handler()

    def _handler(self) -> Callable[[int, FrameType | None], None]:
        def handler(signum: int, frame: FrameType | None) -> None:
            for runtime in list(self.runtimes):
                if runtime._native is not None:
                    runtime._native._begin_shutdown()
            previous = self.previous.get(signum, signal.SIG_DFL)
            if callable(previous):
                previous(signum, frame)
            elif previous == signal.SIG_IGN:
                return
            elif signum == signal.SIGINT:
                signal.default_int_handler(signum, frame)
            else:
                signal.signal(signum, signal.SIG_DFL)
                signal.raise_signal(signum)

        return handler

    def add(self, runtime: Runtime) -> None:
        if not self.installed:
            for sig in _SIGNALS:
                self.previous[sig] = signal.getsignal(sig)
                signal.signal(sig, self.handler)
            self.installed = True
        self.runtimes.add(runtime)

    def remove(self, runtime: Runtime) -> None:
        self.runtimes.discard(runtime)
        if self.runtimes or not self.installed:
            return
        if threading.current_thread() is not threading.main_thread():
            return
        for sig, previous in self.previous.items():
            # Another handler there now (a server's): leave it.
            if signal.getsignal(sig) is self.handler:
                signal.signal(sig, previous if previous is not None else signal.SIG_DFL)
        self.previous.clear()
        self.installed = False

    def replaced(self) -> bool:
        return self.installed and signal.getsignal(signal.SIGTERM) is not self.handler


_HANDLERS = _Signals()

# The Runtimes started and not shut down, for the exit (ruling P2).
_LIVE: weakref.WeakSet[Runtime] = weakref.WeakSet()


def _before_exit() -> None:
    """Runs before the interpreter is torn down (ruling P2): every Runtime still started stops
    its engine at once (the engine logs one warning naming the runs it lets go), then the
    bindings' tokio runtime stops within a short bound, so that none of its threads enters Python
    while the interpreter finalizes."""
    for runtime in list(_LIVE):
        runtime._close()
    _native._finalize()


atexit.register(_before_exit)


def _list(value: object, what: str, item: str) -> None:
    """A single item where a list goes is the commonest slip; say so plainly."""
    if isinstance(value, (str, bytes)) or not isinstance(value, Iterable):
        raise TypeError(f"{what} is a list of {item}, not {type(value).__name__}: write [{item}(..)]")


class Runtime:
    """The store, the model providers, the agents, and the work in the background (writing
    events, renewing leases, taking over abandoned runs).

    Start it with `await runtime.start()` or `async with Runtime(..) as runtime:`; end it with
    `await runtime.shutdown()`. Every setting is keyword-only; one left out takes the framework's
    default. Durations are seconds (`int` or `float`) or a `datetime.timedelta`.

    `observers=`, `gate=`, `may_answer=`, `agent_resolver=`: an `async def` runs on the event loop;
    a plain `def` runs in a worker thread of the loop's default executor (`asyncio.to_thread`),
    which has `min(32, os.cpu_count() + 4)` threads; set your own with
    `loop.set_default_executor(..)` before `start()`. An observer that starts runs
    (`await runtime.run(..)`) must be an `async def`. Every hook runs in a copy of the context
    variables taken at `start()`.

    `handle_signals=True` (the default): on the main thread, `start()` installs handlers for
    SIGTERM and SIGINT that begin the shutdown (open streams end, runs are handed over) and then
    call the handler that was there before. Start the Runtime in the application's lifespan, after
    the server installed its own handlers.
    """

    def __init__(
        self,
        *,
        store: MemoryStore | MysqlStore | None = None,
        model_providers: Sequence[OpenAiCompatible | ScriptedProvider] = (),
        agents: Sequence[Agent] = (),
        agent_resolver: object | None = None,
        observers: Mapping[str, object] | None = None,
        data: Mapping[str, Any] | None = None,
        gate: Callable[[ToolCall, ToolContext], Any] | None = None,
        may_answer: Callable[[PendingQuestion, Answer, Author], Any] | None = None,
        context_policy: ContextPolicy | None = None,
        output_speed: OutputSpeed | None = None,
        lease_duration: Seconds | None = None,
        flush_interval: Seconds | None = None,
        client_tool_timeout: Seconds | None = None,
        question_timeout: Seconds | None = None,
        shutdown_timeout: Seconds | None = None,
        worker_name: str | None = None,
        max_concurrent_runs: int | None = None,
        max_attempts: int | None = None,
        handle_signals: bool = True,
    ) -> None:
        _list(model_providers, "model_providers", "a provider")
        _list(agents, "agents", "Agent")
        if observers is not None and not isinstance(observers, Mapping):
            raise TypeError(
                "observers= is a dict of name to observer: observers={\"feed\": Feed(db)}"
            )
        if data is not None and not isinstance(data, Mapping):
            raise TypeError(f"data= is a dict, not {type(data).__name__}: data={{\"db\": db}}")
        if not isinstance(handle_signals, bool):
            raise TypeError(f"handle_signals is a bool, not {type(handle_signals).__name__}")
        self._config: dict[str, Any] = {
            "store": store,
            "model_providers": list(model_providers),
            "agents": list(agents),
            "agent_resolver": agent_resolver,
            "observers": dict(observers) if observers is not None else None,
            # Tools read `ctx.data[..]`: a read-only view of a shallow copy taken here.
            "data": MappingProxyType(dict(data)) if data is not None else None,
            "gate": gate,
            "may_answer": may_answer,
            "context_policy": context_policy,
            "output_speed": output_speed,
            "lease_duration": lease_duration,
            "flush_interval": flush_interval,
            "client_tool_timeout": client_tool_timeout,
            "question_timeout": question_timeout,
            "shutdown_timeout": shutdown_timeout,
            "worker_name": worker_name,
            "max_concurrent_runs": max_concurrent_runs,
            "max_attempts": max_attempts,
        }
        self._handle_signals = handle_signals
        self._native: NativeRuntime | None = None
        self._state = "new"
        self._claim: int | None = None
        self._signals = False
        self._warned = False
        self._streams_checked = False

    # ---- lifecycle ----

    async def start(self) -> None:
        """Builds the runtime and starts its background work. A setting the framework refuses is
        an `InvalidArgumentError` here; a store is required."""
        if self._state != "new":
            raise RuntimeError(
                "the Runtime was started already" if self._state != "shut down"
                else "a Runtime that was shut down cannot start again: make a new one"
            )
        self._state = "starting"
        context = contextvars.copy_context()
        try:
            claim = _native._claim_home_loop(context)
        except BaseException:
            self._state = "new"
            raise
        try:
            native = await _native.start(self._config, weakref.ref(self))
        except BaseException:
            _native._release_home_loop(claim)
            self._state = "new"
            raise
        self._native = native
        self._claim = claim
        self._state = "started"
        _LIVE.add(self)
        if self._handle_signals:
            self._install_signals()

    async def shutdown(self) -> None:
        """Ends this process's part: first its subscriptions, so open SSE responses end; then the
        runs, which are handed over to another process; then the background work. Python tools
        still run while it waits. Calling it again is fine."""
        native = self._native
        if native is None:
            return
        if self._handle_signals:
            self._warn_if_replaced(stacklevel=3)
        await native.shutdown()
        self._restore_signals()
        if self._claim is not None:
            _native._release_home_loop(self._claim)
            self._claim = None
        self._state = "shut down"
        _LIVE.discard(self)

    def _close(self) -> None:
        """Stops the engine at once, without waiting for its runs (a Runtime collected or left
        started at exit, brief 2.10, ruling P2)."""
        if self._state != "started" or self._native is None:
            return
        self._state = "shut down"
        _LIVE.discard(self)
        self._native._close_now()
        self._restore_signals()
        if self._claim is not None:
            _native._release_home_loop(self._claim)
            self._claim = None

    def __del__(self) -> None:
        # A Runtime collected without shutdown() must not leave its engine running (brief 2.10).
        # A constructor that raised leaves no attributes.
        if getattr(self, "_state", None) != "started" or self._native is None:
            return
        try:
            log.warning(
                "a Runtime was garbage-collected without shutdown(); its engine stops now "
                "without waiting for its runs: call await runtime.shutdown()"
            )
            self._close()
        except Exception:  # noqa: BLE001 - at interpreter exit the modules may be gone
            pass

    async def __aenter__(self) -> Runtime:
        await self.start()
        return self

    async def __aexit__(
        self,
        exc_type: type[BaseException] | None,
        exc: BaseException | None,
        traceback: types.TracebackType | None,
    ) -> None:
        await self.shutdown()

    def _rt(self) -> NativeRuntime:
        native = self._native
        if native is None:
            raise RuntimeError(
                "the Runtime is not started: await runtime.start(), or use "
                "async with Runtime(..) as runtime:"
            )
        # After shutdown the facade answers: reads still work, anything that would start work is
        # `ShutDownError`, as it is for a call that races the shutdown.
        return native

    # ---- signals (brief 2.10) ----

    def _install_signals(self) -> None:
        if threading.current_thread() is not threading.main_thread():
            log.info("signals are handled only on the main thread")
            return
        _HANDLERS.add(self)
        self._signals = True

    def _restore_signals(self) -> None:
        if self._signals:
            self._signals = False
            _HANDLERS.remove(self)

    def _warn_if_replaced(self, stacklevel: int) -> None:
        if self._warned or not self._signals:
            return
        if _HANDLERS.replaced():
            self._warned = True
            warnings.warn(
                RuntimeWarning(
                    "handle_signals=True has no effect: the SIGTERM handler was replaced after "
                    "the Runtime started. Start the Runtime in the application's lifespan."
                ),
                stacklevel=stacklevel,
            )

    def _check_streams(self) -> None:
        if self._handle_signals and not self._streams_checked:
            self._streams_checked = True
            self._warn_if_replaced(stacklevel=4)

    # ---- methods (brief 3.3) ----

    async def receive(self, thread: str, request: Mapping[str, Any] | bytes | str, *, by: Author) -> Received:
        """Takes one AG-UI request whole: the answers of `resume`, client tool results and the
        person's new messages, with `by` as their author, all or nothing; queues the runs the
        answers and results carry on. `request` is the request as a dict, or the body as
        `bytes` or `str` (`await request.body()`, which also reads a body sent without a JSON
        `Content-Type`). Which agent answers the new messages is the application's choice
        (`received.messages`)."""
        result: Received = await self._rt().receive(thread, request, by)
        return result

    async def run(
        self,
        thread: str,
        agent: str,
        *,
        messages: Sequence[Message] = (),
        client_tools: Sequence[Mapping[str, Any]] | None = None,
        requested_by: Author | None = None,
        run_id: str | None = None,
        starts_after: str | None = None,
        skills: Sequence[str] = (),
        output_speed: OutputSpeed | None = None,
    ) -> RunHandle:
        """Starts a run, or queues it behind the thread's running run, or merges it into the same
        person's running run of the same agent. Returns at once; the run goes on whether the
        handle is kept or not. `client_tools` left out: the run takes the client tools of the run
        it continues; a list, an empty one too, is what it offers."""
        if client_tools is not None:
            _list(client_tools, "client_tools", "dict")
        handle: RunHandle = await self._rt().run(
            thread,
            agent,
            messages=messages,
            client_tools=client_tools,
            requested_by=requested_by,
            run_id=run_id,
            starts_after=starts_after,
            skills=skills,
            output_speed=output_speed,
        )
        return handle

    async def append(self, thread: str, messages: Sequence[Message]) -> int:
        """Adds messages without a run. Returns the thread's last message sequence number."""
        seq: int = await self._rt().append(thread, messages)
        return seq

    async def answer(self, thread: str, answers: Sequence[Answer], *, by: Author) -> RunHandle:
        """Answers questions as `by`. Returns the handle of the run that carries the first answer
        on. `QuestionNotPendingError` for a question that is closed or unknown,
        `AnswerNotAllowedError` when `by` may not answer it; then nothing is stored."""
        if isinstance(answers, Answer):
            raise TypeError("answers is a list: write [Answer.approve(..)]")
        _list(answers, "answers", "Answer.approve")
        handle: RunHandle = await self._rt().answer(thread, answers, by)
        return handle

    async def submit_tool_results(self, thread: str, results: Sequence[ClientToolResult]) -> list[RunHandle]:
        """Hands in client tool results. Returns one handle per run that carries on. A second
        result for the same call is ignored."""
        _list(results, "results", "ClientToolResult")
        handles: list[RunHandle] = await self._rt().submit_tool_results(thread, results)
        return handles

    async def cancel(self, run: RunHandle | RunRef) -> None:
        """Stops a run (a `RunHandle`, or a `RunRef(thread_id, run_id)`), closes its open
        questions and its calls that wait."""
        await self._rt().cancel(run)

    async def run_handle(self, thread: str, run_id: str) -> RunHandle:
        """The handle of a run that exists, by its ids, also one another process started or that
        has ended: `wait()` and `current_status()` work on it. `RunNotFoundError` when the thread
        or the run is not there."""
        handle: RunHandle = await self._rt().run_handle(thread, run_id)
        return handle

    async def cancel_thread(self, thread: str) -> None:
        """Stops every running and queued run of the thread."""
        await self._rt().cancel_thread(thread)

    def subscribe(
        self,
        thread: str,
        *,
        after: int | None = None,
        beginning: bool = False,
        until_idle: bool = False,
    ) -> AsyncIterator[Frame]:
        """The thread's events, as `Frame`s, from the current state (the default), from after the
        event `after`, or from the beginning; `until_idle=True` ends it when the thread is idle.
        Not awaited: iterate it with `async for`. Stopping or dropping it ends only this
        subscriber."""
        if after is not None and beginning:
            raise TypeError("subscribe() takes after= or beginning=True, not both")
        native = self._rt()
        self._check_streams()
        return _items(native.subscribe(thread, after, beginning, until_idle))

    def sse(
        self,
        thread: str,
        *,
        after: int | None = None,
        beginning: bool = False,
        until_idle: bool = False,
    ) -> AsyncIterator[bytes]:
        """The same events as SSE text, ready for a streaming response:
        `StreamingResponse(runtime.sse(..), media_type="text/event-stream", headers=SSE_HEADERS)`.
        A keep-alive comment is sent after 15 s of silence."""
        if after is not None and beginning:
            raise TypeError("sse() takes after= or beginning=True, not both")
        native = self._rt()
        self._check_streams()
        return _chunks(native.sse(thread, after, beginning, until_idle))

    def watch(self, threads: Sequence[str]) -> AsyncIterator[ThreadUpdated]:
        """One `ThreadUpdated` each time one of the threads' last event sequence number rises. It
        ends only at `shutdown()` or when dropped."""
        _list(threads, "threads", "str")
        native = self._rt()
        self._check_streams()
        return _items(native.watch(threads))

    async def snapshot(self, thread: str) -> dict[str, Any]:
        """The conversation as people see it, as a dict in the AG-UI shape: `"messages"` (AG-UI
        message dicts), `"pending_questions"` (the questions still open), `"state"`."""
        snapshot: dict[str, Any] = await self._rt().snapshot(thread)
        return snapshot

    async def stored_messages(self, thread: str) -> list[StoredMessage]:
        """Every stored message of the thread, hidden ones too."""
        messages: list[StoredMessage] = await self._rt().stored_messages(thread)
        return messages

    async def last_event_seq(self, thread: str) -> int:
        """The thread's last event sequence number; 0 for a thread that does not exist."""
        seq: int = await self._rt().last_event_seq(thread)
        return seq

    async def run_summaries(
        self, *, agent: str | None = None, threads: Sequence[str] | None = None, limit: int | None = None
    ) -> list[RunSummary]:
        """The run summaries that match. `threads=None` is any thread; a list given is the scope,
        and an empty one matches nothing."""
        if threads is not None:
            _list(threads, "threads", "str")
        summaries: list[RunSummary] = await self._rt().run_summaries(
            agent=agent, threads=threads, limit=limit
        )
        return summaries

    async def grants(
        self,
        *,
        granted_by: Author | None = None,
        agent: str | None = None,
        thread: str | None = None,
        include_revoked: bool = False,
    ) -> list[Grant]:
        """The remembered approvals that match."""
        grants: list[Grant] = await self._rt().grants(
            granted_by=granted_by, agent=agent, thread=thread, include_revoked=include_revoked
        )
        return grants

    async def grant(
        self,
        agent: str,
        key: str,
        *,
        granted_by: Author,
        account: str | None = None,
        requested_by: Author | None = None,
        any_requester: bool = False,
        thread: str | None = None,
        every_thread: bool = False,
        expires_in: Seconds | None = None,
    ) -> Grant:
        """Puts in a remembered approval without a question. `expires_in`: seconds or a
        `timedelta` (`timedelta(days=30)`)."""
        grant: Grant = await self._rt().grant(
            agent,
            key,
            granted_by=granted_by,
            account=account,
            requested_by=requested_by,
            any_requester=any_requester,
            thread=thread,
            every_thread=every_thread,
            expires_in=expires_in,
        )
        return grant

    async def revoke_grant(self, grant_id: int, *, by: Author) -> None:
        """Revokes a remembered approval; one that is revoked or unknown is fine."""
        await self._rt().revoke_grant(grant_id, by)

    async def archive_thread(self, thread: str) -> None:
        """Archives the thread: no run, message or answer is taken any more."""
        await self._rt().archive_thread(thread)

    async def delete_thread(self, thread: str) -> None:
        """Deletes the thread; its id cannot be used again."""
        await self._rt().delete_thread(thread)

    def __repr__(self) -> str:
        return f"<stonetread.Runtime {self._state}>"


async def _items(batches: AsyncIterator[list[Any]]) -> AsyncIterator[Any]:
    """The items of a native iterator's batches, one by one."""
    async for batch in batches:
        for item in batch:
            yield item


async def _chunks(chunks: AsyncIterator[bytes]) -> AsyncIterator[bytes]:
    """The SSE chunks of a native iterator; closing this drops it, and so the subscription."""
    async for chunk in chunks:
        yield chunk
