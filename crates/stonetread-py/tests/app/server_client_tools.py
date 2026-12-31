"""Filter the screen's client tools in a dedicated FastAPI test application."""

# ruff: noqa
from stonetread import agui
from fastapi import Depends, FastAPI, Request

from app.server import receive, sse
from app.web import User, current_user

app = FastAPI()

SCREEN_TOOLS = {"open_page", "show_message"}  # 브라우저가 실행하는 도구 가운데 이 앱이 받는 것


@app.post("/threads/{thread}/runs")
async def run(thread: str, request: Request, after: int | None = None, me: User = Depends(current_user)):
    db, runtime = app.state.db, app.state.runtime
    await db.require_member(thread, me)

    # 클라이언트가 가진 위치에서 시작한다. 위치가 없으면 요청을 받기 전의 상태부터 보낸다.
    stream = await agui.sse(runtime, thread, after=after, until_idle=True).open()
    try:
        # 질문의 답, 브라우저가 실행한 도구의 결과, 새 메시지를 함께 받는다.
        # 결과가 있으면 그 도구를 부른 agent의 run이 줄에 선다(received.continued).
        # receive는 HTTP 서버에 붙이기의 것이다. 본문을 바이트로 읽어 넘긴다. 403이나 400이면 아무것도 저장되지 않는다
        received = await receive(runtime, thread, request, me)

        # 화면을 움직이는 도구는 budeul과 둘이 하는 thread에만 준다(규칙 10).
        client_tools = []
        if await db.is_assistant_thread(thread, me):
            client_tools = [t for t in received.client_tools if t["name"] in SCREEN_TOOLS]

        for agent in await db.responders(thread, received.messages):
            await runtime.run(thread, agent, client_tools=client_tools, requested_by=me.author)
    except BaseException:
        await stream.aclose()
        raise
    return sse(stream)
