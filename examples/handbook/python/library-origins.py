"""Two reading rooms share one display. Resolve the original request after reopening the store."""

import asyncio

from stonetread import Agent, Collaboration, MemoryStore, Message, RunStart, Runtime, Skill
from stonetread.task import BackgroundRequest, BackgroundStart
from stonetread.testing import Call, Pause, Reply, ScriptedProvider, Text


def authorize(request: BackgroundRequest) -> BackgroundStart | None:
    origin = request.origin
    room = origin.run.thread_id
    if request.action != "start" or request.requested_by != "patron" or room not in {"east", "west"}:
        return None
    if origin.launcher != "desk" or origin.lead != "search" or origin.source is None:
        return None
    # The application owns the assignment and scope, independent of the model's proposed text.
    return BackgroundStart(
        "display", f"index-{room}", request_id=f"{room}-{origin.source.message_id}",
        instruction=f"Check the public {room} catalog only.", skills=["public"], task_timeout=60,
    )


def resolve(start: RunStart) -> Agent:
    if start.agent not in {"index-east", "index-west"} or start.requested_by != "patron":
        raise PermissionError("Unknown assignment")
    return Agent(start.agent, model=f"scripted:{start.agent}", skills=[Skill("public", "Catalog", "Public titles only.")])


async def main() -> None:
    store, pause = MemoryStore(), Pause()
    launch = Call("start_task", {"instruction": "Search the catalog."})
    model = ScriptedProvider().script("desk", [launch, Text("Started"), launch, Text("Started")])
    model.script("index-east", [Reply.text("East edition").pause_after(0, pause)])
    model.script("index-west", [Text("West edition")])

    def worker() -> Runtime:
        return Runtime(
            store=store, model_providers=[model], agent_resolver=resolve,
            agents=[Agent("desk", model="scripted:desk", background_agent="search")],
            background_task_policy=authorize,
            task_lead_policy=lambda room, key, by: (
                Collaboration(max_tasks=1) if room == "display" and key in {"index-east", "index-west"}
                and by == "patron" else None
            ),
        )

    async with asyncio.timeout(30), worker() as runtime:
        tasks = []
        try:
            for room in ("east", "west"):
                question = Message.user("Any editions?", id="visit", author="patron")
                run = await runtime.run(room, "desk", requested_by="patron", messages=[question])
                assert (await run.wait()).text == "Started"
                [task] = await run.launched_tasks("display", by="patron")
                tasks.append(task)
            await pause.entered()
            assert (await tasks[1].wait()).status == "completed"
            assert not (await tasks[0].snapshot()).is_terminal()
        finally:
            pause.release()
        assert (await tasks[0].wait()).status == "completed"

    async with worker() as runtime:
        # The host checks the viewer's current memberships before displaying status.
        memberships = {"patron": {"display", "east", "west"}}
        visible = memberships["patron"]
        for old in reversed(tasks):
            if old.thread_id not in visible:
                continue
            task = await runtime.task_handle("display", old.id)
            origin = await task.origin(by="patron")
            assert origin and origin.source
            if origin.request.thread_id not in visible:
                continue
            [same] = await runtime.run_handle(origin.request).launched_tasks("display", by="patron")
            assert same.id == task.id
            print(origin.request.thread_id, origin.source.message_id, (await task.snapshot()).status)
    model.assert_done()


if __name__ == "__main__":
    asyncio.run(main())
