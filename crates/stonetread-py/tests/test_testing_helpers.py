"""`stonetread.testing`: the twins of the facade's `testing_helpers.rs`, and the
scripted model's per-model scripts."""

from __future__ import annotations

import asyncio
from typing import Any

import pytest

from stonetread import (
    WorkerSettings,
    Agent,
    Answer,
    FinishedRun,
    PermissionDecision,
    MemoryStore,
    Message,
    Runtime,
    ToolContext,
    ToolError,
)
from stonetread.errors import AnswerNotAllowedError
from stonetread.mcp import ToolsetTool
from stonetread.testing import (
    Call,
    Reply,
    ScriptedProvider,
    ScriptedToolset,
    Text,
    observers_delivered,
    run_start,
    tool_context,
)


def notion(**options: Any) -> ScriptedToolset:
    return ScriptedToolset(
        "notion",
        tools={"create_page": "Notion에 페이지를 만든다"},
        results={"create_page": {"url": "https://notion.example/p/1"}},
        **options,
    )


def runtime(model: ScriptedProvider, toolset: ScriptedToolset) -> Runtime:
    agent = Agent("assistant", model="scripted", toolsets=[toolset])
    return Runtime(store=MemoryStore(), model_providers=[model], agents=[agent], worker=WorkerSettings(flush_interval=0.001))


async def ask(rt: Runtime) -> Any:
    return await (await rt.run("t-1", "assistant", messages=[Message.user("올려 줘", author="user:1")])).wait()


@pytest.mark.asyncio
async def test_scripted_toolset_lists_its_tools_and_records_calls() -> None:
    toolset = notion(gate=lambda tool, _arguments, ctx: PermissionDecision.open())
    model = ScriptedProvider([Call("notion__create_page", {"title": "회의록"}), Text("만들었습니다")])
    async with runtime(model, toolset) as rt:
        result = await ask(rt)
        assert result.text == "만들었습니다"
        assert model.requests[0].tool_names == ["notion__create_page"]
        assert [(c.tool, c.arguments) for c in toolset.calls] == [("create_page", {"title": "회의록"})]
        assert '{"url":"https://notion.example/p/1"}' in [m.text for m in model.requests[1].messages]
    assert model.remaining == 0
    assert model.overdrawn == 0


@pytest.mark.asyncio
async def test_scripted_toolset_without_a_gate_asks_every_call() -> None:
    toolset = notion()
    model = ScriptedProvider([Call("notion__create_page", {})])
    async with runtime(model, toolset) as rt:
        result = await ask(rt)
        assert result.interrupts[0].message == "Run notion__create_page?"
        assert toolset.calls == []
    assert model.remaining == 0
    assert model.overdrawn == 0


@pytest.mark.asyncio
async def test_scripted_toolset_owner_alone_may_approve() -> None:
    toolset = notion(account="jiyoung@example.com", account_owner="user:jiyoung")
    model = ScriptedProvider([Call("notion__create_page", {}), Text("만들었습니다")])
    async with runtime(model, toolset) as rt:
        asks = (await ask(rt)).interrupts
        with pytest.raises(AnswerNotAllowedError):
            await rt.answer("t-1", [Answer.approve(asks[0].id)], by="user:1")
        result = await (await rt.answer("t-1", [Answer.approve(asks[0].id)], by="user:jiyoung")).wait()
        assert result.text == "만들었습니다"
        assert len(toolset.calls) == 1
    assert model.remaining == 0
    assert model.overdrawn == 0


@pytest.mark.asyncio
async def test_scripted_toolset_gate_reads_the_tool() -> None:
    seen: list[ToolsetTool] = []

    def gate(tool: ToolsetTool, arguments: dict[str, object], ctx: ToolContext) -> PermissionDecision:
        assert arguments == {"project": "dev"}
        seen.append(tool)
        return PermissionDecision.deny(f"{tool.name}은 막았다")

    toolset = notion(gate=gate, idempotent=["create_page"])
    model = ScriptedProvider([Call("notion__create_page", {"project": "dev"}), Text("못 만들었습니다")])
    async with runtime(model, toolset) as rt:
        await ask(rt)
        assert any("create_page은 막았다" in m.text for m in model.requests[1].messages)
    assert [(t.name, t.description, t.is_idempotent) for t in seen] == [("create_page", "Notion에 페이지를 만든다", True)]
    assert toolset.calls == []
    assert model.remaining == 0


