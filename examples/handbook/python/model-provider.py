import asyncio
import os

from stonetread import (
    Agent,
    MemoryStore,
    Message,
    ModelParams,
    ModelSpec,
    OpenAiCompatible,
    Runtime,
)


async def main() -> None:
    base_url = os.environ["STONETREAD_MODEL_BASE_URL"]
    api_key = os.environ["STONETREAD_MODEL_API_KEY"]
    model_name = os.environ["STONETREAD_MODEL_NAME"]
    spec = ModelSpec(
        context_window=32_768,
        params=ModelParams(temperature=0.5, max_tokens=512),
    )
    provider = OpenAiCompatible("office", base_url, api_key, models={model_name: spec})
    writer = Agent(
        "writer",
        model=f"office:{model_name}",
        instructions="회의에서 결정한 사항만 정리한다.",
        params=ModelParams(temperature=0.25),
    )
    async with Runtime(store=MemoryStore(), model_providers=[provider], agents=[writer]) as runtime:
        run = await runtime.run(
            "meeting-42", "writer", messages=[Message.user("금요일에 배포합니다.")]
        )
        result = await run.wait()
        if result.error:
            raise result.error
        if result.outcome != "succeeded":
            raise RuntimeError(f"예상하지 않은 종료 상태: {result.outcome}")
        print(result.text)


if __name__ == "__main__":
    asyncio.run(main())
