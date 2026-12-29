"""Live HTTP contract on a disposable local database, run by the admin CI job."""

import asyncio
import os
import signal
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from pathlib import Path
from uuid import uuid4

import httpx
from stonetread import AgentCatalog, MysqlStore, Runtime, Tool, tool
from stonetread.testing import ScriptedProvider, Text
from stonetread_admin import RunApi

BINARY = Path(__file__).resolve().parents[1] / "target/debug/examples/conversations"
EDITOR = {"Authorization": "Bearer demo-editor", "X-StoneTread-Admin": "1"}


@asynccontextmanager
async def server() -> AsyncIterator[httpx.AsyncClient]:
    if not os.environ.get("STONETREAD_RUN_DEMO_MYSQL_URL"):
        raise RuntimeError("Provide a dedicated local MySQL database")
    process = await asyncio.create_subprocess_exec(
        str(BINARY),
        env={**os.environ, "STONETREAD_RUN_DEMO_PORT": "0"},
        stdout=asyncio.subprocess.PIPE,
    )
    try:
        assert process.stdout
        address = (await asyncio.wait_for(process.stdout.readline(), 40)).decode().strip()
        assert address.startswith("http://127.0.0.1:")
        async with httpx.AsyncClient(
            base_url=address,
            headers={"Authorization": "Bearer demo-user"},
            trust_env=False,
            timeout=20,
        ) as client:
            yield client
    finally:
        if process.returncode is None:
            process.send_signal(signal.SIGINT)
            try:
                await asyncio.wait_for(process.wait(), 20)
            except TimeoutError:
                process.kill()
                await process.wait()
                raise
        assert process.returncode == 0


async def settled(client: httpx.AsyncClient, url: str) -> dict:
    async with asyncio.timeout(30):
        while True:
            row = (await client.get(url)).raise_for_status().json()
            if row["status"] not in {"queued", "running"}:
                return row
            await asyncio.sleep(0.03)


async def rust_restart() -> None:
    key = "ops-" + uuid4().hex
    spec = {"key": key, "model": "local", "instructions": "test", "tools": ["service_status"]}
    delivery = {"agent": key, "message": "check status", "requestId": "message-1"}
    async with server() as client:
        posted = await client.post("/admin/api/agents", headers=EDITOR, json=spec)
        assert posted.status_code == 201
        assert (
            await client.post("/api/threads", headers=EDITOR, json={"agent": key})
        ).status_code == 403
        thread = (await client.post("/api/threads", json={"agent": key})).raise_for_status().json()
        url = f"/api/threads/{thread['threadId']}"
        assert (await client.get(url)).json()["messages"] == []
        first = (await client.post(url + "/runs", json=delivery)).raise_for_status().json()
        run = f"{url}/runs/{first['runId']}"
        paused = await settled(client, run)
        assert paused["status"] == "interrupted" and paused["definitionRevision"] == "1"
        (question,) = paused["pendingQuestions"]
        assert paused["toolCalls"] == [
            {
                "toolCallId": question["toolCallId"],
                "name": "service_status",
                "status": "awaiting_approval",
            }
        ]

    async with server() as client:
        assert (await client.get(run)).json() == paused
        retry = (await client.post(url + "/runs", json=delivery)).raise_for_status().json()
        assert retry["replayed"] and retry["runId"] == first["runId"]
        answer = {"answers": [{"kind": "approve", "questionId": question["id"]}]}
        responses = await asyncio.gather(
            *(client.post(run + "/resume", json=answer) for _ in range(8))
        )
        assert sorted(r.status_code for r in responses) == [202] + [409] * 7
        continued = next(r.json() for r in responses if r.status_code == 202)
        assert continued["continues"] == first["runId"] != continued["runId"]
        follow = f"{url}/runs/{continued['runId']}"
        final = await settled(client, follow)
        assert final["status"] == "succeeded" and "healthy" in final["text"]
        updated = await client.put(
            f"/admin/api/agent?key={key}",
            json={**spec, "tools": []},
            headers={**EDITOR, "If-Match": posted.headers["etag"]},
        )
        assert updated.headers["etag"] == '"2"'
        next_run = (
            (await client.post(url + "/runs", json={**delivery, "requestId": "message-2"}))
            .raise_for_status()
            .json()
        )
        later = await settled(client, f"{url}/runs/{next_run['runId']}")
        assert later["status"] == "succeeded" and later["definitionRevision"] == "2"

    async with server() as client:
        original = (await client.get(run)).json()
        assert original["continuedBy"] == final["runId"]
        assert original["definitionRevision"] == "1"
        assert original["toolCalls"][0]["status"] == "succeeded"
        assert (await client.get(follow)).json() == final
        snapshot = (await client.get(url)).raise_for_status().json()
        assert not snapshot["pendingQuestions"]
        assert sum(m["role"] == "user" for m in snapshot["messages"]) == 2
        print("PASS create, replay, eight answers, one continuation, revision update, two restarts")


