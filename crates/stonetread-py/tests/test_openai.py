"""Exercise the OpenAI handbook program against a local Chat Completions server."""
import json
import runpy
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from threading import Thread
from typing import Any

import pytest


@pytest.mark.parametrize("room", ["버들", "버들 회의실"])
def test_openai_room_tool_round_trip(monkeypatch: pytest.MonkeyPatch, room: str) -> None:
    requests: list[dict[str, Any]] = []

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            if self.path != "/v1/chat/completions" or self.headers.get("Authorization") != "Bearer local-demo":
                self.send_error(400)
                return
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            requests.append(body)
            if len(requests) == 1:
                function = {"name": "lookup_room", "arguments": json.dumps({"room": room})}
                delta = {"tool_calls": [{"index": 0, "id": "call_room", "type": "function", "function": function}]}
                finish = "tool_calls"
            else:
                delta = {"content": body["messages"][-1]["content"]}
                finish = "stop"
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            chunks = [
                {"choices": [{"index": 0, "delta": delta, "finish_reason": None}]},
                {"choices": [{"index": 0, "delta": {}, "finish_reason": finish}]},
                {"choices": [], "usage": {"prompt_tokens": 30, "completion_tokens": 10}},
            ]
            for chunk in chunks:
                self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
            self.wfile.write(b"data: [DONE]\n\n")

    with HTTPServer(("127.0.0.1", 0), Handler) as server:
        monkeypatch.setenv("OPENAI_API_KEY", "local-demo")
        monkeypatch.setenv("OPENAI_BASE_URL", f"http://127.0.0.1:{server.server_port}/v1")
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            example = Path(__file__).resolve().parents[3] / "examples/handbook/python/openai-room.py"
            runpy.run_path(str(example), run_name="__main__")
        finally:
            server.shutdown()
            thread.join()

    first, followup = requests
    for request in requests:
        assert request["model"] == "gpt-6-luna"
        assert request["stream"] and request["stream_options"]["include_usage"]
        assert request["max_completion_tokens"] == 512 and "max_tokens" not in request
        assert request["reasoning_effort"] == "none"
    assert "lookup_room" in [tool["function"]["name"] for tool in first["tools"]]
    assistant, result = followup["messages"][-2:]
    assert assistant["role"] == "assistant"
    [call] = assistant["tool_calls"]
    assert call["function"]["name"] == "lookup_room" and call["id"]
    assert result["role"] == "tool" and result["tool_call_id"] == call["id"]
    assert result["content"].startswith("정원 17명, 조회 코드 ")


@pytest.mark.asyncio
@pytest.mark.parametrize("configured", ["settings", "environment"])
@pytest.mark.parametrize("usage_case", ["missing", "direct", "fallback"])
async def test_responses_provider_streams_text_and_usage(
    monkeypatch: pytest.MonkeyPatch, configured: str, usage_case: str,
) -> None:
    from stonetread import Agent, MemoryStore, Message, OpenAiCompatible, Runtime, openai_responses, WorkerSettings

    requests: list[dict[str, Any]] = []

    class Responses(BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            if self.path != "/v1/responses" or self.headers.get("Authorization") != "Bearer local-demo":
                self.send_error(400)
                return
            requests.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            events: list[dict[str, Any]] = [
                {"type": "response.output_text.delta", "sequence_number": 1,
                 "item_id": "msg_1", "output_index": 0, "content_index": 0, "delta": "서울"},
                {"type": "response.completed", "sequence_number": 2, "response": {
                    "object": "response", "id": "resp_1", "model": "gpt", "created_at": 123,
                    "status": "completed", "output": [],
                    "usage": {"input_tokens": 8, "output_tokens": 3, "total_tokens": 11,
                              "input_tokens_details": {
                                  "cached_tokens": 2, "cache_write_tokens": 4,
                                  "cache_creation_tokens": 4,
                                  "cache_write_tokens_details": {"ttl_30m_tokens": 3},
                              },
                              "output_tokens_details": {"reasoning_tokens": 1}},
                }},
            ]
            if usage_case == "missing":
                del events[-1]["response"]["usage"]
            elif usage_case == "fallback":
                usage = events[-1]["response"]["usage"]
                usage["input_tokens_details"]["cache_write_tokens_details"] = {}
                usage["cache_creation"] = {"ephemeral_5m_input_tokens": 1, "ephemeral_1h_input_tokens": 2}
            for event in events:
                self.wfile.write(f"data: {json.dumps(event, ensure_ascii=False)}\n\n".encode())

    with HTTPServer(("127.0.0.1", 0), Responses) as server:
        url = f"http://127.0.0.1:{server.server_port}/v1"
        if configured == "environment":
            monkeypatch.setenv("OPENAI_BASE_URL", url)
            monkeypatch.setenv("OPENAI_API_KEY", "local-demo")
            provider = openai_responses()
            model = "openai-responses:gpt"
        else:
            provider = OpenAiCompatible("local", url, "local-demo", responses=True)
            model = "local:gpt"
        thread = Thread(target=server.serve_forever, args=(0.01,), daemon=True)
        thread.start()
        try:
            async with Runtime(
                store=MemoryStore(), model_providers=[provider], agents=[Agent("a", model=model)],
                worker=WorkerSettings(flush_interval=0.001), handle_signals=False,
            ) as runtime:
                run = await runtime.run("thread", "a", messages=[Message.user("수도는?")])
                result = await run.wait()
                assert result.outcome == "succeeded", result.error
                assert result.text == "서울"
                if usage_case != "missing":
                    assert (result.usage.input_tokens, result.usage.output_tokens) == (8, 3)
                    assert result.usage.source == "provider"
                    assert result.usage.cache_read_tokens == result.usage.cached_tokens == 2
                    assert result.usage.cache_write_tokens == 4
                    assert result.usage.uncached_input_tokens == 2
                    if usage_case == "fallback":
                        assert result.usage.cache_writes_by_ttl == ((300, 1), (3600, 2), (None, 1))
                    else:
                        assert result.usage.cache_writes_by_ttl == ((1800, 3), (None, 1))
                else:
                    assert result.usage.source == "estimated"
                    assert result.usage.input_tokens > 0
                    assert result.usage.cache_read_tokens is None
                    assert result.usage.cache_write_tokens is None
                    assert result.usage.uncached_input_tokens is None
                    assert result.usage.cache_writes_by_ttl == ()
        finally:
            server.shutdown()
            thread.join()
    [request] = requests
    assert request["model"] == "gpt"
    assert request["stream"] is True and request["store"] is False
    assert request["input"][-1]["role"] == "user"
    assert "수도는?" in request["input"][-1]["content"]
    assert "messages" not in request


def test_responses_refuses_a_chat_only_thinking_field() -> None:
    from stonetread import OpenAiCompatible

    with pytest.raises(TypeError, match="thinking_field"):
        OpenAiCompatible("local", "http://127.0.0.1", "demo", responses=True, thinking_field="enable_thinking")
