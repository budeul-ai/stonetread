"""Native Gemini wire behavior through the installed Python wheel."""
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread
from types import MappingProxyType
from typing import Any

import pytest
from stonetread import (
    Agent,
    Answer,
    Gemini,
    MemoryStore,
    Message,
    ModelParams,
    ModelSpec,
    Runtime,
    gemini,
    tool,
)
from stonetread.errors import ModelFailedError
from stonetread.store import MysqlStore


def test_gemini_credentials(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("GEMINI_API_KEY", raising=False)
    with pytest.raises(ModelFailedError, match="GEMINI_API_KEY"):
        gemini()
    monkeypatch.setenv("GEMINI_API_KEY", "fixture-key")
    assert repr(gemini(max_retries=0)) == "Gemini()"
    assert "fixture-key" not in repr(Gemini("fixture-key"))
    with pytest.raises(ModelFailedError, match="HTTPS"):
        Gemini("fixture-key", base_url="http://example.org")
    with pytest.raises(ModelFailedError, match="API key"):
        Gemini("   ")
    with pytest.raises(TypeError, match="ModelSpec"):
        Gemini("fixture-key", models={"flash": object()})  # type: ignore[dict-item]


async def roundtrip(store: MemoryStore | MysqlStore, peer: MemoryStore | MysqlStore) -> None:
    seen: list[dict[str, Any]] = []
    effects: list[str] = []
    call = {
        "functionCall": {"name": "reserve", "args": {"room": "A7"}, "id": "remote-7"},
        "thoughtSignature": "opaque-signature",
    }

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self) -> None:
            if (self.path != "/v1beta/models/flash:streamGenerateContent?alt=sse"
                    or self.headers.get("x-goog-api-key") != "fixture-key"
                    or self.headers.get("Authorization")):
                self.send_error(400)
                return
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            seen.append(body)
            part = call if len(seen) == 1 else {"text": "done"}
            candidate = {"content": {"role": "model", "parts": [part]}, "finishReason": "STOP"}
            usage = {"promptTokenCount": 13, "candidatesTokenCount": 9, "thoughtsTokenCount": 3}
            data = json.dumps({"candidates": [candidate], "usageMetadata": usage})
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            self.wfile.write(f"data: {data}\n\n".encode())

    @tool(approval=True)
    async def reserve(room: str) -> str:
        """Reserve the synthetic room."""
        effects.append(room)
        return f"reserved {room}"

    def host(journal: MemoryStore | MysqlStore) -> Runtime:
        model = ModelSpec(params=ModelParams(max_tokens=20, extra={"topK": 11}))
        provider = Gemini("fixture-key", base_url=base, models=MappingProxyType({"flash": model}), max_retries=0)
        desk = Agent("desk", model="gemini:flash", tools=[reserve], params=ModelParams(max_tokens=64))
        return Runtime(store=journal, agents=[desk], model_providers=[provider])

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        base = f"http://127.0.0.1:{server.server_port}/v1beta"
        worker = Thread(target=server.serve_forever, args=(0.02,), daemon=True)
        worker.start()
        try:
            owner = "user:sam"
            async with host(store) as rt:
                run = await rt.run("t", "desk", requested_by=owner,
                                   messages=[Message.user("Reserve A7", author=owner)])
                first = await run.wait()
                assert first.outcome == "interrupted", first.error
                [approval] = first.interrupts
                assert not effects
                assert len(seen) == 1
            async with host(peer) as rt:
                resumed = await rt.answer("t", [Answer.approve(approval.id)], by=owner)
                assert resumed.run_id != run.run_id
                answer = await resumed.wait()
                assert answer.outcome == "succeeded", answer.error
                assert answer.text == "done"
                assert (answer.usage.input_tokens, answer.usage.output_tokens) == (13, 12)
                assert effects == ["A7"]
                history = repr(await rt.stored_messages("t"))
                assert "opaque-signature" not in history and "remote-7" not in history
        finally:
            server.shutdown()
            worker.join()

    initial, after = seen
    assert initial["generationConfig"] == {"maxOutputTokens": 64, "topK": 11}
    assert initial["tools"][0]["functionDeclarations"][0]["name"] == "reserve"
    assert after["contents"][1] == {"role": "model", "parts": [call]}
    assert after["contents"][2]["parts"] == [{"functionResponse": {
        "id": "remote-7", "name": "reserve", "response": {"output": "reserved A7"},
    }}]


@pytest.mark.asyncio
async def test_signed_tool_turn_survives_runtime_restart() -> None:
    store = MemoryStore()
    await roundtrip(store, store)


@pytest.mark.mysql
@pytest.mark.asyncio
async def test_signed_tool_turn_survives_mysql_reopen(mysql_url: str) -> None:
    store = MysqlStore(mysql_url)
    await store.migrate()
    await roundtrip(store, MysqlStore(mysql_url))
