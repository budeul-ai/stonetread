"""Payload access is explicit, tied to the original call and verified by Rust."""
from __future__ import annotations

import asyncio
from dataclasses import replace

import pytest
from stonetread import (
    WorkerSettings,
    Agent,
    Answer,
    ClientToolResult,
    Collaboration,
    MemoryStore,
    Message,
    RunRef,
    Runtime,
    tool,
)
from stonetread.dispatch import DispatchPlan
from stonetread.errors import (
    InvalidArgumentError,
    RunNotFoundError,
    ThreadDeletedError,
    ToolOutcomeUnknown,
)
from stonetread.testing import Call, Reply, ScriptedProvider, Text


@pytest.mark.asyncio
async def test_task_results_follow_approval_and_survive_restart() -> None:
    staged: list[str] = []

    @tool(approval=True, effect="external_change")
    def stage(copy: str) -> str:
        """Stage one requested copy."""
        staged.append(copy)
        return "private-bin"

    model = ScriptedProvider([
        Reply(Call("stage", {"copy": "private-copy"}), Call("stage", {"copy": "other"})),
        Text("Handled"),
    ])
    store = MemoryStore()
    owner = "user:staff"

    def host() -> Runtime:
        return Runtime(
            store=store, agents=[Agent("shelf", model="scripted", tools=[stage], collaboration=Collaboration())],
            model_providers=[model], delegated_approvals=True, worker=WorkerSettings(flush_interval=0.002),
        )

    async with asyncio.timeout(30), host() as rt:
        task = await rt.start_task(
            "library", "shelf", "Collect", by=owner, request_id="hold", agent_instance="desk-east",
        )
        questions = await task.wait_for_questions(by=owner)
        assert questions and len(questions) == 2
        pending = (await task.tool_outcomes(by=owner))[0]
        assert await task.tool_result(pending, by=owner) is None
        await rt.answer("library", [
            Answer.approve(q.id) if "private-copy" in (q.arguments or "") else Answer.reject(q.id)
            for q in questions
        ], by=owner)
        await task.wait()
        calls = await task.tool_outcomes(by=owner)
        yes = next(c for c in calls if c.status == "succeeded")
        no = next(c for c in calls if c.status == "rejected")
        assert await task.tool_result(no, by=owner) is None
        assert await task.tool_dispatch(no, by=owner) is None
        with pytest.raises(InvalidArgumentError):
            await task.tool_dispatch(pending, by=owner)
        sent = await task.tool_dispatch(yes, by=owner)
        assert sent and sent.allowed_by == "approval" and sent.approved_by == owner
        assert "private-copy" in sent.arguments and "private-copy" not in repr(sent)
        assert sent.connection is None and sent.target is None
        assert sent.grant_id is None and sent.retries == 0
        assert await task.tool_result(replace(yes, tool="forged"), by=owner) is None
        with pytest.raises(InvalidArgumentError):
            await task.tool_result(yes, by="user:other")
        result = await task.tool_result(yes, by=owner)
        assert result and result.content == "private-bin" and "private-copy" in result.arguments
        assert result.approved_by == owner and result.allowed_by == "approval"
        assert result.agent_instance == "desk-east" and result.requested_by == owner
        assert result.connection is None and result.target is None
        with pytest.raises(InvalidArgumentError):
            await task.tool_results(by="user:other")
        bundle = await task.tool_results(by=owner)
        assert len(bundle) == 2
        [found] = [proof for _, proof in bundle if proof is not None]
        assert found.reference == result.reference
        assert all(proof is None for call, proof in bundle if call.status == "rejected")
        assert "private-bin" not in repr(bundle)
        pointer = result.reference
        assert pointer.result_run_id and pointer.result_run_id != pointer.run.run_id
        for secret in ["private-copy", "private-bin"]:
            assert secret not in repr((calls, result, pointer, result.call))

    async with asyncio.timeout(30), host() as rt:
        ref = pointer.run
        original = rt.run_handle(ref)
        await rt.archive_thread("library")
        saved = await pointer.resolve(original, by=owner)
        assert saved and saved.content == "private-bin"
        assert saved.call == await original.tool_call(pointer.tool_call_id)
        assert await replace(pointer, revision="changed").resolve(original, by=owner) is None
        links = await original.relations()
        assert links.ancestors(pointer.result_run_id) == [pointer.result_run_id, ref.run_id]
        assert set(links.downstream([ref.run_id])) == {pointer.result_run_id, ref.run_id}
        with pytest.raises(InvalidArgumentError):
            await pointer.resolve(original, by="user:other")
        await rt.delete_thread("library")
        with pytest.raises((RunNotFoundError, ThreadDeletedError)):
            await original.relations()
        assert staged == ["private-copy"]
    model.assert_done()


