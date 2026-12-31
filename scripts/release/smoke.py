"""Run with an isolated interpreter and only the wheel installed."""

import asyncio
import sys
import sysconfig
from importlib.metadata import distribution
from pathlib import Path

if not __debug__:
    raise SystemExit("Run the smoke test without -O")
request, version = sys.argv[1:]
free_threaded = request.endswith("t")
assert sys.version_info[:2] == tuple(map(int, request.rstrip("t").split(".")))
assert bool(sysconfig.get_config_var("Py_GIL_DISABLED")) == free_threaded
assert sys._is_gil_enabled() == (not free_threaded)

import stonetread as st
from stonetread import _native
from stonetread.testing import Call, ScriptedProvider, Text

package = distribution("stonetread")
assert package.version == version and not package.requires
abi = {"3.14": "cp314-abi3", "3.14t": "cp314-cp314t", "3.15": "cp315-abi3", "3.15t": "cp315-abi3t"}[request]
assert f"Tag: {abi}-" in package.read_text("WHEEL")
root = Path(st.__file__).resolve().parent
assert root.is_relative_to(Path(sys.prefix).resolve())
assert Path(_native.__file__).resolve().parent == root
assert (root / "py.typed").exists() and (root / "_native.pyi").stat().st_size
assert (root / "_licenses/dependencies.txt").stat().st_size
assert (root / "_licenses/COPYRIGHT-library.html").stat().st_size
assert sys._is_gil_enabled() == (not free_threaded)


async def main():
    saved = []

    @st.tool(approval=st.Approval(remember="note:{team}", upto="thread"))
    def save(team: str) -> str:
        """Save a note."""
        saved.append(team)
        return team

    store = st.MemoryStore()
    agent = st.Agent("writer", model="scripted", tools=[save])
    assert agent.permissions()[0].mode == "approval"

    def runtime(model):
        return st.Runtime(
            store=store, agents=[agent], model_providers=[model], require_declared_permissions=True
        )

    by = "user:reader"
    model = ScriptedProvider([Call("save", {"team": "spring"})])
    async with runtime(model) as rt:
        run = await rt.run("room", "writer", requested_by=by)
        [question] = (await run.wait()).interrupts
        assert question.remember.key == "note:spring"
        assert question.remember.upto == "thread" and not saved
    model.assert_done()

    # Re-open the store in a new Runtime and resume the persisted approval.
    model = ScriptedProvider(
        [
            Text("saved"),
            Call("save", {"team": "spring"}),
            Text("reused"),
            Call("save", {"team": "spring"}),
            Text("declined"),
        ]
    )
    async with runtime(model) as rt:
        answer = st.Answer.approve(question.id, remember="thread")
        attached = rt.run_handle(run.run_ref)
        assert attached.status is None
        resumed = await attached.answer([answer], by=by)
        assert (await resumed.wait()).text == "saved"
        view = await attached.progress(by=by)
        assert isinstance(view, st.RunProgress) and view.origin == run.run_ref
        assert view.current.run_ref == resumed.run_ref and view.current.status == "succeeded"
        assert view.usage.input_tokens > 0
        assert saved == ["spring"]
        reused = await rt.run("room", "writer", requested_by=by)
        assert (await reused.wait()).text == "reused"
        [grant] = await rt.grants()
        await rt.revoke_grant(grant.id, by=by)
        assert not await rt.grants()
        run = await rt.run("room", "writer", requested_by=by)
        [again] = (await run.wait()).interrupts
        rejected = await run.answer([st.Answer.reject(again.id)], by=by)
        assert (await rejected.wait()).text == "declined"
        assert saved == ["spring", "spring"]
    model.assert_done()
    # Verify the wheel exposes the same delegated approval as the Rust archive.
    model = ScriptedProvider([Call("save", {"team": "summer"}), Text("saved by task")])
    writer = st.Agent("writer", model="scripted", tools=[save], collaboration=st.Collaboration())
    async with asyncio.timeout(30), st.Runtime(
        store=store, agents=[writer], model_providers=[model], delegated_approvals=True
    ) as rt:
        task = await rt.start_task("room", "writer", "Save a note", by=by, request_id="audit")
        [card] = await task.wait_for_questions(by=by)
        assert card.origin.task_id == task.id
        await rt.answer("room", [st.Answer.approve(card.id)], by=by)
        assert (await task.wait()).status == "completed"
        [call] = await task.tool_outcomes(by=by)
        assert call.status == "succeeded" and saved == ["spring", "spring", "summer"]
    model.assert_done()
    assert sys._is_gil_enabled() == (not free_threaded)


asyncio.run(main())
print(f"CPython {request}: installed stonetread {version}, resumed, reused, revoked and rejected")