def test_tool_context_builds_a_context_with_data_and_who_asked() -> None:
    ctx = tool_context(
        "assistant", thread="t-1", run="r-1", tool_call="c-1", requested_by="user:1", approved_by="user:2",
        input={"env": "staging"}, data={"limit": 7},
    )
    assert (ctx.thread_id, ctx.run_id, ctx.tool_call_id, ctx.agent) == ("t-1", "r-1", "c-1", "assistant")
    assert (ctx.requested_by, ctx.approved_by) == ("user:1", "user:2")
    assert ctx.input == {"env": "staging"}
    assert ctx.data["limit"] == 7
    with pytest.raises(KeyError):
        ctx.data["missing"]
    with pytest.raises(TypeError):
        ctx.data["limit"] = 8  # type: ignore[index]  # read-only
    assert not ctx.is_cancelled
    plain = tool_context("assistant")
    assert plain.requested_by is None and plain.approved_by is None and plain.input is None
    assert dict(plain.data) == {}
    assert plain.thread_id != tool_context("assistant").thread_id


@pytest.mark.asyncio
async def test_a_tool_context_has_no_host_so_post_question_is_a_tool_error() -> None:
    with pytest.raises(ToolError, match="no host"):
        await tool_context("assistant").post_question("보낼까요?")


def test_run_start_has_attempt_one_and_nobody_who_asked() -> None:
    start = run_start("instance:aa", "t-1")
    assert (start.thread_id, start.agent, start.attempt, start.requested_by) == ("t-1", "instance:aa", 1, None)
    assert start.run_id != run_start("instance:aa", "t-1").run_id


@pytest.mark.asyncio
async def test_observers_delivered_waits_for_a_held_observer() -> None:
    entered, release = asyncio.Event(), asyncio.Event()

    async def held(runtime: Runtime, run: FinishedRun) -> None:
        entered.set()
        await release.wait()

    model = ScriptedProvider([Text("끝")])
    rt = Runtime(
        store=MemoryStore(), model_providers=[model], agents=[Agent("a", model="scripted")],
        observers={"held": held}, worker=WorkerSettings(flush_interval=0.001),
    )
    async with rt:
        await (await rt.run("t-1", "a", messages=[Message.user("해 줘", author="user:1")])).wait()
        await asyncio.wait_for(entered.wait(), 5)
        with pytest.raises(TimeoutError):
            await asyncio.wait_for(observers_delivered(rt), 0.05)  # the held observer is not delivered yet
        release.set()
        await asyncio.wait_for(observers_delivered(rt), 5)
    assert model.remaining == 0


# ---- Python only: the scripts ----


@pytest.mark.asyncio
async def test_a_per_model_script_reaches_only_its_agent() -> None:
    model = ScriptedProvider().script("a", [Text("에이")]).script("b", [Text("비"), Text("비2")])
    agents = [Agent("a", model="scripted:a"), Agent("b", model="scripted:b")]
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=agents, worker=WorkerSettings(flush_interval=0.001)) as rt:
        b = await (await rt.run("t-b", "b", messages=[Message.user("하나", author="user:1")])).wait()
        a = await (await rt.run("t-a", "a", messages=[Message.user("둘", author="user:1")])).wait()
        b2 = await (await rt.run("t-b", "b", messages=[Message.user("셋", author="user:1")])).wait()
    assert (a.text, b.text, b2.text) == ("에이", "비", "비2")
    assert len(model.requests_for("a")) == 1 and len(model.requests_for("b")) == 2
    assert len(model.requests) == 3
    assert model.remaining == 0
    assert model.overdrawn == 0


@pytest.mark.asyncio
async def test_a_reply_queued_after_start_is_the_next_one_taken() -> None:
    model = ScriptedProvider([Text("첫째")])
    agents = [Agent("a", model="scripted"), Agent("b", model="scripted:b")]
    async with Runtime(store=MemoryStore(), model_providers=[model], agents=agents, worker=WorkerSettings(flush_interval=0.001)) as rt:
        assert (await (await rt.run("t-1", "a", messages=[Message.user("1", author="user:1")])).wait()).text == "첫째"
        model.queue(Reply(Text("둘째"), reasoning="생각"))
        model.queue_for("b", Text("비"))
        assert (await (await rt.run("t-1", "a", messages=[Message.user("2", author="user:1")])).wait()).text == "둘째"
        assert (await (await rt.run("t-2", "b", messages=[Message.user("3", author="user:1")])).wait()).text == "비"
    assert model.remaining == 0
    assert model.overdrawn == 0


