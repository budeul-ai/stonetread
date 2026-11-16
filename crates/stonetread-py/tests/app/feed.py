"""examples/memory.md lines 256-279, as written. Added: the import of the application's `Db`
the block names."""

from app.db import Db  # added

# ---- examples/memory.md block 3 (lines 259-282) ----
from stonetread import FinishedRun, Runtime


class Feed:
    """끝난 run을 시킨 사람의 피드에 "작업 완료"로 올린다."""

    def __init__(self, db: Db) -> None:
        self.db = db

    async def run_finished(self, runtime: Runtime, run: FinishedRun) -> None:
        # 끝까지 답한 run만 올린다. 승인을 기다리는 run은 "승인 요청" 항목이 따로 있다.
        if run.outcome != "succeeded":
            return
        # 사람이 시키지 않은 run과, run 요약을 끈 agent의 run은 올리지 않는다.
        if run.requested_by is None or run.run_summary is None:
            return
        # feed_items의 기본 키가 run_id다. 두 번째 INSERT IGNORE는 아무것도 하지 않는다.
        await self.db.execute(
            "INSERT IGNORE INTO feed_items"
            " (run_id, to_ref, kind, thread_id, by_ref, request, response, at)"
            " VALUES (%s, %s, 'answer', %s, %s, %s, %s, %s)",
            (run.run_id, run.requested_by, run.thread_id, run.agent,
             run.run_summary.request, run.run_summary.response, run.finished_at),
        )
# ---- end of examples/memory.md block 3 ----
