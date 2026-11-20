import asyncio

from stonetread import Agent, MemoryStore, Message, Runtime, ToolContext, tool
from stonetread.testing import Call, Pause, Reply, ScriptedProvider, Text


@tool(idempotent=True)
async def search(ctx: ToolContext, query: str, limit: int = 5) -> str:
    """이 대화의 회의록 제목을 검색한다."""
    titles = ctx.data["documents"][ctx.thread_id]
    return "\n".join([title for title in titles if query in title][:limit])


async def main() -> None:
    pause = Pause()
    model = ScriptedProvider(
        [
            Reply(Call("search", {"query": "회의록"})).pause_after(0, pause),
            Text("지영 님, PDF를 찾았습니다."),
            Text("민수 님, 작년 자료를 찾았습니다."),
        ]
    )
    async with Runtime(
        store=MemoryStore(),
        data={"documents": {"minutes": ["주간 회의록.pdf"]}},
        agents=[Agent("search", model="scripted", tools=[search])],
        model_providers=[model],
    ) as runtime:

        async def request(user: str, text: str):
            return await runtime.run(
                "minutes", "search", messages=[Message.user(text, author=f"user:{user}")]
            )

        first = await request("jiyoung", "회의록을 찾아 줘")
        try:
            await asyncio.wait_for(pause.entered(), 5)
            more = await request("jiyoung", "PDF만")
            waiting = await request("minsu", "작년 것도")
            again = await request("minsu", "11월은 빼고")
            assert waiting.run_id == again.run_id
            assert more.run_id != waiting.run_id
        finally:
            pause.release()
        assert (await first.wait()).text == (await more.wait()).text
        assert any("PDF만" in m.text for m in model.requests[1].messages)
        print((await waiting.wait()).text)
        stopping = Pause()
        model.queue(Reply(Text("추가 검색 중")).pause_after(0, stopping))
        running = await request("jiyoung", "추가로 찾아 줘")
        try:
            await asyncio.wait_for(stopping.entered(), 5)
            queued = await request("minsu", "내 요청도")
            await runtime.cancel_thread("minutes")
        finally:
            stopping.release()
        assert (await running.wait()).outcome == "cancelled"
        assert (await queued.wait()).outcome == "cancelled"
    model.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
