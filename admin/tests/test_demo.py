"""Exercise the example with its own runtime, ASGI adapter and isolated test runner."""

from pathlib import Path
import runpy

import httpx
import pytest
from starlette.applications import Starlette


@pytest.mark.asyncio
async def test_demo_only_exposes_the_current_revision_to_its_local_test_runner():
    demo = runpy.run_path(str(Path(__file__).parents[1] / "examples" / "demo.py"))
    app = Starlette(lifespan=demo["lifespan"])
    async with app.router.lifespan_context(app):
        async with httpx.AsyncClient(
            transport=httpx.ASGITransport(app=app),
            base_url=f"http://127.0.0.1:{demo['PORT']}/admin/api/",
            headers={"X-StoneTread-Admin": "1"},
        ) as client:
            assert (
                await client.get("context", headers={"host": "unrelated.example"})
            ).status_code == 401
            initial = await client.get("agent?key=devops")
            first = initial.headers["etag"]
            assert first == '"1"'
            spec = initial.json()["spec"]
            spec["tools"] = ["log_search"]
            spec["toolsets"][0]["tools"] = ["issues"]
            spec["instructions"] = "test prompt for the revised agent"
            updated = await client.put("agent?key=devops", json=spec, headers={"If-Match": first})
            assert updated.headers["etag"] == '"2"'
            stale = await client.post("test?key=devops", content="go", headers={"If-Match": first})
            assert stale.status_code == 409
            result = await client.post(
                "test?key=devops", content="hello", headers={"If-Match": updated.headers["etag"]}
            )
            assert result.json()["revision"] == "2"
            text = result.json()["text"]
            assert "log_search" in text and "service_status" not in text
            assert "github__issues" in text and "github__pull_requests" not in text
            assert "incident-response" in text and spec["instructions"] in text
