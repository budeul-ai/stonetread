import asyncio
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager

import uvicorn
from fastapi import FastAPI, Request, Response
from fastapi.responses import PlainTextResponse, StreamingResponse
from stonetread import Agent, MemoryStore, Runtime, StoneTreadError, Stream
from stonetread.agui import SSE_HEADERS, last_event_id
from stonetread.testing import ScriptedProvider, Text


@asynccontextmanager
async def lifespan(app: FastAPI) -> AsyncIterator[None]:
    model = ScriptedProvider([Text("안녕하세요!"), Text("추가 메시지를 받았습니다.")])
    agent = Agent("assistant", model="scripted")
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=[agent]) as runtime:
        app.state.runtime = runtime
        yield


app = FastAPI(lifespan=lifespan)


@app.exception_handler(StoneTreadError)
async def http_error(request: Request, error: StoneTreadError) -> PlainTextResponse:
    status = {
        "INVALID_ID": 400, "INVALID_ARGUMENT": 400, "REMEMBER_NOT_OFFERED": 400,
        "ANSWER_NOT_ALLOWED": 403, "THREAD_NOT_FOUND": 404, "RUN_NOT_FOUND": 404,
        "THREAD_ARCHIVED": 409, "QUESTION_NOT_PENDING": 409, "THREAD_DELETED": 410,
        "SHUT_DOWN": 503,
    }
    return PlainTextResponse(error.message, status_code=status.get(error.code, 500))


def sse_response(stream: Stream[bytes]) -> StreamingResponse:
    async def chunks() -> AsyncIterator[bytes]:
        try:
            while True:
                # HTTP 연결이 먼저 끊겨도 진행 중인 읽기는 aclose()로 마무리한다.
                pending = asyncio.ensure_future(anext(stream, None))
                chunk = await asyncio.shield(pending)
                if chunk is None:
                    break
                yield chunk
        finally:
            await stream.aclose()

    return StreamingResponse(chunks(), media_type="text/event-stream", headers=SSE_HEADERS)


@app.post("/threads/{thread}/runs")
async def start(thread: str, request: Request, after: int | None = None) -> StreamingResponse:
    runtime: Runtime = request.app.state.runtime
    stream = await runtime.respond_thread(thread, "assistant", await request.body(), by="user:demo", after=after)
    return sse_response(stream.as_sse())


@app.get("/threads/{thread}/events")
async def events(thread: str, request: Request, after: int | None = None) -> StreamingResponse:
    runtime: Runtime = request.app.state.runtime
    cursor = after if after is not None else last_event_id(request.headers.get("Last-Event-ID"))
    stream = await runtime.sse(thread, after=cursor).open()
    return sse_response(stream)


@app.post("/threads/{thread}/messages")
async def accept(thread: str, request: Request) -> Response:
    runtime: Runtime = request.app.state.runtime
    received = await runtime.receive(thread, await request.body(), by="user:demo")
    if received.messages:
        await runtime.run(thread, "assistant", requested_by="user:demo", client_tools=received.client_tools)
    return Response(status_code=202)


async def main() -> None:
    config = uvicorn.Config(app, host="127.0.0.1", port=18086)
    await uvicorn.Server(config).serve()


if __name__ == "__main__":
    try:
        asyncio.run(main())
    except KeyboardInterrupt:
        pass
