"""HTTP contract for stored-agent conversations, using the installed SDK and ASGI package."""

import asyncio

import httpx
import pytest
from starlette.applications import Starlette
from starlette.routing import Mount
from stonetread import AgentSpec, AgentCatalog, MemoryStore, Runtime, tool, tools
from stonetread.testing import Call, ScriptedProvider, Text
from stonetread_admin import Access, Admin, RunApi


def application(rt, allowed):
    async def authorize(request, action):
        if request.headers.get("authorization") != "caller":
            return None
        if action.kind == "create":
            allowed.add(action.thread_id)
        if action.thread_id in allowed:
            return "user:caller"
        return None

    def editor(request):
        if request.headers.get("authorization") == "editor":
            return Access("user:editor", edit=True)
        return None

    return Starlette(
        routes=[
            Mount("/admin", app=Admin(rt, authorize=editor)),
            Mount("/api", app=RunApi(rt, authorize)),
        ]
    )


def client(rt, allowed):
    return httpx.AsyncClient(
        transport=httpx.ASGITransport(app=application(rt, allowed)),
        base_url="http://test",
        headers={"Authorization": "caller"},
    )


async def publish(c):
    saved = await c.post(
        "/admin/api/agents",
        headers={"authorization": "editor", "x-stonetread-admin": "1"},
        json={
            "key": "ops",
            "model": "local",
            "instructions": "original private prompt",
            "tools": [{"use": "record", "approval": True}],
        },
    )
    assert saved.status_code == 201, saved.text


async def create(c):
    r = await c.post("/api/threads", json={"agent": "ops"})
    assert r.status_code == 201, r.text
    t = r.json()["threadId"]
    path = f"/api/threads/{t}"
    empty = (await c.get(path)).json()
    assert empty["threadId"] == t and empty["messages"] == []
    return t, path


async def settled(c, path):
    async with asyncio.timeout(15):
        while True:
            r = await c.get(path)
            assert r.status_code == 200, r.text
            value = r.json()
            if value["status"] not in ("queued", "running"):
                return value
            await asyncio.sleep(0.005)


START = {"agent": "ops", "message": "record this", "requestId": "msg-1"}


def runtime(store, calls, script):
    @tool(open=True)
    def record() -> str:
        """Record the example."""
        calls.append("recorded")
        return "done"

    return Runtime(
        store=store,
        agent_source=store.agents(),
        model_providers=[ScriptedProvider(script)],
        catalog=AgentCatalog(models={"local": ("scripted", "sample")}, tools=[record]),
        agent_policy=lambda start, uses: start.requested_by == "user:caller",
        handle_signals=False,
    )


