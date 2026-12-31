import asyncio

from stonetread import Agent, MemoryStore, Message, Runtime, WorkerSettings
from stonetread.testing import ScriptedProvider, Text


async def main():
    # agent마다 모델 하나, 모델마다 대본 하나. 두 run이 어느 차례로 모델을 불러도 각자 자기 대본에서 받는다.
    provider = (
        ScriptedProvider()
        .script("writer", [Text("초안입니다: 내일 회의는 취소합니다.")])
        .script("reviewer", [Text("좋습니다. 그대로 보내도 됩니다.")])
    )
    async with Runtime(
        store=MemoryStore(),
        model_providers=[provider],
        agents=[
            Agent("writer", model="scripted:writer"),
            Agent("reviewer", model="scripted:reviewer"),
        ],
        worker=WorkerSettings(flush_interval=0.001),
    ) as runtime:
        # 한 메시지로 둘을 부른다. reviewer는 writer의 일이 끝난 뒤에 시작한다.
        draft = await runtime.run(
            "t-1", "writer", messages=[Message.user("회의 취소 공지를 써 줘", author="user:1")]
        )
        review = await runtime.run(
            "t-1", "reviewer", requested_by="user:1", starts_after=draft.run_id
        )
        assert (await draft.wait()).text == "초안입니다: 내일 회의는 취소합니다."
        assert (await review.wait()).text == "좋습니다. 그대로 보내도 됩니다."

        # reviewer가 받은 요청에는 writer의 초안이 있다.
        assert any("초안입니다" in m.text for m in provider.requests_for("reviewer")[0].messages)
        provider.assert_done()  # 남은 답도, 모자란 답도, 내놓지 않은 도구를 부른 답도 없다
    print("모든 검증을 통과했습니다.")


if __name__ == "__main__":
    asyncio.run(main())
