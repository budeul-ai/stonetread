import asyncio
from contextlib import asynccontextmanager
from typing import Literal

import uvicorn
from fastapi import FastAPI, HTTPException, Request
from pydantic import BaseModel
from stonetread import Agent, Answer, PermissionDecision, MemoryStore, Message, Runtime, ToolContext, tool, agui
from stonetread.errors import AnswerNotAllowedError, QuestionNotPendingError
from stonetread.testing import Call, ScriptedProvider, Text


def publish_gate(args: dict, ctx: ToolContext) -> PermissionDecision:
    return PermissionDecision.approval("회의록을 게시할까요?", remember="meeting.publish", upto="always")


@tool(gate=publish_gate)
def publish_minutes() -> str:
    """회의록을 게시한다."""
    return "회의록을 게시했습니다."


class Choice(BaseModel):
    choice: Literal["once", "thread", "always", "reject"]
    reason: str | None = None


@asynccontextmanager
async def lifespan(app: FastAPI):
    model = ScriptedProvider([Call("publish_minutes", {}), Text("답변을 반영했습니다.")])
    agent = Agent("notes", model="scripted", tools=[publish_minutes])
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=[agent]) as runtime:
        run = await runtime.run("minutes", "notes", requested_by="user:sam",
                                messages=[Message.user("회의록을 게시해 주세요.")])
        assert (await run.wait()).outcome == "interrupted"
        app.state.runtime = runtime
        yield


app = FastAPI(lifespan=lifespan)


@app.get("/question")
async def question(request: Request):
    runtime: Runtime = request.app.state.runtime
    pending = (await agui.snapshot(runtime, "minutes"))["pendingQuestions"]
    if not pending:
        raise HTTPException(404, "열린 질문이 없습니다.")
    return {"id": pending[0]["id"], "message": pending[0]["message"]}


@app.post("/questions/{question_id}/answer")
async def answer(question_id: str, body: Choice, request: Request):
    reply = {
        "once": Answer.approve(question_id),
        "thread": Answer.approve(question_id, remember="thread"),
        "always": Answer.approve(question_id, remember="always"),
        "reject": Answer.reject(question_id, reason=body.reason),
    }[body.choice]
    # 루프백 데모의 요청자는 sam으로 고정한다.
    runtime: Runtime = request.app.state.runtime
    try:
        resumed = await runtime.answer("minutes", [reply], by="user:sam")
    except AnswerNotAllowedError as error:
        raise HTTPException(403, error.message) from error
    except QuestionNotPendingError as error:
        raise HTTPException(409, error.message) from error
    result = await resumed.wait()
    return {"run_id": resumed.run_id, "outcome": result.outcome, "text": result.text}


async def main() -> None:
    await uvicorn.Server(uvicorn.Config(app, host="127.0.0.1", port=18087)).serve()


if __name__ == "__main__":
    try:
        asyncio.run(main())
    except KeyboardInterrupt:
        pass
