"""Publish the Rust example's YAML. A visitor can keep chatting while a private search runs."""

import asyncio
from pathlib import Path

from stonetread import (
    Agent, AgentCatalog, AgentSpec, Collaboration, MemoryStore, Message, RunHandle, Runtime, agui,
)
from stonetread.task import BackgroundRequest, BackgroundStart
from stonetread.testing import Call, Pause, Reply, ScriptedProvider, Text


def authorize(request: BackgroundRequest) -> BackgroundStart | None:
    origin = request.origin
    if (request.action, request.requested_by, origin.launcher, origin.lead) != (
        "start", "visitor", "librarian", "research",
    ) or origin.run.thread_id != "desk":
        return None
    return BackgroundStart(
        "desk", "research", instruction="Check editions in the public catalog.",
        task_timeout=60, refuse_questions=True,
    )


async def main() -> None:
    spec = AgentSpec.from_yaml((Path(__file__).parents[1] / "fixtures/library-chat.yaml").read_bytes())
    catalog = AgentCatalog(models={"desk": ("scripted", "chat")}, background_agents=["research"])
    store = MemoryStore()
    search = Pause()
    model = ScriptedProvider().script("chat", [
        Text("Open until six."),
        Call("start_task", {"instruction": "Find other editions."}), Text("Search started."),
        Call("delegate_task", {"agent": "reader", "task": "Check the title."}), Text("Atlas."),
    ])
    model.script("research", [Reply.text("Two editions.").pause_after(0, search)])
    model.script("reader", [Text("Atlas.")])
    async with asyncio.timeout(30), Runtime(
        store=store, model_providers=[model], catalog=catalog, agent_source=store.agents(),
        agents=[
            Agent("reader", model="scripted:reader"),
            Agent("research", model="scripted:research", collaboration=Collaboration()),
        ],
        agent_policy=lambda _, resources: resources["background_agent"] in (None, "research"),
        background_task_policy=authorize,
    ) as rt:
        validator = await rt.validator()
        checked = await validator.check(spec)
        published = await store.agents().create(checked, by="editor")
        assert published.revision == "1"

        async def ask(text: str) -> RunHandle:
            run = await rt.run("desk", spec.key, requested_by="visitor",
                               messages=[Message.user(text, author="visitor")])
            print((await run.wait()).text)
            return run

        first = await ask("Closing time?")
        assert (await agui.run_snapshot(rt, "desk", first.run_id))["definitionRevision"] == published.revision
        assert await first.launched_tasks("desk", by="visitor") == []
        try:
            launch = await ask("Look for other editions in the background.")
            await search.entered()
            [task] = await launch.launched_tasks("desk", by="visitor")
            origin = await task.origin(by="visitor")
            assert origin and origin.run == launch.run_ref
            await ask("Meanwhile, ask the reader to confirm the title.")
            assert not (await task.snapshot()).is_terminal()
        finally:
            search.release()
        assert (await task.wait()).result == "Two editions."
    model.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
