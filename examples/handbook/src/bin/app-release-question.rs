use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{Outcome, Question};

/// 릴리스 노트의 수신자를 묻고 준비를 계속한다.
#[tool]
async fn plan_release(cx: &ToolContext, version: String) -> ToolResult<String> {
    let question = cx
        .post_question(Question::new("고객에게도 보낼까요?").choices(["보낸다", "보내지 않는다"]))
        .await?;
    Ok(format!("{version} 준비 시작. 수신자 질문 {}", question.id))
}

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let model = ScriptedProvider::new()
        .then_call(
            "ask_user",
            json!({"question":"언제 배포할까요?","wait":true}),
        )
        .then_call("plan_release", json!({"version":"1.0"}))
        .then_text("릴리스 준비 중입니다.")
        .then_text("고객에게도 릴리스 노트를 보냅니다.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("assistant")
                .model("scripted")
                .tool(stonetread::tools::ask_user())
                .tool(plan_release)
                .build()?,
        )
        .build()
        .await?;
    let thread = ThreadId::generate();
    let me = Author::user("1");
    let first = runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("1.0 배포를 준비해 줘").author(me.clone())),
        )
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(asks) = first.outcome else {
        panic!("날짜 질문 필요")
    };
    let next = runtime
        .answer(&thread, [Answer::reply(&asks[0].id, json!("화요일"))], &me)
        .await?
        .wait()
        .await?;
    assert_eq!(next.outcome, Outcome::Succeeded);
    let recipient = &next.pending_questions[0];
    let last = runtime
        .answer(
            &thread,
            [Answer::reply(&recipient.id, json!("보낸다"))],
            &me,
        )
        .await?;
    println!("{}", last.wait().await?.text());
    runtime.shutdown().await;
    model.assert_done();
    Ok(())
}