async def handoff(contract: str) -> None:
    """Rust records a question, Python answers it, a new Rust process reads both runs."""
    key = "handoff-" + uuid4().hex
    async with server() as rust:
        spec = {"key": key, "model": "local", "instructions": "test", "tools": ["service_status"]}
        (await rust.post("/admin/api/agents", headers=EDITOR, json=spec)).raise_for_status()
        thread = (
            (await rust.post("/api/threads", json={"agent": key}))
            .raise_for_status()
            .json()["threadId"]
        )
        path = f"/threads/{thread}/runs"
        request = {"agent": key, "message": "status", "requestId": "start"}
        original = (await rust.post("/api" + path, json=request)).raise_for_status().json()["runId"]
        run = f"{path}/{original}"
        paused = await settled(rust, "/api" + run)
        (question,) = paused["pendingQuestions"]
    calls = []

    @tool(approval=True)
    def service_status() -> str:
        """Read the demo service status"""
        calls.append("called")
        return "healthy"

    async def execute(ctx, args):
        calls.append("called")
        return "healthy"

    # Same public schema, but @tool also binds and fingerprints Python arguments.
    # That is a different approval contract from this Rust Tool::function.
    schema = {"type": "object", "properties": {}, "required": [], "additionalProperties": False}
    if contract == "changed-schema":
        schema = {"type": "object", "properties": {}}
    binding = (
        service_status
        if contract == "decorated"
        else Tool.function(
            "service_status", "Read the demo service status", schema, execute, approval=True
        )
    )
    changed = contract != "equivalent"
    store = MysqlStore(os.environ["STONETREAD_RUN_DEMO_MYSQL_URL"])
    async with Runtime(
        store=store,
        agent_source=store.agents(),
        handle_signals=False,
        catalog=AgentCatalog(models={"local": ("scripted", "offline")}, tools=[binding]),
        model_providers=[ScriptedProvider([Text("demo response")])],
        require_declared_permissions=True,
    ) as runtime:
        api = RunApi(runtime, lambda _, action: "user:demo" if action.thread_id == thread else None)
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=api), base_url="http://test"
        ) as client:
            assert (await client.get(run)).json() == paused
            decision = {"answers": [{"kind": "approve", "questionId": question["id"]}]}
            accepted = (await client.post(run + "/resume", json=decision)).raise_for_status().json()
            follow = f"{path}/{accepted['runId']}"
            result = await settled(client, follow)
            assert result["continues"] == original
            assert result["status"] == "succeeded"
            assert (await client.post(run + "/resume", json=decision)).status_code == 409
            assert calls == ([] if changed else ["called"])
    async with server() as rust:
        row = (await rust.get("/api" + run)).raise_for_status().json()
        assert row["continuedBy"] == result["runId"] and not row["pendingQuestions"]
        assert row["toolCalls"][0]["status"] == ("denied" if changed else "succeeded")
        assert (await rust.get("/api" + follow)).json() == result
        print("PASS Rust to Python to Rust", contract, row["toolCalls"][0]["status"])


async def main() -> None:
    await rust_restart()
    for contract in ("equivalent", "changed-schema", "decorated"):
        await handoff(contract)


if __name__ == "__main__":
    asyncio.run(main())
