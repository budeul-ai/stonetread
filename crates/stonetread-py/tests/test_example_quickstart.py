"""examples/quickstart.md: both Python blocks, placed as written, and the page's claims.

Block 1 is at module level, in two parts: its last line, `asyncio.run(main())`, would run at
import, so it is under an added `if __name__ == "__main__":` (brief 5.3 rule 3). The tests run `main()`
with the name `qwen_cloud` bound to a scripted model (the page needs a live model; brief 5.3
rule 4); no line of `main` changes.
"""

import pytest

import stonetread
from stonetread import Frame, Runtime
from stonetread.testing import Call, ScriptedProvider, Text

# ---- examples/quickstart.md block 1, part (lines 52-80) ----
import asyncio
from stonetread import Agent, MemoryStore, Message, Runtime, qwen_cloud, tool


@tool
async def weather(city: str) -> str:
    """도시의 지금 날씨를 알려 준다."""
    return f"{city}: 맑음, 12도"


async def main() -> None:
    agent = Agent(
        "assistant",
        model="qwen3.7-plus",
        instructions="너는 짧고 정확하게 답하는 조수다.",
        tools=[weather],
    )

    async with Runtime(
        store=MemoryStore(),
        model_providers=[qwen_cloud()],
        agents=[agent],
    ) as runtime:
        thread = "thread-1"
        run = await runtime.run(thread, "assistant", messages=[Message.user("서울 날씨 어때?")])

        result = await run.wait()
        print(result.text)

# ---- end of examples/quickstart.md block 1 ----


if __name__ == "__main__":  # added: the page's last line would run at import (brief 5.3 rule 3)
    # ---- examples/quickstart.md block 1, part (lines 82-82) ----
    asyncio.run(main())
    # ---- end of examples/quickstart.md block 1 ----


async def quickstart_block_2(runtime: Runtime, thread: str) -> None:
    # ---- examples/quickstart.md block 2 (lines 120-131) ----
    frames = runtime.subscribe(thread, beginning=True, until_idle=True)
    await runtime.run(thread, "assistant", messages=[Message.user("서울 날씨 어때?")])

    async for frame in frames:
        event = frame.event  # AG-UI 이벤트 dict. frame.seq는 순번이고, 따라잡기 이벤트에는 없다(None).
        match event["type"]:
            case "TEXT_MESSAGE_CONTENT":
                print(event["delta"], end="", flush=True)
            case "TOOL_CALL_START":
                print(f"\n[도구: {event['toolCallName']}]")
            case "RUN_FINISHED":
                print()
    # ---- end of examples/quickstart.md block 2 ----


ANSWER = "서울은 맑고 12도입니다."


def scripted() -> ScriptedProvider:
    """The model of the page's run: it calls `weather`, then answers."""
    return ScriptedProvider([Call("weather", {"city": "서울"}), Text(ANSWER)])


def quickstart_runtime(model: ScriptedProvider) -> Runtime:
    """The Runtime of `main()`, with the scripted model in place of `qwen_cloud()` (the only
    provider, so "qwen3.7-plus" resolves to it)."""
    agent = Agent(
        "assistant",
        model="qwen3.7-plus",
        instructions="너는 짧고 정확하게 답하는 조수다.",
        tools=[weather],
    )
    return Runtime(store=MemoryStore(), model_providers=[model], agents=[agent], flush_interval=0.001)


@pytest.mark.asyncio
async def test_quickstart_runs_with_a_scripted_model(
    monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    model = scripted()
    monkeypatch.setitem(globals(), "qwen_cloud", lambda: model)

    await main()

    assert capsys.readouterr().out == ANSWER + "\n"
    requests = model.requests
    assert len(requests) == 2
    assert any("서울: 맑음, 12도" in m.text for m in requests[1].messages)
    assert model.remaining == 0
    assert model.overdrawn == 0


@pytest.mark.asyncio
async def test_the_streamed_frames_of_the_page_print_text_and_the_tool(capsys: pytest.CaptureFixture[str]) -> None:
    model = scripted()
    async with quickstart_runtime(model) as runtime:
        await asyncio.wait_for(quickstart_block_2(runtime, "thread-1"), 5)

    out = capsys.readouterr().out
    assert "[도구: weather]" in out
    assert ANSWER in out
    assert model.remaining == 0
    assert model.overdrawn == 0


@pytest.mark.asyncio
async def test_a_subscription_from_the_beginning_ends_when_the_thread_is_idle() -> None:
    model = scripted()
    async with quickstart_runtime(model) as runtime:
        frames = runtime.subscribe("t-1", beginning=True, until_idle=True)
        run = await runtime.run("t-1", "assistant", messages=[Message.user("서울 날씨 어때?")])

        async def collect() -> list[Frame]:
            return [frame async for frame in frames]

        events = [frame.event for frame in await asyncio.wait_for(collect(), 5)]
        result = await run.wait()

    # A run started by a message of a person is wrapped, so the first frame is its run's start.
    assert events[0]["type"] == "RUN_STARTED"
    assert any(e["type"] == "TOOL_CALL_START" and e["toolCallName"] == "weather" for e in events)
    text = "".join(e["delta"] for e in events if e["type"] == "TEXT_MESSAGE_CONTENT")
    assert text == result.text
    assert events[-1]["type"] == "RUN_FINISHED"
    assert model.remaining == 0
    assert model.overdrawn == 0


def test_the_tool_name_description_and_schema_come_from_the_function() -> None:
    assert isinstance(weather, stonetread.Tool)
    assert weather.name == "weather"
    assert weather.description == "도시의 지금 날씨를 알려 준다."
    assert weather.input_schema == {
        "type": "object",
        "properties": {"city": {"type": "string"}},
        "required": ["city"],
        "additionalProperties": False,
    }
