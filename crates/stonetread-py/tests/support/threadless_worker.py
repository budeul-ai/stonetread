"""Two independent workers for the MySQL crash and takeover test."""

from __future__ import annotations

import asyncio
import os
import signal
import sys
from pathlib import Path

from stonetread import Agent, Message, RunRef, Runtime, ToolContext, tool, WorkerSettings, agui
from stonetread.store import MysqlStore
from stonetread.testing import Call, Pause, Reply, ScriptedProvider, Text


async def main(mode: str, publications: Path) -> None:
    @tool(idempotent=False)
    def publish(ctx: ToolContext) -> str:
        """Publish this wiki revision."""
        assert ctx.thread_id is None
        with publications.open("a", encoding="utf-8") as history:
            history.write(f"{ctx.run_id}\n")
        return "published revision 4"

    pause = Pause()
    model = ScriptedProvider(
        [Call("publish", {}), Reply.text("incomplete").pause_after(0, pause)]
        if mode == "original" else [Text("recovered draft")]
    )
    store = MysqlStore(os.environ["TEST_DATABASE"])
    async with Runtime(
        store=store, agents=[Agent("writer", model="scripted", tools=[publish])], model_providers=[model],
        worker=WorkerSettings(name=mode, lease_duration=2.0, flush_interval=0.01), handle_signals=False,
    ) as runtime:
        if mode == "successor":
            attached = runtime.run_handle(RunRef(None, "revision-4"))
            assert attached.run_ref == RunRef(None, "revision-4")
        # On the successor, this also retries admission after the caller lost its first receipt.
        run = await runtime.run(agent="writer", threadless=True, messages=[Message.user("review source")],
                                run_id="revision-4")
        if mode == "original":
            await pause.entered()  # The next model step can already read the committed tool result.
            assert [m.text for m in model.requests[-1].messages if m.role == "tool"] == ["published revision 4"]
            print("tool result committed", flush=True)
            os.kill(os.getpid(), signal.SIGKILL)
        else:
            result = await asyncio.wait_for(run.wait(), timeout=40)
            assert (result.outcome, result.text) == ("succeeded", "recovered draft"), result
            assert len(model.requests) == 1
            assert [m.text for m in model.requests[0].messages if m.role == "tool"] == ["published revision 4"]
            model.assert_done()
            assert (await agui.snapshot(runtime, "revision-4"))["messages"] == []


if __name__ == "__main__":
    asyncio.run(main(sys.argv[1], Path(sys.argv[2])))
