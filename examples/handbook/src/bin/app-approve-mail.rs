use serde_json::json;
use std::time::Duration;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{ErrorCode, Outcome, RunStatus};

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
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let provider = ScriptedProvider::new()
        .then_call("send_mail", json!({"to": "team@example.com", "subject": "회의 취소", "body": "내일 회의는 취소합니다."}))
        .then_text("보냈습니다");
    let mailer = Mailer::default(); // 보내지 않고 기억만 한다

    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(provider.clone())
        .agent(
            Agent::builder("assistant")
                .model("scripted")
                .tool(send_mail)
                .build()?,
        )
        .data(mailer.clone())
        .worker(stonetread::WorkerSettings {
            flush_interval: Duration::from_millis(1), // 테스트가 쓰기 주기를 오래 기다리지 않게
            ..stonetread::WorkerSettings::default()
        })
        .build()
        .await?;
    let thread = ThreadId::generate();
    let me = Author::user("1");

    // 1. run이 승인 질문을 남기고 끝난다. 메일은 아직 나가지 않았다.
    let run = runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("팀에 회의 취소 메일 보내 줘").author("user:1"))
                .requested_by(me.clone()),
        )
        .await?;
    let result = run.wait().await?;
    let Outcome::Interrupted(asks) = &result.outcome else {
        panic!("승인에서 멈춰야 한다: {:?}", result.outcome);
    };
    assert_eq!(mailer.0.lock().unwrap().len(), 0);

    // 2. 승인을 기다리는 동안 한 번 더 말한다. assistant의 run은 줄에서 기다린다.
    let waiting = runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("제목에 [공지]를 붙여 줘").author("user:1")),
        )
        .await?;
    assert_eq!(waiting.status, RunStatus::Queued);

    // 3. 승인하면 따로 된 run이 생기지 않는다. 돌아오는 handle은 같은 사람(user:1)이 시켜 줄에서 기다리던 그 run의 것이다.
    let resumed = runtime
        .answer(&thread, [Answer::approve(&asks[0].id)], &me)
        .await?;
    assert_eq!(resumed.run_id, waiting.run_id);

    // 4. 그 run이 승인된 도구부터 실행하고, 쌓인 메시지까지 읽고 대본의 다음 줄로 답한다.
    let result = resumed.wait().await?;
    assert!(matches!(result.outcome, Outcome::Succeeded));
    assert_eq!(result.text(), "보냈습니다");
    assert_eq!(mailer.0.lock().unwrap().len(), 1);
    assert_eq!(provider.requests().len(), 2); // 멈춰 있는 동안 모델을 부르지 않았다
    assert!(
        provider.requests()[1]
            .messages()
            .iter()
            .any(|m| m.text().contains("[공지]"))
    );

    // 5. 같은 질문에 다시 답할 수 없다.
    let again = runtime
        .answer(&thread, [Answer::approve(&asks[0].id)], &me)
        .await;
    assert_eq!(again.unwrap_err().code(), ErrorCode::QuestionNotPending);
    provider.assert_done();

    runtime.shutdown().await;
    println!("모든 검증을 통과했습니다.");
    Ok(())
}
