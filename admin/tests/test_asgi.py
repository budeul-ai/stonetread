"""Test the installed Python package at a non-root mount, using the SDK wheel."""

import pytest
import httpx
from starlette.applications import Starlette
from starlette.routing import Mount
from stonetread import AgentDir, AgentCatalog, MemoryStore, Message, Runtime, Skill, tool
from stonetread.testing import ScriptedProvider, Text
from stonetread_admin import Access, Admin

YAML = "key: notes\nmodel: local\ninstructions: first\n"


def role(request):
    match request.headers.get("authorization"):
        case "editor":
            return Access("user:me", edit=True, delete=True, test=True)
        case "reader":
            return Access("user:reader")
        case _:
            return None


@pytest.mark.asyncio
async def test_mounted_console():
    async def run(author, definition, message):
        return f"{author} {definition.spec.instructions} {message}"

    store = MemoryStore()
    agents = store.agents()
    async with Runtime(
        store=store,
        model_providers=[ScriptedProvider()],
        catalog=AgentCatalog(models={"local": ("scripted", "offline")}),
        agent_source=agents,
    ) as runtime:
        admin = Admin(
            runtime,
            agents,
            authorize=role,
            policy=lambda _, c: c.spec.key != "denied",
            test_with=run,
        )
        site = Starlette(routes=[Mount("/console", app=admin)])
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=site), base_url="http://localhost/console/"
        ) as c:
            assert (await c.get("index.html")).status_code == 401
            c.headers["Authorization"] = "reader"
            html = await c.get("index.html")
            assert html.status_code == 200 and "StoneTread" in html.text
            assert "frame-ancestors 'none'" in html.headers["content-security-policy"]
            for asset in ["admin.js", "format.mjs", "form.mjs", "admin.css", "stonetread.svg"]:
                assert (await c.get(asset)).status_code == 200
            assert (await c.get("api/context")).status_code == 403
            c.headers.update({"X-StoneTread-Admin": "1", "Content-Type": "application/yaml"})
            assert (await c.get("api/context")).json()["edit"] is False
            assert (await c.post("api/agents", content=YAML)).status_code == 403
            c.headers["Authorization"] = "editor"
            assert (
                await c.post("api/agents", headers={"sec-fetch-site": "cross-site"}, content=YAML)
            ).status_code == 403
            assert (await c.post("api/check", content=YAML + "tools: [missing]")).json()["issues"][
                0
            ]["path"] == "tools[0]"
            assert (
                await c.post("api/agents", content=YAML.replace("first", "{file: x}"))
            ).status_code == 422
            assert (
                await c.post("api/agents", content=YAML.replace("notes", "denied"))
            ).status_code == 403
            assert (await c.post("api/agents", content="x" * 262145)).status_code == 413
            assert (await c.post("api/agents", content=YAML)).status_code == 201
            assert (await c.post("api/agents", content=YAML)).status_code == 409
            assert (await c.get("api/agents")).json()["items"][0]["key"] == "notes"
            url = "api/agent?key=notes"
            assert (await c.put(url, content=YAML)).status_code == 428
            c.headers["If-Match"] = '"1"'
            assert (await c.put(url, content=YAML.replace("first", "second"))).json()[
                "revision"
            ] == "2"
            assert (await c.put(url, content=YAML)).status_code == 409
            assert (await c.post("api/test?key=notes", content="hi")).status_code == 409
            c.headers["If-Match"] = '"2"'
            assert (await c.post("api/test?key=notes", content="hi")).json()[
                "text"
            ] == "user:me second hi"
            assert (await c.delete(url)).status_code == 204
            rows = (await c.get("api/history?key=notes")).json()["items"]
            assert [r["revision"] for r in rows] == ["3", "2", "1"]
            assert rows[1]["changed_by"] == "user:me"
            assert (await c.get(url)).status_code == 404
            assert (await c.post("api/agents", content=YAML)).status_code == 409


@pytest.mark.asyncio
async def test_read_only(tmp_path):
    (tmp_path / "notes.yml").write_text(YAML)
    directory = AgentDir(tmp_path)
    async with Runtime(
        store=MemoryStore(),
        model_providers=[ScriptedProvider()],
        catalog=AgentCatalog(models={"local": ("scripted", "demo")}),
        agent_source=directory,
    ) as runtime:
        site = Admin(runtime, authorize=role)
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=site),
            headers={"Authorization": "editor", "X-StoneTread-Admin": "1"},
            base_url="http://localhost/",
        ) as c:
            assert (await c.get("api/context")).json()["edit"] is False
            assert (await c.get("api/agents")).json()["items"][0]["key"] == "notes"
            assert (await c.delete("api/agent?key=notes")).status_code == 403
            assert (await c.post("api/test?key=notes", content="hi")).status_code == 403


