"""Test the installed Python package at a non-root mount, using the SDK wheel."""

import pytest
import httpx
from starlette.applications import Starlette
from starlette.routing import Mount
from stonetread import AgentDir, Catalog, MemoryStore, Runtime
from stonetread.testing import ScriptedProvider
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
        catalog=Catalog(models={"local": ("scripted", "offline")}),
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
            for asset in ["admin.js", "format.mjs", "admin.css"]:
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
        catalog=Catalog(models={"local": ("scripted", "demo")}),
        agent_source=directory,
    ) as runtime:
        site = Admin(runtime, directory, role)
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
        catalog=Catalog(models={"local": ("scripted", "demo")}),
        agent_source=source,
    ) as runtime:
        site = Admin(runtime, source, authorize, protected=["notes00"])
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
