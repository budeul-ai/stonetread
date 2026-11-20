use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::tool_context;

#[derive(Default, Clone)]
struct Mailer(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

/// 메일 발송기에 전달할 메시지를 기록한다.
#[tool(approval)]
async fn send_mail(
    cx: &ToolContext,
    to: String,
    subject: String,
    body: String,
) -> ToolResult<String> {
    cx.data::<Mailer>()
        .0
        .lock()
        .unwrap()
        .push(format!("{to}: {subject} — {body}"));
    Ok(format!("{to}에게 보냈다"))
}

#[tokio::main]
async fn main() {
    let mailer = Mailer::default();
    let cx = tool_context("assistant")
        .requested_by(Author::user("1"))
        .data(mailer.clone())
        .build();

    // .call(..)은 ToolResult<ToolOutput>을 돌려준다. 모델이 읽는 글은 .content다.
    let out = send_mail()
        .call(cx, json!({"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}))
        .await
        .expect("send_mail이 실패하면 안 된다");
    assert_eq!(out.content, "team@example.com에게 보냈다");
    assert_eq!(mailer.0.lock().unwrap().len(), 1);
    println!("모든 검증을 통과했습니다.");
}
