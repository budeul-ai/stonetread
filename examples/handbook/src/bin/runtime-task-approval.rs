//! 수신자 두 명 중 한 명에게만 발송을 허용한다. 메일은 메모리에만 기록한다.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, ensure};
use serde_json::{Value, json};
use stonetread::ToolCallStatus;
use stonetread::prelude::*;
use stonetread::testing::{Reply, ScriptedProvider};
use stonetread::{QuestionKind, TaskStatus};

#[derive(Clone, Default)]
struct Mailbox {
    recipients: Arc<Mutex<Vec<String>>>,
}

/// 회의록을 보낼 수신자를 기록한다.
#[tool(approval)]
async fn send_mail(mailbox: Data<Mailbox>, to: String) -> ToolResult<String> {
    mailbox.recipients.lock().expect("mailbox").push(to);
    Ok("기록했습니다.".into())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let model = ScriptedProvider::new()
        .then(
            Reply::call("send_mail", json!({"to": "team@example.com"}))
                .and_call("send_mail", json!({"to": "guest@example.com"})),
        )
        .then_text("수신자별로 처리했습니다.");
    let mailbox = Mailbox::default();
    let agent = Agent::builder("mail")
        .model("scripted")
        .collaboration(Collaboration::new())
        .tool(send_mail)
        .build()?;
    let rt = Runtime::builder()
        .delegated_approvals(true)
        .store(MemoryStore::new())
        .agent(agent)
        .model_provider(model.clone())
        .data(mailbox.clone())
        .build()
        .await?;
    let thread = ThreadId::generate();
    let owner = Author::user("sam");
    let task = rt
        .start_task(TaskRequest::new(
            &thread,
            "mail",
            &owner,
            "minutes-1",
            "두 사람에게 회의록 보내기",
        ))
        .await?;

    let questions = tokio::time::timeout(Duration::from_secs(10), task.wait_for_questions(&owner))
        .await??
        .context("승인 요청이 없습니다.")?;
    ensure!(questions.len() == 2 && mailbox.recipients.lock().expect("mailbox").is_empty());
    let mut answers = Vec::new();
    for q in questions {
        ensure!(q.origin.task.as_deref() == Some(task.id()));
        ensure!(q.kind == QuestionKind::Approval && q.tool.as_deref() == Some("send_mail"));
        let args: Value = serde_json::from_str(q.arguments.as_deref().context("호출 인자 누락")?)?;
        // 이 예제에서는 두 수신자를 확인한 사용자의 선택을 재현한다.
        answers.push(if args["to"] == "team@example.com" {
            Answer::approve(&q.id)
        } else {
            Answer::reject(&q.id)
        });
    }
    rt.answer(&thread, answers, &owner).await?;
    let done = tokio::time::timeout(Duration::from_secs(10), task.wait()).await??;
    let calls = task.tool_outcomes(&owner).await?;
    ensure!(done.status == TaskStatus::Completed);
    ensure!(calls.len() == 2 && calls[0].tool_call_id != calls[1].tool_call_id);
    ensure!(calls.iter().any(|c| c.status == ToolCallStatus::Succeeded));
    ensure!(calls.iter().any(|c| c.status == ToolCallStatus::Rejected));
    ensure!(*mailbox.recipients.lock().expect("mailbox") == ["team@example.com"]);
    model.assert_done();
    rt.shutdown().await;
    println!("업무 완료 · 모의 발송 1건, 거절 1건");
    Ok(())
}
