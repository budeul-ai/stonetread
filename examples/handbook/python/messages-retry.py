import asyncio

from stonetread import Agent, MemoryStore, Message, Runtime, agui
from stonetread.testing import ScriptedProvider


async def main() -> None:
    model = ScriptedProvider()
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("writer", model="scripted")],
    ) as runtime:
        note = Message.user("배포일은 금요일로 정했습니다.", id="note-7", author="user:editor")
        await runtime.append("meeting-42", [note])
        await runtime.append("meeting-42", [note])
        saved = await runtime.stored_messages("meeting-42")
        screen = await agui.snapshot(runtime, "meeting-42")
        assert len(saved) == 1 and saved[0].id == "note-7"
        assert len(screen["messages"]) == 1
        print(f"{saved[0].id} → {saved[0].text}")


if __name__ == "__main__":
    asyncio.run(main())
