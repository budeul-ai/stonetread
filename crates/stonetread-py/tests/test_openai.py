"""Exercise the OpenAI handbook program against a local Chat Completions server."""
import json
import runpy
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from threading import Thread
from typing import Any

import pytest


@pytest.mark.parametrize("room", ["노들", "노들 회의실"])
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
