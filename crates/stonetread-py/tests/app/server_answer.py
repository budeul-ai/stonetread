"""examples/skills-and-toolsets.md block 5, as written: the answer endpoint, registered on
server.md's `app` (importing this module adds the route). Added: the imports the block assumes."""

# ruff: noqa
from fastapi import Depends  # added

from app.server import app  # added
from app.web import User, current_user  # added

# ---- examples/skills-and-toolsets.md block 5 (lines 550-580) ----
from typing import Literal

from fastapi import HTTPException
from pydantic import BaseModel

from stonetread import Answer, AnswerNotAllowedError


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
        handle = await runtime.answer(thread, [reply], by=me.author)
    except AnswerNotAllowedError:
        raise HTTPException(403, "이 계정의 주인만 답할 수 있습니다")
    # 돌아오는 handle은 이어 갈 노트봇의 run이다. 그 run의 시킨 사람은 여전히 민수다.
    return {"run_id": handle.run_id}
# ---- end of examples/skills-and-toolsets.md block 5 ----
