"""Request-scoped progress through the public Python SDK and both stores."""

import asyncio

import pytest

from stonetread import Agent, Answer, Author, MemoryStore, Message, RunProgress, RunRef, Runtime, tool
from stonetread.errors import RunNotFoundError, ThreadDeletedError
from stonetread.store import MysqlStore
from stonetread.testing import Call, ScriptedProvider, Text


async def approval_chain(store: MemoryStore | MysqlStore) -> None:
    owner = Author("user:visitor")
    reserved: list[str] = []

    @tool(approval=True)
    def reserve() -> str:
        """Reserve a kiln."""
        reserved.append("B")
        return "ok"

    turn: list[Call | Text] = [Call("reserve"), Call("reserve"), Text("done")]
    model = ScriptedProvider(turn * 2 + [Call("reserve")])
    agent = Agent("desk", model="scripted", tools=[reserve])
    async with asyncio.timeout(30), Runtime(store=store, agents=[agent], model_providers=[model]) as rt:
        for thread in ("same", None):
            original = RunRef(thread, "same")
            run = await rt.run(thread, "desk", threadless=thread is None, run_id=original.run_id,
                               requested_by=owner, messages=[Message.user("hold")])
            refs = [original]
            inputs = outputs = 0
            for _ in range(2):
                result = await run.wait()
                [question] = result.interrupts
                inputs += result.usage.input_tokens
                outputs += result.usage.output_tokens
                view = await rt.run_handle(original).progress(by=owner)
                assert isinstance(view, RunProgress)
                assert view.current.run_ref == run.run_ref and view.current.status == "interrupted"
                assert (view.usage.input_tokens, view.usage.output_tokens) == (inputs, outputs)
                run = await view.current.answer([Answer.approve(question.id)], by=owner)
                refs.append(run.run_ref)
            result = await run.wait()
            assert result.text == "done"
            inputs += result.usage.input_tokens
            outputs += result.usage.output_tokens
            missing = RunRef(None, "not-found")
            assert await rt.run_progress([]) == []
            states = await rt.run_progress([(original, owner), (missing, owner), (original, "user:other"), (original, owner.id)])
            first, absent, hidden, duplicate = states
            assert absent is None and hidden is None
            assert first and duplicate and first.current.run_ref == duplicate.current.run_ref == refs[-1]
            assert first.origin == duplicate.origin == original
            batch = await rt.run_handle(original).tool_results(by=owner)
            assert len(batch) == 2 and all(result and result.requested_by == owner for _, result in batch)
            with pytest.raises(RunNotFoundError):
                await rt.run_handle(original).tool_results(by="user:other")
            for ref in refs:
                handle = rt.run_handle(ref)
                assert handle.status is None
                with pytest.raises(RunNotFoundError):
                    await handle.progress(by="user:other")
                view = await handle.progress(by=owner.id)
                assert view.origin == original and view.agent == "desk"
                assert view.current.run_ref == refs[-1] and view.current.status == "succeeded"
                assert (view.usage.input_tokens, view.usage.output_tokens) == (inputs, outputs)
        stopped = await rt.run("same", "desk", requested_by=owner, messages=[Message.user("stop")])
        interrupted = await stopped.wait()
        assert len(interrupted.interrupts) == 1
        await rt.run_handle(stopped.run_ref).cancel()
        view = await stopped.progress(by=owner)
        assert view.current.status == "cancelled"
        assert await view.current.current_status() == "interrupted"
        assert view.usage == interrupted.usage
        await rt.archive_thread("same")
        assert (await stopped.progress(by=owner)).current.status == "cancelled"
        await rt.delete_thread("same")
        with pytest.raises((RunNotFoundError, ThreadDeletedError)):
            await stopped.progress(by=owner)
        with pytest.raises((RunNotFoundError, ThreadDeletedError)):
            await rt.run_handle(stopped.run_ref).current_status()
        assert (await rt.run_handle(RunRef(None, "same")).progress(by=owner)).current.status == "succeeded"
    assert reserved == ["B"] * 4
    model.assert_done()


@pytest.mark.asyncio
async def test_approvals_memory() -> None:
    await approval_chain(MemoryStore())


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_approvals_mysql(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    await approval_chain(store)
