"""Mount an authenticated definition editor in an ASGI application."""

from __future__ import annotations

from collections.abc import Awaitable, Callable, Sequence
from dataclasses import dataclass
from importlib.resources import files
from inspect import isawaitable
from typing import Protocol, runtime_checkable

from starlette.requests import Request
from starlette.responses import Response, JSONResponse
from starlette.routing import Route, Router
from starlette.types import Scope, Receive, Send
from stonetread import (
    AgentDir,
    AgentSource,
    AgentSpec,
    AgentRevision,
    AgentSpecError,
    CheckedAgent,
    Runtime,
    StoneTreadError,
    StoredAgent,
)

__all__ = ["Access", "Admin", "WritableSource"]


@runtime_checkable
class WritableSource(AgentSource, Protocol):
    """An SDK or host-backed versioned store. Updates and deletes compare atomically.

    Implementations must reserve deleted keys and keep histories within the mount's
    read scope. Raise the SDK's conflict, duplicate or missing agent exceptions.
    """

    async def create(self, agent: CheckedAgent, by: str, /) -> StoredAgent: ...
    async def update(self, agent: CheckedAgent, expected: str, by: str, /) -> StoredAgent: ...
    async def delete(self, key: str, expected: str, by: str, /) -> None: ...
    async def list(self, after: str | None, limit: int, /) -> Sequence[StoredAgent]: ...
    async def history(
        self, key: str, before: str | None, limit: int, /
    ) -> Sequence[AgentRevision]: ...


@dataclass(frozen=True, slots=True)
class Access:
    """A reader can see all definitions, historical prompts and the scoped catalog."""

    author: str
    edit: bool = False
    delete: bool = False
    test: bool = False


type Auth = Callable[[Request], Access | None | Awaitable[Access | None]]
type Policy = Callable[[str, CheckedAgent], bool | Awaitable[bool]]
type Tester = Callable[[str, StoredAgent, str], Awaitable[str]]


async def resolve[T](result: T | Awaitable[T]) -> T:
    if isawaitable(result):
        return await result
    return result


class Rejected(Exception):
    def __init__(self, status: int, code: str = "INVALID_ARGUMENT") -> None:
        self.status = status
        self.code = code


def expected(request: Request) -> str:
    value = request.headers.get("if-match", "")
    if not (3 <= len(value) <= 258 and value[0] == value[-1] == '"' and '"' not in value[1:-1]):
        raise Rejected(428, "IF_MATCH_REQUIRED")
    return value[1:-1]


async def body(request: Request, limit: int = 256 * 1024) -> bytes:
    raw = bytearray()
    async for chunk in request.stream():
        if len(raw) + len(chunk) > limit:
            raise Rejected(413, "TOO_LARGE")
        raw.extend(chunk)
    return bytes(raw)


async def draft(request: Request) -> AgentSpec:
    media = request.headers.get("content-type", "").partition(";")[0].strip()
    if media == "application/json":
        return AgentSpec.from_json(await body(request))
    if media == "application/yaml":
        return AgentSpec.from_yaml(await body(request))
    raise Rejected(415, "UNSUPPORTED_MEDIA_TYPE")


def forbidden() -> Rejected:
    return Rejected(403, "FORBIDDEN")


