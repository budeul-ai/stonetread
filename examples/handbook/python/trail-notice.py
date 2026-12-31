"""산책로 안내판이 재접속해도 같은 공지를 두 번 작성하지 않는다."""

import asyncio

from stonetread import Agent, MemoryStore, Runtime, Skill
from stonetread.agui import AguiRunOptions
from stonetread.testing import ScriptedProvider, Text


async def main() -> None:
    rule = "우회로 이름과 통제 종료 시각을 한 문장에 쓴다."
    guide = Agent("guide", model="scripted", skills=[Skill("notice", "산책로 안내", rule)])
    notice = "강변길은 오후 4시까지 보수 중이니 숲길로 돌아가세요."
    model = ScriptedProvider([Text(notice)])
    request = {
        "threadId": "riverside", "runId": "repair-42", "protocolVersion": "1.0",
        "messages": [{"id": "m42", "role": "user", "content": "강변길 보수, 오후 4시 종료, 숲길로 우회"}],
        "tools": [], "context": [], "state": {}, "forwardedProps": {},
    }
    options = AguiRunOptions(skills=["notice"])
    async with Runtime(store=MemoryStore(), agents=[guide], model_providers=[model]) as runtime:
        first = await runtime.respond_with("riverside", "guide", request, by="user:park", options=options)
        started = await anext(first)
        await first.aclose()
        assert started.event["runId"] == "repair-42"

        # 요청별 응답을 받던 중 연결이 끊겼다. 저장한 대화 커서가 없어 처음부터 읽는다.
        replay = await runtime.respond_with(
            "riverside", "guide", request, by="user:park", options=options, after=0,
        )
        frames = [frame async for frame in replay]
        assert frames[-1].seq == await runtime.last_event_seq("riverside")
        text = "".join(f.event["delta"] for f in frames if f.event["type"] == "TEXT_MESSAGE_CONTENT")
        assert text == notice
        assert len(model.requests) == 1 and rule in model.requests[0].instructions
        print(text)
        print(f"모델 호출 {len(model.requests)}회")
    model.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
