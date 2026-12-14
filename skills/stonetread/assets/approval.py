"""Offline exercise. The CLI argument stands in for an authenticated person's answer."""

import asyncio
import sys

from stonetread import (
    Agent,
    Answer,
    Approval,
    MemoryStore,
    Message,
    Runtime,
    ToolContext,
    tool,
)
from stonetread.testing import Call, ScriptedProvider, Text


@tool(approval=Approval(remember="note.append.v1:{notebook}", upto="thread"))
def append_note(ctx: ToolContext, notebook: str, text: str) -> str:
    """Append a note to a notebook."""
    ctx.data["notes"].append((notebook, text))
    return "Saved"


async def main(approve: bool) -> None:
    notes: list[tuple[str, str]] = []

    model = ScriptedProvider(
        [
            Call("append_note", {"notebook": "garden", "text": "Water basil"}),
            Text("Done"),
        ]
    )
    agent = Agent("writer", model="scripted", tools=[append_note])
    async with Runtime(
        store=MemoryStore(),
        data={"notes": notes},
        agents=[agent],
        model_providers=[model],
        require_declared_permissions=True,
    ) as runtime:
        actor = "user:sam"
        run = await runtime.run(
            "room",
            "writer",
            requested_by=actor,
            messages=[Message.user("Save a reminder", author=actor)],
        )
        [question] = (await run.wait()).interrupts
        assert not notes
        answer = (
            Answer.approve(question.id, remember="thread")
            if approve
            else Answer.reject(question.id)
        )
        resumed = await runtime.answer(run, [answer], by=actor)
        assert (await resumed.wait()).outcome == "succeeded"
        grants = await runtime.grants()
        assert notes == ([("garden", "Water basil")] if approve else [])
        assert [g.key for g in grants] == (["note.append.v1:garden"] if approve else [])
        print(f"writes={len(notes)} grants={len(grants)}")
    model.assert_done()


if __name__ == "__main__":
    if sys.argv[1:] not in (["approve"], ["reject"]):
        raise SystemExit("Pass approve or reject")
    asyncio.run(main(sys.argv[1] == "approve"))
