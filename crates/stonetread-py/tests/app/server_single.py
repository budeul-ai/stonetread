"""Single-agent FastAPI routes for atomic request admission and HTTP error mapping."""

from app.db import Db
from app.server import stonetread_error
from app.web import User, current_user

import os
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager

from fastapi import Depends, FastAPI, Request, Response
from fastapi.responses import StreamingResponse
from stonetread import Agent, Runtime, StoneTreadError, qwen_cloud
from stonetread.agui import SSE_HEADERS
from stonetread.store import MysqlStore


@asynccontextmanager
async def lifespan(app: FastAPI) -> AsyncIterator[None]:
    url = os.environ["DATABASE_URL"]
    store = MysqlStore(url)
    await store.migrate()
    app.state.db = await Db.connect(url)
    agent = Agent("assistant", model="qwen3.7-plus", instructions="짧고 정확하게 답한다.")
    async with Runtime(store=store, model_providers=[qwen_cloud()], agents=[agent]) as runtime:
        app.state.runtime = runtime
        yield


app = FastAPI(lifespan=lifespan)
app.exception_handler(StoneTreadError)(stonetread_error)


@app.post("/threads/{thread}/runs")
async def run(
    thread: str, request: Request, after: int | None = None, me: User = Depends(current_user),
) -> StreamingResponse:
    await app.state.db.require_member(thread, me)
    runtime: Runtime = app.state.runtime
    stream = await runtime.respond(thread, "assistant", await request.body(), by=me.author, after=after)
    return StreamingResponse(stream.as_sse(), media_type="text/event-stream", headers=SSE_HEADERS)


@app.post("/threads/{thread}/messages", status_code=202)
async def post_message(thread: str, request: Request, me: User = Depends(current_user)) -> Response:
    await app.state.db.require_member(thread, me)
    runtime: Runtime = app.state.runtime
    received = await runtime.receive(thread, await request.body(), by=me.author)
    if received.messages:
        await runtime.run(thread, "assistant", client_tools=received.client_tools, requested_by=me.author)
    return Response(status_code=202)
