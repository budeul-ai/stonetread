"""Local FastAPI demo with synthetic messages and a scripted provider."""

from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from typing import Annotated

import uvicorn
from fastapi import Depends, FastAPI, Header, HTTPException, Request, Response
from fastapi.responses import JSONResponse
from pydantic import BaseModel, ConfigDict
from stonetread import AgentSpec, AgentCatalog, MemoryStore, Message, Runtime, StoneTreadError
from stonetread.definition import AgentSpecError
from stonetread.errors import AgentAlreadyExistsError, AgentNotFoundError, AgentRevisionConflictError
from stonetread.testing import ScriptedProvider, Text


@asynccontextmanager
async def lifespan(app: FastAPI) -> AsyncIterator[None]:
    store = MemoryStore()
    agents = store.agents()
    model = ScriptedProvider()
    catalog = AgentCatalog(models={"local": ("scripted", "demo")})
    # This demo editor may select only registered local aliases.
    app.state.models = frozenset(catalog.inventory()["models"]).intersection({"local"})
    async with Runtime(
        store=store,
        agent_source=agents,
        catalog=catalog,
        model_providers=[model],
        handle_signals=False,
        agent_policy=lambda start, uses: start.requested_by == "user:editor",
    ) as runtime:
        app.state.runtime = runtime
        app.state.validator = await runtime.validator()
        app.state.agents = agents
        app.state.model = model
        yield


def authenticate(authorization: Annotated[str | None, Header()] = None) -> None:
    # The demo account is the only editor and can access one test conversation.
    if authorization != "Bearer demo-editor":
        raise HTTPException(401)


app = FastAPI(lifespan=lifespan, dependencies=[Depends(authenticate)])


@app.exception_handler(StoneTreadError)
async def agent_error(request: Request, error: StoneTreadError) -> JSONResponse:
    if isinstance(error, AgentSpecError):
        return JSONResponse({"code": error.code, "issues": error.issues}, status_code=422)
    status = (
        409 if isinstance(error, (AgentAlreadyExistsError, AgentRevisionConflictError)) else 400
    )
    if isinstance(error, AgentNotFoundError):
        status = 404
    return JSONResponse({"code": error.code}, status_code=status)


def version(request: Request) -> str:
    raw = request.headers.get("if-match", "")
    if len(raw) < 3 or raw[0] != '"' or raw[-1] != '"':
        raise HTTPException(428, "Use the quoted revision in If-Match")
    return raw[1:-1]


async def parse(request: Request) -> AgentSpec:
    # Preserve duplicate keys for the SDK parser and bound the body before buffering it.
    raw = bytearray()
    async for chunk in request.stream():
        if len(raw) + len(chunk) > 256 * 1024:
            raise HTTPException(413)
        raw.extend(chunk)
    spec = AgentSpec.from_json(bytes(raw))
    if not all(c.isascii() and (c.isalnum() or c in "-_") for c in spec.key):
        raise HTTPException(403)
    declared = spec.declared_resources()
    alias = declared["model"]
    if not isinstance(alias, str) or alias not in request.app.state.models or declared["subagents"]:
        raise HTTPException(403)
    return spec


@app.post("/agents", status_code=201)
async def create(request: Request):
    checked = await app.state.validator.check(await parse(request))
    return (await app.state.agents.create(checked, by="user:editor")).to_dict()


@app.get("/agents/{key}")
async def read(key: str):
    row = await app.state.agents.get(key)
    if row is None:
        raise AgentNotFoundError(key)
    return row.to_dict()


@app.put("/agents/{key}")
async def update(key: str, request: Request):
    spec = await parse(request)
    if spec.key != key:
        raise HTTPException(422, "Agent key mismatch")
    checked = await app.state.validator.check(spec)
    return (
        await app.state.agents.update(checked, expected=version(request), by="user:editor")
    ).to_dict()


@app.delete("/agents/{key}", status_code=204)
async def retire(key: str, request: Request) -> Response:
    await app.state.agents.delete(key, expected=version(request), by="user:editor")
    return Response(status_code=204)


@app.get("/agents/{key}/history")
async def history(key: str):
    return [
        {
            "key": r.key,
            "revision": r.revision,
            "changed_by": r.changed_by,
            "changed_at": r.changed_at,
            "spec": r.spec.to_dict() if r.spec else None,
        }
        for r in await app.state.agents.history(key)
    ]


class NewRun(BaseModel):
    model_config = ConfigDict(extra="forbid")
    agent: str
    message: str


@app.post("/threads/t1/runs")
async def run(body: NewRun):
    # A fixed reply keeps this example offline. The requests log shows the resolved prompt.
    if await app.state.agents.get(body.agent) is None:
        raise AgentNotFoundError(body.agent)
    app.state.model.queue(Text("실행 완료"))
    handle = await app.state.runtime.run(
        "t1", body.agent, requested_by="user:editor", messages=[Message.user(body.message)]
    )
    result = await handle.wait()
    if result.error:
        raise result.error
    return {"runId": handle.run_id, "text": result.text}


if __name__ == "__main__":
    uvicorn.run(app, host="127.0.0.1", port=8789)
