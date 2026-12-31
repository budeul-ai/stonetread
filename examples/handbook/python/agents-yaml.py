import asyncio
from pathlib import Path

from stonetread import AgentCatalog, MemoryStore, Message, Runtime, tool
from stonetread.definition import AgentDir
from stonetread.testing import Call, ScriptedProvider, Text


@tool(open=True)
def service_status() -> str:
    """테스트용 서비스의 현재 상태를 확인한다."""
    return "정상"


async def main() -> None:
    definitions = AgentDir(Path(__file__).resolve().parents[1] / "fixtures/agents")
    catalog = AgentCatalog(tools=[service_status], models={"local": ("scripted", "demo")})
    model = ScriptedProvider([Call("service_status", {}), Text("서비스는 정상입니다.")])
    async with Runtime(
        store=MemoryStore(),
        model_providers=[model],
        catalog=catalog,
        agent_source=definitions,
        require_declared_permissions=True,
    ) as runtime:
        run = await runtime.run("t1", "devops", messages=[Message.user("상태 알려줘")])
        result = await run.wait()
        assert result.text == "서비스는 정상입니다."
        assert "도구의 결과" in model.requests[0].instructions
        print(result.text)


if __name__ == "__main__":
    asyncio.run(main())