@pytest.mark.asyncio
async def test_application_store_and_history_pagination():
    store = MemoryStore()
    db = store.agents()

    class HostDB:
        async def get(self, key):
            return await db.get(key)

        async def create(self, checked, author):
            return await db.create(checked, author)

        async def update(self, checked, expected, author):
            return await db.update(checked, expected, author)

        async def delete(self, key, expected, author):
            await db.delete(key, expected, author)

        async def history(self, key, before, count):
            return await db.history(key, before, count)

        async def list(self, after, count):
            return await db.list(after, count)

    source = HostDB()

    async def authorize(request):
        return role(request)

    async with Runtime(
        store=store,
        model_providers=[ScriptedProvider()],
        catalog=AgentCatalog(models={"local": ("scripted", "demo")}),
        agent_source=source,
    ) as runtime:
        site = Admin(runtime, authorize=authorize, protected=["notes00"])
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=site),
            headers={"Authorization": "editor", "X-StoneTread-Admin": "1"},
            base_url="http://localhost/",
        ) as client:
            draft = {"key": "notes00", "model": "local", "instructions": "First"}
            for i in range(21):
                reply = await client.post("api/agents", json={**draft, "key": f"notes{i:02d}"})
                assert reply.status_code == 201
            page = (await client.get("api/agents")).json()
            assert len(page["items"]) == 20 and page["more"]
            assert page["items"][-1]["key"] == "notes19"
            page = (await client.get("api/agents?after=notes19")).json()
            assert [row["key"] for row in page["items"]] == ["notes20"] and not page["more"]
            for revision in range(1, 11):
                client.headers["If-Match"] = f'"{revision}"'
                result = await client.put(
                    "api/agent?key=notes00", json={**draft, "instructions": f"Updated {revision}"}
                )
                assert result.json()["revision"] == str(revision + 1)
            assert (await client.put("api/agent?key=notes00", json=draft)).status_code == 409
            client.headers["If-Match"] = '"11"'
            assert (await client.delete("api/agent?key=notes00")).status_code == 403
            client.headers["Authorization"] = "reader"
            assert (await client.put("api/agent?key=notes00", json=draft)).status_code == 403
            history = (await client.get("api/history?key=notes00")).json()
            assert history["more"] and len(history["items"]) == 10
            assert history["items"][-1]["revision"] == "2"
            older = (await client.get("api/history?key=notes00&before=2")).json()
            assert not older["more"] and older["items"][0]["spec"]["instructions"] == "First"

        scoped = Admin(runtime, source, authorize, read_only=True, keys=["notes01"])
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=scoped),
            headers={"Authorization": "editor", "X-StoneTread-Admin": "1"},
            base_url="http://localhost/",
        ) as client:
            assert (await client.get("api/agent?key=notes00")).status_code == 404
            assert (await client.get("api/history?key=notes00")).status_code == 403
            assert (await client.get("api/agent?key=notes01")).status_code == 200
            assert (await client.post("api/agents", json=draft)).status_code == 403


@pytest.mark.asyncio
async def test_catalog_picker_and_code_conversion_use_the_mounted_runtime():
    @tool(open=True)
    def health() -> str:
        """Service health."""
        raise AssertionError("selection must not call tools")

    def connect(request):
        raise AssertionError("selection must not connect accounts")

    catalog = AgentCatalog(
        models={"local": ("scripted", "offline")},
        tools=[health],
        toolset_providers={"github": connect},
        skills=[Skill("ops", "Operations", "private instructions")],
    )
    db = MemoryStore()
    agents = db.agents()
    async with Runtime(
        store=db, agent_source=agents, model_providers=[ScriptedProvider()], catalog=catalog
    ) as runtime:
        site = Admin(
            runtime, agents, role, policy=lambda author, checked: checked.spec.key != "reserved"
        )
        async with httpx.AsyncClient(
            base_url="http://localhost/",
            transport=httpx.ASGITransport(app=site),
            headers={"X-StoneTread-Admin": "1"},
        ) as client:
            assert (await client.post("api/parse", content=YAML)).status_code == 401
            assert (await client.get("stonetread.svg")).status_code == 401
            client.headers["Authorization"] = "editor"
            assert (await client.get("stonetread.svg")).headers["content-type"] == "image/svg+xml"
            assert (
                (await client.get("form.mjs")).headers["content-type"].startswith("text/javascript")
            )
            response = await client.get("api/context")
            assert "private instructions" not in response.text
            choices = response.json()["catalog"]
            assert choices["models"]["local"]["name"] == "offline"
            assert choices["tools"][0]["name"] == "health"
            assert choices["skills"][0]["name"] == "ops"
            assert choices["toolsets"] == [{"name": "github", "connector": True}]
            headers = {"content-type": "application/yaml"}
            assert (
                await client.post("api/parse", content=YAML + "key: again", headers=headers)
            ).status_code == 422
            assert (
                await client.post(
                    "api/parse",
                    content=YAML.replace("first", "{file: private.md}"),
                    headers=headers,
                )
            ).status_code == 422
            assert (
                await client.post("api/parse", content="x" * 262145, headers=headers)
            ).status_code == 413
            draft = {
                "key": "reserved",
                "model": "local",
                "instructions": "test",
                "tools": [{"use": "health", "approval": True}],
                "skills": [{"use": "ops", "preload": True}],
                "toolsets": [{"use": "github", "account": "team", "tools": []}],
                "metadata": {"keep": True},
            }
            result = await client.post("api/parse", json=draft)
            assert result.status_code == 200
            assert (await client.post("api/agents", json=result.json())).status_code == 403
            assert await agents.list() == []
            draft["key"] = "notes"
            parsed = (await client.post("api/parse", json=draft)).json()
            checked = (await client.post("api/check", json=draft)).json()
            assert checked["spec"] == parsed
            assert checked["uses"]["connections"] == {"github": "team"}
            assert checked["uses"]["members"] == {"github": []}
            assert checked["uses"]["preloaded_skills"] == ["ops"]
            assert checked["uses"]["approval_required"] == ["health"]
            assert (await client.post("api/agents", json=draft)).json()["spec"] == parsed


