"""Exercise a scripted model that calls a weather tool and streams its answer."""

import pytest

import stonetread
from stonetread import Runtime, WorkerSettings, agui
from stonetread.agui import Frame
from stonetread.testing import Call, ScriptedProvider, Text

import asyncio

from stonetread import Agent, MemoryStore, Message, Runtime, tool
from stonetread.testing import Call, ScriptedProvider, Text


@tool
async def weather(city: str) -> str:
    """예제 도시의 날씨를 반환한다."""
    return f"{city}: 맑음, 12도"


async def main() -> None:
    provider = ScriptedProvider([
        Call("weather", {"city": "서울"}),
        Text("서울은 맑고 12도입니다."),
    ])
    agent = Agent(
        "assistant",
        model="scripted",
        tools=[weather],
    )

    async with Runtime(
        store=MemoryStore(),
        model_providers=[provider],
        agents=[agent],
    ) as runtime:
        thread = "thread-1"
        run = await runtime.run(thread, agent=agent.key, messages=[Message.user("서울 날씨 어때?")])

        result = await run.wait()
        print(result.text)

    provider.assert_done()


if __name__ == "__main__":
    asyncio.run(main())


async def quickstart_block_2(runtime: Runtime, thread: str) -> None:
    frames = await agui.subscribe(runtime, thread, beginning=True, until_idle=True).open()
    await runtime.run(thread, "assistant", messages=[Message.user("서울 날씨 어때?")])

    async for frame in frames:
        event = frame.event
        match event["type"]:
            case "TEXT_MESSAGE_CONTENT":
                print(event["delta"], end="", flush=True)
            case "TOOL_CALL_START":
                print(f"\n[도구: {event['toolCallName']}]")
            case "RUN_FINISHED":
                print()


from fastapi.responses import StreamingResponse
from stonetread import Runtime
from stonetread.agui import SSE_HEADERS


async def sse_reply(runtime: Runtime, thread: str, body: bytes, user: str) -> StreamingResponse:
    events = await agui.respond(runtime, thread, "assistant", body, by=user)
    return StreamingResponse(events.as_sse(), media_type="text/event-stream", headers=SSE_HEADERS)


ANSWER = "서울은 맑고 12도입니다."


def scripted() -> ScriptedProvider:
    """Call the weather tool, then return the scripted forecast."""
    return ScriptedProvider([Call("weather", {"city": "서울"}), Text(ANSWER)])


def quickstart_runtime(model: ScriptedProvider) -> Runtime:
    """Create a memory-backed Runtime with the assistant and its weather tool."""
    agent = Agent(
        "assistant",
        model="scripted",
        tools=[weather],
    )
    return Runtime(store=MemoryStore(), model_providers=[model], agents=[agent], worker=WorkerSettings(flush_interval=0.001))


@pytest.mark.asyncio
async def test_quickstart_runs_with_a_scripted_model(capsys: pytest.CaptureFixture[str]) -> None:
    await main()
    assert capsys.readouterr().out == ANSWER + "\n"


@pytest.mark.asyncio
async def test_the_quickstart_server_answers_an_ag_ui_request() -> None:
    import json

    body = json.dumps({
        "threadId": "http", "runId": "request", "state": {}, "tools": [], "context": [],
        "forwardedProps": {}, "messages": [{"role": "user", "id": "m1", "content": "서울 날씨 어때?"}],
    }).encode()
    provider = scripted()
    async with quickstart_runtime(provider) as runtime:
        response = await sse_reply(runtime, "http", body, "user:1")
        chunks = [chunk async for chunk in response.body_iterator]
    assert response.media_type == "text/event-stream"
    assert any(isinstance(chunk, bytes) and b"RUN_FINISHED" in chunk for chunk in chunks)
    provider.assert_done()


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
        frames = agui.subscribe(runtime, "t-1", beginning=True, until_idle=True)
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
    assert weather.description == "예제 도시의 날씨를 반환한다."
    assert weather.input_schema == {
        "type": "object",
        "properties": {"city": {"type": "string"}},
        "required": ["city"],
        "additionalProperties": False,
    }
