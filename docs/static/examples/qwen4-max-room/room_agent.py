"""회의실 안내 Agent. 직접 실행할 때는 QWEN_API_KEY와 ROOM_MCP_URL을 설정한다."""
import asyncio
import os

from stonetread import (
    Agent, PermissionDecision, MemoryStore, Message, ModelParams, Runtime, Skill,
    SkillToolset, ToolContext, qwen_cloud, tool,
)
from stonetread.mcp import McpToolset


@tool(idempotent=True)
async def room_code(ctx: ToolContext, name: str) -> str:
    """회의실 이름으로 사내 회의실 코드를 조회한다."""
    return ctx.data["rooms"][name]


async def check_room(provider, mcp_url: str) -> str:
    calendar = McpToolset(
        "calendar", mcp_url, tools=["next_slot"], idempotent=["next_slot"],
        gate=lambda tool, _arguments, ctx: PermissionDecision.open(),
    )
    skill = Skill(
        "room-check", "회의실의 다음 빈 시간을 확인한다.",
        "먼저 room_code로 회의실 코드를 조회한다. 그 코드로 calendar__next_slot을 "
        "호출한다. 조회한 빈 시간을 한국어 한 문장으로 답한다.",
    )
    office = Agent(
        "office", model="qwen:qwen4-max",
        instructions="회의실 안내 담당자다. 빈 시간 질문은 room-check 스킬을 읽고 따른다.",
        toolsets=[SkillToolset(skill, tools=[room_code], toolsets=[calendar])],
        params=ModelParams(thinking=False, temperature=0, max_tokens=256), max_steps=7,
    )
    async with Runtime(
        store=MemoryStore(), model_providers=[provider], agents=[office],
        data={"rooms": {"소나무": "R-17"}},
    ) as runtime:
        run = await runtime.run(
            "demo-room", "office", requested_by="user:demo",
            messages=[Message.user("소나무 회의실의 다음 빈 시간은?", author="user:demo")],
        )
        result = await run.wait()
        if result.error:
            raise result.error
        if result.outcome != "succeeded":
            raise RuntimeError(result.outcome)
        return result.text


if __name__ == "__main__":
    print(asyncio.run(check_room(
        qwen_cloud(), os.environ["ROOM_MCP_URL"]
    )))
