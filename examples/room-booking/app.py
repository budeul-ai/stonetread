"""회의실 예약 요청을 AG-UI로 받고 시설 담당자의 승인 뒤 실행하는 앱."""
import os
from contextlib import asynccontextmanager
from datetime import date
from pathlib import Path
from typing import Annotated, Literal
from uuid import UUID

from fastapi import Depends, FastAPI, HTTPException, Request
from fastapi.responses import FileResponse, StreamingResponse
from fastapi.security import HTTPAuthorizationCredentials, HTTPBearer
from pydantic import BaseModel, Field
from stonetread import (
    Agent,
    Answer,
    Author,
    MemoryStore,
    PendingQuestion,
    RunStart,
    Runtime,
    Skill,
    SkillToolset,
    ToolContext,
    ToolError,
    qwen_cloud,
    tool,
)
from stonetread.agui import SSE_HEADERS
from stonetread.errors import AnswerNotAllowedError, QuestionNotPendingError
from stonetread.testing import Call, ScriptedProvider, Text

MEMBER = Author("user:mina", name="민아")
APPROVER = Author("user:jun", name="준")
DEMO_TOKENS = {"demo-member": MEMBER, "demo-approver": APPROVER}
bearer = HTTPBearer(auto_error=False)


def current_user(credentials: Annotated[HTTPAuthorizationCredentials | None, Depends(bearer)]) -> Author:
    user = DEMO_TOKENS.get(credentials.credentials) if credentials else None
    if user is None:
        raise HTTPException(401, "데모 이용자 토큰을 확인하세요.", headers={"WWW-Authenticate": "Bearer"})
    return user


User = Annotated[Author, Depends(current_user)]


class Slot(BaseModel, frozen=True):
    room: Literal["한강", "버들"]
    day: date
    hour: int = Field(ge=9, le=17)

    def label(self) -> str:
        return f"{self.day} {self.hour:02}:00–{self.hour + 1:02}:00 · {self.room}"


class Decision(BaseModel):
    question_id: str = Field(min_length=1, max_length=128, pattern=r"^[!-~]+$")
    approved: bool


class Office:
    """요청과 확정 예약. 이 객체는 한 프로세스의 asyncio loop에서만 접근한다."""

    def __init__(self) -> None:
        self.requests: dict[str, Slot] = {}
        self.reservations: dict[Slot, tuple[str, str]] = {}

    def reserve(self, thread: str, call_id: str) -> str:
        slot = self.requests[thread]
        existing = self.reservations.get(slot)
        if existing is not None and existing != (thread, call_id):
            raise ToolError(f"{slot.label()}에 다른 예약이 있습니다.")
        self.reservations[slot] = (thread, call_id)
        return f"{slot.label()} 예약이 확정됐습니다."


@tool(approval=True, idempotent=True)
async def reserve_room(ctx: ToolContext) -> str:
    """이 요청의 회의실을 한 시간 예약합니다."""
    office: Office = ctx.data["office"]
    thread = ctx.thread_id
    if thread is None:
        raise ToolError("회의실 예약을 확정하려면 신청 대화가 필요합니다.")
    return office.reserve(thread, ctx.tool_call_id)


async def may_answer(question: PendingQuestion, answer: Answer, by: Author) -> bool:
    return by == APPROVER


@asynccontextmanager
async def lifespan(app: FastAPI):
    office = Office()
    model = os.environ.get("ROOM_BOOKING_MODEL")
    scripted = None if model else ScriptedProvider()
    provider = scripted if scripted is not None else qwen_cloud()

    booking = SkillToolset(
        Skill("booking", "회의실을 한 시간 예약합니다.", "확정하려면 reserve_room을 한 번 요청하고 결과를 전달하세요."),
        tools=[reserve_room],
    )

    async def resolve(start: RunStart) -> Agent:
        # 요청마다 대본을 분리해 서로 다른 대화가 동시에 진행될 수 있다.
        return Agent(
            "booking", model=model or f"scripted:{start.thread_id}", skills=[booking],
            instructions="회의실 예약 요청이 오면 booking 스킬을 읽고 안내에 따라 한국어로 답하세요.",
        )

    async with Runtime(
        store=MemoryStore(), agent_resolver=resolve, model_providers=[provider],
        data={"office": office}, may_answer=may_answer,
    ) as runtime:
        app.state.office = office
        app.state.scripted = scripted
        app.state.runtime = runtime
        yield