class Admin:
    """Use one runtime, scoped source and authentication callback per mount.

    Supplying a tester is an explicit opt-in. The application must isolate it
    from live credentials and execute the exact revision passed to it.
    """

    def __init__(
        self,
        runtime: Runtime,
        source: AgentSource,
        authorize: Auth,
        *,
        read_only: bool = False,
        protected: Sequence[str] = (),
        scope_label: str | None = None,
        keys: Sequence[str] | None = None,
        policy: Policy | None = None,
        test_with: Tester | None = None,
    ):
        if not callable(authorize):
            raise TypeError("authorize must authenticate every request")
        self.runtime = runtime
        self.source = source
        self.store = source if not read_only and isinstance(source, WritableSource) else None
        if keys is not None and self.store is not None:
            raise ValueError("supply a scoped store or select read_only=True for a key list")
        self.keys = None if keys is None else sorted(set(keys))
        if (
            self.store is None
            and self.keys is None
            and not isinstance(source, (WritableSource, AgentDir))
        ):
            raise ValueError("a custom source requires its readable keys")
        self.protected = tuple(protected)
        self.scope_label = scope_label
        self.auth = authorize
        self.policy = policy
        self.tester = test_with
        self.router = Router(
            routes=[
                Route("/", self.handle),
                Route("/index.html", self.handle),
                Route("/admin.js", self.handle),
                Route("/format.mjs", self.handle),
                Route("/admin.css", self.handle),
                Route("/api/context", self.handle),
                Route("/api/agents", self.handle, methods=["GET", "POST"]),
                Route("/api/agent", self.handle, methods=["GET", "PUT", "DELETE"]),
                Route("/api/history", self.handle),
                Route("/api/check", self.handle, methods=["POST"]),
                Route("/api/test", self.handle, methods=["POST"]),
            ]
        )

    async def __call__(self, scope: Scope, receive: Receive, send: Send) -> None:
        await self.router(scope, receive, send)

    async def handle(self, request: Request) -> Response:
        try:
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

    async def checked(self, user: Access, spec: AgentSpec) -> CheckedAgent:
        checked = await self.runtime.check_agent(spec)
        if self.policy is not None and await resolve(self.policy(user.author, checked)) is not True:
            raise forbidden()
        return checked

    async def row(self, key: str) -> StoredAgent:
        if not key:
            raise Rejected(400)
        if self.keys is not None and key not in self.keys:
            raise Rejected(404, "AGENT_NOT_FOUND")
        row = await self.source.get(key)
        if row is None:
            raise Rejected(404, "AGENT_NOT_FOUND")
        if row.spec.key != key:
            raise Rejected(503, "STORE_FAILED")
        return row

    async def page(self, after: str | None) -> Response:
        if self.keys is not None:
            rows = []
            for key in self.keys:
                if after and key <= after:
                    continue
                row = await self.source.get(key)
                if row is not None:
                    if row.spec.key != key:
                        raise Rejected(503, "STORE_FAILED")
                    rows.append(row)
                if len(rows) > 20:
                    break
        elif isinstance(self.source, AgentDir):
            rows = [row for row in self.source.preloaded() if not after or row.spec.key > after]
        elif isinstance(self.source, WritableSource):
            rows = list(await self.source.list(after, 21))
        else:
            raise forbidden()
        return JSONResponse(
            {
                "items": [
                    {"key": r.spec.key, "name": r.spec.name, "revision": r.revision}
                    for r in rows[:20]
                ],
                "more": len(rows) > 20,
            }
        )

    async def dispatch(self, request: Request) -> Response:
        headers = request.headers
        if headers.get("sec-fetch-site") not in (None, "none", "same-origin"):
            raise forbidden()
        asset = request.url.path.rsplit("/", 1)[-1]
        if asset == "":
            asset = "index.html"
        media = {
            "index.html": "text/html",
            "admin.js": "text/javascript",
            "format.mjs": "text/javascript",
            "admin.css": "text/css",
        }
        if asset not in media and headers.get("x-stonetread-admin") != "1":
            raise forbidden()
        user = await resolve(self.auth(request))
        if (
            not isinstance(user, Access)
            or not isinstance(user.author, str)
            or not all(isinstance(grant, bool) for grant in (user.edit, user.delete, user.test))
            or not user.author
            or len(user.author) > 128
            or any(not 33 <= ord(c) <= 126 for c in user.author)
        ):
            raise Rejected(401, "UNAUTHORIZED")
        if asset in media:
            return Response(
                files(__package__).joinpath("assets", asset).read_bytes(), media_type=media[asset]
            )
        key = request.query_params.get("key", "")
        method = request.method
        if asset == "context":
            writable = self.store is not None
            catalog = self.runtime.catalog
            return JSONResponse(
                {
                    "author": user.author,
                    "scope": self.scope_label,
                    "edit": writable and user.edit,
                    "delete": writable and user.delete,
                    "test": self.tester is not None and user.test,
                    "protected": self.protected,
                    "history": writable,
                    "catalog": catalog.inventory() if catalog else None,
                }
            )
        if asset == "agents" and method in ("GET", "HEAD"):
            return await self.page(request.query_params.get("after"))
        if asset == "agent" and method in ("GET", "HEAD"):
            return JSONResponse((await self.row(key)).to_dict())
        if asset == "check":
            checked = await self.checked(user, await draft(request))
            return JSONResponse({"spec": checked.spec.to_dict(), "uses": checked.uses()})
        if asset == "test":
            if self.tester is None or not user.test:
                raise forbidden()
            row = await self.row(key)
            if expected(request) != row.revision:
                raise Rejected(409, "AGENT_REVISION_CONFLICT")
            try:
                message = (await body(request, 8192)).decode().strip()
            except UnicodeDecodeError as e:
                raise Rejected(400) from e
            if not message:
                raise Rejected(400)
            await self.checked(user, row.spec)
            return JSONResponse(
                {"revision": row.revision, "text": await self.tester(user.author, row, message)}
            )
        store = self.store
        if store is None:
            raise forbidden()
        if asset == "history":
            if not key:
                raise Rejected(400)
            rows = await store.history(key, request.query_params.get("before"), 11)
            return JSONResponse(
                {
                    "items": [
                        {
                            "revision": h.revision,
                            "changed_by": h.changed_by,
                            "changed_at": h.changed_at.isoformat(),
                            "spec": h.spec.to_dict() if h.spec else None,
                        }
                        for h in rows[:10]
                    ],
                    "more": len(rows) > 10,
                }
            )
        if method == "DELETE":
            if not key:
                raise Rejected(400)
            if not user.delete or key in self.protected:
                raise forbidden()
            await store.delete(key, expected(request), user.author)
            return Response(status_code=204)
        if not user.edit:
            raise forbidden()
        spec = await draft(request)
        if method == "PUT" and key != spec.key:
            raise Rejected(400)
        checked = await self.checked(user, spec)
        if method == "POST":
            created = await store.create(checked, user.author)
            return JSONResponse(created.to_dict(), 201)
        updated = await store.update(checked, expected(request), user.author)
        return JSONResponse(updated.to_dict())