@pytest.mark.asyncio
async def test_http_resume_after_reopening_the_runtime():
    store, allowed, calls = MemoryStore(), set(), []
    async with runtime(store, calls, [Call("record", {})]) as rt, client(rt, allowed) as c:
        await publish(c)
        thread, path = await create(c)
        assert await rt.thread_exists(thread)
        started = await c.post(path + "/runs", json=START)
        assert started.status_code == 202 and not started.json()["replayed"]
        run = started.json()["runId"]
        url = f"{path}/runs/{run}"
        view = await settled(c, url)
        assert view["status"] == "interrupted" and calls == []
        assert view["definitionRevision"] == "1"
        assert "private prompt" not in str(view)
        (question,) = view["pendingQuestions"]
        assert question["kind"] == "approval" and question["requestedBy"]["id"] == "user:caller"
        decision = {"answers": [{"kind": "approve", "questionId": question["id"]}]}
    async with (
        runtime(store, calls, [Text("recorded once"), Text("follow-up")]) as rt,
        client(rt, allowed) as c,
    ):
        retry = await c.post(path + "/runs", json=START)
        assert retry.status_code == 202 and retry.json()["replayed"]
        assert retry.json()["runId"] == run
        assert (
            await c.post(path + "/runs", json={**START, "message": "different"})
        ).status_code == 400
        pending = (await c.get(path)).json()["pendingQuestions"]
        assert pending == [question]
        assert (
            await c.post(url + "/resume", json=decision, headers={"authorization": "editor"})
        ).status_code == 403
        assert (await c.post(url + "/resume", json={"answers": []})).status_code == 400
        bad = {"answers": [{"kind": "approve", "questionId": "another"}]}
        assert (await c.post(url + "/resume", json=bad)).status_code == 409
        assert calls == []
        responses = await asyncio.gather(
            *(c.post(url + "/resume", json=decision) for _ in range(2))
        )
        assert sorted(r.status_code for r in responses) == [202, 409], [r.text for r in responses]
        answer = next(r.json() for r in responses if r.status_code == 202)
        assert answer["continues"] == run and answer["runId"] != run
        next_id = answer["runId"]
        result = await settled(c, f"{path}/runs/{next_id}")
        assert result["status"] == "succeeded" and result["text"] == "recorded once"
        assert result["continues"] == run and calls == ["recorded"]
        origin = (await c.get(url)).json()
        assert origin["toolCalls"] == [
            {"toolCallId": question["toolCallId"], "name": "record", "status": "succeeded"}
        ]
        assert origin["continuedBy"] == next_id and origin["pendingQuestions"] == []
        assert (await c.get(path)).json()["pendingQuestions"] == []
        await store.agents().update(
            await rt.check_agent(
                AgentSpec.from_dict({"key": "ops", "model": "local", "instructions": "updated"})
            ),
            "1",
            "user:editor",
        )
        fresh = await c.post(
            path + "/runs", json={**START, "requestId": "msg-2", "message": "then what?"}
        )
        latest = await settled(c, f"{path}/runs/{fresh.json()['runId']}")
        assert latest["text"] == "follow-up" and latest["definitionRevision"] == "2"
        assert (await c.get(url)).json()["definitionRevision"] == "1"
        assert sum(m["role"] == "user" for m in (await c.get(path)).json()["messages"]) == 2


@pytest.mark.asyncio
async def test_thread_access_and_rejection_are_isolated():
    calls = []
    async with (
        runtime(
            MemoryStore(), calls, [Call("record", {}), Call("record", {}), Text("declined")]
        ) as rt,
        client(rt, set()) as c,
    ):
        assert (await c.post("/api/threads", json={"agent": "missing"})).status_code == 404
        assert (
            await c.post("/api/threads", json={"agent": "ops"}, headers={"authorization": "editor"})
        ).status_code == 403
        await publish(c)
        assert (await c.get("/api/threads/hidden")).status_code == 403
        t, one = await create(c)
        _, two = await create(c)
        assert (
            await c.post(one + "/runs", json={**START, "requestedBy": "admin"})
        ).status_code == 400
        assert (
            await c.post(one + "/runs", json=START, headers={"sec-fetch-site": "cross-site"})
        ).status_code == 403
        first = (await c.post(one + "/runs", json=START)).json()["runId"]
        url = f"{one}/runs/{first}"
        ask = (await settled(c, url))["pendingQuestions"][0]
        other = (await c.post(two + "/runs", json=START)).json()["runId"]
        second = f"{two}/runs/{other}"
        await settled(c, second)
        assert (await c.get(f"{two}/runs/{first}")).status_code == 404
        assert (
            await c.post(
                second + "/resume", json={"answers": [{"kind": "approve", "questionId": ask["id"]}]}
            )
        ).status_code == 409
        rejected = await c.post(
            url + "/resume",
            json={"answers": [{"kind": "reject", "questionId": ask["id"], "reason": "not now"}]},
        )
        assert rejected.status_code == 202
        final = await settled(c, f"{one}/runs/{rejected.json()['runId']}")
        assert final["text"] == "declined" and not calls
        assert (await c.get(url)).json()["toolCalls"][0]["status"] == "rejected"
        await rt.delete_thread(t)
        assert not await rt.thread_exists(t)
        assert (await c.get(url)).status_code == 404


