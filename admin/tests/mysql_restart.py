"""Live HTTP contract on a disposable local database, run by the admin CI job."""

import asyncio
import os
import signal
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from pathlib import Path
from uuid import uuid4

import httpx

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


async def main() -> None:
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
        assert (await client.get(follow)).json() == final
        snapshot = (await client.get(url)).raise_for_status().json()
        assert not snapshot["pendingQuestions"]
        assert sum(m["role"] == "user" for m in snapshot["messages"]) == 2
        print("PASS create, replay, eight answers, one continuation, revision update, two restarts")


if __name__ == "__main__":
    asyncio.run(main())
