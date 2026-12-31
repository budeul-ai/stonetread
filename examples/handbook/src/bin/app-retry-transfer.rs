use serde_json::json;
use stonetread::prelude::*;
use stonetread::testing::ScriptedProvider;
use stonetread::{Outcome, QuestionKind};

/// 송금 접수 뒤 영수증 연결이 끊기는 상황을 재현한다.
#[tool(approval)]
async fn transfer(amount: u64) -> ToolResult<String> {
    Err(ToolError::unknown(format!(
        "{amount}원 송금 영수증을 받지 못했습니다."
    )))
}

#[tokio::main]
async fn main() -> stonetread::Result<()> {
    let model = ScriptedProvider::new()
        .then_call("transfer", json!({"amount": 200000}))
        .then_text("재송금하지 않았습니다.");
    let runtime = Runtime::builder()
        .store(MemoryStore::new())
        .model_provider(model.clone())
        .agent(
            Agent::builder("assistant")
                .model("scripted")
                .tool(transfer)
                .build()?,
        )
        .build()
        .await?;
    let thread = ThreadId::generate();
    let me = Author::user("1");
    let first = runtime
        .run(
            RunRequest::new(&thread, "assistant")
                .message(Message::user("20만 원 송금해 줘").author(me.clone())),
        )
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(asks) = first.outcome else {
        panic!("송금 승인 필요")
    };
    let next = runtime
        .answer(&thread, [Answer::approve(&asks[0].id)], &me)
        .await?
        .wait()
        .await?;
    let Outcome::Interrupted(questions) = next.outcome else {
        panic!("재송금 확인 필요")
    };
    let retry = &questions[0];
    assert_eq!(retry.kind, QuestionKind::Retry);
    let continuation = runtime
        .answer(
            &thread,
            [Answer::reject(&retry.id).reason("이미 보냈다")],
            &me,
        )
        .await?;
    println!("{}", continuation.wait().await?.text());
    runtime.shutdown().await;
    model.assert_done();
    Ok(())
}
