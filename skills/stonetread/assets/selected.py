"""One published role, with and without a skill. No network or database."""

import asyncio

from stonetread import AgentSpec, AgentCatalog, Collaboration, MemoryStore, Message, Runtime, Skill, tool
from stonetread.testing import Call, ScriptedProvider, Text


@tool(open=True)
def delivery_count() -> str:
    """Count this week's scheduled deliveries."""
    return "3"


async def main() -> None:
    weekly = Skill("weekly", "Weekly delivery report", "Include a count for this week.",
                   tool_refs=["delivery_count"])
    catalog = AgentCatalog(
        models={"local": ("scripted", "desk")},
        tools=[delivery_count], skill_only=["delivery_count"],
        skills=[weekly],
    )
    store = MemoryStore()
    definitions = store.agents()
    model = ScriptedProvider(
        [Text("Hello."), Call("delivery_count", {}), Text("Three deliveries.")]
    )
    async with Runtime(
        store=store, agent_source=definitions, catalog=catalog,
        task_leads={"desk": Collaboration()}, model_providers=[model],
    ) as runtime:
        role = AgentSpec.from_yaml(
            "key: desk\nmodel: local\ninstructions: Help with deliveries.\nskills: [weekly]"
        )
        validator = await runtime.validator()
        await definitions.create(await validator.check(role), by="editor")
        hello = await runtime.start_task("desk", "desk", "Hello", by="sam", request_id="hello")
        assert (await hello.wait()).status == "completed"
        request = Message.user("Weekly count", id="week-4")
        report = await runtime.start_task(
            "desk", "desk", request, by="sam", skills=["weekly"],
        )
        assert (await report.wait()).status == "completed"
        replay = await runtime.start_task(
            "desk", "desk", request, by="sam", skills=["weekly"],
        )
        assert replay.id == report.id
        assert "delivery_count" not in model.requests[0].tool_names
        assert "delivery_count" in model.requests[1].tool_names
        assert len(await runtime.tasks("desk")) == 2
    model.assert_done()
    print("tasks=2 replay=same tool=weekly")


if __name__ == "__main__":
    asyncio.run(main())
