"""Private HTTP input and response helpers shared by the independent mounts."""

from abc import ABC, abstractmethod
from collections.abc import Awaitable
from inspect import isawaitable
from starlette.requests import Request
from starlette.responses import JSONResponse, Response
from starlette.routing import Router
from starlette.types import Scope, Receive, Send
from stonetread import AgentSpecError, StoneTreadError


async def resolve[T](result: T | Awaitable[T]) -> T:
    if isawaitable(result):
        return await result
    return result


class Rejected(Exception):
    def __init__(self, status: int, code: str = "INVALID_ARGUMENT") -> None:
        self.status = status
        self.code = code


def valid_id(value: str) -> bool:
    return 1 <= len(value) <= 128 and all(33 <= ord(c) <= 126 for c in value)


def valid_revision(value: str) -> bool:
    return 1 <= len(value) <= 256 and all(33 <= ord(c) <= 126 and c != '"' for c in value)


async def body(request: Request, limit: int = 256 * 1024) -> bytes:
    raw = bytearray()
    async for chunk in request.stream():
        if len(raw) + len(chunk) > limit:
            raise Rejected(413, "TOO_LARGE")
        raw.extend(chunk)
    return bytes(raw)


def forbidden() -> Rejected:
    return Rejected(403, "FORBIDDEN")


class Endpoint(ABC):
    router: Router

    @abstractmethod
    async def dispatch(self, request: Request) -> Response: ...

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        await self.router(scope, receive, send)

    async def handle(self, request: Request) -> Response:
        try:
            if request.headers.get("sec-fetch-site") not in (None, "none", "same-origin"):
                raise forbidden()
            response = await self.dispatch(request)
        except Rejected as e:
            response = JSONResponse({"code": e.code}, e.status)
        except AgentSpecError as e:
            response = JSONResponse({"code": e.code, "issues": e.issues}, 422)
        except StoneTreadError as e:
            status = {
                "AGENT_ALREADY_EXISTS": 409,
                "AGENT_REVISION_CONFLICT": 409,
                "AGENT_NOT_FOUND": 404,
                "THREAD_NOT_FOUND": 404,
                "THREAD_DELETED": 404,
                "RUN_NOT_FOUND": 404,
                "QUESTION_NOT_PENDING": 409,
                "THREAD_ARCHIVED": 409,
                "ANSWER_NOT_ALLOWED": 403,
                "INVALID_ID": 400,
                "INVALID_ARGUMENT": 400,
            }.get(e.code, 503)
            response = JSONResponse({"code": e.code}, status)
        response.headers.update(
            {
                "Cache-Control": "no-store",
                "Referrer-Policy": "no-referrer",
                "X-Content-Type-Options": "nosniff",
                "Content-Security-Policy": (
                    "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; "
                    "img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
                ),
            }
        )
        return response
