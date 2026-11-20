import asyncio

from stonetread import Agent, MemoryStore, Message, Runtime
from stonetread.testing import ScriptedProvider, Text


async def main() -> None:
    model = ScriptedProvider([Text("금요일 배포로 기록했습니다."), Text("배포일은 금요일입니다.")])
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("writer", model="scripted")],
    ) as runtime:
        for text in ["배포는 금요일이야.", "배포일이 언제였지?"]:
            message = Message.user(text, author="user:editor")
            run = await runtime.run("meeting-42", "writer", messages=[message])
            result = await run.wait()
            assert result.outcome == "succeeded", result.error
            print(result.text)
        assert any("배포는 금요일이야." in message.text for message in model.requests[1].messages)


if __name__ == "__main__":
    asyncio.run(main())
