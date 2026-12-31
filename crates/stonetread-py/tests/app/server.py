"""Multi-agent FastAPI routes for runs, incoming messages, events, and thread management."""

# ruff: noqa
from app.db import Db
from app.feed import Feed
from app.instances import Instances
from app.web import User, current_user

import os
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager

from fastapi import Depends, FastAPI, Header, HTTPException, Request
from fastapi.responses import JSONResponse, StreamingResponse
from stonetread import PermissionDecision, RunRef, Runtime, StoneTreadError, qwen_cloud, agui
from stonetread.agui import Received, SSE_HEADERS, last_event_id
from stonetread.errors import (
    AnswerNotAllowedError,
    InvalidArgumentError,
    InvalidIdError,
    RememberNotOfferedError,
)
from stonetread.store import MysqlStore


@asynccontextmanager
async def lifespan(app: FastAPI) -> AsyncIterator[None]:
    db = await Db.connect(os.environ["DATABASE_URL"])

    async def app_gate(call, ctx):
        # 앱의 gate. 모든 도구 호출이 지나간다. 묻게 하거나 거절할 수만 있고, 도구가 묻는 것을 열지 못한다.
        who = ctx.requested_by
        if who is None or ctx.thread_id is None or not await db.is_member(ctx.thread_id, who):
            return PermissionDecision.deny("이 thread의 참여자가 시킨 일이 아니다")
        return PermissionDecision.open()

    store = MysqlStore(os.environ["DATABASE_URL"])
    await store.migrate()  # 아직 올리지 않은 스키마만 올린다. 이미 올라가 있으면 아무것도 하지 않는다
    async with Runtime(
        store=store,
        model_providers=[qwen_cloud()],
        agent_resolver=Instances(db),  # 앱이 run마다 agent를 조립한다
        observers={"feed": Feed(db)},  # observer는 이름으로 등록한다
        data={"db": db},
        gate=app_gate,
        handle_signals=True,           # SIGTERM을 받으면 바로 구독을 끝내고 run을 내려놓는다
    ) as runtime:
        app.state.db, app.state.runtime = db, runtime
        yield


app = FastAPI(lifespan=lifespan)

# 아래 "오류를 HTTP 상태로"의 표. Rust의 ApiError가 하는 일이다. 표에 없는 코드는 서버의 잘못이라 500이다.
STATUS = {"INVALID_ID": 400, "INVALID_ARGUMENT": 400, "REMEMBER_NOT_OFFERED": 400,
          "ANSWER_NOT_ALLOWED": 403, "THREAD_NOT_FOUND": 404, "RUN_NOT_FOUND": 404,
          "QUESTION_NOT_PENDING": 409, "THREAD_ARCHIVED": 409, "THREAD_DELETED": 410,
          "SHUT_DOWN": 503}


@app.exception_handler(StoneTreadError)
async def stonetread_error(request: Request, error: StoneTreadError) -> JSONResponse:
    return JSONResponse({"code": error.code, "message": error.message}, status_code=STATUS.get(error.code, 500))


def sse(chunks: AsyncIterator[bytes]) -> StreamingResponse:
    # Rust의 응답과 같은 헤더(cache-control, x-accel-buffering)다. 프록시가 스트림을 모아 두지 않게 한다.
    return StreamingResponse(chunks, media_type="text/event-stream", headers=SSE_HEADERS)


async def receive(runtime: Runtime, thread: str, request: Request, me: User) -> Received:
    """답할 수 없는 답이나 기억을 내놓지 않은 질문에 기억하게 한 답이 있으면 아무것도 저장되지 않는다."""
    # 본문을 바이트로 넘긴다. request: dict로 받으면 FastAPI가 JSON Content-Type이 없는 본문에
    # handler를 부르기도 전에 422로 답한다. Rust의 agui::Input처럼 그런 본문도 읽는다.
    body = await request.body()
    try:
        return await agui.receive(runtime, thread, body, by=me.author)  # 확인한 사람. id와 이름
    except AnswerNotAllowedError:
        raise HTTPException(403, "이 질문에 답할 수 없습니다")
    except RememberNotOfferedError:
        raise HTTPException(400, "이 질문은 기억하게 답할 수 없습니다")
    except (InvalidIdError, InvalidArgumentError) as e:
        # 읽지 못하는 본문이나 틀린 id. Rust의 agui::Input도 400이다. 까닭을 함께 돌려준다
        raise HTTPException(400, f"AG-UI 요청이 아닙니다: {e}")


