"""Register the question-answer endpoint on the test application's FastAPI router."""

# ruff: noqa
from fastapi import Depends

from app.server import app
from app.web import User, current_user

from typing import Literal

from fastapi import HTTPException
from pydantic import BaseModel

from stonetread import Answer
from stonetread.errors import AnswerNotAllowedError


class AnswerBody(BaseModel):
    choice: Literal["once", "thread", "always", "reject"]
    reason: str | None = None


@app.post("/threads/{thread}/questions/{question_id}/answer")
async def answer(thread: str, question_id: str, body: AnswerBody, me: User = Depends(current_user)):
    """질문 하나에 답한다. 피드와 thread의 승인 카드가 부른다."""
    db, runtime = app.state.db, app.state.runtime
    await db.require_member(thread, me)
    reply = {
        "once": Answer.approve(question_id),
        "thread": Answer.approve(question_id, remember="thread"),
        "always": Answer.approve(question_id, remember="always"),
        "reject": Answer.reject(question_id, reason=body.reason),
    }[body.choice]
    try:
        # 답해도 되는 사람인지는 runtime이 본다. toolset에 적은 계정의 주인(지영)만 승인할 수 있다.
        continued_run = await runtime.answer(thread, [reply], by=me.author)
    except AnswerNotAllowedError:
        raise HTTPException(403, "이 계정의 주인만 답할 수 있습니다")
    # 답을 받아 일을 이어 가는 노트봇의 run도 민수가 요청한 것이다.
    return {"run_id": continued_run.run_id}