@pytest.mark.asyncio
async def test_publish_to_the_runtime_and_run_with_an_etag():
    store = MemoryStore()
    provider = ScriptedProvider([Text("ok")])
    async with Runtime(
        store=store,
        agent_source=store.agents(),
        model_providers=[provider],
        catalog=AgentCatalog(models={"local": ("scripted", "demo")}),
    ) as runtime:
        site = Admin(runtime, authorize=role)
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=site),
            base_url="http://test",
            headers={
                "Authorization": "editor",
                "X-StoneTread-Admin": "1",
                "Content-Type": "application/yaml",
            },
        ) as c:
            created = await c.post("/api/agents", content=YAML)
            assert created.status_code == 201
            tag = created.headers["etag"]
            assert tag == '"1"'
            route = "/api/agent?key=notes"
            for values in ([], ['""'], ['"a b"'], ['W/"1"'], [tag, tag]):
                rejected = await c.put(
                    route, content=YAML, headers=[("If-Match", v) for v in values]
                )
                assert rejected.status_code == 428
            updated = await c.put(
                route, content=YAML.replace("first", "published"), headers={"If-Match": tag}
            )
            assert updated.headers["etag"] == '"2"' == (await c.get(route)).headers["etag"]
            assert (await c.put(route, content=YAML, headers={"If-Match": tag})).status_code == 409
            handle = await runtime.run("discussion", "notes", messages=[Message.user("go")])
            assert (await handle.wait()).text == "ok"
            assert "published" in provider.requests[0].instructions
            for query, code in [
                ("agent", "INVALID_ARGUMENT"),
                ("agent?key=", "INVALID_ID"),
                ("agent?key=bad%20id", "INVALID_ID"),
                ("agent?key=a&key=b", "INVALID_ARGUMENT"),
                ("history?key=", "INVALID_ID"),
                ("agents?after=bad%20key", "INVALID_ID"),
            ]:
                response = await c.get("/api/" + query)
                assert response.status_code == 400
                assert response.json()["code"] == code


@pytest.mark.asyncio
async def test_hidden_subagents_have_no_lookup_or_test_side_effects():
    reads = []

    class Source:
        async def get(self, key):
            reads.append(key)
            return None

    async with Runtime(
        store=MemoryStore(),
        agent_source=Source(),
        model_providers=[ScriptedProvider()],
        catalog=AgentCatalog(models={"local": ("scripted", "demo")}),
    ) as runtime:
        site = Admin(runtime, authorize=role, keys=["notes"], protected=["private"])
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=site),
            base_url="http://test",
            headers={
                "X-StoneTread-Admin": "1",
                "Authorization": "reader",
                "Content-Type": "application/yaml",
            },
        ) as client:
            for target in ["private", "missing"]:
                response = await client.post(
                    "/api/check", content=YAML + f"subagents: [{{key: {target}}}]"
                )
                assert response.status_code == 404
            assert (await client.post("/api/check", content=YAML)).status_code == 200
            assert (await client.get("/api/context")).json()["protected"] == []
            assert reads == []


def test_admin_requires_an_explicit_or_runtime_source():
    runtime = Runtime(store=MemoryStore(), model_providers=[ScriptedProvider()])
    with pytest.raises(ValueError, match="agent_source"):
        Admin(runtime, authorize=role)
