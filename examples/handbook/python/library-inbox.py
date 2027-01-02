"""여러 분관의 승인 요청을 한 번에 읽고 선택한 업무에만 응답한다."""
import asyncio

from stonetread import Agent, Answer, Collaboration, MemoryStore, Runtime, tool
from stonetread.testing import Call, ScriptedProvider, Text


@tool(approval=True)
def reserve(title: str) -> str:
    """자료 한 권을 예약한다."""
    return f"{title} 예약 완료"


async def main() -> None:
    model = ScriptedProvider([
        Call("reserve", {"title": "봄"}), Call("reserve", {"title": "가을"}), Text("봄 예약 완료"),
    ])
    reader = "reader"
    agent = Agent("desk", model="scripted", tools=[reserve], collaboration=Collaboration())
    async with asyncio.timeout(20), Runtime(
        store=MemoryStore(), agents=[agent], model_providers=[model], delegated_approvals=True,
    ) as rt:
        holds = {}
        for branch, title in [("east", "봄"), ("west", "가을")]:
            holds[branch] = await rt.start_task(
                branch, "desk", f"{title}을 예약해 줘", by=reader,
                request_id="hold", agent_instance=branch,
            )
            await holds[branch].wait_for_questions(by=reader)

        page = await rt.questions_for(reader, kind="approval")
        print([q.agent_instance for q in page.items])
        east = next(q for q in page.items if q.agent_instance == "east")
        source = page.task_context(east)
        assert source and source.root_id == holds["east"].id and source.root_request_id == "hold"
        # 사용자가 선택한 동부 분관 요청만 승인한다.
        await rt.run_handle(east.run_ref).answer_once(
            [Answer.approve(east.id)], by=reader, request_id="approve-east",
        )
        print((await holds["east"].wait()).result)
        assert [q.agent_instance for q in (await rt.questions_for(reader)).items] == ["west"]
        await holds["west"].cancel()
    model.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
