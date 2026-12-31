import asyncio
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager

import uvicorn
from fastapi import Depends, FastAPI, HTTPException, Request, Response
from fastapi.responses import JSONResponse, PlainTextResponse, StreamingResponse
from stonetread import Agent, Author, MemoryStore, RunRef, Runtime, StoneTreadError, Stream, tool
from stonetread.agui import SSE_HEADERS, last_event_id
from stonetread.testing import Call, ScriptedProvider, Text


@tool(approval=True)
async def publish(title: str) -> str:
    """회의록 게시를 기록한다."""
    return f"{title} 게시 완료"


@asynccontextmanager
async def lifespan(app: FastAPI):
    model = (
        ScriptedProvider()
        .script("search", [Text("지난주 회의록을 찾았습니다.")])
        .script(
            "summary", [Call("publish", {"title": "주간 회의록"}), Text("회의록을 게시했습니다.")]
        )
    )
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        handle_signals=True,
        agents=[
            Agent("search", model="scripted:search", name="검색봇"),
            Agent("summary", model="scripted:summary", name="정리봇", tools=[publish]),
        ],
    ) as runtime:
        app.state.runtime = runtime
        yield


app = FastAPI(lifespan=lifespan)


def member(thread: str, request: Request) -> Author:
    # 로컬 데모의 두 토큰은 같은 프로젝트 대화 t1의 참여자다.
    users = {
        "Bearer demo-jiyoung": Author("user:jiyoung", name="지영"),
        "Bearer demo-minsu": Author("user:minsu", name="민수"),
    }
    user = users.get(request.headers.get("authorization", ""))
    if user is None:
        raise HTTPException(401, "토큰을 확인하세요.")
    if thread != "t1":
        raise HTTPException(403, "이 대화의 참여자가 아닙니다.")
    return user


@app.exception_handler(StoneTreadError)
async def error(request: Request, e: StoneTreadError):
    status = {
        "INVALID_ID": 400,
        "INVALID_ARGUMENT": 400,
        "REMEMBER_NOT_OFFERED": 400,
        "ANSWER_NOT_ALLOWED": 403,
        "THREAD_NOT_FOUND": 404,
        "RUN_NOT_FOUND": 404,
        "THREAD_ARCHIVED": 409,
        "QUESTION_NOT_PENDING": 409,
        "THREAD_DELETED": 410,
        "SHUT_DOWN": 503,
    }
    return PlainTextResponse(e.code, status_code=status.get(e.code, 500))


async def dispatch(rt: Runtime, thread: str, request: Request, user: Author):
    body = bytearray()
    async for chunk in request.stream():
        if len(body) + len(chunk) > 16 * 1024 * 1024:
            raise HTTPException(413, "요청 본문이 너무 큽니다.")
        body.extend(chunk)
    received = await rt.receive(thread, bytes(body), by=user)
    text = "\n".join(message.text for message in received.messages)
    agents = [
        (text.index(f"@{name}"), key)
        for name, key in [("검색봇", "search"), ("정리봇", "summary")]
        if f"@{name}" in text
    ]
    previous = None
    for _, agent in sorted(agents):
        run = await rt.run(thread, agent, requested_by=user, starts_after=previous)
        previous = run.run_id


def sse(stream: Stream[bytes]) -> StreamingResponse:
    async def chunks() -> AsyncIterator[bytes]:
        try:
            while True:
                pending = asyncio.ensure_future(anext(stream, None))
                chunk = await asyncio.shield(pending)
                if chunk is None:
                    break
                yield chunk
        finally:
            await stream.aclose()

    return StreamingResponse(chunks(), media_type="text/event-stream", headers=SSE_HEADERS)


@app.post("/threads/{thread}/runs")
async def runs(
    thread: str, request: Request, after: int | None = None, user: Author = Depends(member)
):
    rt = request.app.state.runtime
    stream = await rt.sse(thread, after=after, until_idle=True).open()
    try:
        await dispatch(rt, thread, request, user)
    except BaseException:
        await stream.aclose()
        raise
    return sse(stream)


@app.post("/threads/{thread}/messages")
async def messages(thread: str, request: Request, user: Author = Depends(member)):
    await dispatch(request.app.state.runtime, thread, request, user)
    return Response(status_code=202)


@app.get("/threads/{thread}/events", dependencies=[Depends(member)])
async def events(thread: str, request: Request, after: int | None = None):
    cursor = after if after is not None else last_event_id(request.headers.get("last-event-id"))
    return sse(await request.app.state.runtime.sse(thread, after=cursor).open())


@app.get("/threads/{thread}", dependencies=[Depends(member)])
async def history(thread: str, request: Request):
    return JSONResponse(await request.app.state.runtime.snapshot(thread))


@app.post("/threads/{thread}/stop", dependencies=[Depends(member)])
async def stop(thread: str, request: Request):
    await request.app.state.runtime.cancel_thread(thread)
    return Response(status_code=204)


@app.get("/threads/{thread}/runs/{run}", dependencies=[Depends(member)])
async def status(thread: str, run: str, request: Request):
    handle = await request.app.state.runtime.run_handle(RunRef(thread, run))
    return JSONResponse(handle.status)


@app.get("/", response_class=PlainTextResponse)
async def index():
    return "StoneTread 회의록 데모. 이 페이지의 개발자 콘솔에서 웹 예제를 실행하세요."


if __name__ == "__main__":
    uvicorn.run(app, host="127.0.0.1", port=18107)