def test_remaining_counts_every_script() -> None:
    model = ScriptedProvider([Text("a")]).script("x", [Text("b"), Text("c")])
    assert model.remaining == 3
    model.queue_for("y", Call("tool", {}))
    assert model.remaining == 4


@pytest.mark.asyncio
async def test_overdrawn_counts_requests_that_found_their_script_empty() -> None:
    model = ScriptedProvider()
    async with Runtime(
        store=MemoryStore(), model_providers=[model], agents=[Agent("a", model="scripted")], worker=WorkerSettings(flush_interval=0.001)
    ) as rt:
        result = await (await rt.run("t-1", "a", messages=[Message.user("안녕", author="user:1")])).wait()
    assert result.outcome == "failed"
    assert model.overdrawn == 1


def test_a_call_with_str_arguments_must_be_its_replys_only_part() -> None:
    ScriptedProvider([Call("tool", "{not json")])  # alone: fine
    with pytest.raises(TypeError, match="must be its reply's only part"):
        ScriptedProvider([Reply(Call("tool", "{not json"), Text("끝"))])
    with pytest.raises(TypeError, match="a script item is a Text, FileRef, Call or Reply, not str"):
        ScriptedProvider(["보냈습니다"])  # type: ignore[list-item]


def test_assert_done_lists_left_over_replies_empty_scripts_and_unoffered_tools() -> None:
    model = ScriptedProvider([Text("a"), Text("b")]).script("x", [Text("c")])
    with pytest.raises(AssertionError) as caught:
        model.assert_done()
    assert str(caught.value) == (
        "the scripted model was not used as scripted:\n"
        "- 2 replies of the default script were not taken\n"
        "- 1 replies of the script of `x` were not taken"
    )


@pytest.mark.asyncio
async def test_assert_done_names_an_empty_script_and_a_tool_that_was_not_offered() -> None:
    model = ScriptedProvider([Call("no_such_tool", {})])
    async with Runtime(
        store=MemoryStore(), model_providers=[model], agents=[Agent("a", model="scripted")], worker=WorkerSettings(flush_interval=0.001)
    ) as rt:
        await (await rt.run("t-1", "a", messages=[Message.user("해 줘", author="user:1")])).wait()
    with pytest.raises(AssertionError) as caught:
        model.assert_done()
    text = str(caught.value)
    assert text.startswith("the scripted model was not used as scripted:\n- ")
    assert "no_such_tool" in text  # a call to a tool its request did not offer
    assert "was asked for reply 2, but its script has 1" in text  # then the script ran out


@pytest.mark.asyncio
async def test_a_call_of_a_tool_the_request_did_not_offer_fails_assert_done_unless_allowed() -> None:
    for allowed in (False, True):
        model = ScriptedProvider([Call("no_such_tool", {}, allow_unoffered=allowed), Text("끝")])
        async with Runtime(
            store=MemoryStore(), model_providers=[model], agents=[Agent("a", model="scripted")], worker=WorkerSettings(flush_interval=0.001)
        ) as rt:
            await (await rt.run("t-1", "a", messages=[Message.user("해 줘", author="user:1")])).wait()
        if allowed:
            model.assert_done()
        else:
            with pytest.raises(AssertionError, match="no_such_tool"):
                model.assert_done()


@pytest.mark.asyncio
async def test_scripted_policy_uses_the_validated_arguments() -> None:
    toolset = notion(policy={
        "default": {"closed": "no"},
        "approval": [{"tools": ["create_page"], "remember": {"key": "write:{project}"}}],
    })
    model = ScriptedProvider([Call("notion__create_page", {"project": "demo"})])
    async with runtime(model, toolset) as rt:
        [question] = (await ask(rt)).interrupts
        assert question.remember is not None
        assert question.remember.key == "write:demo"
        assert question.remember.upto == "thread"
        assert toolset.calls == []
    model.assert_done()
