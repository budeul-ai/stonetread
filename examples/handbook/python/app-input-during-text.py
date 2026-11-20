import asyncio

from stonetread import Agent, MemoryStore, Message, Runtime
from stonetread.testing import Pause, Reply, ScriptedProvider, Text


async def main() -> None:
    pause = Pause()
    model = ScriptedProvider(
        [
            Reply(Text("지난주 회의록은 셋입니다."), in_pieces=4).pause_after(1, pause),
            Text("작년 것도 찾아 두겠습니다."),
        ]
    )
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("assistant", model="scripted")],
    ) as runtime:
        first = await runtime.run(
            "t", "assistant", messages=[Message.user("지난주 회의록 찾아 줘", author="user:1")]
        )
        try:
            await asyncio.wait_for(pause.entered(), 5)
            more = await runtime.run(
                "t", "assistant", messages=[Message.user("작년 것도", author="user:1")]
            )
            assert more.status == "queued"
        finally:
            pause.release()
        assert (await first.wait()).text == "지난주 회의록은 셋입니다."
        assert (await more.wait()).text == "작년 것도 찾아 두겠습니다."
        assert any("작년 것도" in message.text for message in model.requests[1].messages)
    model.assert_done()
    print("모든 검증을 통과했습니다.")


if __name__ == "__main__":
    asyncio.run(main())
