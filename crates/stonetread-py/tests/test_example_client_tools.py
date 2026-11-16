"""examples/client-tools.md: both Python blocks and the page's claims.

Block 1, the run handler that keeps only the screen's tools, is `app/server_client_tools.py`; it is
served on its own app (its route path is server.md's) with the server tests' lifespan, and
`test_the_client_tools_handler_keeps_only_the_screen_tools` checks it through HTTP. Block 2 uses
names the page assumes (`runtime`, `thread`): it is the body of `client_tools_block_2`, unchanged.

Rust only (they move the clock): the client tool clock stopped while an interrupt is open, and a
client tool call that expires after `client_tool_timeout`.
"""

from __future__ import annotations

import asyncio
from collections.abc import AsyncIterator, Mapping
from contextlib import asynccontextmanager
from dataclasses import dataclass
from typing import Any

import pytest

from app import server_client_tools
from stonetread import (
    Agent,
    ClientToolResult,
    MemoryStore,
    Message,
    RunHandle,
    Runtime,
    Tool,
    ToolCallNotFoundError,
)
from stonetread.testing import Call, Reply, ScriptedProvider, Text
from support.wait import wait_idle
from test_example_server import body, frames, server, user_message


async def client_tools_block_2(runtime: Runtime, thread: str) -> None:
    # ---- examples/client-tools.md block 2 (lines 225-248) ----
    open_page = {
        "name": "open_page",
        "description": "앱의 화면을 연다",
        "parameters": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]},
    }

    run = await runtime.run(
        thread,
        "instance:nodeul",
        messages=[Message.user("봄 행사 프로젝트 열어 줘", author="user:1")],
        client_tools=[open_page],
        requested_by="user:1",
    )

    # run은 성공으로 끝나고, 결과를 기다리는 호출이 남는다.
    result = await run.wait()
    assert result.outcome == "succeeded"
    call = result.client_tool_calls[0]
    assert call.name == "open_page"

    # 브라우저 대신 결과를 넘긴다. nodeul의 run이 줄에 서고, 그 handle이 돌아온다.
    [next_run] = await runtime.submit_tool_results(thread, [ClientToolResult(call.id, "봄 행사 프로젝트 화면을 열었다")])
    result = await next_run.wait()
    print(result.text)   # "봄 행사 프로젝트를 열었습니다."
    # ---- end of examples/client-tools.md block 2 ----


def approval_tool(name: str) -> Tool:
    """A tool that asks every call."""

    async def done(ctx: Any, arguments: Any) -> str:
        return "done"

    return Tool.function(name, "Does something that needs approval.", {"type": "object"}, done, approval=True)


def client_tool(name: str) -> dict[str, Any]:
    """A tool the screen offers."""
    return {"name": name, "description": "Picks something on the screen.", "parameters": {"type": "object"}}


def request(thread: str, messages: list[Any], resume: list[Any], tools: list[Any]) -> dict[str, Any]:
    """An AG-UI request body for `thread`, as a dict."""
    return {
        "threadId": thread, "runId": "client-run", "state": {}, "messages": messages,
        "tools": tools, "context": [], "forwardedProps": {}, "resume": resume,
    }


@dataclass
class Setup:
    model: ScriptedProvider
    runtime: Runtime

    async def opened(self, thread: str) -> tuple[RunHandle, str]:
        """A run that calls the screen's `open_page`; its handle and the call's id."""
        run = await self.runtime.run(
            thread,
            "instance:nodeul",
            messages=[Message.user("봄 행사 열어 줘", author="user:1")],
            client_tools=[client_tool("open_page")],
        )
        result = await run.wait()
        assert result.outcome == "succeeded", result
        return run, result.client_tool_calls[0].id

    def told(self, i: int) -> str:
        return "\n".join(m.text for m in self.model.requests[i].messages)


@asynccontextmanager
async def setup(*script: Text | Call | Reply) -> AsyncIterator[Setup]:
    """`instance:nodeul` with an approval tool `send`."""
    model = ScriptedProvider(script)
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        agents=[Agent("instance:nodeul", model="scripted", tools=[approval_tool("send")])],
        flush_interval=0.001,
    ) as runtime:
        yield Setup(model, runtime)
    assert model.remaining == 0
    assert model.overdrawn == 0


def opens() -> Call:
    return Call("open_page", {"path": "/projects/spring"})


@pytest.mark.asyncio
async def test_the_browserless_flow_of_the_page(capsys: pytest.CaptureFixture[str]) -> None:
    async with setup(opens(), Text("봄 행사 프로젝트를 열었습니다.")) as s:
        await client_tools_block_2(s.runtime, "t-1")
        assert "봄 행사 프로젝트 화면을 열었다" in s.told(1)
    assert capsys.readouterr().out == "봄 행사 프로젝트를 열었습니다.\n"


