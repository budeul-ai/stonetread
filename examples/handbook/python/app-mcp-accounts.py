import os

from stonetread import Agent, PermissionDecision
from stonetread.mcp import McpToolset


def notion_gate(tool, _arguments, ctx):
    if tool.name in {"search", "fetch"}:
        return PermissionDecision.open()
    if tool.name == "create_page":
        return PermissionDecision.approval("지영의 Notion에 페이지를 만들까요?", remember="notion.write")
    return PermissionDecision.deny("허용하지 않은 도구입니다.")


def main() -> None:
    # 로컬에서 Agent 구성을 검사한다. 자격 증명은 실제 요청을 보낼 때 조회한다.
    notion = McpToolset(
        "notion",
        os.getenv("NOTION_MCP_URL", "https://notion.example/mcp"),
        account="jiyoung@example.com",
        account_owner="user:jiyoung",
        credentials=lambda request: os.getenv("NOTION_TOKEN"),
        tools=["search", "fetch", "create_page"],
        idempotent=["search", "fetch"],
        gate=notion_gate,
    )
    github = McpToolset(
        "github",
        "https://api.githubcopilot.com/mcp/",
        account="jiyoung",
        account_owner="user:jiyoung",
        credentials=lambda request: os.getenv("GITHUB_TOKEN"),
        headers={"X-MCP-Toolsets": "repos,issues", "X-MCP-Readonly": "true"},
        tools=["get_file_contents", "issue_read"],
        gate=lambda tool, _arguments, ctx: PermissionDecision.open(),
    )
    agent = Agent("notes", model="scripted", toolsets=[notion, github])
    print(f"{agent.key}: Notion과 GitHub 도구 구성을 확인했습니다.")


if __name__ == "__main__":
    main()
