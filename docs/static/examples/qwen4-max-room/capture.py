"""Qwen에 실제 요청을 보내며 모델 요청 본문, 도구 호출, MCP JSON-RPC를 기록한다."""
import asyncio
import http.client
import json
import os
import secrets
import threading
from contextlib import ExitStack, contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit

from room_agent import check_room
from stonetread import OpenAiCompatible

TOOL = {
    "name": "next_slot",
    "description": "회의실 코드로 다음 빈 시간대를 조회한다.",
    "inputSchema": {
        "type": "object",
        "properties": {"code": {"type": "string"}},
        "required": ["code"],
    },
    "annotations": {"readOnlyHint": True},
}
SLOTS = {"R-17": "14:30–15:00"}
TRACE = []


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def read_body(self):
        size = int(self.headers.get("Content-Length", 0))
        if not 0 < size <= 1_048_576:
            raise ValueError("invalid body size")
        return self.rfile.read(size)

    def reply(self, status, content_type, data):
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


class Calendar(Handler):
    def do_POST(self):
        if self.path != "/mcp":
            self.send_error(404)
            return
        req = json.loads(self.read_body())
        method = req["method"]
        if method == "server/discover":
            result = {
                "resultType": "complete", "supportedVersions": ["2026-07-28"],
                "capabilities": {"tools": {}}, "ttlMs": 60000, "cacheScope": "private",
                "_meta": {"io.modelcontextprotocol/serverInfo": {"name": "demo-calendar", "version": "1"}},
            }
        elif method == "tools/list":
            result = {"resultType": "complete", "tools": [TOOL], "ttlMs": 60000, "cacheScope": "private"}
        elif method == "tools/call" and req["params"]["name"] == "next_slot":
            slot = SLOTS.get(req["params"]["arguments"]["code"])
            result = {
                "resultType": "complete", "isError": slot is None,
                "content": [{"type": "text", "text": slot or "등록되지 않은 회의실 코드"}],
            }
        else:
            self.send_error(400, "Unsupported calendar method")
            return
        response = {"jsonrpc": "2.0", "id": req["id"], "result": result}
        TRACE.append({"peer": "local-calendar", "method": "POST", "path": self.path,
                      "request": req, "response": response})
        self.reply(200, "application/json", json.dumps(response, ensure_ascii=False).encode())


def completion_summary(raw):
    calls = {}
    text = []
    finish = None
    usage = None
    model = None
    for line in raw.splitlines():
        if not line.startswith(b"data:"):
            continue
        data = line[5:].strip()
        if data == b"[DONE]" or not data:
            continue
        event = json.loads(data)
        if event.get("model"):
            model = event["model"]
        if event.get("usage"):
            usage = event["usage"]
        for choice in event.get("choices", []):
            if choice.get("index", 0) != 0:
                continue
            delta = choice.get("delta", {})
            if delta.get("content"):
                text.append(delta["content"])
            for part in delta.get("tool_calls", []):
                call = calls.setdefault(part["index"], {"id": "", "name": "", "arguments": ""})
                call["id"] += part.get("id") or ""
                call["name"] += part.get("function", {}).get("name") or ""
                call["arguments"] += part.get("function", {}).get("arguments") or ""
            if choice.get("finish_reason"):
                finish = choice["finish_reason"]
    return {"model": model, "tool_calls": list(calls.values()), "text": "".join(text),
            "finish_reason": finish, "usage": usage}


def relay_handler(endpoint, api_key, local_token):
    class Relay(Handler):
        def do_POST(self):
            if self.path != "/v1/chat/completions" or self.headers.get("Authorization") != "Bearer " + local_token:
                self.send_error(403)
                return
            raw = self.read_body()
            entry = {"peer": "qwen", "method": "POST", "url": endpoint.geturl(),
                     "request": json.loads(raw)}
            TRACE.append(entry)
            conn = http.client.HTTPSConnection(endpoint.hostname, endpoint.port, timeout=90)
            try:
                conn.request("POST", endpoint.path, raw, headers={
                    "Authorization": "Bearer " + api_key, "Content-Type": "application/json",
                    "Accept": "text/event-stream",
                })
                response = conn.getresponse()
                body = response.read()
                entry["status"] = response.status
                if response.status == 200:
                    entry["response"] = completion_summary(body)
                self.reply(response.status, response.getheader("Content-Type", "application/json"), body)
            except OSError as exc:
                entry["transport_error"] = type(exc).__name__
                self.send_error(502, type(exc).__name__)
            finally:
                conn.close()
    return Relay


@contextmanager
def serve(handler):
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}"
        finally:
            server.shutdown()
            thread.join()


def main():
    base = os.getenv("QWEN_BASE_URL") or "https://token-plan.maas.qwencloudapi.com/compatible-mode/v1"
    endpoint = urlsplit(base.rstrip("/") + "/chat/completions")
    if endpoint.scheme != "https" or not endpoint.hostname or endpoint.username or endpoint.query or endpoint.fragment:
        raise ValueError("QWEN_BASE_URL must be an HTTPS API base URL")
    local_token = secrets.token_urlsafe()
    handler = relay_handler(endpoint, os.environ["QWEN_API_KEY"], local_token)
    try:
        with ExitStack() as stack:
            mcp_url = stack.enter_context(serve(Calendar)) + "/mcp"
            relay_base = stack.enter_context(serve(handler)) + "/v1"
            provider = OpenAiCompatible("qwen", relay_base, local_token,
                                        thinking_field="enable_thinking", max_retries=0)
            print(asyncio.run(check_room(provider, mcp_url)))
    finally:
        path = Path(__file__).with_name("trace.qwen4-max.latest.json")
        path.write_text(json.dumps(TRACE, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        print(f"{len(TRACE)} HTTP exchanges -> {path.name}")


if __name__ == "__main__":
    main()
