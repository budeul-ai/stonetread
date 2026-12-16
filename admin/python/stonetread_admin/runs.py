"""Opt-in ASGI conversation routes, independent of administrator privileges."""

import json
from collections.abc import Awaitable, Callable
from dataclasses import dataclass
from typing import Any, Literal
from uuid import uuid7

from starlette.requests import Request
from starlette.responses import Response, JSONResponse
from starlette.routing import Route, Router
from stonetread import AgentSpecError, Answer, ExternalMessage, RunRef, Runtime

from ._http import Endpoint, Rejected, body, forbidden, resolve, valid_id, valid_revision

type Operation = Literal["create", "read_thread", "start", "read_run", "resume"]


@dataclass(frozen=True, slots=True)
class RunAction:
    """Authorize the concrete operation before loading any thread or definition."""

    kind: Operation
    thread_id: str
    agent: str | None = None
    run_id: str | None = None


type Authorize = Callable[[Request, RunAction], str | None | Awaitable[str | None]]


def unique(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise Rejected(400)
    return obj


def invalid_constant(_: str) -> None:
    raise Rejected(400)


async def payload(request: Request, fields: set[str]) -> dict[str, Any]:
    media = request.headers.get("content-type", "").partition(";")[0].strip().lower()
    if media != "application/json":
        raise Rejected(415, "UNSUPPORTED_MEDIA_TYPE")
    try:
        data = json.loads(
            (await body(request)).decode(),
            object_pairs_hook=unique,
            parse_constant=invalid_constant,
        )
        # The decoder accepts lone UTF-16 surrogates and floating-point
        # overflow (1e999). Reject either before crossing the native boundary.
        json.dumps(data, ensure_ascii=False, allow_nan=False).encode()
    except (ValueError, RecursionError) as error:
        raise Rejected(400) from error
    if not isinstance(data, dict) or data.keys() != fields:
        raise Rejected(400)
    return data


def identifier(value: object) -> str:
    if not isinstance(value, str) or not valid_id(value):
        raise Rejected(400, "INVALID_ID")
    return value


def answer(item: object) -> Answer:
    if not isinstance(item, dict):
        raise Rejected(400)
    question = identifier(item.get("questionId"))
    kind = item.get("kind")
    base = {"questionId", "kind"}
    if kind == "approve" and item.keys() == base:
        return Answer.approve(question)
    if (
        kind == "reject"
        and item.keys() <= base | {"reason"}
        and isinstance(item.get("reason", ""), str)
    ):
        return Answer.reject(question, reason=item.get("reason"))
    if kind == "reply" and item.keys() == base | {"value"}:
        return Answer.reply(question, item["value"])
    raise Rejected(400)


class RunApi(Endpoint):
    """Applications authorize each operation and own their thread directory.

    The host returns the authenticated actor ID or None. Access to a conversation
    includes its messages and questions. Admin grants do not apply here.
    """

    def __init__(self, runtime: Runtime, authorize: Authorize):
        if runtime.agent_source is None:
            raise ValueError("RunApi requires an agent_source")
        if not callable(authorize):
            raise TypeError("authorize must check each conversation operation")
        self.runtime = runtime
        self.authorize = authorize
        self.router = Router(
            routes=[
                Route("/threads", self.handle, methods=["POST"], name="create"),
                Route("/threads/{thread}", self.handle, name="read_thread"),
                Route("/threads/{thread}/runs", self.handle, methods=["POST"], name="start"),
                Route("/threads/{thread}/runs/{run}", self.handle, name="read_run"),
                Route(
                    "/threads/{thread}/runs/{run}/resume",
                    self.handle,
                    methods=["POST"],
                    name="resume",
                ),
            ]
        )

    async def actor(self, request: Request, action: RunAction) -> str:
        by = await resolve(self.authorize(request, action))
        if not isinstance(by, str) or not valid_id(by):
            raise forbidden()
        if action.kind != "create" and not await self.runtime.thread_exists(action.thread_id):
            raise Rejected(404, "THREAD_NOT_FOUND")
        return by

    async def published(self, key: str) -> None:
        try:
            row = await self.runtime.lookup_agent(key)
        except AgentSpecError as error:
            raise Rejected(503, "STORE_FAILED") from error
        if row is None:
            raise Rejected(404, "AGENT_NOT_FOUND")
        if not valid_revision(row.revision):
            raise Rejected(503, "STORE_FAILED")
        try:
            await self.runtime.check_agent(row.spec)
        except AgentSpecError as error:
            # The editor can show field diagnostics. Callers only learn the agent is unavailable.
            raise Rejected(422, "AGENT_SETUP_FAILED") from error

    async def dispatch(self, request: Request) -> Response:
        path = request.path_params
        if "thread" not in path:
            draft = await payload(request, {"agent"})
            agent = identifier(draft["agent"])
            thread = str(uuid7())
            await self.actor(request, RunAction("create", thread, agent=agent))
            await self.published(agent)
            await self.runtime.append(thread, [])
            return JSONResponse({"threadId": thread, "agent": agent}, 201)

        thread = identifier(path["thread"])
        if "run" not in path:
            if request.method in ("GET", "HEAD"):
                await self.actor(request, RunAction("read_thread", thread))
                return JSONResponse(await self.runtime.snapshot(thread))
            draft = await payload(request, {"agent", "message", "requestId"})
            agent = identifier(draft["agent"])
            message = draft["message"]
            request_id = identifier(draft["requestId"])
            if not isinstance(message, str) or not message.strip():
                raise Rejected(400)
            by = await self.actor(request, RunAction("start", thread, agent=agent))
            await self.published(agent)
            accepted = await self.runtime.accept_message(
                thread, agent, ExternalMessage("stonetread.run-api", request_id, message), by=by
            )
            return JSONResponse(
                {
                    "threadId": thread,
                    "runId": accepted.run.run_id,
                    "status": accepted.run.status,
                    "replayed": accepted.replayed,
                    "messageSeq": accepted.message_seq,
                },
                202,
            )

        run = identifier(path["run"])
        if request.method in ("GET", "HEAD"):
            await self.actor(request, RunAction("read_run", thread, run_id=run))
            return JSONResponse(await self.runtime.run_snapshot(thread, run))
        data = await payload(request, {"answers"})
        replies = data["answers"]
        if not isinstance(replies, list) or not replies:
            raise Rejected(400)
        by = await self.actor(request, RunAction("resume", thread, run_id=run))
        handle = await self.runtime.answer(
            RunRef(thread, run), [answer(item) for item in replies], by=by
        )
        return JSONResponse(
            {"threadId": thread, "runId": handle.run_id, "status": handle.status, "continues": run},
            202,
        )