@pytest.mark.asyncio
async def test_the_run_request_stream_ends_when_the_thread_waits_for_the_client() -> None:
    async with setup(opens()) as s:
        frames_ = s.runtime.subscribe("t-1", until_idle=True)
        await s.opened("t-1")

        async def last() -> Mapping[str, Any] | None:
            ended_with = None
            async for frame in frames_:
                ended_with = frame.event
            return ended_with

        ended_with = await asyncio.wait_for(last(), 5)
        assert ended_with is not None and ended_with["type"] == "RUN_FINISHED", ended_with
        # The call waits for the screen.
        pending = (await s.runtime.snapshot("t-1"))["pending_questions"]
        assert [q["kind"] for q in pending] == ["client_tool"], pending


@pytest.mark.asyncio
async def test_a_tool_message_in_the_next_request_carries_the_run_on() -> None:
    async with setup(opens(), Text("열었습니다")) as s:
        _, call = await s.opened("t-1")
        received = await s.runtime.receive(
            "t-1",
            request("t-1", [{"id": "res-1", "role": "tool", "toolCallId": call, "content": "열었다"}], [], []),
            by="user:1",
        )
        assert received.messages == []
        assert len(received.continued) == 1
        assert (await received.continued[0].wait()).text == "열었습니다"
        # The result is stored under the screen's id for its tool message.
        assert any(m.id == "res-1" for m in await s.runtime.stored_messages("t-1"))


@pytest.mark.asyncio
async def test_a_second_result_for_one_call_is_ignored() -> None:
    async with setup(opens(), Text("열었습니다")) as s:
        _, call = await s.opened("t-1")
        first = await s.runtime.submit_tool_results("t-1", [ClientToolResult(call, "처음")])
        await first[0].wait()
        again = await s.runtime.submit_tool_results("t-1", [ClientToolResult(call, "다시")])
        assert again == [], "nothing carries on"
        assert "처음" in s.told(1) and "다시" not in s.told(1)


@pytest.mark.asyncio
async def test_a_result_for_an_unknown_call_is_tool_call_not_found() -> None:
    async with setup(opens()) as s:
        await s.opened("t-1")
        with pytest.raises(ToolCallNotFoundError):
            await s.runtime.submit_tool_results("t-1", [ClientToolResult("no-such-call", "열었다")])


@pytest.mark.asyncio
async def test_an_approval_and_a_client_tool_in_one_step_carry_on_in_one_run() -> None:
    async with setup(Reply(Call("send", {}), Call("open_page", {"path": "/"})), Text("보내고 열었습니다")) as s:
        run = await s.runtime.run(
            "t-1",
            "instance:nodeul",
            messages=[Message.user("보내고 열어 줘", author="user:1")],
            client_tools=[client_tool("open_page")],
        )
        result = await run.wait()
        assert result.outcome == "interrupted", result
        call = result.client_tool_calls[0].id
        # CopilotKit sends both in one request.
        received = await s.runtime.receive(
            "t-1",
            request(
                "t-1",
                [{"id": "res-1", "role": "tool", "toolCallId": call, "content": "열었다"}],
                [{"interruptId": result.interrupts[0].id, "status": "resolved", "payload": {"approved": True}}],
                [],
            ),
            by="user:1",
        )
        assert len(received.continued) == 1, "one run carries both on"
        assert (await received.continued[0].wait()).text == "보내고 열었습니다"


@pytest.mark.asyncio
async def test_cancel_closes_a_waiting_client_tool_call() -> None:
    async with setup(opens()) as s:
        run, call = await s.opened("t-1")
        await s.runtime.cancel(run)
        assert (await s.runtime.snapshot("t-1"))["pending_questions"] == []
        # A result after the stop queues nothing (review-store A.3).
        handles = await s.runtime.submit_tool_results("t-1", [ClientToolResult(call, "늦었다")])
        assert handles == []
        await wait_idle(s.runtime, "t-1")


@pytest.mark.asyncio
async def test_the_client_tools_handler_keeps_only_the_screen_tools() -> None:
    model = ScriptedProvider([Text("도구 없이 답합니다")]).script("nodeul", [Text("화면을 열 수 있습니다")])
    tools = [
        {"name": "open_page", "description": "앱의 화면을 연다", "parameters": {"type": "object"}},
        {"name": "show_message", "description": "알림을 띄운다", "parameters": {"type": "object"}},
        {"name": "delete_everything", "description": "모두 지운다", "parameters": {"type": "object"}},
    ]
    async with server(model, app=server_client_tools.app) as s:
        request_t3 = body("t3", [user_message("u1", "봄 행사 열어 줘")], [])
        request_t3["tools"] = tools
        frames(await s.post("/threads/t3/runs", "user:1", request_t3))
        names = model.requests_for("nodeul")[0].tool_names
        assert "open_page" in names and "show_message" in names, names
        assert "delete_everything" not in names, names

        # In a thread that is not the assistant's, no screen tool at all.
        request_t1 = body("t1", [user_message("u2", "열어 줘")], [])
        request_t1["tools"] = tools
        frames(await s.post("/threads/t1/runs", "user:1", request_t1))
        assert "open_page" not in model.requests[-1].tool_names, model.requests[-1].tool_names
