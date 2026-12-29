"""An offline editor backed by disposable definitions and a scripted model.

Run from the repository root with uv run --locked --project admin admin/examples/demo.py
and visit http://127.0.0.1:8788/admin/. Only enter synthetic data.
"""

from collections.abc import AsyncIterator
from contextlib import asynccontextmanager

import uvicorn
from starlette.applications import Starlette
from starlette.requests import Request
from stonetread import AgentSpec, AgentCatalog, MemoryStore, Message, Runtime, Skill, StoredAgent, tool
from stonetread.testing import ScriptedProvider, ScriptedToolset, Text
from stonetread_admin import Access, Admin

PORT = 8788


@tool(open=True)
def service_status() -> str:
    """서비스별 가동 상태와 응답 시간을 조회합니다."""
    return "정상"


@tool(open=True)
def recent_deployments() -> str:
    """최근 배포 내역을 조회합니다."""
    return "오늘 배포한 버전이 없습니다."


@tool(open=True)
def log_search() -> str:
    """서비스 로그에서 일치하는 항목을 찾습니다."""
    return "없음"


def authorize(request: Request) -> Access | None:
    # Only local users share this disposable demo. A deployed app must verify its own session.
    if request.client is None or request.client.host != "127.0.0.1":
        return None
    if request.headers.get("host") != f"127.0.0.1:{PORT}":
        return None
    return Access("user:editor", edit=True, delete=True, test=True)


def catalog() -> AgentCatalog:
    github = ScriptedToolset(
        "github",
        tools={"issues": "이슈 목록", "pull_requests": "PR 목록"},
        account="incident-review",
        policy={"open": ["issues", "pull_requests"], "default": {"closed": "unavailable"}},
    )
    return AgentCatalog(
        models={"balanced": ("scripted", "local"), "fast": ("scripted", "small")},
        tools=[service_status, recent_deployments, log_search],
        skills=[
            Skill(
                "incident-response",
                "장애 분류와 대응 절차",
                "영향을 받은 서비스를 먼저 확인합니다.",
            ),
            Skill("release-check", "배포 전후 확인 항목", "배포 전후의 응답 시간을 비교합니다."),
        ],
        toolset_providers={"github": lambda _: github},
    )


SAMPLE = """key: devops
name: 운영 점검 도우미
description: 서비스 장애를 진단하고 담당자에게 대응 방법을 안내합니다.
model: balanced
instructions: |-
  먼저 서비스 이름과 장애가 발생한 시각을 묻습니다.

  최근 배포 기록과 서비스 상태를 확인하고, 확인된 사실과 추정 원인을 구분해 기록합니다.
  복구 작업은 담당자가 승인한 뒤에 진행합니다.
tools: [service_status, recent_deployments]
skills: [incident-response]
toolsets:
  - use: github
    tools: [issues, pull_requests]
    account: incident-review
    approval: true
max_steps: 5
max_tool_calls: 12
metadata: {role: DevOps}
"""


@asynccontextmanager
async def lifespan(app: Starlette) -> AsyncIterator[None]:
    store = MemoryStore()
    agents = store.agents()
    registry = catalog()

    async def preview(actor: str, saved: StoredAgent, message: str) -> str:
        class Pinned:
            async def get(self, key: str) -> StoredAgent | None:
                return saved if key == saved.spec.key else await agents.get(key)

        model = ScriptedProvider([Text("모의 실행 완료")])
        async with Runtime(
            store=MemoryStore(),
            catalog=registry,
            agent_source=Pinned(),
            model_providers=[model],
            handle_signals=False,
        ) as isolated:
            handle = await isolated.run(
                agent=saved.spec.key,
                threadless=True,
                requested_by=actor,
                messages=[Message.user(message)],
            )
            result = await handle.wait()
            if result.error:
                raise result.error
            request = model.requests[0]
            names = ", ".join(request.tool_names) or "없음"
            return (
                f"{result.text} · {saved.spec.key} v{saved.revision}\n\n"
                f"입력\n{message}\n\n모델에 전달된 도구\n{names}\n\n적용된 지침\n{request.instructions}"
            )

    async with Runtime(
        store=store,
        catalog=registry,
        agent_source=agents,
        model_providers=[ScriptedProvider()],
        handle_signals=False,
    ) as runtime:
        await agents.create(await runtime.check_agent(AgentSpec.from_yaml(SAMPLE)), "user:editor")
        for key, name in [
            ("docs", "기술 문서 검토"),
            ("release", "릴리스 노트 작성"),
            ("support", "고객 문의 분류"),
        ]:
            spec = AgentSpec.from_dict(
                {
                    "key": key,
                    "name": name,
                    "model": "fast",
                    "description": name,
                    "instructions": name,
                }
            )
            await agents.create(await runtime.check_agent(spec), "user:editor")
        app.mount(
            "/admin",
            Admin(
                runtime, authorize=authorize, scope_label="운영팀 · 개발 환경", test_with=preview
            ),
        )
        yield


if __name__ == "__main__":
    uvicorn.run(Starlette(lifespan=lifespan), host="127.0.0.1", port=PORT, proxy_headers=False)