@app.post("/threads/{thread}/runs")
async def run(thread: str, request: Request, after: int | None = None, me: User = Depends(current_user)):
    """메시지를 받고, 답할 agent의 run을 시작하고, 이어지는 이벤트를 준다."""
    db, runtime = app.state.db, app.state.runtime
    await db.require_member(thread, me)

    # 클라이언트가 가진 위치에서 구독한다. after가 없으면 요청을 받기 전의 상태부터 보낸다.
    # until_idle은 응답이 이벤트를 읽기 시작할 때 적용된다.
    stream = await agui.sse(runtime, thread, after=after, until_idle=True).open()
    try:
        # 질문의 답, 클라이언트 도구의 결과, 새 메시지를 통째로 받고 이어 갈 run을 줄에 세운다.
        received = await receive(runtime, thread, request, me)
        # 사람의 새 메시지에 누가 답할지는 앱이 정한다.
        for agent in await db.responders(thread, received.messages):
            await runtime.run(thread, agent, client_tools=received.client_tools, requested_by=me.author)
    except BaseException:
        await stream.aclose()
        raise
    return sse(stream)


@app.post("/threads/{thread}/messages", status_code=202)
async def post_message(thread: str, request: Request, me: User = Depends(current_user)):
    """run이 도는 중에 사람이 보낸 메시지와 질문의 답을 받는다. SSE는 없다."""
    db, runtime = app.state.db, app.state.runtime
    await db.require_member(thread, me)
    received = await receive(runtime, thread, request, me)
    # received.answers: 질문의 답으로 읽은 메시지. 물은 agent에게 이미 갔다.
    # received.messages: 보통 메시지. 누가 답할지는 앱이 정한다.
    for agent in await db.responders(thread, received.messages):
        # 같은 사람이 시킨 그 agent의 run이 돌고 있으면, 이 run은 그 run의 다음 단계에 합쳐진다.
        await runtime.run(thread, agent, client_tools=received.client_tools, requested_by=me.author)
    # 뒤의 일은 이 화면에 이미 열린 스트림으로 온다


@app.get("/threads/{thread}/events")
async def events(
    thread: str,
    after: int | None = None,
    header_id: str | None = Header(None, alias="Last-Event-ID"),
    me: User = Depends(current_user),
):
    """thread에 붙는다. 다른 화면이 시작한 run도 여기로 온다."""
    await app.state.db.require_member(thread, me)
    # ?after=가 없으면, 브라우저의 EventSource가 다시 붙을 때 싣는 Last-Event-ID를 위치로 읽는다.
    if after is None:
        after = last_event_id(header_id)
    # until_idle을 주지 않는다. 열어 두어야 다른 화면이 나중에 시작한 run도 받는다.
    return sse(await agui.sse(app.state.runtime, thread, after=after).open())


@app.get("/threads/{thread}")
async def history(thread: str, me: User = Depends(current_user)):
    """화면을 처음 열 때 읽는 것."""
    await app.state.db.require_member(thread, me)
    return await agui.snapshot(app.state.runtime, thread)  # Rust의 응답과 같은 camelCase JSON의 dict. 그대로 돌려준다


@app.post("/threads/{thread}/stop")
async def stop(thread: str, me: User = Depends(current_user)):
    await app.state.db.require_member(thread, me)
    await app.state.runtime.cancel_thread(thread)


@app.get("/threads/{thread}/runs/{run_id}")
async def run_status(thread: str, run_id: str, me: User = Depends(current_user)):
    """run 하나의 지금 상태. run id만 가진 쪽(다시 연 페이지, 다른 pod의 일)이 읽는다."""
    await app.state.db.require_member(thread, me)
    # 이 프로세스가 시작하지 않은 run도 store에서 읽는다. 없는 run의 RunNotFoundError는 위의 처리기가 404로 바꾼다
    run = app.state.runtime.run_handle(RunRef(thread, run_id))
    return await run.current_status()  # "running" 같은 문자열. 끝나기를 기다리려면 await run.wait()