@pytest.mark.asyncio
async def test_reply_must_name_the_waiting_input_run():
    store = MemoryStore()
    model = ScriptedProvider(
        [
            Call("ask_user", {"question": "Choose a day", "wait": True}),
            Text("Tuesday it is"),
        ]
    )
    async with (
        Runtime(
            store=store,
            agent_source=store.agents(),
            model_providers=[model],
            catalog=AgentCatalog(models={"local": ("scripted", "sample")}, tools=[tools.ask_user()]),
        ) as rt,
        client(rt, set()) as c,
    ):
        spec = AgentSpec.from_dict(
            {
                "key": "ops",
                "model": "local",
                "instructions": "arrange meeting",
                "tools": ["ask_user"],
            }
        )
        await store.agents().create(await rt.check_agent(spec), "user:editor")
        _, path = await create(c)
        started = (await c.post(path + "/runs", json=START)).json()
        url = f"{path}/runs/{started['runId']}"
        view = await settled(c, url)
        (pending,) = view["pendingQuestions"]
        assert pending["kind"] == "input"
        invalid = {"kind": "reply", "questionId": pending["id"]}
        assert (await c.post(url + "/resume", json={"answers": [invalid]})).status_code == 400
        assert (
            await c.post(
                url + "/resume",
                json={"answers": [{**invalid, "kind": "approve", "remember": "always"}]},
            )
        ).status_code == 400
        overflow = await c.post(
            url + "/resume",
            headers={"content-type": "application/json"},
            content=b'{"answers":[{"kind":"reply","questionId":"invalid","value":1e999}]}',
        )
        assert overflow.status_code == 400
        reply = await c.post(url + "/resume", json={"answers": [{**invalid, "value": "Tuesday"}]})
        assert reply.status_code == 202
        result = await settled(c, f"{path}/runs/{reply.json()['runId']}")
        assert result["status"] == "succeeded" and result["text"] == "Tuesday it is"
        assert "Tuesday" in str(model.requests[1].messages)


@pytest.mark.asyncio
async def test_revoking_a_tool_while_interrupted_does_not_replay_it_on_resume():
    store = MemoryStore()
    calls = []
    async with (
        runtime(store, calls, [Call("record", {}), Text("no longer available")]) as rt,
        client(rt, set()) as c,
    ):
        await publish(c)
        _, thread = await create(c)
        started = (await c.post(thread + "/runs", json=START)).json()
        url = f"{thread}/runs/{started['runId']}"
        view = await settled(c, url)
        (question,) = view["pendingQuestions"]
        changed = await c.put(
            "/admin/api/agent?key=ops",
            headers={"Authorization": "editor", "X-StoneTread-Admin": "1", "If-Match": '"1"'},
            json={
                "key": "ops",
                "model": "local",
                "instructions": "recording disabled",
                "tools": [],
            },
        )
        assert changed.status_code == 200
        r = await c.post(
            url + "/resume", json={"answers": [{"kind": "approve", "questionId": question["id"]}]}
        )
        assert r.status_code == 202
        after = await settled(c, f"{thread}/runs/{r.json()['runId']}")
        assert after["status"] == "succeeded" and after["text"] == "no longer available"
        assert after["definitionRevision"] == "2" and after["continues"] == started["runId"]
        assert calls == []
        original = (await c.get(url)).json()
        assert original["definitionRevision"] == "1"
        assert original["toolCalls"][0]["status"] == "denied"


@pytest.mark.asyncio
async def test_lookup_errors_and_timeouts_are_private():
    class FailingSource:
        async def get(self, key: str):
            if key == "slow":
                await asyncio.Event().wait()
            raise OSError("private connection details")

    async with (
        Runtime(
            store=MemoryStore(),
            agent_source=FailingSource(),
            model_providers=[ScriptedProvider()],
            hook_timeout=0.15,
            handle_signals=False,
        ) as rt,
        httpx.AsyncClient(
            transport=httpx.ASGITransport(app=RunApi(rt, lambda *_: "user:caller")),
            base_url="http://test",
        ) as c,
        asyncio.timeout(3),
    ):
        for key in ("broken", "slow"):
            result = await c.post("/threads", json={"agent": key})
            assert result.status_code == 503
            assert result.json() == {"code": "STORE_FAILED"}


@pytest.mark.asyncio
async def test_bad_unicode_in_a_message_never_reaches_the_run():
    async with (
        runtime(MemoryStore(), [], [Text("ok")]) as rt,
        client(rt, set()) as c,
    ):
        await publish(c)
        _, thread = await create(c)
        rejected = await c.post(
            thread + "/runs",
            headers={"content-type": "application/json"},
            content=br'{"agent":"ops","message":"\ud800","requestId":"bad"}',
        )
        assert rejected.status_code == 400
        assert (await c.get(thread)).json()["messages"] == []
