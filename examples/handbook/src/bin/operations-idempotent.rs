use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use stonetread::Outcome;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;

#[derive(Default)]
struct Mailbox {
    deliveries: HashMap<String, String>,
    attempts: usize,
}

#[derive(Clone, Default)]
struct Mailer(Arc<Mutex<Mailbox>>);

impl Mailer {
    fn send_once(&self, key: String, to: String) -> ToolResult<String> {
        let mut mailbox = self.0.lock().unwrap();
        mailbox.attempts += 1;
        if let Some(receipt) = mailbox.deliveries.get(&key) {
            return Ok(receipt.clone());
        }
        mailbox
            .deliveries
            .insert(key, format!("{to}에게 발송했습니다."));
        // 메일을 접수한 서비스가 첫 응답을 돌려주기 전에 연결이 끊긴다.
        Err(ToolError::unknown("발송 영수증을 받지 못했습니다."))
    }
}

/// 배포 일정을 메일로 알린다. 같은 호출에 대해서는 영수증을 재사용한다.
#[tool(approval, idempotent)]
async fn send_mail(cx: &ToolContext, to: String) -> ToolResult<String> {
    let key = format!("{}/{}", cx.scope(), cx.tool_call_id());
    cx.data::<Mailer>().send_once(key, to)
}

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let mailer = Mailer::default();
    let model = ScriptedProvider::new()
        .then_call("send_mail", json!({"to": "team@example.test"}))
        .then_text("발송했습니다.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("writer")
                .model("scripted")
                .tool(send_mail)
                .build()?,
        )
        .data(mailer.clone())
        .build()
        .await?;
    let thread = ThreadId::parse("ops-mail")?;
    let me = Author::user("editor");
    let request = RunRequest::new(&thread, "writer")
        .message(Message::user("팀에 배포 일정을 알려 줘.").author(me.clone()));
    let first = runtime.run(request).await?.wait().await?;
    let Outcome::Interrupted(questions) = first.outcome else {
        panic!("승인 질문을 기대했습니다.")
    };
    let approved = runtime
        .answer(&thread, [Answer::approve(&questions[0].id)], &me)
        .await?;
    assert_eq!(approved.wait().await?.outcome, Outcome::Succeeded);
    {
        let mailbox = mailer.0.lock().unwrap();
        assert_eq!((mailbox.attempts, mailbox.deliveries.len()), (2, 1));
        println!(
            "도구 실행 {}회, 발송 {}건",
            mailbox.attempts,
            mailbox.deliveries.len()
        );
    }
    model.assert_done();
    runtime.shutdown().await;
    Ok(())
}
