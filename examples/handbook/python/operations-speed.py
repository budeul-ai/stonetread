import asyncio

from stonetread import Agent, MemoryStore, Message, OutputSpeed, Runtime, WorkerSettings, agui
from stonetread.testing import ScriptedProvider, Text


async def main() -> None:
    text = "가나다라마바사아자차카타파하"
    model = ScriptedProvider([Text(text), Text(text)])
    writer = Agent(
        "writer", model="scripted", output_speed=OutputSpeed.chars_per_sec(40, max_lag=2.0)
    )
    async with Runtime(
        store=MemoryStore(), model_providers=[model], agents=[writer], worker=WorkerSettings(flush_interval=0.1)
    ) as runtime:
        for thread in ["chat", "widget"]:
            speed = OutputSpeed.unlimited() if thread == "widget" else None
            run = await runtime.run(
                thread, "writer", output_speed=speed, messages=[Message.user("글자를 읽어 줘.")]
            )
            result = await run.wait()
            assert result.text == text, result.error
            stream = agui.subscribe(runtime, thread, beginning=True, until_idle=True)
            try:
                pieces = [
                    len(frame.event["delta"])
                    async for frame in stream
                    if frame.event["type"] == "TEXT_MESSAGE_CONTENT"
                ]
            finally:
                await stream.aclose()
            assert sum(pieces) == len(text)
            if thread == "chat":
                assert len(pieces) > 1
            else:
                assert len(pieces) == 1
            print(f"{thread} → {pieces}")


if __name__ == "__main__":
    asyncio.run(main())
