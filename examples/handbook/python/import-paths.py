"""Publish a YAML agent and answer one question without a network service."""
import asyncio

from stonetread import AgentCatalog, AgentSpec, MemoryStore, Message, Runtime
from stonetread.definition import AgentStore, CheckedAgent
from stonetread.testing import ScriptedProvider, Text

GUIDE = "key: guide\nmodel: local\ninstructions: Answer trail questions."


async def publish(runtime: Runtime, store: AgentStore, yaml: str) -> None:
    validator = await runtime.validator()
    checked: CheckedAgent = await validator.check(AgentSpec.from_yaml(yaml))
    await store.create(checked, by="editor")


async def main() -> None:
    store = MemoryStore()
    definitions = store.agents()
    async with Runtime(
        store=store,
        model_providers=[ScriptedProvider([Text("The lake trail is open.")])],
        catalog=AgentCatalog(models={"local": ("scripted", "guide")}),
        agent_source=definitions,
    ) as runtime:
        await publish(runtime, definitions, GUIDE)
        message = Message.user("Can I walk around the lake?", author="visitor")
        run = await runtime.run("day", "guide", messages=[message])
        answer = await run.wait()
        assert answer.text == "The lake trail is open."
        print(answer.text)


if __name__ == "__main__":
    asyncio.run(main())
