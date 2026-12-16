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


ASSETS = {
    "index.html": "text/html",
    "admin.js": "text/javascript",
    "form.mjs": "text/javascript",
    "format.mjs": "text/javascript",
    "admin.css": "text/css",
    "stonetread.svg": "image/svg+xml",
}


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


def valid_id(value: str) -> bool:
    return 1 <= len(value) <= 128 and all(33 <= ord(c) <= 126 for c in value)


def valid_revision(value: str) -> bool:
    return 1 <= len(value) <= 256 and all(33 <= ord(c) <= 126 and c != '"' for c in value)


def expected(request: Request) -> str:
    values = request.headers.getlist("if-match")
    if len(values) == 1:
        tag = values[0]
        if tag.startswith('"') and tag.endswith('"') and valid_revision(tag[1:-1]):
            return tag[1:-1]
    raise Rejected(428, "IF_MATCH_REQUIRED")


def record(key: str, row: StoredAgent, status: int = 200) -> Response:
    if row.spec.key != key or not valid_revision(row.revision):
        raise Rejected(503, "STORE_FAILED")
    return JSONResponse(row.to_dict(), status, headers={"ETag": f'"{row.revision}"'})


async def body(request: Request, limit: int = 256 * 1024) -> bytes:
    raw = bytearray()
    async for chunk in request.stream():
        if len(raw) + len(chunk) > limit:
            raise Rejected(413, "TOO_LARGE")
        raw.extend(chunk)
    return bytes(raw)


async def draft(request: Request) -> AgentSpec:
    media = request.headers.get("content-type", "").partition(";")[0].strip().lower()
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
        source: AgentSource | None = None,
        authorize: Auth | None = None,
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
        if source is None:
            source = runtime.agent_source
        if source is None:
            raise ValueError("configure an agent_source before mounting the admin")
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
                *(Route("/" + name, self.handle) for name in ASSETS),
                Route("/api/context", self.handle),
                Route("/api/agents", self.handle, methods=["GET", "POST"]),
                Route("/api/agent", self.handle, methods=["GET", "PUT", "DELETE"]),
                Route("/api/history", self.handle),
                Route("/api/parse", self.handle, methods=["POST"]),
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
        # Resolve no delegation target outside the read scope, even during validation.
        if self.keys is not None and (
            spec.key not in self.keys or any(k not in self.keys for k in spec.uses()["subagents"])
        ):
            raise Rejected(404, "AGENT_NOT_FOUND")
        checked = await self.runtime.check_agent(spec)
        if self.policy is not None and await resolve(self.policy(user.author, checked)) is not True:
            raise forbidden()
        return checked

    async def row(self, key: str) -> StoredAgent:
        if self.keys is not None and key not in self.keys:
            raise Rejected(404, "AGENT_NOT_FOUND")
        row = await self.source.get(key)
        if row is None:
            raise Rejected(404, "AGENT_NOT_FOUND")
        if row.spec.key != key or not valid_revision(row.revision):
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
        if any(not valid_id(r.spec.key) or not valid_revision(r.revision) for r in rows):
            raise Rejected(503, "STORE_FAILED")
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
        if asset not in ASSETS and headers.get("x-stonetread-admin") != "1":
            raise forbidden()
        user = await resolve(self.auth(request))
        if (
            not isinstance(user, Access)
            or not isinstance(user.author, str)
            or not all(isinstance(grant, bool) for grant in (user.edit, user.delete, user.test))
            or not valid_id(user.author)
        ):
            raise Rejected(401, "UNAUTHORIZED")
        if asset in ASSETS:
            return Response(
                files(__package__).joinpath("assets", asset).read_bytes(), media_type=ASSETS[asset]
            )
        query = request.query_params
        key = query.get("key", "")
        if asset in ("agent", "history", "test"):
            if len(query.getlist("key")) != 1 or len(query.getlist("before")) > 1:
                raise Rejected(400)
            if not valid_id(key):
                raise Rejected(400, "INVALID_ID")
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
                    "protected": self.protected if writable and user.delete else (),
                    "history": writable,
                    "catalog": catalog.inventory() if catalog else None,
                }
            )
        if asset == "agents" and method in ("GET", "HEAD"):
            after = query.get("after")
            if len(query.getlist("after")) > 1:
                raise Rejected(400)
            if after is not None and not valid_id(after):
                raise Rejected(400, "INVALID_ID")
            return await self.page(after)
        if asset == "agent" and method in ("GET", "HEAD"):
            return record(key, await self.row(key))
        if asset == "parse":
            # Decode the draft only. The write endpoints still recheck policy and references.
            return JSONResponse((await draft(request)).to_dict())
        if asset == "check":
            checked = await self.checked(user, await draft(request))
            return JSONResponse({"spec": checked.spec.to_dict(), "uses": checked.uses()})
        if asset == "test":
            if self.tester is None or not user.test:
                raise forbidden()
            revision = expected(request)
            try:
                message = (await body(request, 8192)).decode().strip()
            except UnicodeDecodeError as e:
                raise Rejected(400) from e
            if not message:
                raise Rejected(400)
            row = await self.row(key)
            if revision != row.revision:
                raise Rejected(409, "AGENT_REVISION_CONFLICT")
            await self.checked(user, row.spec)
            return JSONResponse(
                {"revision": row.revision, "text": await self.tester(user.author, row, message)}
            )
        store = self.store
        if store is None:
            raise forbidden()
        if asset == "history":
            rows = await store.history(key, query.get("before"), 11)
            if any(
                h.key != key
                or (h.spec is not None and h.spec.key != key)
                or not valid_revision(h.revision)
                for h in rows
            ):
                raise Rejected(503, "STORE_FAILED")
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
            if not user.delete or key in self.protected:
                raise forbidden()
            await store.delete(key, expected(request), user.author)
            return Response(status_code=204)
        if not user.edit:
            raise forbidden()
        revision = expected(request) if method == "PUT" else ""
        spec = await draft(request)
        if method == "PUT" and key != spec.key:
            raise Rejected(400)
        checked = await self.checked(user, spec)
        if method == "POST":
            created = await store.create(checked, user.author)
            return record(spec.key, created, 201)
        updated = await store.update(checked, revision, user.author)
        return record(key, updated)
