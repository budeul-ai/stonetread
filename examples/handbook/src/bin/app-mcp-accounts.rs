use stonetread::mcp::McpToolset;
use stonetread::prelude::*;

fn main() -> anyhow::Result<()> {
    // 로컬에서 Agent 구성을 검사한다. 자격 증명은 실제 요청을 보낼 때 조회한다.
    let notion_url =
        std::env::var("NOTION_MCP_URL").unwrap_or_else(|_| "https://notion.example/mcp".into());
    let notion = McpToolset::http("notion", notion_url)
        .account("jiyoung@example.com")
        .account_owner(Author::user("jiyoung"))
        .credentials(|_| async { Ok(std::env::var("NOTION_TOKEN").ok()) })
        .tools(["search", "fetch", "create_page"])
        .idempotent(["search", "fetch"])
        .gate(|tool, _args, _| match tool.name() {
            "search" | "fetch" => PermissionDecision::Open,
            "create_page" => PermissionDecision::approval("지영의 Notion에 페이지를 만들까요?")
                .remember("notion.write"),
            _ => PermissionDecision::deny("허용하지 않은 도구입니다."),
        })
        .build()?;
    let github = McpToolset::http("github", "https://api.githubcopilot.com/mcp/")
        .account("jiyoung")
        .account_owner(Author::user("jiyoung"))
        .credentials(|_| async { Ok(std::env::var("GITHUB_TOKEN").ok()) })
        .header("X-MCP-Toolsets", "repos,issues")
        .header("X-MCP-Readonly", "true")
        .tools(["get_file_contents", "issue_read"])
        .gate(|_, _, _| PermissionDecision::Open)
        .build()?;
    let agent = Agent::builder("notes")
        .model("scripted")
        .toolset(notion)
        .toolset(github)
        .build()?;
    println!("{}: Notion과 GitHub 도구 구성을 확인했습니다.", agent.key());
    Ok(())
}
