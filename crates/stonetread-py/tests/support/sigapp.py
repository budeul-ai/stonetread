"""A server with a Runtime in its lifespan and an open `/events` response, for the SIGTERM test
(`python -m uvicorn support.sigapp:app` from `tests/`)."""

from __future__ import annotations

from collections.abc import AsyncIterator
from contextlib import asynccontextmanager

from fastapi import FastAPI
from fastapi.responses import StreamingResponse

from stonetread import Agent, MemoryStore, Runtime
from stonetread.agui import SSE_HEADERS
from stonetread.testing import ScriptedProvider


@asynccontextmanager
async def lifespan(app: FastAPI) -> AsyncIterator[None]:
    async with Runtime(
        store=MemoryStore(),
        model_providers=[ScriptedProvider()],
        agents=[Agent("a", model="scripted")],
        handle_signals=True,
    ) as runtime:
        app.state.runtime = runtime
        print("started", flush=True)
        yield
    print("stopped", flush=True)


app = FastAPI(lifespan=lifespan)


@app.get("/events")
async def events() -> StreamingResponse:
    return StreamingResponse(app.state.runtime.sse("t-1"), media_type="text/event-stream", headers=SSE_HEADERS)
