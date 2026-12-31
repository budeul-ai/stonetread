//! The application's tools: examples/tools.md's first block (lines 23–74; its four tools are
//! `pub`, as examples/testing.md imports them from the application), its `plan_release` block
//! (lines 347–354), and the tools `build` and `deploy` of
//! examples/testing.md "기다리지 않는 질문".

// Added: the application's own types, which the page assumes.
use super::{Bank, Docs, Git, Hold, Mailer};

// ---- examples/tools.md lines 23–74 ----

use std::time::Duration;
use stonetread::Question;
use stonetread::prelude::*;

/// 프로젝트 문서에서 찾는다.
#[tool(idempotent)]
pub async fn search(cx: &ToolContext, query: String, limit: Option<u32>) -> ToolResult<String> {
    let docs = cx.data::<Docs>(); // Runtime에 넣어 둔 앱의 상태
    let thread = cx
        .conversation_id()
        .ok_or_else(|| ToolError::new("대화가 필요하다"))?;
    let hits = docs.search(thread, &query, limit.unwrap_or(5)).await?;
    Ok(hits.join("\n"))
}

/// 메일을 보낸다.
#[tool(approval)]
pub async fn send_mail(
    cx: &ToolContext,
    to: String,
    subject: String,
    body: String,
) -> ToolResult<String> {
    cx.data::<Mailer>()
        .send(cx.requested_by(), &to, &subject, &body)
        .await?;
    Ok(format!("{to}에게 보냈다"))
}

/// 돈을 보낸다. 10만 원이 넘으면 승인을 받고, 1,000만 원이 넘으면 보내지 않는다.
#[tool(gate = transfer_gate)]
pub async fn transfer(cx: &ToolContext, to: String, amount: u64) -> ToolResult<String> {
    // 승인을 거쳐 실행되면 승인한 사람이 있다. gate가 열었으면 None이다.
    let approver = cx.approved_by();
    cx.data::<Bank>().transfer(&to, amount, approver).await?;
    Ok(format!("{amount}원을 보냈다"))
}

fn transfer_gate(args: &TransferArgs, _cx: &ToolContext) -> PermissionDecision {
    if args.amount > 10_000_000 {
        PermissionDecision::deny("한 번에 1,000만 원을 넘게 보낼 수 없다") // 묻지 않고 거절한다
    } else if args.amount > 100_000 {
        PermissionDecision::approval(format!("{}에게 {}원을 보낼까요?", args.to, args.amount))
            .expires_in(Duration::from_hours(1)) // 한 시간 안에 답이 없으면 보내지 않는다
    } else {
        PermissionDecision::Open
    }
}

/// 저장소에 push한다.
#[tool(gate = push_gate)]
pub async fn push(cx: &ToolContext, repo: String, branch: String) -> ToolResult<String> {
    cx.data::<Git>().push(&repo, &branch).await?;
    Ok(format!("{repo}에 {branch}를 push했다"))
}

fn push_gate(args: &PushArgs, _cx: &ToolContext) -> PermissionDecision {
    if args.branch == "main" {
        return PermissionDecision::deny("main에는 직접 push하지 않는다");
    }
    // 기억을 내놓는다. 저장소를 키에 넣어서, "계속"이라고 하면 같은 저장소의 push만 다시 묻지 않는다.
    PermissionDecision::approval(format!("{}에 push할까요?", args.repo))
        .remember(format!("github.push:{}", args.repo))
}

// ---- examples/tools.md lines 347–354 ----

/// 릴리스를 준비한다.
#[tool]
async fn plan_release(cx: &ToolContext, version: String) -> ToolResult<String> {
    let question = cx
        .post_question(
            Question::new("릴리스 노트를 고객에게도 보낼까요?")
                .choices(["보낸다", "보내지 않는다"]),
        )
        .await?;
    Ok(format!(
        "{version} 준비를 시작했다. 질문 {}의 답은 나중에 메시지로 온다.",
        question.id
    ))
}

/// `plan_release` for the tests: the page's function is private, and `#[tool]` keeps its
/// visibility.
pub fn plan_release_tool() -> Tool {
    plan_release()
}

// ---- the tools of examples/testing.md "기다리지 않는 질문" ----

/// 릴리스를 빌드한다. 테스트가 `Hold`로 붙잡아 둘 수 있다.
#[tool]
pub async fn build(cx: &ToolContext) -> ToolResult<String> {
    cx.data::<Hold>().wait().await;
    Ok("빌드했다".into())
}

/// 정한 환경에 배포한다.
#[tool]
pub async fn deploy(env: String) -> ToolResult<String> {
    Ok(format!("{env}에 배포했다"))
}
