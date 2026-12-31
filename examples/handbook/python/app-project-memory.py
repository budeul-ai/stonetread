import asyncio

from stonetread import (
    Agent,
    ContextAddition,
    Instruction,
    MemoryStore,
    Message,
    RecentRuns,
    RunStart,
    Runtime,
    ToolContext,
    tool,
)
from stonetread.errors import AgentNotFoundError
from stonetread.testing import Call, ScriptedProvider, Text

PROJECT_THREADS = {"t-a", "t-b"}


def documents(ctx: ToolContext) -> dict[str, str]:
    if ctx.thread_id not in PROJECT_THREADS:
        raise PermissionError("프로젝트 접근 권한이 없습니다.")
    return ctx.data["project"].documents


@tool(idempotent=True)
async def memory_write(ctx: ToolContext, path: str, body: str) -> str:
    """프로젝트의 메모리 문서를 갱신한다."""
    documents(ctx)[path] = body
    return "저장했습니다."


@tool(idempotent=True)
async def memory_read(ctx: ToolContext, path: str) -> str:
    """프로젝트의 메모리 문서를 읽는다."""
    return documents(ctx)[path]


async def notices(start: RunStart) -> ContextAddition:
    return ContextAddition(
        messages=[Message.user("프로젝트 공지: 금요일에 예산을 검토합니다.", id="notice-7")]
    )


class Project:
    def __init__(self):
        self.documents: dict[str, str] = {}
        self.paused = False

    async def resolve(self, start: RunStart) -> Agent:
        if start.thread_id not in PROJECT_THREADS or start.agent != "instance:aa" or self.paused:
            raise AgentNotFoundError(start.agent)
        others = sorted(PROJECT_THREADS - {start.thread_id})
        return Agent(
            start.agent,
            name="AA",
            model="scripted",
            tools=[memory_read, memory_write],
            instructions=[
                Instruction("workspace", "프로젝트 지침을 우선한다."),
                Instruction("agent", "계산 근거를 한 줄 적는다."),
                Instruction("instance", "존댓말로 답한다."),
                Instruction("project", "행사 예산은 원 단위로 적는다."),
                Instruction("memory", "\n".join(sorted(self.documents))),
            ],
            context_sources=[RecentRuns(threads=others, limit=20), notices],
        )


async def main() -> None:
    project = Project()
    model = ScriptedProvider(
        [
            Call("memory_write", {"path": "budget.md", "body": "예산은 30만 원입니다."}),
            Text("예산을 기록했습니다."),
            Call("memory_read", {"path": "budget.md"}),
            Text("예산은 30만 원입니다."),
        ]
    )
    async with Runtime(
        store=MemoryStore(),
        agent_resolver=project,
        data={"project": project},
        model_providers=[model],
    ) as runtime:
        for thread, prompt in [
            ("t-a", "행사 예산 30만 원을 기억해 줘"),
            ("t-b", "행사 예산은 얼마야?"),
        ]:
            run = await runtime.run(thread, "instance:aa", messages=[Message.user(prompt)])
            result = await run.wait()
            assert result.outcome == "succeeded"
            print(result.text)
        assert "budget.md" in model.requests[2].instructions
        assert any("예산을 기록했습니다." in m.text for m in model.requests[2].messages)
        assert any("예산은 30만 원입니다." in m.text for m in model.requests[3].messages)
        stored = await runtime.stored_messages("t-b")
        assert sum(not m.visible and "금요일" in m.text for m in stored) == 1

        project.paused = True
        stopped = await runtime.run("t-a", "instance:aa")
        assert isinstance((await stopped.wait()).error, AgentNotFoundError)
    model.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
