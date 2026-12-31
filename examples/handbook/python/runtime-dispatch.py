import asyncio

from stonetread import Agent, MemoryStore, Message, Runtime
from stonetread.dispatch import DispatchPlan
from stonetread.testing import ScriptedProvider, Text


async def main() -> None:
    model = ScriptedProvider([Text("금요일 배포로 결정했습니다."), Text("금요일에 배포합니다.")])
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("search", model="scripted"), Agent("summary", model="scripted")],
    ) as rt:
        thread = "minutes"
        plan = DispatchPlan.start("search").then_on_success("summary")
        msg = Message.user("회의록을 요약해 줘", id="m1", author="user:sam")
        job = await rt.dispatch(thread, msg, plan=plan)
        state = await job.wait()
        assert state.status == "succeeded"
        if state.final_message is not None:
            print(state.final_message.text)

        # 응답을 잃어버려 같은 입력을 보내도 새 Run이 생기지 않는다.
        replay = await rt.dispatch(thread, msg, plan=plan)
        assert replay.replayed
        reopened = await rt.dispatch_handle(thread, "m1")
        assert await reopened.snapshot() == state

        # 검색이 실패하면 요약 모델은 호출되지 않는다.
        failed = await rt.dispatch(
            thread, Message.user("다시 검색해 줘", id="m2", author="user:sam"),
            plan=DispatchPlan.start("unknown").then_on_success("summary"),
        )
        result = await failed.wait()
        assert result.status == "failed"
        assert result.steps[1].status == "skipped"
    model.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
