"""Exercise credential refresh and per-request client identity over MCP 2026-07-28 HTTP."""
from __future__ import annotations

import contextvars
from typing import Any

import pytest
from starlette.applications import Starlette
from starlette.requests import Request
from starlette.responses import JSONResponse, Response
from starlette.routing import Route

from stonetread import Agent, PermissionDecision, MemoryStore, Message, Runtime, WorkerSettings
from stonetread.errors import InvalidArgumentError
from stonetread.mcp import CredentialRequest, McpToolset
from stonetread.testing import Call, ScriptedProvider, Text
from support.server import serve


@pytest.mark.asyncio
async def test_credentials_refresh_after_401_and_server_receives_client_identity() -> None:
    revision = "2026-07-28"
    methods: list[str] = []
    refused: list[str] = []

    async def rpc(request: Request) -> Response:
        body = await request.json()
        method = body["method"]
        methods.append(method)
        assert request.headers["mcp-protocol-version"] == revision
        assert "mcp-session-id" not in request.headers
        meta = body["params"]["_meta"]
        assert meta["io.modelcontextprotocol/protocolVersion"] == revision
        assert meta["io.modelcontextprotocol/clientInfo"] == {"name": "test-client", "version": "1.2"}
        token = request.headers["authorization"]
        if token != "Bearer refreshed":
            refused.append(token)
            return Response(status_code=401, headers={"WWW-Authenticate": 'Bearer error="invalid_token"'})
        if method == "server/discover":
            result = {
                "resultType": "complete", "supportedVersions": [revision], "capabilities": {"tools": {}},
                "ttlMs": 0, "cacheScope": "private",
                "_meta": {"io.modelcontextprotocol/serverInfo": {"name": "test-tools", "version": "1"}},
            }
        elif method == "tools/list":
            result = {
                "ttlMs": 0, "cacheScope": "private",
                "tools": [{"name": "whoami", "description": "Identify the client.", "inputSchema": {"type": "object"}}],
            }
        elif method == "tools/call":
            assert body["params"]["name"] == "whoami"
            result = {"resultType": "complete", "content": [{"type": "text", "text": "verified client"}]}
        else:
            raise AssertionError(f"Unexpected MCP method {method!r}")
        return JSONResponse({"jsonrpc": "2.0", "id": body["id"], "result": result})

    app = Starlette(routes=[Route("/mcp", rpc, methods=["POST"])])
    request = contextvars.ContextVar[str]("request")
    seen: list[tuple[str, str | None, bool, str]] = []

    async def credentials(req: CredentialRequest) -> str:
        seen.append((req.purpose, req.tool, req.refused, request.get()))
        return "expired" if req.purpose == "call" and not req.refused else "refreshed"

    async with serve(app) as url:
        toolset = McpToolset.from_config({
            "name": "remote", "url": f"{url}/mcp", "account": "test",
            "policy": {"default": "ask", "open": ["whoami"]},
            "client_info": ["test-client", "1.2"],
        }, credentials=credentials)
        agent = Agent("a", model="scripted", toolsets=[toolset])
        model = ScriptedProvider([Call("remote__whoami", {}), Text("done")])
        request.set("startup")
        async with Runtime(store=MemoryStore(), model_providers=[model], agents=[agent],
                           worker=WorkerSettings(flush_interval=0.001), handle_signals=False) as rt:
            request.set("outside")
            result = await (await rt.run("t", "a", messages=[Message.user("go")])).wait()
            assert result.text == "done"
        assert [m.text for m in model.requests[1].messages if m.role == "tool"] == ["verified client"]
    assert seen == [("list_tools", None, False, "startup"), ("call", "whoami", False, "startup"),
                    ("call", "whoami", True, "startup")]
    assert refused == ["Bearer expired"]
    assert set(methods) == {"server/discover", "tools/list", "tools/call"}


def test_from_config_and_direct_builder_reject_the_same_invalid_settings() -> None:
    base = {"name": "notion", "url": "https://example.com/mcp"}
    cases: list[dict[str, Any]] = [
        {"timeout": 0}, {"name": "bad__name"}, {"account": " "}, {"url": "file:///no"},
        {"headers": {"Cookie": "secret"}}, {"headers": {"Authorization": "secret"}},
        {"tools": [], "policy": {"open": ["search"]}},
        {"policy": {"open": ["search"], "deny": [{"tools": ["search"], "reason": "no"}]}},
    ]
    for invalid in cases:
        settings: dict[str, Any] = {**base, **invalid}
        with pytest.raises(InvalidArgumentError) as from_data:
            McpToolset.from_config(settings)
        with pytest.raises(InvalidArgumentError) as from_builder:
            McpToolset(**settings)
        assert from_data.value.message == from_builder.value.message
        assert "secret" not in from_data.value.message
    with pytest.raises(InvalidArgumentError):
        McpToolset.from_config(base, credentials=lambda request: "token")
    with pytest.raises(InvalidArgumentError):
        McpToolset("n", base["url"], gate=lambda *_: PermissionDecision.open(), policy={"default": "ask"})
    with pytest.raises(InvalidArgumentError):
        McpToolset.from_config({**base, "credentials": "token"})