app = FastAPI(title="회의실 예약", lifespan=lifespan)


@app.get("/", include_in_schema=False)
async def home():
    return FileResponse(Path(__file__).with_name("index.html"))


@app.post("/requests/{request_id}", response_class=StreamingResponse)
async def submit(request_id: UUID, slot: Slot, request: Request, user: User):
    """신청자의 예약 요청을 접수하고 thread가 한가해질 때까지 SSE로 응답합니다."""
    if user != MEMBER:
        raise HTTPException(403, "신청자만 새 요청을 보낼 수 있습니다.")
    thread = str(request_id)
    office: Office = request.app.state.office
    scripted: ScriptedProvider | None = request.app.state.scripted
    runtime: Runtime = request.app.state.runtime
    if thread in office.requests:
        if slot != office.requests[thread]:
            raise HTTPException(409, "같은 요청 ID에 다른 예약 내용이 있습니다.")
    else:
        office.requests[thread] = slot
        if scripted is not None:
            scripted.script(thread, [Call("read_skill", {"name": "booking"}), Call("reserve_room", {}), Text("예약 요청 처리를 마쳤습니다.")])
    body = {
        "threadId": thread, "runId": thread, "state": {}, "context": [], "forwardedProps": {}, "tools": [],
        "messages": [{"role": "user", "id": f"request-{thread}", "content": f"{slot.label()} 예약을 신청합니다."}],
    }
    response = await runtime.respond(thread, "booking", body, by=user)
    return StreamingResponse(
        response.as_sse(),
        media_type="text/event-stream",
        headers=SSE_HEADERS,
    )


@app.get("/requests/{request_id}")
async def inspect_request(request_id: UUID, request: Request, user: User):
    """신청과 열린 승인 질문, 메시지, 이 예약의 확정 여부를 읽습니다."""
    thread = str(request_id)
    office: Office = request.app.state.office
    if thread not in office.requests:
        raise HTTPException(404, "예약 요청을 찾을 수 없습니다.")
    slot = office.requests[thread]
    reservation = office.reservations.get(slot)
    runtime: Runtime = request.app.state.runtime
    return {
        "slot": slot, "confirmed": reservation is not None and reservation[0] == thread,
        "snapshot": await runtime.snapshot(thread),
    }


@app.post("/requests/{request_id}/decision")
async def decide(request_id: UUID, decision: Decision, request: Request, user: User):
    """질문에 답합니다. may_answer가 시설 담당자만 승인하거나 거절하게 합니다."""
    thread = str(request_id)
    if thread not in request.app.state.office.requests:
        raise HTTPException(404, "예약 요청을 찾을 수 없습니다.")
    if decision.approved:
        answer = Answer.approve(decision.question_id)
    else:
        answer = Answer.reject(decision.question_id)
    runtime: Runtime = request.app.state.runtime
    try:
        continued_run = await runtime.answer(thread, [answer], by=user)
    except AnswerNotAllowedError as exc:
        raise HTTPException(403, "시설 담당자만 이 요청을 처리할 수 있습니다.") from exc
    except QuestionNotPendingError as exc:
        raise HTTPException(409, "이미 처리됐거나 열려 있지 않은 질문입니다.") from exc
    result = await continued_run.wait()
    return {"run_id": continued_run.run_id, "outcome": result.outcome, "text": result.text}