@pytest.mark.asyncio
async def test_unknown_is_not_a_successful_response() -> None:
    @tool(effect="external_change")
    def notify() -> str:
        """Notify the reader."""
        raise ToolOutcomeUnknown("receipt unavailable")

    model = ScriptedProvider([Call("notify"), Text("Check")])
    owner = "user:staff"
    async with asyncio.timeout(30), Runtime(
        store=MemoryStore(), agents=[Agent("shelf", model="scripted", tools=[notify], collaboration=Collaboration())],
        model_providers=[model],
    ) as rt:
        task = await rt.start_task("library", "shelf", "Notify", by=owner, request_id="notice")
        await task.wait()
        [call] = await task.tool_outcomes(by=owner)
        assert call.reason == "result_unknown" and await task.tool_result(call, by=owner) is None
        [(metadata, unknown)] = await task.tool_results(by=owner)
        assert metadata.reason == "result_unknown" and unknown is None
        lost = await task.tool_dispatch(call, by=owner)
        assert lost and lost.allowed_by == "gate" and lost.approved_by is None
    model.assert_done()


@pytest.mark.asyncio
async def test_client_answers_are_external_but_their_carriers_are_related() -> None:
    model = ScriptedProvider([Call("scan"), Text("Received")])
    async with asyncio.timeout(30), Runtime(
        store=MemoryStore(), agents=[Agent("desk", model="scripted")], model_providers=[model],
    ) as rt:
        scan = await rt.run("library", "desk", messages=[Message.user("Read")], client_tools=[
            {"name": "scan", "description": "Scan copy", "parameters": {"type": "object"}},
        ])
        [action] = (await scan.wait()).client_tool_calls
        assert await scan.tool_result(action.id) is None
        [carrier] = await rt.submit_tool_results("library", [ClientToolResult(action.id, "B-104")])
        await carrier.wait()
        result = await scan.tool_result(action.id)
        assert result and result.call.runs_on == "client" and result.content == "B-104"
        assert result.reference.result_run_id is None
        assert await carrier.tool_call(action.id) is None
        assert (await scan.relations()).ancestors(carrier.run_id) == [carrier.run_id, scan.run_id]
    model.assert_done()


@pytest.mark.asyncio
async def test_dispatch_peers_are_not_continuation_ancestors() -> None:
    model = ScriptedProvider([Text("Located"), Text("Ready")])
    async with asyncio.timeout(30), Runtime(
        store=MemoryStore(), agents=[Agent("shelf", model="scripted"), Agent("desk", model="scripted")],
        model_providers=[model],
    ) as rt:
        job = await rt.dispatch("library", Message.user("Check", id="hold", author="user:staff"),
                                plan=DispatchPlan.start("shelf").then_on_success("desk"))
        a, b = (await job.wait()).steps
        assert a.run_id and b.run_id
        links = await rt.run_handle(RunRef("library", a.run_id)).relations()
        assert links.dispatch_id(a.run_id) == "hold"
        assert set(links.downstream([b.run_id])) == {a.run_id, b.run_id}
        assert links.ancestors(b.run_id) == [b.run_id]
    model.assert_done()
