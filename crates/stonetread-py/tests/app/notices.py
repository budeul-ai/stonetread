"""examples/memory.md lines 418-436, as written."""

# ---- examples/memory.md block 4 (lines 426-444) ----
from stonetread import ContextAddition, Message, RunStart


def notices(db, project_id):
    """프로젝트의 최근 공지를 숨은 메시지로 준다."""

    async def before_run(start: RunStart) -> ContextAddition:
        rows = await db.notices(project_id, limit=10)
        # 같은 id는 한 번만 들어간다. 그래서 매번 최근 것을 다 돌려줘도 된다.
        return ContextAddition(messages=[
            Message.user(f"프로젝트 공지 ({n.posted_at}): {n.body}", id=f"notice-{n.id}")
            for n in rows
        ])

    return before_run


# Instances.resolve에서 붙인다.
# context_sources=[RecentRuns(threads=others, limit=20), notices(self.db, project.id)]
# ---- end of examples/memory.md block 4 ----
