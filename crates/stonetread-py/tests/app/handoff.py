"""examples/multi-agent.md lines 271-295, as written (the lifespan lines 297-306 that follow are a
fragment; the page's test places them). Added: the import of the application's `Db`."""

from app.db import Db  # added

# ---- examples/multi-agent.md block 4, part (lines 270-293) ----
from stonetread import FinishedRun, Runtime


class Handoff:
    """인스턴스의 답이 다른 인스턴스를 부르면 그 인스턴스의 run을 시작한다."""

    def __init__(self, db: Db) -> None:
        self.db = db

    async def run_finished(self, runtime: Runtime, run: FinishedRun) -> None:
        # 끝까지 답한 run만 넘긴다. 멈췄거나 실패한 run은 다음 agent를 부르지 않는다.
        if run.outcome != "succeeded":
            return
        # 사람이 끼지 않고 넘긴 횟수를 센다. 둘이 서로를 끝없이 부르지 않게 한다.
        if await self.db.handoffs_since_person(run.thread_id) >= 5:
            return
        # 인스턴스의 말에서는 @이름만 센다. 자기 자신은 뺀다.
        for agent in await self.db.called_in(run.thread_id, run.agent, run.text):
            await runtime.run(
                run.thread_id,
                agent,
                requested_by=run.requested_by,      # 시킨 사람을 물려준다
                run_id=f"{run.run_id}-{agent}",   # 두 번 불려도 run은 하나다
            )
# ---- end of examples/multi-agent.md block 4 ----
