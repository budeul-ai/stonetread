//! examples/operations.md's `send_mail` (lines 286–293), verbatim, in its own module: the
//! name is taken by examples/tools.md's.

// Added: what the page's block names and shows elsewhere.
use super::Mailer;
use stonetread::prelude::*;

/// 메일을 보낸다. 같은 tool call로는 한 번만 나간다.
#[tool(approval, idempotent)]
async fn send_mail(cx: &ToolContext, to: String, subject: String, body: String) -> ToolResult<String> {
    // 메일 서비스가 같은 키의 두 번째 요청을 버린다. 그래서 다시 실행해도 된다.
    let key = format!("{}/{}", cx.thread_id(), cx.tool_call_id());
    cx.data::<Mailer>().send_once(&key, cx.requested_by(), &to, &subject, &body).await?;
    Ok(format!("{to}에게 보냈다"))
}

/// The page's `send_mail` for the tests: the function is private, and `#[tool]` keeps its
/// visibility.
pub fn send_mail_tool() -> Tool {
    send_mail()
}
