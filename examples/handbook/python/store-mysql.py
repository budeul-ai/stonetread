import asyncio
import os

from stonetread import Agent, Message, Runtime
from stonetread.store import MysqlStore
from stonetread.testing import ScriptedProvider


async def main() -> None:
    url = os.environ["STONETREAD_HANDBOOK_MYSQL_URL"]
    store = MysqlStore(url)
    await store.migrate()
    async with Runtime(
        store=store,
        model_providers=[ScriptedProvider()],
        agents=[Agent("writer", model="scripted")],
    ) as runtime:
        note = Message.user("스키마 준비를 확인했습니다.", id="schema-check", author="user:editor")
        await runtime.append("handbook-store", [note])
        messages = await runtime.stored_messages("handbook-store")
        saved = next(m for m in messages if m.id == "schema-check")
        print(saved.text)


if __name__ == "__main__":
    asyncio.run(main())
