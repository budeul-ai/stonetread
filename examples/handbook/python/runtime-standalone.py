import asyncio

from stonetread import Agent, MemoryStore, Message, RunRef, Runtime
from stonetread.testing import ScriptedProvider, Text


async def main() -> None:
    model = ScriptedProvider([Text("금요일에 배포합니다.")])
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("writer", model="scripted")],
    ) as runtime:
        revision_id = "minutes-42-v1"
        source = [Message.user("회의 원문: 금요일에 배포한다.")]
        await runtime.run(agent="writer", threadless=True, run_id=revision_id, messages=source)
        reopened = await runtime.run_handle(RunRef(None, revision_id))
        result = await reopened.wait()
        assert result.outcome == "succeeded", result.error
        print(f"{revision_id} → {result.text}")

        # 접수 응답을 잃어 같은 작업을 다시 요청한 경우.
        retried = await runtime.run(agent="writer", threadless=True, run_id=revision_id, messages=source)
        assert retried.run_ref == reopened.run_ref
        assert (await retried.wait()).text == result.text
        model.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
