"""examples/memory.md lines 80-116, as written. Added: the import of the memory tools the block
names (memory.md lines 167-188, `app.memory_tools`), and of the application's `Db`."""

from app.db import Db  # added
from app.memory_tools import memory_read, memory_write  # added

# ---- examples/memory.md block 1 (lines 76-112) ----
from stonetread import Agent, AgentNotFoundError, Instruction, RecentRuns, RunStart


class Instances:
    """Agent Navigator의 인스턴스를 run마다 agent로 조립한다."""

    def __init__(self, db: Db) -> None:
        self.db = db

    async def resolve(self, start: RunStart) -> Agent:
        # 지웠거나 멈춘 인스턴스는 찾지 못한다(규칙 2).
        inst = await self.db.active_instance(start.agent)
        if inst is None:
            raise AgentNotFoundError(start.agent)
        base = await self.db.agent(inst.agent_id)            # 설치된 Agent의 기본값
        project = await self.db.project_of(start.thread_id)  # thread는 프로젝트 하나에 속한다
        workspace = await self.db.workspace(project.workspace_id)
        index = await self.db.memory_index(project.id)       # MEMORY.md
        # 이 thread의 일은 이미 대화에 있다
        others = [t for t in await self.db.threads_of(project.id) if t != start.thread_id]

        return Agent(
            start.agent,
            name=inst.name,                                  # 표시 이름. "AA"
            model=inst.model or base.model,
            # 층은 이 순서로 쌓인다. 부딪칠 때 무엇을 따를지는 첫 층이 모델에게 알린다.
            instructions=[
                Instruction("workspace", workspace.preamble(project)),
                Instruction("agent", base.instructions),
                Instruction("instance", inst.instructions),
                Instruction("project", project.instructions),
                Instruction("memory", index),
            ],
            tools=[memory_read, memory_write],
            # 같은 프로젝트의 다른 thread에서 이 인스턴스가 끝낸 run들의 run 요약
            context_sources=[RecentRuns(threads=others, limit=20)],
        )
# ---- end of examples/memory.md block 1 ----
