"""Configure MCP toolsets and credentials for an instance's connected accounts."""

# mypy: disable-error-code="attr-defined"


from stonetread import PermissionDecision
from stonetread.mcp import McpToolset

NOTION_MCP = "https://mcp.notion.example/mcp"


def notion(db, conn) -> McpToolset:
    """커넥터 하나(인스턴스에 연결된 소유자의 Notion 계정)로 만든 toolset."""

    async def credentials(req):
        # 토큰은 앱이 갖고 있다. 이 agent(인스턴스)에 연결된 계정의 것을 호출마다 준다.
        return await db.tokens().bearer_for(req.agent, "notion")

    def gate(tool, _arguments, ctx):
        if tool.name in ("search", "fetch"):
            return PermissionDecision.open()   # 읽기는 묻지 않는다
        # 쓰는 도구는 묻는다. 키 하나를 나눠 쓰므로 한 번 "계속"이라고 하면 함께 묻지 않는다.
        return PermissionDecision.approval(f"{conn.account}의 Notion 계정으로 {tool.name}을 실행할까요?", remember="notion.write")

    return McpToolset(
        "notion", NOTION_MCP,
        account=conn.account,                   # 질문과 tool call에 실리고, 실행 직전에 다시 견준다
        account_owner=conn.owner,               # "user:jiyoung". 승인은 기본으로 이 사람이 한다
        credentials=credentials,
        tools=["search", "fetch", "create_page"],   # 이 셋만 모델에 보인다
        gate=gate,
        idempotent=["search", "fetch"],         # 결과를 모를 때 다시 불러도 되는 것
        timeout=30,
    )


class Instances:
    async def toolsets(self, inst) -> list[McpToolset]:
        """인스턴스의 커넥터(소유자가 연결한 계정)마다 toolset 하나."""
        return [notion(self.db, c) for c in await self.db.connectors(inst.id) if c.kind == "notion"]


GITHUB_MCP = "https://api.githubcopilot.com/mcp/"


def github(db, conn) -> McpToolset:
    async def credentials(req):
        # 개인 액세스 토큰을 bearer 토큰으로 싣는다. 비밀은 credentials로만 준다.
        return await db.tokens().bearer_for(req.agent, "github")

    return McpToolset(
        "github", GITHUB_MCP,
        account=conn.account,                  # "jiyoung"
        account_owner=conn.owner,
        credentials=credentials,
        headers={"X-MCP-Toolsets": "repos,issues", "X-MCP-Readonly": "true"},   # 비밀이 아닌 고정 헤더
        gate=lambda tool, _arguments, ctx: PermissionDecision.open(),    # 읽기 전용이라 묻지 않는다
    )
