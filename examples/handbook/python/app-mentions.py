import asyncio

from stonetread import (
    Agent,
    Answer,
    Author,
    FinishedRun,
    MemoryStore,
    Message,
    RunRef, Runtime,
    tool,
)
from stonetread.testing import Call, ScriptedProvider, Text, observers_delivered

MEMBERS = [("search", "검색봇", True), ("summary", "정리봇", True)]


def responders(text, users, agents):
    if not text:
        return []
    live = [(key, name) for key, name, active in agents if active]
    if users == 1 and len(agents) == 1:
        return [key for key, _ in live]
    called = [(text.index(f"@{name}"), key) for key, name in live if f"@{name}" in text]
    return [key for _, key in sorted(called)]


@tool(approval=True)
async def publish() -> str:
    """검색 결과를 프로젝트에 게시한다."""
    return "회의록을 게시했습니다."


async def handoff(runtime: Runtime, run: FinishedRun) -> None:
    # 이 워크플로에서는 정리봇만 검색봇에 추가 검색을 요청한다.
    if (
        run.thread_id
        and run.agent == "summary"
        and run.outcome == "succeeded"
        and "@검색봇" in run.text
    ):
        await runtime.run(
            run.thread_id, "search", requested_by=run.requested_by, run_id=f"{run.run_id}-search"
        )


async def main() -> None:
    model = (
        ScriptedProvider()
        .script(
            "search",
            [Call("publish", {}), Text("회의록을 게시했습니다."), Text("11월 자료도 찾았습니다.")],
        )
        .script("summary", [Text("세 줄로 정리했습니다. @검색봇 11월 자료도 찾아 주세요.")])
    )
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        observers={"handoff": handoff},
        agents=[
            Agent("search", name="검색봇", model="scripted:search", tools=[publish]),
            Agent("summary", name="정리봇", model="scripted:summary"),
        ],
    ) as runtime:
        thread = "minutes"
        me = Author("user:jiyoung", name="지영")
        text = "@검색봇 @정리봇 지난주 회의록을 찾아 정리해 줘"
        await runtime.append(thread, [Message.user(text, author=me)])
        called = responders(text, 2, MEMBERS)
        assert called == ["search", "summary"]
        search = await runtime.run(thread, called[0], requested_by=me)
        summary = await runtime.run(thread, called[1], requested_by=me, starts_after=search.run_id)
        [ask] = (await search.wait()).interrupts
        assert not model.requests_for("summary")
        resumed = await runtime.answer(thread, [Answer.approve(ask.id)], by=me)
        await resumed.wait()
        print((await summary.wait()).text)
        await observers_delivered(runtime)
        next_run = await runtime.run_handle(RunRef(thread, f"{summary.run_id}-search"))
        print((await next_run.wait()).text)
        assert any(
            "[검색봇] 회의록을 게시했습니다." in m.text
            for m in model.requests_for("summary")[0].messages
        )
    model.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
